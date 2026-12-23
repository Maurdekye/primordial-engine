//! Per-player fields as a player's input (logic.md 7.4; U3): `SetFieldMode` edits and `Input::Publish`.

use bytes::Bytes;
use pe_core::{Frame, MemberKey, ObjectId, Offset, Pos};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{Class, DomainId, Outcome, Reason, SignedEntry};
use pe_sim::{Component, Transform};
use pe_world::components::{Light, Protection, light_kind};
use pe_world::edit::{Actor, Op, Target, Transaction};
use pe_world::per_player::{FeedKey, Mode, ModeKey, ModeRow, Selector};
use pe_world::preset::m1_line;
use pe_world::{BlobStore, Input, World, perm};

const LAMP: u128 = 10;
const OTHER: u128 = 11;
/// `Light`'s fields in offset order: kind, intensity, range, color, inner_angle, outer_angle.
const INTENSITY: u16 = 1;
const RANGE: u16 = 2;
const COLOR: u16 = 3;

fn oid(n: u128) -> ObjectId {
    ObjectId::from_u128(n)
}

struct Fx {
    a: EntryBuilder,
    b: EntryBuilder,
    ka: MemberKey,
    kb: MemberKey,
    hand_b: ObjectId,
    w: World,
}

/// A (admin) and B joined at frame 0, a lamp A made, and another object B made and protected.
fn fx() -> Fx {
    let keys = TestKeys::new(1, 3);
    let (ka, kb) = (keys.key(0), keys.key(1));
    let mut w = World::new(1, BlobStore::default());
    w.admit(m1_line(), ka, perm::ADMIN | perm::EDITOR, Frame(0), Pos::ORIGIN).unwrap();
    let hands_b = w.admit(m1_line(), kb, perm::EDITOR, Frame(0), Pos::ORIGIN).unwrap();
    let light = Light {
        kind: light_kind::POINT,
        intensity: 1.0,
        range: 5.0,
        color: [1.0; 3],
        inner_angle: 0.0,
        outer_angle: 0.0,
    };
    for (n, by) in [(LAMP, ka), (OTHER, kb)] {
        w.create(oid(n), None, by, pe_world::GENESIS).unwrap();
        w.insert(oid(n), Transform::at(Pos::ORIGIN.checked_add(Offset([0.0, 2.0, 0.0])).unwrap())).unwrap();
        w.insert(oid(n), light).unwrap();
    }
    w.insert(oid(OTHER), Protection { owner: kb }).unwrap();
    Fx { a: EntryBuilder::new(&keys, 0), b: EntryBuilder::new(&keys, 1), ka, kb, hand_b: hands_b[0], w }
}

fn edit(w: &mut World, f: u64, b: &mut EntryBuilder, ops: Vec<Op>) -> Outcome {
    let t =
        Transaction { inline: vec![], actor: Actor::Person, label: None, preconditions: vec![], ops, blobs: vec![] };
    let e: SignedEntry = b.next(Class::Edit, Frame(f), Bytes::from(t.encode()));
    w.apply_edit(Frame(f), &e).0
}

fn input(w: &mut World, f: u64, b: &mut EntryBuilder, i: Input) -> Outcome {
    let e: SignedEntry = b.next(Class::Input, Frame(f), Bytes::from(i.encode()));
    w.apply_input(Frame(f), &e).0
}

fn applied(o: &Outcome) -> bool {
    matches!(o, Outcome::Applied { .. })
}

fn reason(o: &Outcome) -> Reason {
    match o {
        Outcome::Refused { reason, .. } => reason.clone(),
        a => panic!("applied: {a:?}"),
    }
}

fn decoupled(selector: Selector) -> Option<ModeRow> {
    Some(ModeRow { mode: Mode::Decoupled, selector })
}

fn set_mode(object: u128, field: u16, mode: Option<ModeRow>) -> Op {
    Op::SetFieldMode { id: Target::Existing(oid(object)), component: Light::ID, field, mode }
}

fn publish(object: u128, field: u16, value: &[u8]) -> Input {
    Input::Publish { object: oid(object), component: Light::ID, field, value: value.to_vec() }
}

fn key(object: u128, field: u16) -> ModeKey {
    ModeKey { component: Light::ID, field, object: Some(oid(object)) }
}

#[test]
fn a_decoupled_field_takes_each_members_publish_in_the_agreed_order() {
    let mut f = fx();
    let root = f.w.root_hash(DomainId(7));
    assert!(applied(&edit(&mut f.w, 1, &mut f.a, vec![set_mode(LAMP, INTENSITY, decoupled(Selector::Latest))])));
    assert_eq!(f.w.per_player().modes.get(&key(LAMP, INTENSITY)), decoupled(Selector::Latest).as_ref());
    assert_ne!(f.w.root_hash(DomainId(7)), root, "the field modes table is in the root");
    // B then A publish in frame 2; A's second publish replaces its first. Indices follow the frame's applied order.
    assert!(applied(&input(&mut f.w, 2, &mut f.b, publish(LAMP, INTENSITY, &3.0f32.to_le_bytes()))));
    assert!(applied(&input(&mut f.w, 2, &mut f.a, publish(LAMP, INTENSITY, &4.0f32.to_le_bytes()))));
    assert!(applied(&input(&mut f.w, 2, &mut f.a, publish(LAMP, INTENSITY, &5.0f32.to_le_bytes()))));
    let feed = &f.w.per_player().feed;
    let of = |m: MemberKey| &feed[&FeedKey { object: oid(LAMP), component: Light::ID, field: INTENSITY, member: m }];
    assert_eq!((of(f.kb).value.as_slice(), of(f.kb).frame, of(f.kb).index), (&3.0f32.to_le_bytes()[..], Frame(2), 0));
    assert_eq!((of(f.ka).value.as_slice(), of(f.ka).frame, of(f.ka).index), (&5.0f32.to_le_bytes()[..], Frame(2), 2));
    // A new frame starts its indices again; the base value in the row is untouched.
    assert!(applied(&input(&mut f.w, 3, &mut f.b, publish(LAMP, INTENSITY, &6.0f32.to_le_bytes()))));
    let b =
        &f.w.per_player().feed[&FeedKey { object: oid(LAMP), component: Light::ID, field: INTENSITY, member: f.kb }];
    assert_eq!((b.frame, b.index), (Frame(3), 0));
    assert_eq!(f.w.store().get::<Light>(oid(LAMP)).unwrap().intensity, 1.0);
}

#[test]
fn a_publish_needs_a_decoupled_field_and_a_valid_value() {
    let mut f = fx();
    assert!(applied(&edit(
        &mut f.w,
        1,
        &mut f.a,
        vec![
            set_mode(LAMP, INTENSITY, decoupled(Selector::Latest)),
            set_mode(LAMP, COLOR, Some(ModeRow { mode: Mode::Desynchronized, selector: Selector::Latest })),
        ]
    )));
    let bad = |r: Reason| matches!(r, Reason::Invalid { .. });
    // A field that isn't per-player, a locked one, a wrong length, a non-finite float.
    assert!(bad(reason(&input(&mut f.w, 2, &mut f.b, publish(LAMP, RANGE, &2.0f32.to_le_bytes())))));
    assert!(bad(reason(&input(&mut f.w, 2, &mut f.b, publish(LAMP, COLOR, &[0; 12])))));
    assert!(bad(reason(&input(&mut f.w, 2, &mut f.b, publish(LAMP, INTENSITY, &[0; 8])))));
    assert!(bad(reason(&input(&mut f.w, 2, &mut f.b, publish(LAMP, INTENSITY, &f32::NAN.to_le_bytes())))));
    assert!(bad(reason(&input(&mut f.w, 2, &mut f.b, publish(OTHER, INTENSITY, &2.0f32.to_le_bytes())))));
    assert!(f.w.per_player().feed.is_empty());
    // An object that isn't there.
    assert_eq!(
        reason(&input(&mut f.w, 2, &mut f.b, publish(99, INTENSITY, &2.0f32.to_le_bytes()))),
        Reason::Unknown(oid(99))
    );
    // A light's kind (an enum) and angles (one rule spans them and the kind) never take a mode, so no publish can
    // break the angle rule; `row_rules` still checks a published row as an edit's.
    for field in [0, 4, 5] {
        assert!(bad(reason(&edit(&mut f.w, 1, &mut f.a, vec![set_mode(LAMP, field, decoupled(Selector::Latest))]))));
    }
}

#[test]
fn set_field_mode_holds_eligibility_selectors_rights_and_hands() {
    let mut f = fx();
    let bad = |r: Reason| matches!(r, Reason::Invalid { .. });
    // Any value field of an engine component, with no script (the user's 11-29 ruling): a light's range too.
    assert!(applied(&edit(&mut f.w, 1, &mut f.a, vec![set_mode(LAMP, RANGE, decoupled(Selector::Latest))])));
    // `any` gathers bools, not floats.
    assert!(bad(reason(&edit(&mut f.w, 1, &mut f.a, vec![set_mode(LAMP, INTENSITY, decoupled(Selector::Any))]))));
    assert!(applied(&edit(&mut f.w, 1, &mut f.a, vec![set_mode(LAMP, INTENSITY, decoupled(Selector::Max))])));
    // Never: a field the fixed step reads (`Transform`), one the world's rules read (`Protection`'s owner, a value),
    // or a reference (`Name`'s text, a blob).
    let on = |component, field| Op::SetFieldMode {
        id: Target::Existing(oid(LAMP)),
        component,
        field,
        mode: decoupled(Selector::Latest),
    };
    for (component, field) in [(Transform::ID, 0), (Protection::ID, 0), (pe_world::components::Name::ID, 0)] {
        assert!(bad(reason(&edit(&mut f.w, 1, &mut f.a, vec![on(component, field)]))), "{component:?}.{field}");
    }
    // B's protected object, by A.
    assert_eq!(
        reason(&edit(&mut f.w, 1, &mut f.a, vec![set_mode(OTHER, INTENSITY, decoupled(Selector::Latest))])),
        Reason::Protected { owner: f.kb }
    );
    // A hand, by its own member.
    let on_hand = Op::SetFieldMode {
        id: Target::Existing(f.hand_b),
        component: Light::ID,
        field: INTENSITY,
        mode: decoupled(Selector::Latest),
    };
    assert!(!applied(&edit(&mut f.w, 1, &mut f.b, vec![on_hand])));
    assert_eq!(f.w.per_player().modes.len(), 2);
}

#[test]
fn leaving_decoupled_drops_the_fields_published_values() {
    let mut f = fx();
    assert!(applied(&edit(
        &mut f.w,
        1,
        &mut f.a,
        vec![
            set_mode(LAMP, INTENSITY, decoupled(Selector::Latest)),
            set_mode(LAMP, COLOR, decoupled(Selector::Latest))
        ]
    )));
    assert!(applied(&input(&mut f.w, 2, &mut f.b, publish(LAMP, INTENSITY, &3.0f32.to_le_bytes()))));
    let white: Vec<u8> = [1.0f32; 3].iter().flat_map(|x| x.to_le_bytes()).collect();
    assert!(applied(&input(&mut f.w, 2, &mut f.b, publish(LAMP, COLOR, &white))));
    // A selector change keeps them; synchronized again drops only that field's.
    assert!(applied(&edit(&mut f.w, 3, &mut f.a, vec![set_mode(LAMP, INTENSITY, decoupled(Selector::Min))])));
    assert_eq!(f.w.per_player().feed.len(), 2);
    assert!(applied(&edit(&mut f.w, 3, &mut f.a, vec![set_mode(LAMP, INTENSITY, None)])));
    assert!(!f.w.per_player().modes.contains_key(&key(LAMP, INTENSITY)));
    let fields: Vec<u16> = f.w.per_player().feed.keys().map(|k| k.field).collect();
    assert_eq!(fields, vec![COLOR]);
    // Deleting the object takes the rest; undeleting brings its modes back, not its published values.
    assert!(applied(&edit(&mut f.w, 4, &mut f.a, vec![Op::Delete { id: Target::Existing(oid(LAMP)) }])));
    assert!(f.w.per_player().modes.is_empty() && f.w.per_player().feed.is_empty());
    assert!(applied(&edit(&mut f.w, 5, &mut f.a, vec![Op::Undelete { id: oid(LAMP) }])));
    assert_eq!(f.w.per_player().modes.get(&key(LAMP, COLOR)), decoupled(Selector::Latest).as_ref());
    assert!(f.w.per_player().feed.is_empty());
}

#[test]
fn the_op_and_the_input_round_trip_canonically() {
    for mode in [None, decoupled(Selector::Member(MemberKey([4; 32]))), decoupled(Selector::Owner)] {
        let t = Transaction {
            inline: vec![],
            actor: Actor::Person,
            label: None,
            preconditions: vec![],
            ops: vec![set_mode(LAMP, COLOR, mode)],
            blobs: vec![],
        };
        assert_eq!(Transaction::decode(&t.encode()).unwrap(), t);
    }
    let p = publish(LAMP, INTENSITY, &2.0f32.to_le_bytes());
    assert_eq!(Input::decode(&p.encode()), Some(p));
    // A value past 64 bytes, and an empty one, don't decode.
    assert_eq!(Input::decode(&publish(LAMP, COLOR, &[0; 65]).encode()), None);
    assert_eq!(Input::decode(&publish(LAMP, COLOR, &[]).encode()), None);
    // A locked mode with a selector other than latest is not canonical.
    let locked = Transaction {
        inline: vec![],
        actor: Actor::Person,
        label: None,
        preconditions: vec![],
        ops: vec![set_mode(LAMP, COLOR, Some(ModeRow { mode: Mode::Desynchronized, selector: Selector::Max }))],
        blobs: vec![],
    };
    assert_eq!(Transaction::decode(&locked.encode()), None);
}

#[test]
fn the_stage_view_finds_an_owner_when_asked_and_as_of_its_start() {
    // It looks an owner up only when a selector reads it (@shader-reviewer: no walk of the column every stage).
    let mut f = fx();
    assert!(applied(&edit(&mut f.w, 1, &mut f.b, vec![set_mode(OTHER, INTENSITY, decoupled(Selector::Owner))])));
    assert!(applied(&input(&mut f.w, 2, &mut f.a, publish(OTHER, INTENSITY, &3.0f32.to_le_bytes()))));
    let v = f.w.per_player_view().expect("a mode row");
    assert_eq!((v.owner(oid(OTHER)), v.owner(oid(LAMP))), (Some(f.kb), None));
    f.w.insert(oid(OTHER), Protection { owner: f.ka }).unwrap();
    assert_eq!(v.owner(oid(OTHER)), Some(f.kb), "as it was when the stage began");
}

/// What the runner looks at again (logic.md 3.7): each object whose per-player field may read otherwise, in either
/// direction, and no other.
#[test]
fn a_view_names_the_objects_that_changed_since_another() {
    let mut f = fx();
    let mode = |f: &mut Fx, at, object, m| {
        let by = if object == LAMP { &mut f.a } else { &mut f.b };
        assert!(applied(&edit(&mut f.w, at, by, vec![set_mode(object, INTENSITY, m)])));
    };
    mode(&mut f, 1, LAMP, decoupled(Selector::Latest));
    mode(&mut f, 1, OTHER, decoupled(Selector::Latest));
    let view = |f: &Fx| f.w.per_player_view().expect("a mode row");
    let mut was = view(&f);
    assert_eq!(view(&f).changed_since(&was), Some(vec![]));
    let mut expect = |f: &Fx, objects: &[u128]| {
        let now = view(f);
        let of = Some(objects.iter().map(|&o| oid(o)).collect::<Vec<_>>());
        assert_eq!((now.changed_since(&was), was.changed_since(&now)), (of.clone(), of));
        was = now;
    };
    assert!(applied(&input(&mut f.w, 2, &mut f.b, publish(LAMP, INTENSITY, &3.0f32.to_le_bytes()))));
    expect(&f, &[LAMP]);
    assert!(applied(&input(&mut f.w, 3, &mut f.b, publish(LAMP, INTENSITY, &4.0f32.to_le_bytes()))));
    expect(&f, &[LAMP]);
    mode(&mut f, 4, OTHER, decoupled(Selector::Owner));
    expect(&f, &[OTHER]);
    assert!(applied(&input(&mut f.w, 5, &mut f.a, publish(OTHER, INTENSITY, &3.0f32.to_le_bytes()))));
    expect(&f, &[OTHER]);
    mode(&mut f, 6, LAMP, None);
    expect(&f, &[LAMP]);
    // Whoever joins or leaves may change what every gathered field reads.
    let was = view(&f);
    let third = TestKeys::new(1, 3).key(2);
    f.w.admit(m1_line(), third, perm::EDITOR, Frame(7), Pos::ORIGIN).unwrap();
    assert_eq!(view(&f).changed_since(&was), None);
}

/// It also names each object with a published value whose owner may be another now (world-model.md 7.8): by its own
/// protection or one above it, or because it or a folder above it hangs elsewhere.
#[test]
fn a_view_names_the_objects_whose_owner_may_have_changed() {
    // TOP holds FOLDER, which holds SHADE, whose value B published; BESIDE is a root, and UNPUBLISHED is a second lamp in
    // FOLDER that nobody published on.
    const TOP: u128 = 20;
    const FOLDER: u128 = 21;
    const SHADE: u128 = 22;
    const UNPUBLISHED: u128 = 23;
    const BESIDE: u128 = 24;
    let world = || {
        let mut f = fx();
        let light = *f.w.store().get::<Light>(oid(LAMP)).unwrap();
        for (n, parent) in
            [(TOP, None), (FOLDER, Some(TOP)), (SHADE, Some(FOLDER)), (UNPUBLISHED, Some(FOLDER)), (BESIDE, None)]
        {
            f.w.create(oid(n), parent.map(oid), f.ka, pe_world::GENESIS).unwrap();
        }
        for n in [SHADE, UNPUBLISHED] {
            f.w.insert(oid(n), Transform::local([0.0; 3])).unwrap();
            f.w.insert(oid(n), light).unwrap();
            assert!(applied(&edit(&mut f.w, 1, &mut f.a, vec![set_mode(n, INTENSITY, decoupled(Selector::Owner))])));
        }
        assert!(applied(&input(&mut f.w, 2, &mut f.b, publish(SHADE, INTENSITY, &3.0f32.to_le_bytes()))));
        f
    };
    let protect = |f: &mut Fx, n, owner| f.w.insert(oid(n), Protection { owner }).unwrap();
    let hang = |f: &mut Fx, n, parent: Target| {
        let op = Op::Reparent { id: Target::Existing(oid(n)), parent, index: None, keep_world: false };
        assert!(applied(&edit(&mut f.w, 3, &mut f.a, vec![op])));
    };
    let view = |f: &Fx| f.w.per_player_view().expect("a mode row");
    // What stood before, what is done, and SHADE's owner before and after. Each way also tells of the way back.
    type Do<'a> = &'a dyn Fn(&mut Fx);
    type Case<'a> = (&'a str, Do<'a>, Do<'a>, Option<MemberKey>, Option<MemberKey>);
    let keys = world();
    let (ka, kb) = (keys.ka, keys.kb);
    let cases: [Case<'_>; 8] = [
        ("its own protection comes", &|_| {}, &|f| protect(f, SHADE, ka), None, Some(ka)),
        ("its own names someone else", &|f| protect(f, SHADE, ka), &|f| protect(f, SHADE, kb), Some(ka), Some(kb)),
        ("one above it comes", &|_| {}, &|f| protect(f, TOP, ka), None, Some(ka)),
        ("one above it names someone else", &|f| protect(f, TOP, ka), &|f| protect(f, TOP, kb), Some(ka), Some(kb)),
        (
            "it moves out from under a protected folder",
            &|f| protect(f, FOLDER, ka),
            &|f| hang(f, SHADE, Target::Root),
            Some(ka),
            None,
        ),
        (
            "it moves to another's folder",
            &|f| {
                protect(f, TOP, ka);
                protect(f, BESIDE, ka);
                protect(f, FOLDER, kb);
            },
            &|f| {
                protect(f, FOLDER, ka);
                hang(f, SHADE, Target::Existing(oid(BESIDE)));
            },
            Some(kb),
            Some(ka),
        ),
        (
            "the folder it lies in moves",
            &|f| protect(f, TOP, ka),
            &|f| hang(f, FOLDER, Target::Existing(oid(BESIDE))),
            Some(ka),
            None,
        ),
        (
            "the folder it lies in moves to the top",
            &|f| protect(f, TOP, ka),
            &|f| hang(f, FOLDER, Target::Root),
            Some(ka),
            None,
        ),
    ];
    for (what, before, act, from, to) in cases {
        let mut f = world();
        before(&mut f);
        let was = view(&f);
        act(&mut f);
        let now = view(&f);
        assert_eq!((was.owner(oid(SHADE)), now.owner(oid(SHADE))), (from, to), "{what}");
        assert_eq!(now.changed_since(&was), Some(vec![oid(SHADE)]), "{what}");
        assert_eq!(was.changed_since(&now), Some(vec![oid(SHADE)]), "{what}, and back");
    }
    // A new object beside it writes the links of its neighbours, and changes nobody's owner.
    let mut f = world();
    let was = view(&f);
    f.w.create(oid(25), Some(oid(FOLDER)), f.ka, pe_world::GENESIS).unwrap();
    assert_eq!(view(&f).changed_since(&was), Some(vec![]));
}

/// The user's ruling A (2026-11-28; logic.md 7.4): a hand edit of a per-player field changes the editor's own value,
/// sent as their input, and the shared value stays. A `SetField` that doesn't say whose value goes by the field's mode
/// at apply: on a decoupled field it is the editor's publish, at the frame's next feed place.
#[test]
fn a_hand_edit_of_a_decoupled_field_sets_the_editors_own_value() {
    let mut f = fx();
    assert!(applied(&edit(&mut f.w, 1, &mut f.a, vec![set_mode(LAMP, INTENSITY, decoupled(Selector::Latest))])));
    let base = |w: &World| w.store().get::<Light>(oid(LAMP)).unwrap().intensity;
    let set = Op::SetField {
        id: Target::Existing(oid(LAMP)),
        component: Light::ID,
        instance: 0,
        field: INTENSITY,
        value: 3.0f32.to_le_bytes().to_vec(),
    };
    // B publishes at frame 2 (feed place 0), then hand-edits the lamp it doesn't own (place 1).
    assert!(applied(&input(&mut f.w, 2, &mut f.b, publish(LAMP, INTENSITY, &2.0f32.to_le_bytes()))));
    assert!(applied(&edit(&mut f.w, 2, &mut f.b, vec![set])));
    assert_eq!(base(&f.w), 1.0, "the shared value stays");
    let k = FeedKey { object: oid(LAMP), component: Light::ID, field: INTENSITY, member: f.kb };
    let row = &f.w.per_player().feed[&k];
    assert_eq!((row.value.clone(), row.frame, row.index), (3.0f32.to_le_bytes().to_vec(), Frame(2), 1));
}

/// Whose value an edit sets, said outright (`SetFieldIn`): `Everyone` writes the shared value, `Mine` needs a decoupled
/// field, and a desynchronized field (local, never sent) refuses a `SetField` that goes by mode.
#[test]
fn an_edit_may_say_whose_value_it_sets() {
    use pe_world::edit::Scope;
    let mut f = fx();
    let desync = Some(ModeRow { mode: Mode::Desynchronized, selector: Selector::Latest });
    let modes = vec![set_mode(LAMP, INTENSITY, decoupled(Selector::Latest)), set_mode(LAMP, COLOR, desync)];
    assert!(applied(&edit(&mut f.w, 1, &mut f.a, modes)));
    let set_in = |field: u16, value: Vec<u8>, scope| Op::SetFieldIn {
        id: Target::Existing(oid(LAMP)),
        component: Light::ID,
        instance: 0,
        field,
        value,
        scope,
    };
    let four = || 4.0f32.to_le_bytes().to_vec();
    assert!(applied(&edit(&mut f.w, 2, &mut f.b, vec![set_in(INTENSITY, four(), Scope::Everyone)])));
    assert_eq!(f.w.store().get::<Light>(oid(LAMP)).unwrap().intensity, 4.0, "for everyone: the shared value");
    assert!(f.w.per_player().feed.is_empty());
    let bad = |r: Reason| matches!(r, Reason::Invalid { .. });
    assert!(bad(reason(&edit(&mut f.w, 2, &mut f.b, vec![set_in(RANGE, four(), Scope::Mine)]))), "range is shared");
    let white = [1.0f32; 3].iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>();
    let by_mode =
        Op::SetField { id: Target::Existing(oid(LAMP)), component: Light::ID, instance: 0, field: COLOR, value: white };
    assert!(bad(reason(&edit(&mut f.w, 2, &mut f.b, vec![by_mode]))), "a desynchronized value is never sent");
    assert!(applied(&edit(&mut f.w, 2, &mut f.b, vec![set_in(INTENSITY, four(), Scope::Mine)])));
    assert_eq!(f.w.per_player().feed.len(), 1);
    let t = Transaction::decode(
        &Transaction {
            inline: vec![],
            actor: Actor::Person,
            label: None,
            preconditions: vec![],
            ops: vec![set_in(INTENSITY, four(), Scope::Mine)],
            blobs: vec![],
        }
        .encode(),
    );
    assert!(t.is_some_and(|t| t.ops == vec![set_in(INTENSITY, four(), Scope::Mine)]), "the op round-trips");
}

/// The inverse of a hand edit restores the editor's own value (@fable-reviewer): applied by the editor it does, and
/// no one else may apply it, since it would set another member's input.
#[test]
fn undoing_a_hand_edit_restores_the_editors_own_value_and_only_the_editor_may() {
    let mut f = fx();
    assert!(applied(&edit(&mut f.w, 1, &mut f.a, vec![set_mode(LAMP, INTENSITY, decoupled(Selector::Latest))])));
    assert!(applied(&input(&mut f.w, 2, &mut f.b, publish(LAMP, INTENSITY, &2.0f32.to_le_bytes()))));
    let set = Op::SetField {
        id: Target::Existing(oid(LAMP)),
        component: Light::ID,
        instance: 0,
        field: INTENSITY,
        value: 3.0f32.to_le_bytes().to_vec(),
    };
    let inverse = match edit(&mut f.w, 3, &mut f.b, vec![set]) {
        Outcome::Applied { inverse: Some(b), .. } => Transaction::decode(&b).unwrap(),
        o => panic!("{o:?}"),
    };
    let k = FeedKey { object: oid(LAMP), component: Light::ID, field: INTENSITY, member: f.kb };
    assert_eq!(f.w.per_player().feed[&k].frame, Frame(3));
    assert_eq!(reason(&edit(&mut f.w, 4, &mut f.a, inverse.ops.clone())), Reason::NoPermission, "A can't set B's");
    assert!(applied(&edit(&mut f.w, 4, &mut f.b, inverse.ops)));
    let row = &f.w.per_player().feed[&k];
    assert_eq!((row.value.clone(), row.frame, row.index), (2.0f32.to_le_bytes().to_vec(), Frame(2), 0));
    // A restore can't place a value ahead of now.
    let ahead = Op::RestoreFeed {
        id: oid(LAMP),
        component: Light::ID,
        field: INTENSITY,
        member: f.kb,
        row: Some(pe_world::per_player::FeedValue { value: 9.0f32.to_le_bytes().to_vec(), frame: Frame(99), index: 0 }),
    };
    assert!(matches!(reason(&edit(&mut f.w, 5, &mut f.b, vec![ahead])), Reason::Invalid { .. }));
}

/// A `RestoreFeed` an editor builds by hand takes only a value a publish would (@world-model's Medium): a non-finite
/// float is refused.
#[test]
fn a_restore_takes_only_a_value_a_publish_would() {
    let mut f = fx();
    assert!(applied(&edit(&mut f.w, 1, &mut f.a, vec![set_mode(LAMP, INTENSITY, decoupled(Selector::Max))])));
    let restore = |v: f32| Op::RestoreFeed {
        id: oid(LAMP),
        component: Light::ID,
        field: INTENSITY,
        member: f.kb,
        row: Some(pe_world::per_player::FeedValue { value: v.to_le_bytes().to_vec(), frame: Frame(1), index: 0 }),
    };
    assert!(matches!(reason(&edit(&mut f.w, 2, &mut f.b, vec![restore(f32::NAN)])), Reason::Invalid { .. }));
    assert!(applied(&edit(&mut f.w, 2, &mut f.b, vec![restore(2.0)])));
}
