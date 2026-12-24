//! Manifest v4 (SDK 4; docs/spec/logic.md 3.2): a system's context, links, methods, calls and other scripts' names.

use pe_logic::manifest::{self, Manifest};
use pe_sdk::component::{ComponentInfo, ObjectId, info};
use pe_sdk::layout::{Access, Context, FieldKind, Stage};
use pe_sdk::manifest::{Call, Fields, Grain, SystemInfo, Use, Writer};

/// The header, no script used, no component, and one step system `s` with context byte `context`, as SDK 4 lays them
/// out.
fn one_system(context: u8) -> Vec<u8> {
    let mut b = [0u8; 256];
    let mut w = Writer::new(&mut b);
    w.bytes(b"PEM1");
    for x in [1, 4, 0, 256, 0, 0, 1] {
        w.u32(x);
    }
    w.str("s");
    w.u8(1);
    w.u8(0);
    w.u8(context);
    // Bound components, other-object reads, events, calls.
    for _ in 0..4 {
        w.u32(0);
    }
    let n = w.len;
    b[..n].to_vec()
}

#[test]
fn an_sdk_4_manifest_decodes_and_an_unknown_context_is_refused() {
    let m = manifest::decode(&one_system(0)).unwrap();
    assert_eq!((m.sdk, m.systems[0].name.as_str()), (4, "s"));
    let e = manifest::decode(&one_system(9)).unwrap_err().to_string();
    assert!(e.contains("unknown context 9"), "{e}");
}

pe_sdk::component! {
    /// What a bar follows: its own `level`, and the object whose health it shows.
    pub struct Bar { target: ObjectId, level: f32, spare: [f32; 3] }
}

pe_sdk::component! {
    pub struct Health { hp: f32, max: f32 }
}

const DOOR: Use = Use { alias: "door", asset: [7; 32] };

/// `Health` as `door`'s component: another script's, by its alias.
fn doors_health() -> ComponentInfo {
    ComponentInfo { name: "door.Health", ..info::<Health>() }
}

fn decoded(uses: &[Use], systems: &[SystemInfo]) -> Result<Manifest, String> {
    let mut buf = [0u8; 4096];
    let components = [info::<Bar>(), info::<Health>(), doors_health()];
    let components = if uses.is_empty() { &components[..2] } else { &components[..] };
    let n = pe_sdk::manifest::encode(&mut buf, 1, (0, 256), uses, components, systems).expect("it fits");
    manifest::decode(&buf[..n]).map_err(|e| e.to_string())
}

/// A bar's `level` from its target's `hp`: it reads `Health { hp }` on the object its own `Bar.target` names.
const FOLLOW: SystemInfo = SystemInfo {
    name: "follow",
    context: Context::Link,
    bound: &[("Health", Access::Read), ("Bar", Access::Write)],
    grain: &[Grain::read(false, Fields::List(&[0])), Grain::write(&[0], &[1], &[])],
    through: &[Some((1, 0)), None],
    ..SystemInfo::EMPTY
};

/// It runs only when `Health.hp` or `Bar.level` changed; it reads `hp` and writes `level`.
const WAIT: SystemInfo = SystemInfo {
    name: "wait",
    bound: &[("Health", Access::Read), ("Bar", Access::Write)],
    grain: &[Grain::read(false, Fields::List(&[0])), Grain::write(&[], &[1], &[])],
    when: &[("Health", Fields::List(&[0])), ("Bar", Fields::List(&[1]))],
    ..SystemInfo::EMPTY
};

/// A system can wait only for what it reads or writes on its own object, and only a step system waits (SDK 5).
#[test]
fn a_system_waits_only_for_fields_it_uses() {
    let m = decoded(&[], &[WAIT]).unwrap();
    let when = |c: &str, f: &[u32]| (c.to_string(), manifest::Fields::List(f.to_vec()));
    assert_eq!(m.systems[0].when, [when("Health", &[0]), when("Bar", &[1])]);
    let kept: Vec<_> = m.components.iter().rev().take(2).map(|c| c.name.as_str()).collect();
    assert_eq!(kept, [pe_world::script::STOPS_NAME, pe_world::script::MARKS_NAME]);
    let refused = |s: SystemInfo, why: &str| {
        let e = decoded(&[], &[s]).unwrap_err();
        assert!(e.contains(why), "{e}");
    };
    refused(WAIT_UNBOUND, "neither reads nor writes it");
    refused(SystemInfo { when: &[("Bar", Fields::List(&[0]))], ..WAIT }, "a field it neither reads nor writes");
    refused(SystemInfo { when: &[("Bar", Fields::NONE)], ..WAIT }, "no field");
    refused(SystemInfo { when: &[("Bar", Fields::List(&[1])), ("Bar", Fields::List(&[1]))], ..WAIT }, "listed twice");
    refused(SystemInfo { context: Context::Frame, ..WAIT }, "only a step system");
}

/// It doesn't bind `Health`, which it waits for.
const WAIT_UNBOUND: SystemInfo =
    SystemInfo { bound: &[("Bar", Access::Write)], grain: &[Grain::write(&[], &[1], &[])], ..WAIT };

const OPEN: SystemInfo = SystemInfo {
    name: "open",
    context: Context::Method,
    bound: &[("Bar", Access::Write)],
    args: &[(FieldKind::F32, 1), (FieldKind::ObjectId, 1)],
    results: &[(FieldKind::Bool, 1)],
    ..SystemInfo::EMPTY
};

const PRESS: SystemInfo = SystemInfo {
    name: "press",
    bound: &[("Bar", Access::Read)],
    members: true,
    calls: &[Call { alias: "door", method: "open", args: &[(FieldKind::F32, 1)], results: &[] }],
    ..SystemInfo::EMPTY
};

const DRAW: SystemInfo =
    SystemInfo { name: "draw", context: Context::Frame, bound: &[("Bar", Access::Write)], ..SystemInfo::EMPTY };

#[test]
fn every_context_comes_back_as_it_was_declared() {
    let m = decoded(&[DOOR], &[FOLLOW, OPEN, PRESS]).unwrap();
    assert_eq!(m.uses, [manifest::Use { alias: "door".into(), asset: [7; 32] }]);
    assert_eq!(m.components[2].name, "door.Health");
    let own: Vec<bool> = m.components.iter().map(|c| manifest::is_own(&c.name)).collect();
    assert_eq!(own, [true, true, false, true, true], "another script's component is not registered with this one");
    // The link's mark has a component nobody declared.
    assert_eq!(m.components[3].name, pe_world::script::MARKS_NAME);
    assert_eq!(m.components[3].fields.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["follow"]);
    let [follow, open, press] = &m.systems[..] else { panic!("three systems") };
    assert_eq!((follow.context, follow.stage), (Context::Link, None));
    assert_eq!(follow.through, [Some((1, 0)), None]);
    assert_eq!((open.context, open.stage), (Context::Method, None));
    assert_eq!(open.args, [(FieldKind::F32, 1), (FieldKind::ObjectId, 1)]);
    assert_eq!(open.results, [(FieldKind::Bool, 1)]);
    assert_eq!((press.context, press.stage, press.members), (Context::Step, Some(Stage::PrePhysics), true));
    let call = manifest::Call { uses: 0, method: "open".into(), args: vec![(FieldKind::F32, 1)], results: vec![] };
    assert_eq!(press.calls, [call]);
    let m = decoded(&[], &[DRAW, SystemInfo { name: "place", draws: true, ..DRAW }]).unwrap();
    assert_eq!((m.systems[0].context, m.systems[0].stage), (Context::Frame, None));
    assert_eq!((m.systems[0].draws, m.systems[1].draws), (false, true));
}

/// `FOLLOW`'s field sets with the bar's `level` as the reference, with the health written, and a read of last step's.
const BY_LEVEL: &[Grain] = &[Grain::read(false, Fields::List(&[0])), Grain::write(&[1], &[0], &[])];
const WRITES_THERE: &[Grain] = &[Grain::whole(Access::Write), Grain::write(&[0], &[1], &[])];
const LAST_STEP: &[Grain] = &[Grain::write(&[], &[1], &[0])];

#[test]
fn what_a_context_may_not_declare_is_refused_with_why() {
    let refused = |uses: &[Use], systems: &[SystemInfo], why: &str| {
        let e = decoded(uses, systems).expect_err(why);
        assert!(e.contains(why), "expected {why:?}: {e}");
    };
    // A pure link: its declared inputs and outputs, and nothing else.
    refused(&[], &[SystemInfo { creates: true, ..FOLLOW }], "creates objects");
    refused(&[], &[SystemInfo { physics: true, ..FOLLOW }], "sets velocities");
    refused(&[], &[SystemInfo { members: true, ..FOLLOW }], "reads the member list");
    for s in [FOLLOW, OPEN, PRESS] {
        refused(&[DOOR], &[SystemInfo { draws: true, ..s }], "only a per-frame system can");
    }
    refused(&[], &[SystemInfo { emits: &[("e", false)], ..FOLLOW }], "emits events");
    refused(&[], &[SystemInfo { reads_other: &["Health"], ..FOLLOW }], "without a reference");
    refused(&[DOOR], &[SystemInfo { calls: PRESS.calls, ..FOLLOW }], "calls methods");
    let read_only = SystemInfo { bound: &[("Bar", Access::Read)], grain: &[], through: &[], ..FOLLOW };
    refused(&[], &[read_only], "writes nothing");
    // Its own pose is its own `Transform` and its parents', so it would read what it writes.
    let own_pose = SystemInfo {
        bound: &[("pe.Pose", Access::Read), ("pe.Transform", Access::Write)],
        grain: &[],
        through: &[],
        ..FOLLOW
    };
    refused(&[], &[own_pose], "reads its own object's pose and writes its Transform");
    // Its reference: one object id, in a row of its own object, that it reads, and never written through.
    refused(&[], &[SystemInfo { through: &[Some((1, 1)), None], ..FOLLOW }], "doesn't read the reference");
    refused(&[], &[SystemInfo { through: &[Some((0, 0)), None], ..FOLLOW }], "own object");
    refused(&[], &[SystemInfo { through: &[Some((9, 0)), None], ..FOLLOW }], "own object");
    let by_level = SystemInfo { grain: BY_LEVEL, through: &[Some((1, 1)), None], ..FOLLOW };
    refused(&[], &[by_level], "isn't one object id");
    let writes_there =
        SystemInfo { bound: &[("Health", Access::Write), ("Bar", Access::Write)], grain: WRITES_THERE, ..FOLLOW };
    refused(&[], &[writes_there], "writes its own object only");
    refused(&[], &[SystemInfo { context: Context::Step, ..FOLLOW }], "only a pure link");
    // Per-frame code: one player's values, no commands, no last step.
    refused(&[], &[SystemInfo { creates: true, ..DRAW }], "creates objects");
    refused(&[], &[SystemInfo { physics: true, ..DRAW }], "sets velocities");
    refused(&[], &[SystemInfo { emits: &[("e", false)], ..DRAW }], "emits events");
    refused(&[DOOR], &[SystemInfo { calls: PRESS.calls, ..DRAW }], "calls methods");
    refused(&[], &[SystemInfo { grain: LAST_STEP, ..DRAW }], "last step's");
    refused(&[], &[SystemInfo { reads_other: &["Health"], prev_other: &[true], ..DRAW }], "last step's");
    refused(&[], &[DRAW, OPEN], "per-frame code");
    // A method runs where its caller does.
    refused(&[], &[SystemInfo { grain: LAST_STEP, ..OPEN }], "last step's");
    refused(&[], &[SystemInfo { args: &[(FieldKind::Hash, 3)], ..OPEN }], "1 to 64 bytes");
    refused(&[], &[SystemInfo { results: &[(FieldKind::F32, 0)], ..OPEN }], "1 to 64 bytes");
    refused(&[], &[SystemInfo { args: &[(FieldKind::F64, u32::MAX)], ..OPEN }], "1 to 64 bytes");
    // Other scripts: by an alias `uses` names, never the engine's.
    refused(&[], &[PRESS], "names no door");
    let twice = [PRESS.calls[0], PRESS.calls[0]];
    refused(&[DOOR], &[SystemInfo { calls: Box::leak(Box::new(twice)), ..PRESS }], "declared twice");
    refused(&[Use { alias: "pe", ..DOOR }], &[], "the engine's own name");
    refused(&[DOOR, DOOR], &[], "twice");
    refused(&[Use { alias: "gate", ..DOOR }], &[], "names no script in `uses`");
}

/// The stage byte belongs to step systems: another context's must be 0, and a step system's 1 or 2.
#[test]
fn only_a_step_system_has_a_stage() {
    // The stage follows the header (five words), the use, component and system counts, and the name.
    let at = 4 * 8 + 4 + 1;
    let mut link = one_system(1);
    assert!(manifest::decode(&link).unwrap_err().to_string().contains("only a step system has one"));
    link[at] = 0;
    assert!(manifest::decode(&link).unwrap_err().to_string().contains("writes nothing"));
    let mut step = one_system(0);
    step[at] = 0;
    assert!(manifest::decode(&step).unwrap_err().to_string().contains("unknown stage 0"));
}
