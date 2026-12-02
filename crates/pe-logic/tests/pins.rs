//! Pins per field and kept pins (logic.md 3.5; design-pins-fields r2, @fable-reviewer's rows), through the order the
//! runner computes (`run::world_order`) over hand-made manifests.

use std::collections::BTreeSet;
use std::sync::Arc;

use pe_core::Hash;
use pe_logic::manifest::{Access, Component, Fields, Grain, Manifest, Stage, System};
use pe_logic::order::{At, Order, Physics, PinUse, Why};
use pe_logic::run::{self, CyclePin, Field, PinField, WHOLE};
use pe_seams::replica::{CycleHow, CycleNote, NoteField};
use pe_sim::ComponentId;

/// C has fields hp (0) and max (1); D and E link the cycle.
const C: ComponentId = ComponentId(ComponentId::FIRST_USER + 1);
const D: ComponentId = ComponentId(ComponentId::FIRST_USER + 2);
const E: ComponentId = ComponentId(ComponentId::FIRST_USER + 3);
const T: ComponentId = ComponentId::TRANSFORM;
const NAMES: [(&str, ComponentId); 4] = [("C", C), ("D", D), ("E", E), ("pe.Transform", T)];

fn key(k: u8) -> Hash {
    Hash([k; 32])
}

fn g(a: Access, reads: Fields, writes: Fields, prev: Fields) -> (Access, Grain) {
    (a, Grain { reads, writes, prev })
}

fn all(a: Access) -> (Access, Grain) {
    (a, Grain::whole(a))
}

fn list(l: &[u32]) -> Fields {
    Fields::List(l.to_vec())
}

fn none() -> Fields {
    Fields::none()
}

/// A one-system script `k`, born `born`, its system `name` binding `bound` (component name, access and grain).
fn script(k: u8, born: u64, name: &str, stage: Stage, bound: &[(&str, (Access, Grain))]) -> (Hash, u64, Manifest) {
    let components =
        NAMES.iter().map(|(n, _)| Component { name: n.to_string(), size: 8, align: 4, fields: Vec::new() }).collect();
    let system = System {
        name: name.into(),
        stage,
        creates: false,
        physics: false,
        bound: bound.iter().map(|(c, (a, _))| (c.to_string(), *a)).collect(),
        grain: bound.iter().map(|(_, (_, g))| g.clone()).collect(),
        reads_other: vec![],
        prev_other: vec![],
        emits: vec![],
    };
    let m = Manifest {
        abi: 1,
        sdk: 3,
        batch_addr: 0,
        batch_cap: 0,
        components,
        systems: vec![system],
        modes: vec![],
        bytes: Arc::from([]),
    };
    (key(k), born, m)
}

/// The order over `scripts`, with `pins`: the widened nodes, the systems' names and the order.
fn order_of(
    scripts: &[(Hash, u64, Manifest)],
    physics: &Physics<Field>,
    pins: &[CyclePin],
) -> (Vec<pe_logic::order::Node<run::SystemKey, Field>>, Vec<String>, Order<Field>) {
    let ids: Vec<ComponentId> = NAMES.iter().map(|(_, id)| *id).collect();
    let mut nodes = Vec::new();
    let mut names = Vec::new();
    for (k, born, m) in scripts {
        nodes.extend(run::nodes_of(*k, *born, m, &ids));
        names.extend(m.systems.iter().map(|s| (*k, s.name.clone())));
    }
    let refs: Vec<(Hash, &str)> = names.iter().map(|(k, n)| (*k, n.as_str())).collect();
    let (nodes, _, o) = run::world_order(nodes, &refs, physics, pins);
    (nodes, names.into_iter().map(|(_, n)| n).collect(), o)
}

/// The reads into system `r` (by index) that go one step late, as (writer index, field).
fn late(o: &Order<Field>, r: usize) -> BTreeSet<(usize, Field)> {
    (o.breaks.iter())
        .filter_map(|b| match (b.from, b.to, &b.why) {
            (At::System(w), At::System(to), Why::Read(f)) if to == r => Some((w, *f)),
            _ => None,
        })
        .collect()
}

fn pin(k: u8, system: &str, component: ComponentId, field: PinField, kept: bool) -> CyclePin {
    CyclePin { script: key(k), system: system.into(), component, field, kept }
}

/// R writes D and reads C's hp and max; X reads D and writes E; W reads E and writes C's hp and max: the cycle
/// R -> X -> W -> R. Optionally a second writer `M` of max that is on no cycle.
fn cycle(w_writes: &[u32], with_m: bool) -> Vec<(Hash, u64, Manifest)> {
    let mut s = vec![
        script(
            1,
            1,
            "w",
            Stage::PrePhysics,
            &[("E", all(Access::Read)), ("C", g(Access::Write, none(), list(w_writes), none()))],
        ),
        script(
            2,
            2,
            "r",
            Stage::PrePhysics,
            &[("C", g(Access::Read, list(&[0, 1]), none(), none())), ("D", all(Access::Write))],
        ),
        script(3, 3, "x", Stage::PrePhysics, &[("D", all(Access::Read)), ("E", all(Access::Write))]),
    ];
    if with_m {
        s.push(script(4, 4, "m", Stage::PrePhysics, &[("C", g(Access::Write, none(), list(&[1]), none()))]));
    }
    s
}

/// One writer of both fields: a pin on hp selects W, so R's read of max from W goes late with it, and X reads on
/// time (@fable-reviewer's F1: no delay the cycle doesn't need).
#[test]
fn a_field_pin_takes_its_writers_other_reads_with_it() {
    let pins = [pin(2, "r", C, PinField::Field(0), false)];
    let (_, _, o) = order_of(&cycle(&[0, 1], false), &Physics::default(), &pins);
    assert_eq!(o.pins, [PinUse::Cut]);
    assert_eq!(late(&o, 1), BTreeSet::from([(0, (C, 0)), (0, (C, 1))]), "both of W's reads into R: {o:?}");
    assert!(late(&o, 2).is_empty() && late(&o, 0).is_empty(), "X and W read on time: {o:?}");
}

/// Two writers: W writes hp (on the cycle), M writes max (on none). The pin on hp cuts only W, and R reads max from M
/// this step: "cut hp, keep max on time" holds because different systems write them.
#[test]
fn with_two_writers_a_field_pin_keeps_the_other_field_on_time() {
    let pins = [pin(2, "r", C, PinField::Field(0), false)];
    let (_, _, o) = order_of(&cycle(&[0], true), &Physics::default(), &pins);
    assert_eq!(o.pins, [PinUse::Cut]);
    assert_eq!(late(&o, 1), BTreeSet::from([(0, (C, 0))]), "only hp, from W: {o:?}");
}

/// A field pin on a reader of the whole component (manifest v2, or no field list) cuts its writer too: a writer of
/// the whole component writes the field.
#[test]
fn a_field_pin_works_on_a_whole_component_reader() {
    let mut s = cycle(&[0, 1], false);
    s[0] = script(1, 1, "w", Stage::PrePhysics, &[("E", all(Access::Read)), ("C", all(Access::Write))]);
    s[1] = script(2, 2, "r", Stage::PrePhysics, &[("C", all(Access::Read)), ("D", all(Access::Write))]);
    let (_, _, o) = order_of(&s, &Physics::default(), &[pin(2, "r", C, PinField::Field(0), false)]);
    assert_eq!(o.pins, [PinUse::Cut]);
    assert!(late(&o, 1).iter().any(|&(w, f)| w == 0 && f == (C, WHOLE)), "R reads C late from W: {o:?}");
}

/// A kept pin on hp, then a cut pin on all of C (field rows apply first): the kept pin decides W, so the cut is
/// shadowed, naming it, and R reads both fields this step; the default rule breaks the cycle elsewhere.
#[test]
fn a_kept_field_row_under_a_cut_component_row_keeps_its_writer() {
    let pins = [pin(2, "r", C, PinField::Field(0), true), pin(2, "r", C, PinField::All, false)];
    let (_, _, o) = order_of(&cycle(&[0, 1], false), &Physics::default(), &pins);
    assert_eq!(o.pins, [PinUse::Kept, PinUse::Shadowed(0)]);
    assert!(late(&o, 1).is_empty(), "R reads on time: {o:?}");
    assert!(!o.breaks.is_empty(), "the cycle is broken somewhere else: {o:?}");
}

/// A kept pin turns the author's `prev` mark current: R marked hp `prev`, so it ran before W; kept, it runs after.
#[test]
fn a_kept_pin_overrides_the_authors_prev_mark() {
    let s = vec![
        script(1, 1, "w", Stage::PrePhysics, &[("C", g(Access::Write, none(), list(&[0]), none()))]),
        script(2, 2, "r", Stage::PrePhysics, &[("C", g(Access::Read, none(), none(), list(&[0])))]),
    ];
    let place = |o: &Order<Field>, i: usize| o.pre.iter().position(|&x| x == i).unwrap();
    let (_, _, before) = order_of(&s, &Physics::default(), &[]);
    assert!(place(&before, 1) < place(&before, 0), "the mark: R before W");
    let (nodes, _, o) = order_of(&s, &Physics::default(), &[pin(2, "r", C, PinField::Field(0), true)]);
    assert_eq!(o.pins, [PinUse::Kept]);
    assert!(nodes[1].prev.is_empty() && nodes[1].reads.contains(&(C, 0)), "{:?}", nodes[1]);
    assert!(place(&o, 0) < place(&o, 1), "kept: W before R: {o:?}");
}

/// A kept pin turns the implied Transform read current too (an all-`prev` `reads:` list). Declared `pre_physics`,
/// the reader can't run after PHYSICS, which writes Transform, so the read is still late: the pin isn't honoured.
#[test]
fn a_kept_pin_on_the_implied_transform_read_and_one_not_honoured() {
    let mut s = vec![script(2, 2, "r", Stage::PostPhysics, &[("E", all(Access::Write))])];
    s[0].2.systems[0].reads_other = vec!["D".into()];
    s[0].2.systems[0].prev_other = vec![true];
    let physics = Physics { reads: BTreeSet::from([(T, WHOLE)]), writes: BTreeSet::from([(T, 0), (T, 1), (T, 2)]) };
    let kept = [pin(2, "r", T, PinField::All, true)];
    let (nodes, _, o) = order_of(&s, &physics, &kept);
    assert!(nodes[0].prev.iter().all(|f| f.0 != T), "Transform read this step: {:?}", nodes[0]);
    assert_eq!(o.pins, [PinUse::Kept], "post_physics: after PHYSICS");
    s[0].2.systems[0].stage = Stage::PrePhysics;
    let (_, _, o) = order_of(&s, &physics, &kept);
    assert_eq!(o.pins, [PinUse::NotHonoured], "pre_physics: still late: {o:?}");
}

/// A row naming a field its component doesn't have is reported so, and `cycle_pins_of` puts field rows before their
/// component's row, by their names' bytes.
#[test]
fn rows_apply_field_first_and_an_unknown_field_is_said() {
    use pe_sim::{ComponentDesc, FieldDesc, FieldKind, Registry};
    use pe_world::cycle_pins::{PinKey, PinRow, Pins};
    let mut registry = Registry::new();
    let fields = vec![FieldDesc::new("hp", FieldKind::F32, 0, 1), FieldDesc::new("max", FieldKind::F32, 4, 1)];
    registry.register(ComponentDesc::new(C, "C", fields).unwrap()).unwrap();
    let row = |field: Option<&str>| PinKey {
        script: [2; 32],
        component: C,
        system: "r".into(),
        field: field.map(Into::into),
    };
    let pins =
        Pins::from([(row(None), PinRow::Cut), (row(Some("max")), PinRow::Kept), (row(Some("hpp")), PinRow::Cut)]);
    let got = run::cycle_pins_of(&pins, &registry);
    let fields: Vec<PinField> = got.iter().map(|p| p.field.clone()).collect();
    assert_eq!(fields, [PinField::NoSuch("hpp".into()), PinField::Field(1), PinField::All]);
    assert_eq!(got.iter().map(|p| p.kept).collect::<Vec<_>>(), [false, true, false]);
    let (_, _, o) = order_of(&cycle(&[0, 1], false), &Physics::default(), &got);
    assert_eq!(o.pins[0], PinUse::NoSuchField);
}

/// A kept row on all of C under a cut row on C.hp (field rows apply first): the field row holds hp, so the author's
/// `prev` mark on hp stands, and the kept row turns only max current (@fable-reviewer's F1).
#[test]
fn a_kept_component_row_leaves_a_field_with_its_own_row_alone() {
    let s = vec![
        script(1, 1, "w", Stage::PrePhysics, &[("C", g(Access::Write, none(), list(&[0, 1]), none()))]),
        script(2, 2, "r", Stage::PrePhysics, &[("C", g(Access::Read, none(), none(), list(&[0, 1])))]),
    ];
    let pins = [pin(2, "r", C, PinField::Field(0), false), pin(2, "r", C, PinField::All, true)];
    let (nodes, _, o) = order_of(&s, &Physics::default(), &pins);
    assert_eq!(nodes[1].prev, BTreeSet::from([(C, 0)]), "hp keeps its mark: {:?}", nodes[1]);
    assert!(nodes[1].reads.contains(&(C, 1)), "max is read this step: {:?}", nodes[1]);
    assert_eq!(o.pins, [PinUse::Unused, PinUse::Kept]);
}

/// The console's notes for `scripts` (`run::cycle_notes` over the order `Logic` computes), each system named by its
/// script's key and its name.
fn notes_of(scripts: &[(Hash, u64, Manifest)], pins: &[CyclePin]) -> Vec<CycleNote> {
    let ids: Vec<ComponentId> = NAMES.iter().map(|(_, id)| *id).collect();
    let (mut nodes, mut at, mut names) = (Vec::new(), Vec::new(), Vec::new());
    for (k, born, m) in scripts {
        nodes.extend(run::nodes_of(*k, *born, m, &ids));
        for (pi, s) in m.systems.iter().enumerate() {
            at.push((*k, pi));
            names.push((*k, s.name.as_str()));
        }
    }
    let o = run::FrameOrder::compute(nodes, &at, &names, &Physics::default(), pins);
    let name = |a: run::OrderAt| {
        let (k, pi) = a?;
        let m = &scripts.iter().find(|s| s.0 == k)?.2;
        Some((k.0, m.systems[pi].name.clone()))
    };
    run::cycle_notes(&o, name)
}

fn sys_of(k: u8, name: &str) -> Option<([u8; 32], String)> {
    Some(([k; 32], name.into()))
}

/// @fable-reviewer's row: one writer of both fields and a cut row on hp. hp's line says the pin, max's says it goes
/// late with it (the same writer), both naming the hp row; a read marked `prev` off the cycle is listed as marked.
#[test]
fn the_notes_name_the_row_that_holds_each_line_and_list_a_marked_read() {
    let mut s = cycle(&[0, 1], false);
    s.push(script(4, 4, "m", Stage::PrePhysics, &[("C", g(Access::Read, none(), none(), list(&[0])))]));
    let notes = notes_of(&s, &[pin(2, "r", C, PinField::Field(0), false)]);
    let line = |reader: Option<([u8; 32], String)>, field: u32| {
        (notes.iter()).find(|n| n.reader == reader && n.component == C.0 && n.field == NoteField::Field(field))
    };
    let hp = line(sys_of(2, "r"), 0).expect("hp's line");
    assert_eq!((hp.how, &hp.row, &hp.writer), (CycleHow::Pinned, &Some(NoteField::Field(0)), &sys_of(1, "w")));
    let max = line(sys_of(2, "r"), 1).expect("max's line");
    assert_eq!((max.how, &max.row, &max.writer), (CycleHow::WithWriter, &Some(NoteField::Field(0)), &sys_of(1, "w")));
    let m = line(sys_of(4, "m"), 0).expect("the marked read");
    assert_eq!((m.how, &m.writer, &m.row), (CycleHow::Marked, &None, &None));
    assert!(notes.iter().all(|n| !matches!(n.how, CycleHow::Late)), "nothing late by default: {notes:?}");
}

/// A `prev` read on a cycle: W (older) reads nothing of R's but E is read by R this step, and R marks C.hp `prev`, so
/// the mark puts R before W while E puts W before R. The default rule runs W first, breaking the mark: R reads hp this
/// step, and the note says so rather than "one step late" (@fable-reviewer's F2).
#[test]
fn a_marked_read_a_cycle_broke_is_said_to_read_this_step() {
    let s = vec![
        script(
            1,
            1,
            "w",
            Stage::PrePhysics,
            &[("E", all(Access::Write)), ("C", g(Access::Write, none(), list(&[0]), none()))],
        ),
        script(
            2,
            2,
            "r",
            Stage::PrePhysics,
            &[("C", g(Access::Read, none(), none(), list(&[0]))), ("E", all(Access::Read))],
        ),
    ];
    let notes = notes_of(&s, &[]);
    let hp = (notes.iter()).find(|n| n.reader == sys_of(2, "r") && n.component == C.0).expect("hp's line");
    assert_eq!(hp.how, CycleHow::MarkedOnTime, "{notes:?}");
}
