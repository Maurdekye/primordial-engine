//! `replay-bundle <file.pefault> [--max-frames N] [--allow-runner-mismatch]` (divergence.md 6): replay a fault bundle
//! on this machine and build.
//!
//! **Script modules:** before loading any module it compares this build's script runner's identity with the bundle's,
//! and refuses a mismatch, printing both, unless `--allow-runner-mismatch`, which runs anyway and marks every line it
//! prints. A bundle with no identity over a state with module rows is refused the same way. It loads each carried
//! module with pe-logic's `load_metered` (its bytes must hash to the hash they're filed under), and the world's rows
//! activate them at their frames as live. A module the state names that the bundle carries only by hash, or not at
//! all, is named, and the replay stops.
//!
//! It imports the bundle's state at its base (a kept state at or below the last frame in step, j) into an empty replica
//! over the real world (pe-replica's `PeWorld`) as a signed image (`import_signed`, checked against my root there),
//! steps the carried entries that the bundle's heads at `at` include, and prints this build's root at every cut-grid
//! frame from the base up to the signature frame the desync was found at (`at`, k), then which root it reached at `at`
//! (this machine's, the peer's, or neither). Two machines' printouts, or two builds', differ first at the first grid
//! frame after the frame that diverged. Each root is the replica's `grid_root` there; the frames are capped
//! (`--max-frames`, 600 by default).
//!
//! Blobs are content-addressed and not in the hash tree, so a bundle does not carry them. A world whose objects name
//! blobs replays only where those blobs are in the local store ([`replay_with`]); a missing mesh is named, and the
//! replay stops [I].

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use pe_diverge::{BaseState, FaultBundle};
use pe_replica::logic::LogicRunner;
use pe_replica::mock::MockClock;
use pe_replica::{PeWorld, ReplicaConfig, ReplicaImpl};
use pe_seams::{
    ChainHead, Cut, CutImport, CutRef, EntrySource, Frame, Hash, HostTime, ImportError, LeafKey, ObjectId, Replica,
    SignedEntry, SimRate,
};
use pe_world::components::Collider;
use pe_world::{BlobStore, World};

/// The default cap on the frames replayed.
pub const MAX_FRAMES: u64 = 600;

/// How many times an import answering `Pending` is given again before the replay gives up.
const IMPORT_TRIES: u32 = 10_000;

/// What a replay found.
#[derive(Debug)]
pub struct Report {
    /// The base's frame, and `at`'s.
    pub base: u64,
    pub at: u64,
    /// This build's root at each cut-grid frame from the base up, or why it has none.
    pub roots: Vec<(u64, Result<Hash, String>)>,
    /// The root at `at`, when the frames reached it.
    pub at_root: Option<Hash>,
    /// The differing objects' leaf hashes at `at` (none with a whole image: the tree-walk diff names them).
    pub objects: Vec<(ObjectId, Option<Hash>)>,
    /// Carried entries that the heads at `at` do not include (this machine hadn't applied them): left out.
    pub not_in_heads: usize,
    /// Run with `--allow-runner-mismatch` on a runner whose identity differs from the bundle's: every line is marked.
    pub other_runner: bool,
}

impl Report {
    /// The first frame whose root differs between two reports, if any.
    pub fn first_difference(&self, other: &Report) -> Option<u64> {
        self.roots.iter().zip(&other.roots).find(|(a, b)| a.0 == b.0 && a.1 != b.1).map(|(a, _)| a.0)
    }
}

/// The bundle's entries, by frame in their agreed order: a replay's entry source.
struct BundleSource {
    entries: BTreeMap<Frame, Vec<SignedEntry>>,
    kept_from: Frame,
}

impl EntrySource for BundleSource {
    fn entries_at(&self, frame: Frame) -> Option<&[SignedEntry]> {
        if frame < self.kept_from {
            return None;
        }
        Some(self.entries.get(&frame).map_or(&[][..], Vec::as_slice))
    }
    fn kept_from(&self) -> Frame {
        self.kept_from
    }
    fn take_changed_from(&mut self) -> Option<Frame> {
        None
    }
}

/// The heads at `frame`: `base`'s, advanced by the entries stamped below `frame`.
pub fn heads_at(base: &[ChainHead], entries: &[SignedEntry], frame: u64) -> Vec<ChainHead> {
    let mut heads: BTreeMap<_, ChainHead> = base.iter().map(|h| (h.chain, *h)).collect();
    for e in entries.iter().filter(|e| e.entry.stamp.0 < frame) {
        let h = ChainHead { chain: e.entry.chain, author: e.entry.author, seq: e.entry.seq, entry: e.id() };
        if heads.get(&h.chain).is_none_or(|old| old.seq < h.seq) {
            heads.insert(h.chain, h);
        }
    }
    heads.into_values().collect()
}

/// Replay `b` on this build, at most `max_frames` frames from its base, refusing a runner whose identity differs from
/// the bundle's unless `allow_other_runner`.
pub fn replay(b: &FaultBundle, max_frames: u64, allow_other_runner: bool) -> Result<Report, String> {
    replay_with(b, max_frames, BlobStore::default(), allow_other_runner)
}

/// [`replay`], with a local blob store: blobs are not in the bundle (they are content-addressed, outside the tree).
pub fn replay_with(
    b: &FaultBundle,
    max_frames: u64,
    blobs: BlobStore,
    allow_other_runner: bool,
) -> Result<Report, String> {
    if b.state_at_base.is_empty() {
        return Err("the bundle carries no state at a base (evidence_skipped)".into());
    }
    let state =
        BaseState::decode(&b.state_at_base).map_err(|e| format!("the state at the base does not decode: {e:?}"))?;
    let entries = b
        .entries
        .iter()
        .map(|e| SignedEntry::decode(e).map_err(|e| format!("an entry does not decode: {e:?}")))
        .collect::<Result<Vec<_>, _>>()?;
    let rate = SimRate::new(state.rate_hz).ok_or(format!("the bundle's rate {} Hz is not a rate", state.rate_hz))?;
    let clock = MockClock { rate, start: HostTime(0) };
    let config = ReplicaConfig::new(rate, Duration::from_millis(133), Arc::new(clock));
    let grid = config.cut_every.max(1);
    let mut world = World::new(0, blobs);
    world.set_rate(rate);
    let runner = LogicRunner::with_defaults().map_err(|e| format!("no script runner: {e}"))?;
    // The runner's identity first, before any module is loaded (divergence.md 6).
    let mine = pe_replica::ScriptRunner::identity(&runner);
    let other_runner = match &b.runner {
        Some(theirs) if *theirs == mine => false,
        Some(theirs) if allow_other_runner => {
            eprintln!("runner differs: the bundle's {}, this build's {}", hex_bytes(theirs), hex_bytes(&mine));
            true
        }
        Some(theirs) => {
            return Err(format!(
                "the bundle's script runner differs from this build's (bundle {}, here {}); \
                 --allow-runner-mismatch replays anyway",
                hex_bytes(theirs),
                hex_bytes(&mine)
            ));
        }
        None => false,
    };
    // The carried modules, each checked against the hash it is filed under, then loaded as metered.
    let inbox = runner.inbox();
    for (h, bytes) in &b.modules {
        if let Some(bytes) = bytes {
            inbox.load_metered(bytes, *h).map_err(|e| format!("module {} does not load: {e:?}", hex(h)))?;
        }
    }
    let runner = Box::new(runner);
    let mut replica = ReplicaImpl::new(PeWorld::new(world, state.domain), config)
        .map_err(|e| format!("no replica: {e:?}"))?
        .with_runner(runner);
    let base = state.frame.0;
    // The heads at `at`, when the bundle names them: the carried entries can hold more, stamped below `at` but not
    // applied here (a late entry the source held). Only the entries they include are stepped.
    let effective: Vec<SignedEntry> = if b.heads.is_empty() {
        entries.clone()
    } else {
        let at = Cut { at: CutRef { line: b.line, height: u64::MAX, frame: b.at }, heads: b.heads.clone() };
        entries.iter().filter(|e| at.includes(&e.entry.chain, e.entry.seq)).cloned().collect()
    };
    let not_in_heads = entries.len() - effective.len();
    let mut source = BundleSource { entries: BTreeMap::new(), kept_from: state.frame };
    for e in &effective {
        source.entries.entry(e.entry.stamp).or_default().push(e.clone());
    }
    let import = CutImport {
        blobs: vec![],
        cut: Cut { at: CutRef { line: b.line, height: u64::MAX, frame: state.frame }, heads: state.heads.clone() },
        target_root: state.root,
        records: state.records.clone(),
        absent: Vec::new(),
        physics: state.physics.clone(),
    };
    let mut tries = 0;
    loop {
        match replica.import_signed(state.frame, state.root, import.clone(), &source) {
            Ok(_) => break,
            Err(ImportError::Pending) if tries < IMPORT_TRIES => tries += 1,
            // A small simulation blob (a mesh of 256 bytes or less) the bundle cannot carry and this store lacks:
            // pe-world refuses the import (world-model.md 3.4), so name it as the check below names a larger one.
            Err(ImportError::MissingBlob(h)) => return Err(format!("blob {} is not in the local store", hex(&h))),
            Err(e) => return Err(format!("the state at the base does not import: {e:?}")),
        }
    }
    // Modules the state names: a bundle without a runner identity over them is refused, as is one that lacks one.
    let named = replica.module_sources();
    if !named.is_empty() && b.runner.is_none() && !allow_other_runner {
        return Err("the state has script modules, but the bundle records no runner identity".into());
    }
    for (h, _) in &named {
        if !b.modules.iter().any(|(m, bytes)| m == h && bytes.is_some()) {
            return Err(format!("module {} is named by the state but not carried by the bundle", hex(h)));
        }
    }
    // A mesh the local store lacks would show as a false divergence: name it and stop (@design-reviewer and
    // @shader-reviewer on 59c742c7).
    let w = replica.world().world();
    for id in w.store().objects() {
        if let Some(shape) = w.store().get::<Collider>(id)
            && !shape.mesh.is_none()
            && w.blobs().get(&shape.mesh).is_none()
        {
            let h: String = shape.mesh.hash.iter().map(|b| format!("{b:02x}")).collect();
            return Err(format!("blob {h} (object {}'s mesh) is not in the local store", id.to_u128()));
        }
    }
    let at = b.at.0;
    let last = at.min(base.saturating_add(max_frames));
    let mut roots = Vec::new();
    for f in (base..=last).filter(|f| f.is_multiple_of(grid)) {
        // Step to just past `f` before asking for its root, so every root is taken near the present, whatever the
        // replica's keyframe retention (@design-reviewer on 59c742c7).
        replica.advance(Frame(f + 1), &mut source);
        roots.push((f, replica.grid_root(Frame(f)).ok_or_else(|| "not kept".to_string())));
    }
    let at_root = roots.last().filter(|r| r.0 == at).and_then(|r| r.1.clone().ok());
    let ids: Vec<ObjectId> = b
        .differing
        .iter()
        .filter_map(|k| if let LeafKey::Object(o) | LeafKey::Placed(o) = k { Some(*o) } else { None })
        .collect();
    let objects = match at_root.and_then(|r| replica.tree(&r)) {
        Some(tree) => tree.object_hashes(&ids),
        None => Vec::new(),
    };
    Ok(Report { base, at, roots, at_root, objects, not_in_heads, other_runner })
}

fn hex(h: &Hash) -> String {
    h.0.iter().map(|b| format!("{b:02x}")).collect()
}

fn hex_bytes(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let Some(path) = args.get(1) else {
        eprintln!("usage: replay-bundle <file.pefault> [--max-frames N] [--allow-runner-mismatch]");
        std::process::exit(2);
    };
    let max = match args.iter().position(|a| a == "--max-frames") {
        Some(i) => args.get(i + 1).and_then(|n| n.parse().ok()).unwrap_or(MAX_FRAMES),
        None => MAX_FRAMES,
    };
    let bytes = std::fs::read(path).unwrap_or_else(|e| {
        eprintln!("cannot read {path}: {e}");
        std::process::exit(1);
    });
    let b = FaultBundle::decode(&bytes).unwrap_or_else(|e| {
        eprintln!("not a fault bundle: {e:?}");
        std::process::exit(1);
    });
    let allow = args.iter().any(|a| a == "--allow-runner-mismatch");
    // pe-logic's runner needs its own native stack (logic.md 3.6): the replay runs on a thread that has it.
    let stack = LogicRunner::with_defaults().map_or(64 << 20, |r| r.thread_stack());
    let worker = b.clone();
    let result = std::thread::Builder::new()
        .stack_size(stack)
        .spawn(move || replay(&worker, max, allow))
        .expect("a replay thread")
        .join()
        .unwrap_or_else(|_| Err("the replay panicked".into()));
    let r = result.unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(1);
    });
    // Every line marked when the runner differs from the bundle's (`--allow-runner-mismatch`).
    let mark = if r.other_runner { "[other runner] " } else { "" };
    macro_rules! println {
        ($($t:tt)*) => { std::println!("{mark}{}", format!($($t)*)) };
    }
    if r.not_in_heads > 0 {
        println!(
            "note: {} carried entries are not in the heads at {} (this machine hadn't applied them); left out",
            r.not_in_heads, r.at
        );
    }
    for (f, root) in &r.roots {
        match root {
            Ok(h) => println!("frame {f} root {}", hex(h)),
            Err(e) => println!("frame {f} no root: {e}"),
        }
    }
    match r.at_root {
        Some(h) if h == b.my_root => println!("frame {}: this build reproduces this machine's root", r.at),
        Some(h) if h == b.their_root => println!("frame {}: this build reproduces the peer's root", r.at),
        Some(h) => println!("frame {}: this build reaches neither root ({})", r.at, hex(&h)),
        None => println!("frame {}: not reached within {max} frames", r.at),
    }
    for (id, h) in &r.objects {
        match h {
            Some(h) => println!("object {} {}", id.to_u128(), hex(h)),
            None => println!("object {} absent", id.to_u128()),
        }
    }
}
