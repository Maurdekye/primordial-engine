//! pe-app's world model (`FaultWorld`, which wraps pe-replica's `PeWorld` in the app and its harnesses) answers as
//! `PeWorld` does. A `WorldModel` method `FaultWorld` doesn't name runs the trait's default, not `PeWorld`'s, so each
//! one it must forward has a row here, and the guard lists every method of the trait: a new one fails it until it is
//! forwarded, or named as left to its default. (The ground rule's row is `tests/grounds.rs`.)

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use pe_app::fault::FaultWorld;
use pe_replica::l4log::{L4LogReport, L4Logs};
use pe_replica::mock::MockClock;
use pe_replica::rerun::{MaskReport, RerunDone};
use pe_replica::{KeptPolicy, PeWorld, ReplicaConfig, ReplicaImpl, WorldModel};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{
    ChainHead, Class, Cut, CutRef, DomainId, EntrySource, FinalCut, Finalized, Frame, Hash, HostTime, LineId,
    MemberKey, ObjectId, Offset, Pos, Replica, SignedEntry,
};
use pe_sim::Transform;
use pe_world::components::{Body, body_kind};
use pe_world::preset::{Preset, Session, m1_session};
use pe_world::{BlobStore, Input, World, perm};

const LINE: LineId = LineId(Hash([7; 32]));
const K: u64 = 8;
const CLOCK: MockClock = MockClock { rate: pe_seams::SimRate::DEFAULT, start: HostTime(1_000_000_000) };

/// Every `WorldModel` method, as pe-replica's `world.rs` declares them.
const METHODS: [&str; 60] = [
    "ancestry",
    "ancestry_in",
    "apply",
    "begin_reads",
    "body",
    "claims",
    "copy_objects_from",
    "copy_table_rows_from",
    "cut_base_rows_of",
    "declared_touches",
    "domain",
    "empty",
    "end_frame",
    "end_reads",
    "hands",
    "import",
    "leaves_of",
    "logic_stage",
    "maintain_transforms",
    "module_sources",
    "nesting_of",
    "object_rows_of",
    "object_ids",
    "objects_in",
    "is_pose",
    "phase",
    "physical",
    "physical_key",
    "players",
    "predicted_from",
    "preview_move",
    "preview_pose",
    "record_diff",
    "reports_non_entry_writes",
    "reports_owners",
    "reports_reads",
    "reports_writes",
    "respawn_point",
    "restore",
    "root",
    "root_with",
    "save",
    "saved_any",
    "script_activations",
    "scripted",
    "set_canonical",
    "set_local",
    "set_scratch",
    "settings",
    "snapshot",
    "snapshot_of",
    "take_cut_leaves",
    "take_replay_from",
    "take_cut_rows",
    "tree",
    "view_objects",
    "write_grounds",
    "write_physics",
    "write_poses",
    "written_since",
];

/// The names of the `fn`s declared at one indent in the block of `src` that opens with the line `open`.
fn fns_in(src: &str, open: &str) -> BTreeSet<String> {
    let at = src.find(open).unwrap_or_else(|| panic!("no `{open}`"));
    let block = &src[at..];
    let end = block.find("\n}\n").expect("the block's end");
    (block[..end].lines())
        .filter_map(|l| l.strip_prefix("    fn "))
        .map(|l| l.split(['(', '<']).next().expect("a name").to_string())
        .collect()
}

/// The methods `FaultWorld` leaves to the trait's defaults: the script rows (`script_activations`, S2 v1.7's vote
/// holds and replay from an activation; `module_sources`, S2 v1.18). Their defaults (no modules) keep the app's script
/// vote holds off, as they have always been there; switching them on is its own change, with the joins that hold a
/// script tested holding it.
const LEFT_TO_DEFAULTS: [&str; 2] = ["module_sources", "script_activations"];

/// The guard: the trait declares exactly `METHODS`, and `FaultWorld` names every one of them but `LEFT_TO_DEFAULTS`,
/// so no other runs the trait's default in place of `PeWorld`'s. Red: `FaultWorld` without a forward.
#[test]
fn fault_world_names_every_world_model_method_but_those_left_to_defaults() {
    let declared = fns_in(include_str!("../../pe-replica/src/world.rs"), "pub trait WorldModel");
    let methods: BTreeSet<String> = METHODS.iter().map(|m| m.to_string()).collect();
    assert_eq!(declared, methods, "WorldModel changed: forward the new method in FaultWorld, and list it here");
    let named = fns_in(include_str!("../src/fault.rs"), "impl WorldModel for FaultWorld");
    let left: BTreeSet<String> = methods.difference(&named).cloned().collect();
    let expected: BTreeSet<String> = LEFT_TO_DEFAULTS.iter().map(|m| m.to_string()).collect();
    assert_eq!(left, expected, "FaultWorld leaves these to the trait's defaults");
}

fn keys() -> TestKeys {
    TestKeys::new(3, 2)
}

fn member(i: usize) -> MemberKey {
    keys().key(i)
}

#[derive(Default)]
struct Source {
    entries: BTreeMap<Frame, Vec<SignedEntry>>,
}

impl EntrySource for Source {
    fn final_cut(&self) -> Option<&FinalCut> {
        None
    }
    fn entries_at(&self, frame: Frame) -> Option<&[SignedEntry]> {
        Some(self.entries.get(&frame).map_or(&[][..], Vec::as_slice))
    }
    fn kept_from(&self) -> Frame {
        Frame(0)
    }
    fn keep_final_from(&mut self, _cv: Frame, _floor: Frame) {}
    fn take_changed_from(&mut self) -> Option<Frame> {
        None
    }
}

fn config() -> ReplicaConfig {
    let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
    config.cut_every = K;
    config
}

/// The friend test's plane with two members.
fn plane() -> World {
    plane_of(&[(0, perm::ADMIN | perm::EDIT), (1, perm::EDIT)])
}

/// The friend test's plane with `members` (each a test key's index and its permissions).
fn plane_of(members: &[(usize, u32)]) -> World {
    let s = Session {
        seed: 5,
        origin: Pos::ORIGIN,
        preset: Preset::Plane,
        line: LINE,
        rate: pe_seams::SimRate::DEFAULT,
        gravity: pe_world::GRAVITY,
        agree: b"pe-agree's settings".to_vec(),
        members: members.iter().map(|&(i, p)| (member(i), p)).collect(),
    };
    m1_session(&s, BlobStore::default()).expect("the plane")
}

/// `physical_key` (E4) is `PeWorld`'s through `FaultWorld`, and the replica over it, which then reads `physical` again
/// only when the key changes, reaches the same roots as over `PeWorld`. Red: the default, no key.
#[test]
fn through_pe_app_s_world_the_physical_key_is_pe_world_s() {
    let world = plane();
    let pe = PeWorld::new(world.clone(), DomainId(0));
    let fault = FaultWorld::new(PeWorld::new(world, DomainId(0)), None);
    assert!(pe.physical_key().is_some());
    assert_eq!(fault.physical_key(), pe.physical_key());
    let mut s = Source::default();
    let mut r = ReplicaImpl::new(fault, config()).expect("a replica");
    let mut p = ReplicaImpl::new(pe, config()).expect("a replica");
    r.advance(Frame(40), &mut s);
    p.advance(Frame(40), &mut s);
    assert_eq!(r.world().physical_key(), p.world().physical_key());
    assert_eq!(r.grid_root(Frame(40)), p.grid_root(Frame(40)));
    assert_eq!((r.faults(), p.faults()), (0, 0));
}

/// The friend test's void (world-model.md 8.2) through pe-app's world model: a body off the plane's edge falls, and
/// past `VOID_DEPTH` it is put back at the spawn (`respawn_point`), with the same roots as over `PeWorld`. Red: the
/// default `respawn_point`, `None`, never respawns, and the body falls on.
#[test]
fn through_pe_app_s_world_a_body_that_falls_into_the_void_is_put_back_at_the_spawn() {
    let mut world = plane();
    let body = world.body_of(member(0)).expect("member 0's body");
    let edge = pe_world::preset::PLANE_SIDE / 2.0;
    let off = Pos::ORIGIN.checked_add(Offset([edge + 5.0, 0.0, 0.0])).expect("in range");
    world.insert(body, Transform::at(off)).expect("its place");
    let spawn = (world.join_spawn() - Pos::ORIGIN).0;
    let fault = FaultWorld::new(PeWorld::new(world.clone(), DomainId(0)), None);
    assert_eq!(fault.respawn_point(), Some(world.join_spawn()));
    let mut s = Source::default();
    let mut r = ReplicaImpl::new(fault, config()).expect("a replica");
    let mut p = ReplicaImpl::new(PeWorld::new(world, DomainId(0)), config()).expect("a replica");
    let feet = |w: &World| (w.store().world_transform(body).expect("placed").pos - Pos::ORIGIN).0;
    let mut low = f64::MAX;
    for n in 1..=240u64 {
        r.advance(Frame(n), &mut s);
        low = low.min(feet(r.world().world())[1]);
    }
    p.advance(Frame(240), &mut s);
    assert!(low < -5.0, "it fell: {low}");
    let end = feet(r.world().world());
    assert!((0..3).all(|i| (end[i] - spawn[i]).abs() < 0.01), "put back at the spawn {spawn:?}: {end:?}");
    assert_eq!(r.grid_root(Frame(240)), p.grid_root(Frame(240)));
    assert_eq!((r.faults(), p.faults()), (0, 0));
}

/// The pit's source: entries by frame, the changes it reports, and the history horizon it gives (P2).
#[derive(Default)]
struct PitSource {
    entries: BTreeMap<Frame, Vec<SignedEntry>>,
    changed: Option<Frame>,
}

impl PitSource {
    fn add(&mut self, e: SignedEntry) {
        let f = e.entry.stamp;
        let at = self.entries.entry(f).or_default();
        at.push(e);
        at.sort_by_key(|e| (e.entry.chain, e.entry.seq));
        self.changed = Some(self.changed.map_or(f, |c| c.min(f)));
    }
}

impl EntrySource for PitSource {
    fn final_cut(&self) -> Option<&FinalCut> {
        None
    }
    fn entries_at(&self, frame: Frame) -> Option<&[SignedEntry]> {
        Some(self.entries.get(&frame).map_or(&[][..], Vec::as_slice))
    }
    fn kept_from(&self) -> Frame {
        Frame(0)
    }
    fn keep_final_from(&mut self, _cv: Frame, _floor: Frame) {}
    fn take_changed_from(&mut self) -> Option<Frame> {
        self.changed.take()
    }
    fn horizon(&self) -> Option<Frame> {
        Some(Frame(0))
    }
}

/// A 24-ball pit with four members. Every 6 frames one member, in turn, pushes a ball a fixed LCG picks, to frame
/// 400; the push stamped at 60 is held back and returned.
fn pushed_pit() -> (World, PitSource, SignedEntry) {
    let keys = TestKeys::new(9, 4);
    let session = Session {
        seed: 11,
        origin: Pos::ORIGIN,
        preset: Preset::BallPit { balls: 24 },
        line: LINE,
        rate: pe_seams::SimRate::DEFAULT,
        gravity: pe_world::GRAVITY,
        agree: b"pe-agree's settings".to_vec(),
        members: (0..4).map(|i| (keys.key(i), perm::ADMIN | perm::EDIT)).collect(),
    };
    let world = m1_session(&session, BlobStore::default()).expect("the pit");
    let balls: Vec<ObjectId> =
        world.store().iter::<Body>().filter(|(_, b)| b.kind == body_kind::DYNAMIC).map(|(id, _)| id).collect();
    let mut builders: Vec<EntryBuilder> = (0..4).map(|i| EntryBuilder::on_line(&keys, i, LINE)).collect();
    let (mut s, mut late) = (PitSource::default(), None);
    let mut x: u64 = 0x2545_F491_4F6C_DD1D;
    for (n, f) in (6..416).step_by(6).enumerate() {
        x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        let ball = balls[(x >> 33) as usize % balls.len()];
        let side = if (x >> 13) & 1 == 0 { 1.0 } else { -1.0 };
        let input = Input::Push { object: ball, impulse: [0.3 * side, 0.4, 0.2], at: None };
        let e = builders[n % 4].next(Class::Input, Frame(f), Bytes::from(input.encode()));
        if f == 60 {
            late = Some(e);
        } else {
            s.add(e);
        }
    }
    (world, s, late.expect("the push at 60"))
}

/// The cut at `frame`, at `height`: every chain's last entry stamped below it.
fn cut_at(s: &PitSource, height: u64, frame: u64) -> Cut {
    let mut heads: BTreeMap<_, ChainHead> = BTreeMap::new();
    for e in s.entries.range(..Frame(frame)).flat_map(|(_, es)| es) {
        let h = ChainHead { chain: e.entry.chain, author: e.entry.author, seq: e.entry.seq, entry: e.id() };
        if heads.get(&h.chain).is_none_or(|old| old.seq < h.seq) {
            heads.insert(h.chain, h);
        }
    }
    Cut { at: CutRef { line: LINE, height, frame: Frame(frame) }, heads: heads.into_values().collect() }
}

/// What a masked re-run job did on the pushed pit over `world`: every cut to 160 final at once, then the push stamped
/// at 60 arrives, below the floor, and its job runs (masked, with the whole copy beside it as the check) until it
/// reaches the present. Its end, the masked chases' reports, every final root, the root log's rows per cut and the
/// faults.
type MaskedRun = (RerunDone, Vec<MaskReport>, Vec<Hash>, Vec<u32>, u64);

fn masked_job<W>(wrap: impl FnOnce(PeWorld) -> W) -> MaskedRun
where
    W: WorldModel<Saved = World> + Clone + Send + 'static,
{
    let (world, mut s, late) = pushed_pit();
    let mut config = config();
    config.kept = KeptPolicy { every: 16, window: 10_000, max_bytes: usize::MAX };
    config.masked_jobs = true;
    config.masked_check = true;
    let sink = Arc::new(Mutex::new(L4LogReport::default()));
    let logs = L4Logs { couplings: true, moves: false, rows: false };
    let mut live = ReplicaImpl::new(wrap(PeWorld::new(world, DomainId(0))), config)
        .expect("a replica")
        .with_reruns()
        .with_l4_logs(logs, sink.clone());
    let mut roots = Vec::new();
    for (height, f) in (K..=160).step_by(K as usize).enumerate() {
        live.advance(Frame(f), &mut s);
        let cut = cut_at(&s, height as u64 + 1, f);
        let root = live.root_at_cut(&cut, &mut s).expect("a root");
        roots.push(root);
        assert_eq!(live.finalize(&FinalCut { cut, root, voters: vec![] }, &mut s), Finalized::Agreed);
    }
    s.add(late);
    let mut present = 160;
    while live.last_rerun().is_none() && present < 400 {
        present += 2;
        live.advance(Frame(present), &mut s);
    }
    let done = live.last_rerun().cloned().expect("the job reached the present");
    let rows = sink.lock().unwrap_or_else(|e| e.into_inner()).root_rows.clone();
    (done, live.l4_masked_runs().to_vec(), roots, rows, live.faults())
}

/// L4's default-on piece 3 (@engine-architect's ruling (c)): a write outside the frame's entries to a record a masked
/// chase serves from the replaced history sends the job whole by name. The pushed pit's floor (a static, so leafed: L8)
/// is moved at frame 100's `maintain_transforms` by an amount read from the world root (`FaultWorld::with_stray_write`),
/// so the replay writes another pose there than the replaced history did. The masked chase goes whole at 100 as
/// `non_entry_write`, and every root the check compared is the whole copy's. Red: the check removed, the copy serves
/// the floor's replaced record at the cuts, and its roots differ from the whole copy's.
#[test]
fn a_write_outside_entries_to_a_leafed_record_sends_the_job_whole() {
    let (world, _, _) = pushed_pit();
    let floor = (world.store().iter::<Body>())
        .find(|(_, b)| b.kind == body_kind::STATIC)
        .map(|(id, _)| id)
        .expect("the pit's static");
    let run = masked_job(|w| FaultWorld::new(w, None).with_stray_write(Frame(100), floor));
    let [r] = run.1.as_slice() else { panic!("one masked job: {:?}", run.1) };
    let violation = r.violation.map(|(v, _)| v);
    assert_eq!(violation, Some(pe_replica::l4mask::Violation::NonEntryWrite), "{r:?}");
    assert_eq!((r.mismatches, r.first_mismatch), (0, None), "every compared root is the whole copy's: {r:?}");
}

/// Re-solve step 4's L4 through pe-app's world model: the pushed pit's late push re-runs masked over `FaultWorld` as
/// over `PeWorld`. The same chase report (its reach, its end at P0, every masked root the whole copy's), the same job
/// end, roots and faults, and the live root log records the same rows at each cut (`reports_writes`,
/// `take_cut_leaves`, `root_with`, `take_cut_rows` and the rest are `PeWorld`'s). Red: `FaultWorld` without the L4
/// hooks, whose defaults refuse the masked job (it runs whole) and record no root.
#[test]
fn through_pe_app_s_world_a_late_push_re_runs_masked_as_over_pe_world() {
    let pe = masked_job(|w| w);
    let fault = masked_job(|w| FaultWorld::new(w, None));
    let [r] = pe.1.as_slice() else { panic!("one masked chase over PeWorld: {:?}", pe.1) };
    assert!(r.end.is_some() && r.refused.is_none(), "it chased to P0: {r:?}");
    assert_eq!((r.mismatches, r.p0_equal), (0, Some(true)), "every masked root is the whole copy's: {r:?}");
    assert!(!pe.3.is_empty(), "the root log recorded");
    assert_eq!(fault.1, pe.1, "the same masked chase");
    assert_eq!(fault.0, pe.0, "the same job end");
    assert_eq!(fault.2, pe.2, "the same final roots");
    assert_eq!(fault.3, pe.3, "the same root log rows");
    assert_eq!(fault.4, pe.4, "the same faults");
}

/// The re-run threading fix (@neon-reviewer's Medium): a build's replica runs each re-run job on a thread of its own.
/// Here pe-app is built as a build has it (no `cfg(test)`), so `pe_app::world::with_reruns` takes its threaded branch.
/// The pushed pit's late push arrives below the floor after every cut to 160 went final; its job ends, is reported on
/// a thread of its own, and swaps in with no fault. Red: `with_reruns` stepping each job on the simulation thread
/// (v0.1.3 and v0.1.4): the job's report says it ran on the driver's thread.
#[test]
fn a_build_s_replica_runs_its_re_run_jobs_on_a_thread_of_their_own() {
    let (world, mut s, late) = pushed_pit();
    let replica =
        ReplicaImpl::new(FaultWorld::new(PeWorld::new(world, DomainId(0)), None), config()).expect("a replica");
    let mut live = pe_app::world::with_reruns(replica);
    for (height, f) in (K..=160).step_by(K as usize).enumerate() {
        live.advance(Frame(f), &mut s);
        let cut = cut_at(&s, height as u64 + 1, f);
        let root = live.root_at_cut(&cut, &mut s).expect("a root");
        assert_eq!(live.finalize(&FinalCut { cut, root, voters: vec![] }, &mut s), Finalized::Agreed);
    }
    s.add(late);
    let mut ended = Vec::new();
    let (mut present, start) = (160, std::time::Instant::now());
    // The job steps on its own thread in wall time: the present moves on two frames each 5 ms to 400, then waits there.
    while live.last_rerun().is_none() && start.elapsed() < Duration::from_secs(60) {
        present = (present + 2).min(400);
        live.advance(Frame(present), &mut s);
        ended.extend(live.resim_report().ended.into_iter().filter(|r| r.frames > 0 && r.from <= Frame(60)));
        std::thread::sleep(Duration::from_millis(5));
    }
    let done = live.last_rerun().cloned().expect("the job reached the present");
    ended.extend(live.resim_report().ended.into_iter().filter(|r| r.frames > 0 && r.from <= Frame(60)));
    assert!(done.base <= Frame(60), "the job re-ran from the push at 60: {done:?}");
    let jobs: Vec<_> = ended.iter().map(|r| (r.from, r.on_thread, r.finished)).collect();
    assert!(!jobs.is_empty(), "the job was reported");
    assert!(jobs.iter().all(|&(_, on_thread, finished)| on_thread && finished), "on a thread of its own: {jobs:?}");
    assert_eq!(live.faults(), 0);
}
