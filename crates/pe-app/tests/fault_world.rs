//! pe-app's world model (`FaultWorld`, which wraps pe-replica's `PeWorld` in the app and its harnesses) answers as
//! `PeWorld` does. A `WorldModel` method `FaultWorld` doesn't name runs the trait's default, not `PeWorld`'s, so each
//! one it must forward has a row here, and the guard lists every method of the trait: a new one fails it until it is
//! forwarded, or named as left to its default. (The ground rule's row is `tests/grounds.rs`.)

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use pe_app::fault::FaultWorld;
use pe_replica::mock::MockClock;
use pe_replica::{PeWorld, ReplicaConfig, ReplicaImpl, WorldModel};
use pe_seams::test_util::TestKeys;
use pe_seams::{
    DomainId, EntrySource, FinalCut, Frame, Hash, HostTime, LineId, MemberKey, Offset, Pos, Replica, SignedEntry,
};
use pe_sim::Transform;
use pe_world::preset::{Preset, Session, m1_session};
use pe_world::{BlobStore, World, perm};

const LINE: LineId = LineId(Hash([7; 32]));
const K: u64 = 8;
const CLOCK: MockClock = MockClock { rate: pe_seams::SimRate::DEFAULT, start: HostTime(1_000_000_000) };

/// Every `WorldModel` method, as pe-replica's `world.rs` declares them.
const METHODS: [&str; 42] = [
    "apply",
    "body",
    "claims",
    "copy_objects_from",
    "declared_touches",
    "domain",
    "empty",
    "end_frame",
    "hands",
    "import",
    "leaves_of",
    "logic_stage",
    "maintain_transforms",
    "module_sources",
    "phase",
    "physical",
    "physical_key",
    "players",
    "predicted_from",
    "preview_pose",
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
    "tree",
    "view_objects",
    "write_grounds",
    "write_physics",
    "write_poses",
];

/// The methods `FaultWorld` leaves to the trait's defaults:
/// - re-solve step 4's L4 hooks. Their defaults refuse a masked re-run job, which then runs whole, so in the app every
///   job runs whole until L4 forwards them.
/// - the script rows (`script_activations`, S2 v1.7's vote holds and replay from an activation; `module_sources`,
///   S2 v1.18). Their defaults (no modules) keep the app's script vote holds off, as they have always been there;
///   switching them on is its own change, with the joins that hold a script tested holding it.
const LEFT_TO_DEFAULTS: [&str; 8] = [
    "copy_objects_from",
    "declared_touches",
    "leaves_of",
    "module_sources",
    "reports_writes",
    "root_with",
    "script_activations",
    "take_cut_leaves",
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

/// The guard: the trait declares exactly `METHODS`, and `FaultWorld` names every one of them but `LEFT_TO_DEFAULTS`.
/// Red: `FaultWorld` without a forward (on 8837a2061 it lacked write_grounds, respawn_point and physical_key).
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
    let s = Session {
        seed: 5,
        origin: Pos::ORIGIN,
        preset: Preset::Plane,
        line: LINE,
        rate: pe_seams::SimRate::DEFAULT,
        gravity: pe_world::GRAVITY,
        agree: b"pe-agree's settings".to_vec(),
        members: vec![(member(0), perm::ADMIN | perm::EDIT), (member(1), perm::EDIT)],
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
