//! The fault bundle (divergence.md 6): written on every repair past rung 1 and on every root split.
//!
//! pe-diverge fills what it knows, the state at `Cv` and the entries from `Cv` to `C` among it (captured before rung
//! 2's import moves `Cv` past them; [`crate::evidence`]); the embedding (pe-app) adds the build before writing the
//! file. The format is versioned and decodes without panicking. On a non-admin's machine the
//! file is discarded with the world when they leave (9.6).

use bytes::Bytes;
use pe_seams::{ChainHead, CutRef, Frame, Hash, LeafKey, LineId, MemberKey, Record};

use crate::evidence::{get_heads, put_heads};
use crate::msg::{DecodeError, EncodeError, Reader, put_bytes, put_cut, put_key, put_record};

/// 2: `stuck` (4.3). 3: `state_at_cv` holds a [`crate::CvState`], and `entries` are filled (6); the layout is v2's.
/// 4: `cut_heads` (@shader-reviewer on 59c742c7). 5: `trusted_imports` (v0.1.3's joiner refresh). 6: `runner` and
/// `modules` (script modules, divergence.md 6).
pub const BUNDLE_VERSION: u8 = 6;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FaultBundle {
    /// Engine build id, platform and CPU features, self-test result: filled by the embedding.
    pub build: String,
    pub cv: Option<(CutRef, Hash)>,
    /// The cut that diverged; its line names the world version.
    pub cut: CutRef,
    pub agreed_root: Hash,
    pub my_root: Hash,
    pub voters: Vec<MemberKey>,
    /// The differing leaves.
    pub differing: Vec<LeafKey>,
    /// Their records under my root, before the import, when my tree was trusted.
    pub mine: Vec<Record>,
    /// Their records under the agreed root.
    pub theirs: Vec<Record>,
    /// The rung that cured it (2 to 5), or 0 for a root split.
    pub rung: u8,
    pub sources: Vec<MemberKey>,
    pub nanos_taken: u64,
    /// The state at `Cv` for the cells holding the differing objects, and the entries from `Cv` to `C`, opaque here:
    /// added by the embedding.
    pub state_at_cv: Bytes,
    pub entries: Vec<Bytes>,
    /// Empty, unless the ladder stopped (4.3): then each repeated failure, named (the rung, the reason and the
    /// differing leaves), one per key seen.
    pub stuck: Vec<String>,
    /// `C`'s heads, with the evidence (6): a replay takes its root at `C` with exactly the entries `C` includes. The
    /// carried entries can hold more, stamped below `C` but included only by a later cut.
    pub cut_heads: Vec<ChainHead>,
    /// The cuts at which this machine voted a root it imported on trust from a donor, not one it computed (v0.1.3's
    /// joiner refresh at `n = 2`, divergence.md 4.5b), with the donor: a divergence through one of them points at the
    /// trust step, not at stepping (@engine-architect's guard 2). Empty in the usual case.
    pub trusted_imports: Vec<(CutRef, MemberKey)>,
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
            cv: None,
            cut: CutRef { line: LineId::default(), height: 0, frame: Frame(0) },
            agreed_root: Hash::ZERO,
            my_root: Hash::ZERO,
            voters: Vec::new(),
            differing: Vec::new(),
            mine: Vec::new(),
            theirs: Vec::new(),
            rung: 0,
            sources: Vec::new(),
            nanos_taken: 0,
            state_at_cv: Bytes::new(),
            entries: Vec::new(),
            stuck: Vec::new(),
            cut_heads: Vec::new(),
            trusted_imports: Vec::new(),
            runner: None,
            modules: Vec::new(),
        }
    }
}

impl FaultBundle {
    /// A file name for the bundle: the line, the cut's height and frame, and the rung (0 for a root split), so a
    /// split's bundle and a repair's at one cut never share a name (@shader-reviewer, L5); a stopped ladder's ends in
    /// `-stuck`.
    pub fn name(&self) -> String {
        let l = &self.cut.line.0.0;
        let stuck = if self.stuck.is_empty() { "" } else { "-stuck" };
        format!(
            "fault-{:02x}{:02x}{:02x}{:02x}-{}-{}-r{}{}.pefault",
            l[0], l[1], l[2], l[3], self.cut.height, self.cut.frame.0, self.rung, stuck
        )
    }

    pub fn encode(&self) -> Result<Bytes, EncodeError> {
        let mut w = vec![BUNDLE_VERSION];
        put_bytes(&mut w, self.build.as_bytes());
        match &self.cv {
            Some((c, h)) => {
                w.push(1);
                put_cut(&mut w, c);
                w.extend_from_slice(&h.0);
            }
            None => w.push(0),
        }
        put_cut(&mut w, &self.cut);
        w.extend_from_slice(&self.agreed_root.0);
        w.extend_from_slice(&self.my_root.0);
        put_keys(&mut w, &self.voters);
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
        put_bytes(&mut w, &self.state_at_cv);
        w.extend_from_slice(&(self.entries.len() as u32).to_le_bytes());
        for e in &self.entries {
            put_bytes(&mut w, e);
        }
        w.extend_from_slice(&(self.stuck.len() as u32).to_le_bytes());
        for s in &self.stuck {
            put_bytes(&mut w, s.as_bytes());
        }
        put_heads(&mut w, &self.cut_heads)?;
        w.extend_from_slice(&(self.trusted_imports.len() as u32).to_le_bytes());
        for (c, k) in &self.trusted_imports {
            put_cut(&mut w, c);
            w.extend_from_slice(&k.0);
        }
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
        let cv = match r.u8()? {
            0 => None,
            1 => Some((r.cut()?, r.hash()?)),
            _ => return Err(DecodeError::Tag),
        };
        let cut = r.cut()?;
        let agreed_root = r.hash()?;
        let my_root = r.hash()?;
        let voters = get_keys(&mut r)?;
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
        let state_at_cv = r.bytes(usize::MAX)?;
        let n = bounded(&mut r, 4)?;
        let mut entries = Vec::with_capacity(n);
        for _ in 0..n {
            entries.push(r.bytes(usize::MAX)?);
        }
        let n = bounded(&mut r, 4)?;
        let mut stuck = Vec::with_capacity(n);
        for _ in 0..n {
            stuck.push(String::from_utf8(r.bytes(usize::MAX)?.to_vec()).map_err(|_| DecodeError::Tag)?);
        }
        let cut_heads = get_heads(&mut r)?;
        let n = bounded(&mut r, 32 + 8 + 8 + 32)?;
        let mut trusted_imports = Vec::with_capacity(n);
        for _ in 0..n {
            trusted_imports.push((r.cut()?, MemberKey(r.hash()?.0)));
        }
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
            cv,
            cut,
            agreed_root,
            my_root,
            voters,
            differing,
            mine,
            theirs,
            rung,
            sources,
            nanos_taken,
            state_at_cv,
            entries,
            stuck,
            cut_heads,
            trusted_imports,
            runner,
            modules,
        })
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
            proof: vec![Node::Inner { prefix: Nibbles::default(), children: vec![(5, Hash([2; 32]))] }],
        };
        let b = FaultBundle {
            build: "pe 0.0.0 x86_64".into(),
            cv: Some((CutRef { line, height: 1, frame: Frame(8) }, Hash([2; 32]))),
            cut: CutRef { line, height: 2, frame: Frame(16) },
            agreed_root: Hash([3; 32]),
            my_root: Hash([4; 32]),
            voters: vec![MemberKey([5; 32])],
            differing: vec![LeafKey::Object(ObjectId::from_u128(5)), LeafKey::Table(1)],
            mine: vec![rec(&[1, 2])],
            theirs: vec![rec(&[3, 4])],
            rung: 2,
            sources: vec![MemberKey([5; 32])],
            nanos_taken: 3,
            state_at_cv: Bytes::from_static(&[7; 10]),
            entries: vec![Bytes::from_static(&[8; 3])],
            stuck: Vec::new(),
            cut_heads: vec![pe_seams::ChainHead {
                chain: pe_seams::ChainId(Hash([9; 32])),
                author: MemberKey([10; 32]),
                seq: 4,
                entry: pe_seams::EntryRef(Hash([11; 32])),
            }],
            trusted_imports: vec![(CutRef { line, height: 3, frame: Frame(24) }, MemberKey([12; 32]))],
            runner: Some(Bytes::from_static(b"wasmtime 99; fuel on")),
            modules: vec![(Hash([13; 32]), Some(Bytes::from_static(&[0, 97, 115, 109]))), (Hash([14; 32]), None)],
        };
        let e = b.encode().unwrap();
        assert_eq!(FaultBundle::decode(&e), Ok(b.clone()));
        for n in 0..e.len() {
            let _ = FaultBundle::decode(&e[..n]);
        }
        assert_eq!(b.name(), "fault-01010101-2-16-r2.pefault");
        // A stopped ladder's bundle (4.3): only `Config` differs, a one-byte key.
        let s = FaultBundle {
            differing: vec![LeafKey::Config],
            stuck: vec!["rung 2: the patch stayed incomplete; differing: Config".into()],
            ..b
        };
        let e = s.encode().unwrap();
        assert_eq!(FaultBundle::decode(&e), Ok(s.clone()));
        for n in 0..e.len() {
            let _ = FaultBundle::decode(&e[..n]);
        }
        assert_eq!(s.name(), "fault-01010101-2-16-r2-stuck.pefault");
    }
}
