//! The commit's preview of the world's order (logic.md 3.5, `pe_logic::preview`), over hand-made manifests: the rows
//! @fable-reviewer named at the design read.

use std::collections::BTreeSet;
use std::sync::Arc;

use pe_core::Hash;
use pe_logic::manifest::{Component, Fields, Grain, Manifest, System};
use pe_logic::order::{Physics, PinUse};
use pe_logic::preview::{Change, Decl, Hide, Kind, preview};
use pe_logic::run::{CyclePin, PinField, WHOLE};
use pe_sdk::layout::{Access, Stage};
use pe_sim::ComponentId;

const C: ComponentId = ComponentId(ComponentId::FIRST_USER + 1);
const D: ComponentId = ComponentId(ComponentId::FIRST_USER + 2);
const E: ComponentId = ComponentId(ComponentId::FIRST_USER + 3);
const LIGHT: ComponentId = ComponentId(ComponentId::FIRST_USER + 4);
const T: ComponentId = ComponentId::TRANSFORM;
const NAMES: [(&str, ComponentId); 5] = [("C", C), ("D", D), ("E", E), ("pe.Light", LIGHT), ("pe.Transform", T)];

fn key(k: u8) -> Hash {
    Hash([k; 32])
}

fn whole(a: Access) -> Grain {
    Grain::whole(a)
}

fn fields(a: Access, l: &[u32]) -> Grain {
    match a {
        Access::Read => Grain { reads: Fields::List(l.to_vec()), writes: Fields::none(), prev: Fields::none() },
        Access::Write => Grain { reads: Fields::none(), writes: Fields::List(l.to_vec()), prev: Fields::none() },
    }
}

/// A system binding `bound` (component name, access, grain).
fn sys(name: &str, stage: Stage, bound: &[(&str, Access, Grain)]) -> System {
    System {
        name: name.into(),
        stage: Some(stage),
        bound: bound.iter().map(|(c, a, _)| (c.to_string(), *a)).collect(),
        grain: bound.iter().map(|(_, _, g)| g.clone()).collect(),
        ..System::default()
    }
}

/// A script with every component of [`NAMES`] (the same ids for every script, as engine components are).
fn decl(k: u8, born: u64, systems: Vec<System>) -> Decl {
    let components =
        NAMES.iter().map(|(n, _)| Component { name: n.to_string(), size: 4, align: 4, fields: Vec::new() }).collect();
    let manifest = Manifest {
        abi: 1,
        sdk: 3,
        batch_addr: 0,
        batch_cap: 0,
        uses: vec![],
        components,
        systems,
        modes: Vec::new(),
        bytes: Arc::from([]),
    };
    Decl {
        key: key(k),
        born,
        manifest: Arc::new(manifest),
        ids: NAMES.iter().map(|(_, id)| *id).collect(),
        stopped: false,
    }
}

/// The physics step: reads all of Transform, writes its chunk, pos and rot (pe-replica's table).
fn physics() -> Physics<(ComponentId, u32)> {
    Physics { reads: BTreeSet::from([(T, WHOLE)]), writes: BTreeSet::from([(T, 0), (T, 1), (T, 2)]) }
}

/// W writes C and reads D; R writes D and reads C: a cycle, broken once.
fn cycle() -> Vec<Decl> {
    let w = sys(
        "w",
        Stage::PrePhysics,
        &[("D", Access::Read, whole(Access::Read)), ("C", Access::Write, whole(Access::Write))],
    );
    let r = sys(
        "r",
        Stage::PrePhysics,
        &[("C", Access::Read, whole(Access::Read)), ("D", Access::Write, whole(Access::Write))],
    );
    vec![decl(1, 1, vec![w]), decl(2, 2, vec![r])]
}

/// A candidate that names a field of C for the first time widens the old whole users' edges onto it: nothing in the
/// world's order changes, so nothing is printed.
#[test]
fn a_field_named_for_the_first_time_changes_nothing() {
    let world = cycle();
    let x = decl(
        3,
        u64::MAX,
        vec![sys(
            "x",
            Stage::PrePhysics,
            &[("C", Access::Read, fields(Access::Read, &[1])), ("E", Access::Write, whole(Access::Write))],
        )],
    );
    let p = preview(&world, &x, None, &physics(), &[]);
    assert_eq!(p.changes, [], "{p:?}");
    assert_eq!(p.hides, [], "{p:?}");
    assert!(p.gone.is_empty() && p.pins.is_empty());
}

/// W stops reading D: the cycle is gone, and so is its break, but nothing reads D late or on time any more, so
/// nothing is printed for it (fable's M2: a dependency that went away isn't one that moved).
#[test]
fn a_read_that_is_dropped_prints_nothing() {
    let world = cycle();
    let w = decl(1, 1, vec![sys("w", Stage::PrePhysics, &[("C", Access::Write, whole(Access::Write))])]);
    let p = preview(&world, &w, Some(key(1)), &physics(), &[]);
    assert_eq!(p.changes, [], "{p:?}");
}

/// Two scripts writing all of Light, while a third names `intensity`: the hidden write is all of Light, not the one
/// field the third happens to name.
#[test]
fn two_whole_writers_share_all_of_the_component() {
    let light = |n: &str, stage| sys(n, stage, &[("pe.Light", Access::Write, whole(Access::Write))]);
    let namer = sys("i", Stage::PrePhysics, &[("pe.Light", Access::Read, fields(Access::Read, &[1]))]);
    let world = vec![decl(1, 1, vec![light("o", Stage::PrePhysics)]), decl(2, 2, vec![namer])];
    let n = decl(3, u64::MAX, vec![light("n", Stage::PrePhysics)]);
    let p = preview(&world, &n, None, &physics(), &[]);
    let hide =
        Hide { mine: "n".into(), other: Some((key(1), "o".into())), fields: vec![(LIGHT, WHOLE)], mine_stands: true };
    assert_eq!(p.hides, [hide], "{p:?}");
}

/// A system that gives the physics step input (`physics: true`) runs before PHYSICS. Declared `post_physics`, it
/// can't, so its input reaches the next step, which the preview reports as a new dependency on PHYSICS.
#[test]
fn a_post_physics_system_that_feeds_physics_reaches_the_next_step() {
    let feeder = |stage| {
        let mut s = sys("push", stage, &[("E", Access::Write, whole(Access::Write))]);
        s.physics = true;
        decl(1, u64::MAX, vec![s])
    };
    let feeds = |p: &pe_logic::preview::Preview| {
        p.changes.iter().any(|c| c.kind == Kind::FeedsPhysics && c.now && c.from == Some((key(1), "push".into())))
    };
    assert!(feeds(&preview(&[], &feeder(Stage::PostPhysics), None, &physics(), &[])), "post: reaches the next step");
    assert!(!feeds(&preview(&[], &feeder(Stage::PrePhysics), None, &physics(), &[])), "pre: this step");
}

/// Reordering two systems of one script that write one field flips whose write stands, though no cycle drops an
/// edge: systems match by name, not index.
#[test]
fn reordering_two_writers_of_one_script_flips_whose_write_stands() {
    let a = || sys("a", Stage::PrePhysics, &[("pe.Light", Access::Write, whole(Access::Write))]);
    let b = || sys("b", Stage::PrePhysics, &[("pe.Light", Access::Write, whole(Access::Write))]);
    let world = vec![decl(1, 5, vec![a(), b()])];
    let swapped = decl(1, 5, vec![b(), a()]);
    let p = preview(&world, &swapped, Some(key(1)), &physics(), &[]);
    let a_over_b = Change {
        from: Some((key(1), "a".into())),
        to: Some((key(1), "b".into())),
        kind: Kind::Stands,
        component: Some(LIGHT),
        now: true,
    };
    assert_eq!(p.changes, [a_over_b], "{p:?}");
    assert_eq!(p.hides, [], "a script's own systems don't hide each other: {p:?}");
}

/// A pin on R's read of C cuts the cycle. Renaming R's system unhooks it, which the preview reports, with the old
/// system gone.
#[test]
fn a_rename_that_unhooks_a_pin_is_reported() {
    let world = cycle();
    let pin = CyclePin::cut(key(2), "r", C);
    let renamed = decl(
        2,
        2,
        vec![sys(
            "r2",
            Stage::PrePhysics,
            &[("C", Access::Read, whole(Access::Read)), ("D", Access::Write, whole(Access::Write))],
        )],
    );
    let p = preview(&world, &renamed, Some(key(2)), &physics(), std::slice::from_ref(&pin));
    assert_eq!(p.gone, ["r"], "{p:?}");
    assert_eq!(p.pins.len(), 1, "{p:?}");
    assert_eq!((p.pins[0].was, p.pins[0].now), (PinUse::Cut, PinUse::Unused));
    assert!(p.changes.iter().all(|c| c.from != Some((key(2), "r".into())) && c.to != Some((key(2), "r".into()))));
}

/// An older `post_physics` writer runs after a newer `pre_physics` one, so the older write stands: the direction
/// comes from the order, not the age.
#[test]
fn an_older_post_physics_writer_stands_over_a_newer_pre_physics_one() {
    let world =
        vec![decl(1, 1, vec![sys("o", Stage::PostPhysics, &[("pe.Light", Access::Write, whole(Access::Write))])])];
    let n = decl(2, u64::MAX, vec![sys("n", Stage::PrePhysics, &[("pe.Light", Access::Write, whole(Access::Write))])]);
    let p = preview(&world, &n, None, &physics(), &[]);
    let hide =
        Hide { mine: "n".into(), other: Some((key(1), "o".into())), fields: vec![(LIGHT, WHOLE)], mine_stands: false };
    assert_eq!(p.hides, [hide], "{p:?}");
}

/// A system writing only a pose's scale isn't one PHYSICS overrides (physics writes chunk, pos and rot); one writing
/// its pos is, and PHYSICS runs later, so its write stands.
#[test]
fn a_scale_writer_isnt_hidden_by_physics_and_a_pos_writer_is() {
    let s = decl(
        1,
        u64::MAX,
        vec![sys("s", Stage::PrePhysics, &[("pe.Transform", Access::Write, fields(Access::Write, &[3]))])],
    );
    assert_eq!(preview(&[], &s, None, &physics(), &[]).hides, []);
    let p = decl(
        1,
        u64::MAX,
        vec![sys("p", Stage::PrePhysics, &[("pe.Transform", Access::Write, fields(Access::Write, &[1]))])],
    );
    let hide = Hide { mine: "p".into(), other: None, fields: vec![(T, 1)], mine_stands: false };
    assert_eq!(preview(&[], &p, None, &physics(), &[]).hides, [hide]);
}

/// A kept pin on a field the candidate marks `prev` reads it this step, so the preview says the mark has no effect
/// here (design-pins-fields r2, point 5).
#[test]
fn a_prev_mark_under_a_kept_pin_is_said() {
    let prev = |l: &[u32]| Grain { reads: Fields::none(), writes: Fields::none(), prev: Fields::List(l.to_vec()) };
    let w = sys("w", Stage::PrePhysics, &[("C", Access::Write, fields(Access::Write, &[0]))]);
    let r = || sys("r", Stage::PrePhysics, &[("C", Access::Read, prev(&[0]))]);
    let world = vec![decl(1, 1, vec![w]), decl(2, 2, vec![r()])];
    let kept = CyclePin { field: PinField::Field(0), kept: true, ..CyclePin::cut(key(2), "r", C) };
    let p = preview(&world, &decl(2, 2, vec![r()]), Some(key(2)), &physics(), std::slice::from_ref(&kept));
    assert_eq!(p.kept, [("r".to_string(), (C, 0))], "{p:?}");
    assert!(p.pins.is_empty(), "{p:?}");
    let p = preview(&world, &decl(2, 2, vec![r()]), Some(key(2)), &physics(), &[]);
    assert!(p.kept.is_empty(), "no pin, no note: {p:?}");
}

/// A script's own component gets a new id each version: a pin on it moves to the new version's component of the
/// same name, its field by name, so the preview reports no change; a version without the component drops the pin.
#[test]
fn a_pin_on_an_own_component_moves_with_the_version_and_a_rename_drops_it() {
    let field = |n: &str, offset| pe_logic::manifest::Field {
        name: n.into(),
        kind: pe_sdk::layout::FieldKind::F32,
        count: 1,
        offset,
        color: None,
    };
    // Script 2's w writes its own component, r reads one field of it: a cycle through D.
    let version = |name: &str, id: ComponentId, names: [&str; 2], max: u32| {
        let mut d = decl(
            2,
            2,
            vec![
                sys(
                    "w",
                    Stage::PrePhysics,
                    &[("D", Access::Read, whole(Access::Read)), (name, Access::Write, whole(Access::Write))],
                ),
                sys(
                    "r",
                    Stage::PrePhysics,
                    &[(name, Access::Read, fields(Access::Read, &[max])), ("D", Access::Write, whole(Access::Write))],
                ),
            ],
        );
        let m = Arc::make_mut(&mut d.manifest);
        let own =
            Component { name: name.into(), size: 8, align: 4, fields: vec![field(names[0], 0), field(names[1], 4)] };
        m.components.push(own);
        d.ids.push(id);
        d
    };
    let (x1, x2, x3) = (
        ComponentId(ComponentId::FIRST_USER + 11),
        ComponentId(ComponentId::FIRST_USER + 12),
        ComponentId(ComponentId::FIRST_USER + 13),
    );
    let world = vec![version("Own", x1, ["hp", "max"], 1)];
    let pin = CyclePin { field: PinField::Field(1), ..CyclePin::cut(key(2), "r", x1) };
    // Version 2 swaps the fields' order: max is now field 0.
    let p =
        preview(&world, &version("Own", x2, ["max", "hp"], 0), Some(key(2)), &physics(), std::slice::from_ref(&pin));
    assert!(p.pins.is_empty(), "the pin moved and still cuts: {p:?}");
    assert!(p.changes.is_empty(), "{p:?}");
    let p =
        preview(&world, &version("Mine", x3, ["hp", "max"], 1), Some(key(2)), &physics(), std::slice::from_ref(&pin));
    assert_eq!(p.pins.len(), 1, "{p:?}");
    assert!(p.pins[0].dropped && p.pins[0].was == PinUse::Cut && p.pins[0].now == PinUse::Unused, "{p:?}");
}

/// A stopped script's writes hide nothing and are hidden by nothing, until a new version of it takes its place, at the
/// stopped one's age.
#[test]
fn a_stopped_script_counts_only_once_a_new_version_replaces_it() {
    let writer = |name: &str| vec![sys(name, Stage::PrePhysics, &[("C", Access::Write, whole(Access::Write))])];
    let (mut old, running) = (decl(1, 1, writer("w")), decl(2, 2, writer("v")));
    let hides = |world: &[Decl], candidate: &Decl, replaces| {
        let p = preview(world, candidate, replaces, &Physics::default(), &[]);
        p.hides.iter().map(|h| (h.other.clone(), h.mine_stands)).collect::<Vec<_>>()
    };
    let fresh = decl(3, u64::MAX, writer("u"));
    let (one, two) = (Some((key(1), "w".to_string())), Some((key(2), "v".to_string())));
    assert_eq!(hides(&[old.clone(), running.clone()], &fresh, None), [(one, true), (two.clone(), true)]);
    old.stopped = true;
    let world = [old, running];
    assert_eq!(hides(&world, &fresh, None), [(two.clone(), true)]);
    assert_eq!(
        hides(&world, &decl(1, 1, writer("w")), Some(key(1))),
        [(two, false)],
        "the older one's write is hidden"
    );
}
