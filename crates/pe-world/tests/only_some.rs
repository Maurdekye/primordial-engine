//! (Regions, step 5) Where everybody has a part, an action goes only to those who need one of the things it is about. So nothing
//! that somebody holds may follow from how many others there were, or from what one of those did: whoever lacks them has the same
//! places, and the same of all that belongs to no place (world-model.md 3.5b).

use std::collections::{BTreeMap, BTreeSet};

use bytes::Bytes;
use pe_core::{Frame, MemberKey, ObjectId, Offset, Pos};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{Class, Outcome, SignedEntry, tie_rank};
use pe_sim::{Component, Transform};
use pe_world::components::{Collider, Light, RigidBody, light_kind, shape_kind};
use pe_world::edit::{Actor, Op, Precondition, Row, Scope, Target, Transaction};
use pe_world::here::about;
use pe_world::per_player::{FeedKey, Mode, ModeRow, Selector};
use pe_world::presence::{Start, Started};
use pe_world::preset::{m1_line, plane_on};
use pe_world::{BlobStore, BodyHandPose, Draft, GENESIS, Input, World, input_phase, perm};

const LAMPS: [u128; 2] = [100, 200];
const BOXES: [u128; 2] = [101, 201];
/// `Light`'s intensity among its fields.
const INTENSITY: u16 = 1;

fn oid(n: u128) -> ObjectId {
    ObjectId::from_u128(n)
}

/// `x` m along from the middle of the one place, or of the other, 6 km away.
fn at(place: usize, x: f64) -> Pos {
    Pos::ORIGIN.checked_add(Offset([5.0 + 6_000.0 * place as f64 + x, 1.0, 1.0])).expect("in range")
}

fn random(mut seed: u64) -> impl FnMut(u64) -> u64 {
    seed = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    move |n| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    }
}

/// Four players in a domain of cells, two at each place, where a lamp and a box are. Everybody has a value of their own for the lamps.
fn world(keys: &TestKeys) -> (World, Vec<[ObjectId; 2]>) {
    let mut w = plane_on(m1_line(), 7, BlobStore::default(), at(0, 0.0));
    w.set_sim_range(2).expect("a settings object");
    let hands = (0..4).map(|k| {
        let near = at(k / 2, k as f64);
        w.admit(m1_line(), keys.key(k), perm::EDITOR, Frame(0), near).expect("admitted")
    });
    let hands = hands.collect();
    let light = Light {
        kind: light_kind::POINT,
        intensity: 1.0,
        range: 5.0,
        color: [1.0; 3],
        inner_angle: 0.0,
        outer_angle: 0.0,
    };
    for place in 0..2 {
        for id in [LAMPS[place], BOXES[place]] {
            w.create(oid(id), None, keys.key(0), GENESIS).expect("made");
            w.insert(oid(id), Transform::at(at(place, 0.5))).expect("placed");
        }
        w.insert(oid(LAMPS[place]), light).expect("a lamp");
        w.insert(oid(BOXES[place]), RigidBody::STATIC_DEFAULT).expect("a body");
    }
    w.end_frame(Frame(0));
    w.set_frame(Frame(1));
    assert!(w.in_parts());
    (w, hands)
}

fn mode() -> Option<ModeRow> {
    Some(ModeRow { mode: Mode::Decoupled, selector: Selector::Latest })
}

/// Random frames of four players who act at both places. One world gets all of it, the other only what concerns the first place. After
/// every frame both have the same there, and the same of what belongs to no place. Red with a published value that says how
/// many of its frame came before it, with a push that goes only to those who have what it pushes, and with a cell's beginning
/// that says how many came before it.
#[test]
fn whoever_lacks_what_does_not_concern_them_has_the_same_places() {
    let (mut published, mut refused, mut left_out, mut began, mut held) = (0, 0, 0, 0, 0);
    for seed in 0..8 {
        let mut next = random(seed + 1);
        let keys = TestKeys::new(5, 4);
        let mut by: Vec<EntryBuilder> = (0..4).map(|k| EntryBuilder::new(&keys, k)).collect();
        let (mut all, hands) = world(&keys);
        // What is at which place, and what was made there since.
        let mut place: BTreeMap<ObjectId, usize> = BTreeMap::new();
        for p in 0..2 {
            place.extend([LAMPS[p], BOXES[p]].map(|x| (oid(x), p)));
        }
        for (k, h) in hands.iter().enumerate() {
            place.extend(h.iter().copied().chain(all.body_of(keys.key(k))).map(|x| (x, k / 2)));
        }
        let mut made: Vec<ObjectId> = Vec::new();
        for id in LAMPS {
            let e = edit(&mut by[0], 1, vec![set_mode(id)]);
            assert!(matches!(all.apply_edit(Frame(1), &e).0, Outcome::Applied { .. }));
        }
        let mut some = all.clone();
        for f in 1..=240u64 {
            let mut frame: Vec<SignedEntry> = Vec::new();
            for _ in 0..next(7) {
                let (who, p) = (next(4) as usize, next(2) as usize);
                let me = keys.key(who);
                let (lamp, thing) = (oid(LAMPS[p]), oid(BOXES[p]));
                let value = (next(100) as f32).to_le_bytes().to_vec();
                let field = |scope| Op::SetFieldIn {
                    id: Target::Existing(lamp),
                    component: Light::ID,
                    instance: 0,
                    field: INTENSITY,
                    value: value.clone(),
                    scope,
                };
                let b = &mut by[who];
                frame.push(match next(16) {
                    0 | 1 => {
                        let value = value.clone();
                        input(b, f, &Input::Publish { object: lamp, component: Light::ID, field: INTENSITY, value })
                    }
                    2..=4 => {
                        // Now and then more than the second allows.
                        let impulse = [0.1 * next(12) as f32, 0.0, 0.0];
                        input(b, f, &Input::Push { object: thing, impulse, at: None })
                    }
                    5 => edit(b, f, vec![field(Scope::Mine)]),
                    6 => edit(b, f, vec![field(Scope::Everyone)]),
                    7 => {
                        let key = FeedKey { object: lamp, component: Light::ID, field: INTENSITY, member: me };
                        let row = all.per_player().feed.get(&key).cloned();
                        let (component, field, member) = (Light::ID, INTENSITY, me);
                        edit(b, f, vec![Op::RestoreFeed { id: lamp, component, field, member, row }])
                    }
                    8 => {
                        // Under the lamp, or by itself, which everybody gets.
                        let parent = if next(2) == 0 { Target::Existing(lamp) } else { Target::Root };
                        edit(b, f, vec![Op::Create { new: 0, parent, index: None, rows: vec![] }])
                    }
                    9 if !made.is_empty() => {
                        let id = Target::Existing(made.swap_remove(next(made.len() as u64) as usize));
                        edit(b, f, vec![Op::Delete { id }])
                    }
                    10 => {
                        let cell = all.places().cell(lamp).expect("a place");
                        let start = Start::Empty { lowest: cell, size: [1, 1, 1 + next(3) as u8] };
                        input(b, f, &Input::Started(Started::From(vec![start])))
                    }
                    11 | 12 => {
                        // By a hand that is there, or as an agent does.
                        let hand = (who / 2 == p && next(3) > 0).then(|| hands[who][0]);
                        input(b, f, &Input::Grab { object: thing, hand })
                    }
                    13 => input(b, f, &Input::Release { object: thing }),
                    14 => {
                        let linear = [next(4) as f32, 1.0, 0.0];
                        input(b, f, &Input::Throw { object: thing, linear, angular: [0.0; 3] })
                    }
                    _ => {
                        let offset = Offset([0.3, 1.0, 0.1 * next(5) as f64]);
                        let rot = [0.0, 0.0, 0.0, 1.0];
                        let poses = vec![BodyHandPose { offset, rot, grip: 0.5, engaged: false, fingers: None }];
                        input(b, f, &Input::BodyHand { hand: hands[who][0], poses, hold: 0 })
                    }
                });
            }
            // As a replica applies them.
            frame.sort_by_key(|e| {
                let x = &e.entry;
                (input_phase(e), tie_rank(x.line, x.stamp, &x.author), x.author, x.chain, x.seq)
            });
            for e in &frame {
                let about = about(e.entry.class, &e.entry.payload).filter(|a| !a.counts_everywhere);
                let named = about.map(|a| a.named).unwrap_or_default();
                let here = named.is_empty() || named.iter().any(|x| place[x] == 0);
                let done = apply(&mut all, f, e);
                // A push goes to everybody, for what it spends. What becomes of it is known where the thing is.
                let input = Input::decode(&e.entry.payload).filter(|_| e.entry.class == Class::Input);
                let far = matches!(input, Some(Input::Push { object, .. }) if place[&object] != 0);
                if here {
                    let said = apply(&mut some, f, e);
                    assert!(said == done || far, "seed {seed}, frame {f}: {e:?}: {said:?}, {done:?}");
                }
                if let Outcome::Applied { created, .. } = &done {
                    let under = named.first().map_or(0, |x| place[x]);
                    place.extend(created.iter().map(|x| (*x, under)));
                    made.extend(created.iter().filter(|_| !named.is_empty()));
                }
                let i = Input::decode(&e.entry.payload).filter(|_| e.entry.class == Class::Input);
                left_out += u32::from(!here);
                published += u32::from(matches!(i, Some(Input::Publish { .. })) && here);
                refused += u32::from(matches!((&i, &done), (Some(Input::Push { .. }), Outcome::Refused { .. })));
                began += u32::from(matches!(i, Some(Input::Started(_))));
                let grabs = matches!(i, Some(Input::Grab { .. })) && matches!(done, Outcome::Applied { .. });
                held += u32::from(grabs && here);
            }
            for w in [&mut all, &mut some] {
                w.end_frame(Frame(f));
                w.set_frame(Frame(f + 1));
            }
            let there: BTreeSet<_> =
                place.iter().filter(|(_, p)| **p == 0).filter_map(|(x, _)| all.places().cell(*x)).collect();
            assert!(!there.is_empty());
            for c in there {
                assert_eq!(some.cell_hash(&c), all.cell_hash(&c), "seed {seed}, frame {f}: {c:?}");
            }
            assert_eq!(some.common_hash(), all.common_hash(), "seed {seed}, frame {f}");
        }
    }
    println!("{published} published, {refused} pushes refused, {began} began, {held} grabbed, {left_out} left out");
    assert!(published > 100 && refused > 20 && began > 100 && held > 50 && left_out > 1_000);
}

fn set_mode(lamp: u128) -> Op {
    Op::SetFieldMode { id: Target::Existing(oid(lamp)), component: Light::ID, field: INTENSITY, mode: mode() }
}

fn edit(b: &mut EntryBuilder, f: u64, ops: Vec<Op>) -> SignedEntry {
    let t =
        Transaction { inline: vec![], actor: Actor::Person, label: None, preconditions: vec![], ops, blobs: vec![] };
    b.next(Class::Edit, Frame(f), Bytes::from(t.encode()))
}

fn input(b: &mut EntryBuilder, f: u64, i: &Input) -> SignedEntry {
    b.next(Class::Input, Frame(f), Bytes::from(i.encode()))
}

fn apply(w: &mut World, f: u64, e: &SignedEntry) -> Outcome {
    match e.entry.class {
        Class::Edit => w.apply_edit(Frame(f), e).0,
        _ => w.apply_input(Frame(f), e).0,
    }
}

/// Of a field that several set in one frame, the last one in the agreed order counts, whatever else the frame has: not always the same
/// player's.
#[test]
fn the_latest_value_goes_by_the_order_of_the_frame() {
    let keys = TestKeys::new(5, 4);
    let mut by: Vec<EntryBuilder> = (0..4).map(|k| EntryBuilder::new(&keys, k)).collect();
    let (mut w, _) = world(&keys);
    let e = edit(&mut by[0], 1, vec![set_mode(LAMPS[0])]);
    assert!(matches!(w.apply_edit(Frame(1), &e).0, Outcome::Applied { .. }));
    let mut last: BTreeSet<MemberKey> = BTreeSet::new();
    for f in 2..40 {
        let publish = Input::Publish {
            object: oid(LAMPS[0]),
            component: Light::ID,
            field: INTENSITY,
            value: 2.0f32.to_le_bytes().to_vec(),
        };
        let mut frame: Vec<SignedEntry> = by.iter_mut().map(|b| input(b, f, &publish)).collect();
        frame.sort_by_key(|e| tie_rank(e.entry.line, e.entry.stamp, &e.entry.author));
        for e in &frame {
            assert!(matches!(apply(&mut w, f, e), Outcome::Applied { .. }));
        }
        let of = w.per_player().feed_of(oid(LAMPS[0]), Light::ID, INTENSITY);
        let newest = of.iter().max_by_key(|(_, v)| (v.frame, v.index)).expect("four values").0;
        assert_eq!(newest, frame[3].entry.author);
        last.insert(newest);
    }
    assert_eq!(last.len(), 4, "each of them now and then");
}

/// An edit names the cells of what it changes and copies, and those where it puts or makes something: whoever has only the last ones
/// has to learn that it acts there. Also if it would be refused as things are now. One that takes nothing goes to everybody, and so does
/// one whose author lacks a thing of it. Red with only the cells of what is there already; and with those of a refused edit left out.
#[test]
#[ignore = "the old way: somebody may lack a part of the domain (tag regions-parts/all)"]
fn an_edit_names_where_it_puts_things_too() {
    let keys = TestKeys::new(11, 4);
    let (w, _) = world(&keys);
    let mut b = EntryBuilder::new(&keys, 0);
    let row = |place: usize| Row::of(&Transform::at(at(place, 3.0)));
    let id = Target::Existing(oid(BOXES[0]));
    let puts = vec![Op::SetRow { id, row: row(1) }];
    let of = pe_world::edit::copied_mark(&[oid(BOXES[0])]);
    let copy = Op::Copy { source: id, new: 0, parent: Target::Root, index: None, size: 1, of };
    let copies = vec![copy, Op::SetRow { id: Target::New(0), row: row(1) }];
    let makes = vec![Op::Create { new: 0, parent: Target::Root, index: None, rows: vec![row(1)] }];
    let (from, to) = (at(0, 0.5), at(1, 3.0));
    let level = w.places().cell(oid(BOXES[0])).expect("a place").level;
    let both: BTreeSet<_> = [from, to].map(|p| p.cell(level).expect("a cell")).into();
    assert_eq!(both.len(), 2);
    let names = |w: &World, b: &mut EntryBuilder, ops: &[Op], preconditions: Vec<Precondition>| {
        let tx = Transaction {
            inline: vec![],
            actor: Actor::Person,
            label: None,
            preconditions,
            ops: ops.to_vec(),
            blobs: vec![],
        };
        let e = b.next(Class::Edit, Frame(1), Bytes::from(tx.encode()));
        let draft = Draft { author: e.entry.author, line: e.entry.line, chain: e.entry.chain, seq: e.entry.seq };
        w.edit_acts_in(&draft, &e.entry.payload)
    };
    for ops in [&puts, &copies] {
        assert_eq!(names(&w, &mut b, ops, vec![]), Some(both.clone()), "{ops:?}");
    }
    assert_eq!(names(&w, &mut b, &puts, vec![Precondition::Absent(oid(BOXES[0]))]), Some(both));
    assert_eq!(names(&w, &mut b, &makes, vec![]), None);
    let part = w.part([oid(LAMPS[0])]).expect("the same registry");
    assert_eq!(names(&part, &mut b, &puts, vec![]), None);
}

/// (@chunks-reviewer) Whoever comes in has the very large things from the start, so an action on one goes to everybody and names no place, also if it is about something small too.
/// Red with the place of the large thing named: whoever comes in then waits for it to come with that place, and it never does.
#[test]
fn an_action_on_what_everybody_has_names_no_place() {
    let keys = TestKeys::new(12, 4);
    let (mut w, _) = world(&keys);
    let (small, large) = (oid(BOXES[0]), oid(LAMPS[0]));
    let push = |object| Input::Push { object, impulse: [1.0, 0.0, 0.0], at: None }.encode();
    let mut b = EntryBuilder::new(&keys, 0);
    let mut edit = |w: &World, all: &[ObjectId]| {
        let row = |x: &ObjectId| Op::SetRow { id: Target::Existing(*x), row: Row::of(&Transform::at(at(0, 3.0))) };
        let ops = all.iter().map(row).collect();
        let tx = Transaction {
            inline: vec![],
            actor: Actor::Person,
            label: None,
            preconditions: vec![],
            ops,
            blobs: vec![],
        };
        let e = b.next(Class::Edit, Frame(1), Bytes::from(tx.encode()));
        let draft = Draft { author: e.entry.author, line: e.entry.line, chain: e.entry.chain, seq: e.entry.seq };
        w.edit_acts_in(&draft, &e.entry.payload)
    };
    assert!(w.acts_in(Class::Input, &push(small)).is_some());
    assert!(edit(&w, &[small, large]).is_some(), "both are small so far");
    let collider = Collider { kind: shape_kind::BOX, size: [600.0; 3], ..Collider::default() };
    w.insert(large, collider).expect("a shape");
    let level = w.places().cell(large).expect("a place").level;
    assert!(level >= pe_world::walk::ALL_FROM, "it tests nothing: level {level}");
    assert!(w.acts_in(Class::Input, &push(small)).is_some());
    assert_eq!(w.acts_in(Class::Input, &push(large)), None);
    assert_eq!([edit(&w, &[large]), edit(&w, &[small, large])], [None, None]);
}
