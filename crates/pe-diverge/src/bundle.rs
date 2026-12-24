//! The fault bundle (divergence.md 6): written once per desync episode that outlives step 1 (the recheck), and on
//! every world taken.
//!
//! pe-diverge fills what it knows: the desync's frame, both roots, the peers, and the replay evidence, my state at a
//! kept base at or below the last frame in step with the entries from there up to the desync's frame
//! ([`crate::evidence`]); the embedding (pe-app) adds the build before writing the file. The format is versioned and
//! decodes without panicking. On a non-admin's machine the file is discarded with the world when they leave (9.6).

use bytes::Bytes;
use pe_seams::{ChainHead, Frame, Hash, LeafKey, LineId, MemberKey, Record};

use crate::evidence::{get_heads, put_heads};
use crate::msg::{DecodeError, EncodeError, Reader, put_bytes, put_key, put_record};

/// 2: `stuck` (4.3). 3: the state at `Cv` and the entries (6). 4: `cut_heads`. 5: `trusted_imports` (v0.1.3's joiner
/// refresh). 6: `runner` and `modules` (script modules, divergence.md 6). 7 (M2 F6): keyed by the line and the desync's
/// signature frame, with both roots, the peers and the last frame in step; the base's frame replaces `Cv`, and
/// `stuck` and `trusted_imports` are gone with the stop rule and the refresh. 8 (the bundle-only diff):
/// `diff_kind`, and rung 2's differing leaves filled.
pub const BUNDLE_VERSION: u8 = 8;

/// (8, the bundle-only diff) What a rung-2 bundle knows of the leaves my state differed in from the world taken.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DiffKind {
    /// Not known: no state of mine was kept at its frame as my line stepped it (its key there lacked its rows or was
    /// a late pose's preview, or my line was past it before the pull started), or the take's job ended without its
    /// swap. Every bundle but rung 2's.
    #[default]
    Unknown = 0,
    /// `differing` names them (empty: my state there was the taken world's).
    Named = 1,
    /// My entry set there wasn't the taken world's: a late entry, either way, makes the states differ where it acted,
    /// so no leaf is named.
    SetsDiffer = 2,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FaultBundle {
    /// Engine build id, platform and CPU features, self-test result: filled by the embedding.
    pub build: String,
    /// The session's line: names the world version.
    pub line: LineId,
    /// The signature frame the desync was found at (note 4.1's `since`, k).
    pub at: Frame,
    /// The members this machine was desynced with there.
    pub peers: Vec<MemberKey>,
    /// My root at `at`, and the first peer's.
    pub my_root: Hash,
    pub their_root: Hash,
    /// The last frame this machine was in step with the first peer (j), if any.
    pub last_in_step: Option<Frame>,
    /// (8, the bundle-only diff) Rung 2's: what this machine found of its own state at the taken world's frame
    /// against that world ([`pe_seams::Replica::differing_at`]); `differing` holds the leaves when they're
    /// [`DiffKind::Named`]. Unknown in every other bundle.
    pub diff_kind: DiffKind,
    pub differing: Vec<LeafKey>,
    /// Their records under my root and under the peer's, when known.
    pub mine: Vec<Record>,
    pub theirs: Vec<Record>,
    /// The rung that cured it (1 or 2), or 0 for a desync step 1 didn't cure.
    pub rung: u8,
    /// The members a world was taken from, in the order asked.
    pub sources: Vec<MemberKey>,
    pub nanos_taken: u64,
    /// The replay evidence (6): the base's frame and my root there, my whole state there ([`crate::BaseState`],
    /// encoded), and the entries from the base up to `at`, each encoded.
    pub base: Option<(Frame, Hash)>,
    pub state_at_base: Bytes,
    pub entries: Vec<Bytes>,
    /// My heads at `at`, with the evidence: a replay takes its root at `at` with exactly these entries applied.
    pub heads: Vec<ChainHead>,
    /// With the replay evidence (6): the script runner's identity (`Replica::runner_identity`, canonical bytes), and
    /// each module the world names, by hash, with its metered bytes (`Replica::module`) while the evidence stays within
    /// `B_evidence`, past it the hash alone. A world without modules carries none.
    pub runner: Option<Bytes>,
    pub modules: Vec<(Hash, Option<Bytes>)>,
}

impl Default for FaultBundle {
    fn default() -> Self {
        FaultBundle {
            build: String::new(),
            line: LineId::default(),
            at: Frame(0),
            peers: Vec::new(),
            my_root: Hash::ZERO,
            their_root: Hash::ZERO,
            last_in_step: None,
            diff_kind: DiffKind::Unknown,
            differing: Vec::new(),
            mine: Vec::new(),
            theirs: Vec::new(),
            rung: 0,
            sources: Vec::new(),
            nanos_taken: 0,
            base: None,
            state_at_base: Bytes::new(),
            entries: Vec::new(),
            heads: Vec::new(),
            runner: None,
            modules: Vec::new(),
        }
    }
}

impl FaultBundle {
    /// A file name for the bundle: the line, the desync's frame and the rung (0 for a desync step 1 didn't cure), so a
    /// desync's bundle and a cure's at one frame never share a name (@shader-reviewer, L5).
    pub fn name(&self) -> String {
        let l = &self.line.0.0;
        format!("fault-{:02x}{:02x}{:02x}{:02x}-{}-r{}.pefault", l[0], l[1], l[2], l[3], self.at.0, self.rung)
    }

    pub fn encode(&self) -> Result<Bytes, EncodeError> {
        let mut w = vec![BUNDLE_VERSION];
        put_bytes(&mut w, self.build.as_bytes());
        w.extend_from_slice(&self.line.0.0);
        w.extend_from_slice(&self.at.0.to_le_bytes());
        put_keys(&mut w, &self.peers);
        w.extend_from_slice(&self.my_root.0);
        w.extend_from_slice(&self.their_root.0);
        put_frame(&mut w, self.last_in_step);
        w.push(self.diff_kind as u8);
        w.extend_from_slice(&(self.differing.len() as u32).to_le_bytes());
        for k in &self.differing {
            put_key(&mut w, k);
        }
        for set in [&self.mine, &self.theirs] {
            w.extend_from_slice(&(set.len() as u32).to_le_bytes());
            for r in set {
                put_record(&mut w, r)?;
            }
        }
        w.push(self.rung);
        put_keys(&mut w, &self.sources);
        w.extend_from_slice(&self.nanos_taken.to_le_bytes());
        match &self.base {
            Some((f, h)) => {
                w.push(1);
                w.extend_from_slice(&f.0.to_le_bytes());
                w.extend_from_slice(&h.0);
            }
            None => w.push(0),
        }
        put_bytes(&mut w, &self.state_at_base);
        w.extend_from_slice(&(self.entries.len() as u32).to_le_bytes());
        for e in &self.entries {
            put_bytes(&mut w, e);
        }
        put_heads(&mut w, &self.heads)?;
        match &self.runner {
            Some(r) => {
                w.push(1);
                put_bytes(&mut w, r);
            }
            None => w.push(0),
        }
        w.extend_from_slice(&(self.modules.len() as u32).to_le_bytes());
        for (h, bytes) in &self.modules {
            w.extend_from_slice(&h.0);
            match bytes {
                Some(b) => {
                    w.push(1);
                    put_bytes(&mut w, b);
                }
                None => w.push(0),
            }
        }
        Ok(Bytes::from(w))
    }

    pub fn decode(bytes: &[u8]) -> Result<FaultBundle, DecodeError> {
        let mut r = Reader { b: bytes };
        if r.u8()? != BUNDLE_VERSION {
            return Err(DecodeError::Version);
        }
        let build = String::from_utf8(r.bytes(usize::MAX)?.to_vec()).map_err(|_| DecodeError::Tag)?;
        let line = LineId(r.hash()?);
        let at = Frame(r.u64()?);
        let peers = get_keys(&mut r)?;
        let my_root = r.hash()?;
        let their_root = r.hash()?;
        let last_in_step = get_frame(&mut r)?;
        let diff_kind = match r.u8()? {
            0 => DiffKind::Unknown,
            1 => DiffKind::Named,
            2 => DiffKind::SetsDiffer,
            _ => return Err(DecodeError::Tag),
        };
        let n = bounded(&mut r, 1)?; // the smallest key, `Config`, is one byte
        let mut differing = Vec::with_capacity(n);
        for _ in 0..n {
            differing.push(r.key()?);
        }
        let mut sets = [Vec::new(), Vec::new()];
        for set in &mut sets {
            let n = bounded(&mut r, 9)?;
            for _ in 0..n {
                set.push(r.record()?);
            }
        }
        let [mine, theirs] = sets;
        let rung = r.u8()?;
        let sources = get_keys(&mut r)?;
        let nanos_taken = r.u64()?;
        let base = match r.u8()? {
            0 => None,
            1 => Some((Frame(r.u64()?), r.hash()?)),
            _ => return Err(DecodeError::Tag),
        };
        let state_at_base = r.bytes(usize::MAX)?;
        let n = bounded(&mut r, 4)?;
        let mut entries = Vec::with_capacity(n);
        for _ in 0..n {
            entries.push(r.bytes(usize::MAX)?);
        }
        let heads = get_heads(&mut r)?;
        let runner = match r.u8()? {
            0 => None,
            1 => Some(r.bytes(usize::MAX)?),
            _ => return Err(DecodeError::Tag),
        };
        let n = bounded(&mut r, 32 + 1)?;
        let mut modules = Vec::with_capacity(n);
        for _ in 0..n {
            let h = r.hash()?;
            let bytes = match r.u8()? {
                0 => None,
                1 => Some(r.bytes(usize::MAX)?),
                _ => return Err(DecodeError::Tag),
            };
            modules.push((h, bytes));
        }
        if !r.b.is_empty() {
            return Err(DecodeError::Trailing);
        }
        Ok(FaultBundle {
            build,
            line,
            at,
            peers,
            my_root,
            their_root,
            last_in_step,
            diff_kind,
            differing,
            mine,
            theirs,
            rung,
            sources,
            nanos_taken,
            base,
            state_at_base,
            entries,
            heads,
            runner,
            modules,
        })
    }
}

fn put_frame(w: &mut Vec<u8>, f: Option<Frame>) {
    match f {
        Some(f) => {
            w.push(1);
            w.extend_from_slice(&f.0.to_le_bytes());
        }
        None => w.push(0),
    }
}

fn get_frame(r: &mut Reader) -> Result<Option<Frame>, DecodeError> {
    match r.u8()? {
        0 => Ok(None),
        1 => Ok(Some(Frame(r.u64()?))),
        _ => Err(DecodeError::Tag),
    }
}

fn put_keys(w: &mut Vec<u8>, v: &[MemberKey]) {
    w.extend_from_slice(&(v.len() as u32).to_le_bytes());
    for k in v {
        w.extend_from_slice(&k.0);
    }
}

/// A u32 count of items at least `min` bytes each, refused if the rest of the input cannot hold them.
fn bounded(r: &mut Reader, min: usize) -> Result<usize, DecodeError> {
    let n = r.u32()?;
    if n.saturating_mul(min) > r.b.len() {
        return Err(DecodeError::Truncated);
    }
    Ok(n)
}

fn get_keys(r: &mut Reader) -> Result<Vec<MemberKey>, DecodeError> {
    let n = bounded(r, 32)?;
    let mut v = Vec::with_capacity(n);
    for _ in 0..n {
        v.push(MemberKey(r.hash()?.0));
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pe_seams::{LineId, Nibbles, Node, ObjectId};

    #[test]
    fn a_bundle_round_trips_and_its_prefixes_never_panic() {
        let line = LineId(Hash([1; 32]));
        let rec = |b: &'static [u8]| Record {
            key: LeafKey::Object(ObjectId::from_u128(5)),
            bytes: Bytes::from_static(b),
            proof: vec![Node::Inner { prefix: Nibbles::default(), children: vec![(5, Hash([2; 32]))] }.into()],
        };
        let b = FaultBundle {
            build: "pe 0.0.0 x86_64".into(),
            line,
            at: Frame(240),
            peers: vec![MemberKey([5; 32])],
            my_root: Hash([4; 32]),
            their_root: Hash([3; 32]),
            last_in_step: Some(Frame(120)),
            diff_kind: DiffKind::Named,
            differing: vec![LeafKey::Object(ObjectId::from_u128(5)), LeafKey::Table(1)],
            mine: vec![rec(&[1, 2])],
            theirs: vec![rec(&[3, 4])],
            rung: 2,
            sources: vec![MemberKey([5; 32])],
            nanos_taken: 3,
            base: Some((Frame(120), Hash([2; 32]))),
            state_at_base: Bytes::from_static(&[7; 10]),
            entries: vec![Bytes::from_static(&[8; 3])],
            heads: vec![pe_seams::ChainHead {
                chain: pe_seams::ChainId(Hash([9; 32])),
                author: MemberKey([10; 32]),
                seq: 4,
                entry: pe_seams::EntryRef(Hash([11; 32])),
            }],
            runner: Some(Bytes::from_static(b"wasmtime 99; fuel on")),
            modules: vec![(Hash([13; 32]), Some(Bytes::from_static(&[0, 97, 115, 109]))), (Hash([14; 32]), None)],
        };
        let e = b.encode().unwrap();
        assert_eq!(FaultBundle::decode(&e), Ok(b.clone()));
        for n in 0..e.len() {
            let _ = FaultBundle::decode(&e[..n]);
        }
        assert_eq!(b.name(), "fault-01010101-240-r2.pefault");
        // A desync step 1 didn't cure, with no evidence and no last frame in step.
        let s = FaultBundle { last_in_step: None, base: None, rung: 0, ..b };
        let e = s.encode().unwrap();
        assert_eq!(FaultBundle::decode(&e), Ok(s.clone()));
        for n in 0..e.len() {
            let _ = FaultBundle::decode(&e[..n]);
        }
        assert_eq!(s.name(), "fault-01010101-240-r0.pefault");
    }
}
