//! A player's body comes into a domain (world-model.md 8.2a), in one that is there whole for everybody: where, how often, what
//! becomes of an earlier one, and how an away one wakes.

use bytes::Bytes;
use pe_core::{EntryRef, Frame, Hash, LineId, MemberKey, ObjectId, Offset, Pos};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{Class, Note, Outcome, Reason};
use pe_world::arrive::{APART_S, Arrive, Arrived};
use pe_world::components::{Hand, Player, RigidBody};
use pe_world::preset::{Preset, Session, m1_session};
use pe_world::{BlobStore, Footprint, Input, World, perm};

const LINE: LineId = LineId(Hash([7; 32]));

fn keys() -> TestKeys {
    TestKeys::new(3, 2)
}

/// An admin and an editor, each with a body at the arrival spot.
fn plane() -> World {
    let keys = keys();
    let session = Session {
        seed: 5,
        origin: Pos::ORIGIN,
        preset: Preset::Plane,
        line: LINE,
        rate: pe_seams::SimRate::DEFAULT,
        gravity: pe_world::GRAVITY,
        agree: b"none".to_vec(),
        members: vec![(keys.key(0), perm::ADMIN | perm::EDITOR), (keys.key(1), perm::EDITOR)],
    };
    m1_session(&session, BlobStore::default()).expect("the plane")
}

fn pos(x: f64, z: f64) -> Pos {
    Pos::ORIGIN.checked_add(Offset([x, 0.0, z])).expect("in range")
}

/// Frames in a second.
fn second(w: &World) -> u64 {
    u64::from(w.settings().rate.hz())
}

fn input(w: &mut World, f: u64, b: &mut EntryBuilder, i: &Input) -> (Outcome, Footprint) {
    let e = b.next(Class::Input, Frame(f), Bytes::from(i.encode()));
    w.apply_input(Frame(f), &e)
}

/// `found`: what the physics says.
fn arrives(w: &mut World, f: u64, b: &mut EntryBuilder, a: Arrive, found: Option<usize>) -> (Outcome, Footprint) {
    let e = b.next(Class::Input, Frame(f), Bytes::from(Input::Arrive(a).encode()));
    w.apply_arrival(Frame(f), &e, found)
}

fn anew(place: Option<Pos>) -> Arrive {
    Arrive::Anew { place, heading: 77 }
}

fn feet(w: &World, body: ObjectId) -> Pos {
    w.store().world_transform(body).expect("placed").pos
}

fn hands_of(w: &World, member: MemberKey) -> Vec<ObjectId> {
    w.store().iter::<Hand>().filter(|(_, h)| h.owner == member).map(|(id, _)| id).collect()
}

fn is_cooldown(o: &Outcome) -> bool {
    matches!(o, Outcome::Refused { reason: Reason::Cooldown { .. }, .. })
}

fn made(o: &Outcome) -> bool {
    matches!(o, Outcome::Applied { created, notes, .. } if created.len() == 4 && notes.is_empty())
}

/// Applied, but there was no room.
fn no_room(o: &Outcome, who: MemberKey) -> bool {
    matches!(o, Outcome::Applied { created, notes, .. }
        if created.is_empty() && notes[..] == [Note::SpawnFailed { key: who }])
}

#[test]
fn an_arrival_is_written_one_way() {
    let body = ObjectId::from_u128(5);
    for place in [None, Some(pos(3.5, -2.0))] {
        for a in [anew(place), Arrive::Wakes { body, place, heading: u32::MAX }] {
            let bytes = Input::Arrive(a).encode();
            assert_eq!(Input::decode(&bytes), Some(Input::Arrive(a)));
            assert_eq!(Input::decode(&bytes[..bytes.len() - 1]), None);
            assert_eq!(Input::decode(&[&bytes[..], &[0]].concat()), None);
            let named = if matches!(a, Arrive::Wakes { .. }) { vec![body] } else { vec![] };
            assert_eq!(Input::Arrive(a).named_objects(), named);
        }
    }
}

/// A new body stands at the arrival spot, and the earlier one is gone with its hands. What it held is let go where it is.
#[test]
fn a_new_body_ends_the_earlier_one() {
    let keys = keys();
    let (mut w, mut b) = (plane(), EntryBuilder::on_line(&keys, 1, LINE));
    let who = keys.key(1);
    let (old, hands) = (w.body_of(who).expect("a body"), hands_of(&w, who));
    let ball = ObjectId::from_u128(0xba11);
    w.create(ball, None, who, pe_world::GENESIS).expect("made");
    let at = feet(&w, hands[0]);
    w.insert(ball, pe_sim::Transform::at(at)).expect("placed");
    let collider = pe_world::components::Collider {
        kind: pe_world::components::shape_kind::SPHERE,
        size: [0.05, 0.0, 0.0],
        ..Default::default()
    };
    w.insert(ball, collider).expect("a shape");
    w.insert(ball, pe_world::components::RigidBody::DYNAMIC_DEFAULT).expect("a body");
    let (o, _) = input(&mut w, 1, &mut b, &Input::Grab { object: ball, hand: Some(hands[0]) });
    assert!(matches!(o, Outcome::Applied { .. }), "{o:?}");
    assert_eq!(w.claims().count(), 1);

    let (o, fp) = arrives(&mut w, 5, &mut b, anew(None), Some(0));
    assert!(made(&o), "{o:?}");
    let new = ObjectId::body(LINE, who, 0, Frame(5));
    assert_eq!((w.body_of(who), w.players().len()), (Some(new), 2));
    assert!(fp.created.contains(&new) && fp.removed.contains(&old) && hands.iter().all(|h| fp.removed.contains(h)));
    assert_eq!((w.claims().count(), feet(&w, ball)), (0, at));
    assert_eq!(hands_of(&w, who).len(), 2);
    let row = *w.store().get::<Player>(new).expect("a row");
    assert_eq!((row.heading, row.prev_heading, row.away, row.span), (77, 77, 0, 0));
    assert_eq!(w.arrivals().get(&who), Some(&Arrived { at: Frame(5), body: new, at_spot: true }));
}

/// A group with two loose crates that hung on a hand came along with it. Once the hand is gone, the crates come by themselves, so the
/// group has the mark for it, whether its player left or came in anew. Red without the marks where an earlier body ends.
#[test]
fn what_hung_on_an_ended_body_is_marked_as_after_a_leave() {
    let keys = keys();
    let (mut w, mut b) = (plane(), EntryBuilder::new(&keys, 1));
    let who = keys.key(1);
    let [group, one, two] = [1, 2, 3].map(|n| ObjectId::from_u128(0xc0a7 + n));
    let hand = hands_of(&w, who)[0];
    for (x, parent, z) in [(group, hand, 0.0), (one, group, 0.3), (two, group, 0.6)] {
        w.create(x, Some(parent), who, pe_world::GENESIS).expect("made");
        w.insert(x, pe_sim::Transform::local([0.0, 0.0, z])).expect("placed");
    }
    for x in [one, two] {
        w.insert(x, RigidBody::DYNAMIC_DEFAULT).expect("a body");
    }
    w.settle_apart_anew();
    assert!(!w.may_have_more(group) && w.units([one]).contains(&two));
    let (mut left, mut anew_) = (w.clone(), w);
    let report = left.leave(who, EntryRef(Hash([4; 32]))).expect("a member");
    let (o, fp) = arrives(&mut anew_, 5, &mut b, anew(None), Some(0));
    assert!(made(&o), "{o:?}");
    for (w, touched) in [(&left, &report.touched), (&anew_, &fp.touched)] {
        assert!(w.store().parent(group).is_none() && !w.units([one]).contains(&two));
        assert!(w.may_have_more(group) && touched.contains(&group) && w.apart_holds());
    }
}

/// For ten seconds after one the next is refused; but after one at a chosen place, where there may have been no room, one at the
/// arrival spot goes at once. One that is refused doesn't count.
#[test]
fn the_next_one_has_to_wait_but_for_one_try_at_the_spot() {
    let keys = keys();
    let (mut w, mut b) = (plane(), EntryBuilder::on_line(&keys, 0, LINE));
    let (who, s) = (keys.key(0), second(&w));
    let chosen = pos(30.0, 4.0);
    let far = Some(chosen);
    // The first one at once, though the domain has only begun.
    let (o, _) = arrives(&mut w, 2, &mut b, anew(far), None);
    assert!(no_room(&o, who), "{o:?}");
    assert_eq!((w.body_of(who), w.arrivals()[&who].at_spot), (None, false));
    assert!(is_cooldown(&arrives(&mut w, 2, &mut b, anew(None), Some(0)).0), "not within the same frame");
    assert!(is_cooldown(&arrives(&mut w, 3, &mut b, anew(far), Some(0)).0));
    assert!(made(&arrives(&mut w, 3, &mut b, anew(None), Some(0)).0));
    let end = 3 + APART_S * s;
    for f in [4, end - 1] {
        assert!(is_cooldown(&arrives(&mut w, f, &mut b, anew(None), Some(0)).0), "{f}");
        assert!(is_cooldown(&arrives(&mut w, f, &mut b, anew(far), Some(0)).0), "{f}");
    }
    assert!(made(&arrives(&mut w, end, &mut b, anew(far), Some(0)).0));
    assert_eq!(feet(&w, w.body_of(who).expect("a body")), chosen);
    // Somebody who left begins anew.
    w.leave(who, EntryRef(Hash([4; 32]))).expect("a member");
    assert!(w.arrivals().is_empty());
}

/// An admin comes in where they choose, anybody else at most a metre from the arrival spot. Beside it, if there is no room. At the
/// arrival spot a body is made whatever is in the way.
#[test]
fn where_somebody_comes_in() {
    let keys = keys();
    let w = plane();
    let spot = w.join_spawn();
    let by = |x: f64| spot.checked_add(Offset([0.0, 0.0, x])).expect("in range");
    let (mut admin, mut editor) = (EntryBuilder::on_line(&keys, 0, LINE), EntryBuilder::on_line(&keys, 1, LINE));
    let stands = |b: &mut EntryBuilder, m: usize, place: Option<Pos>, found: Option<usize>| {
        let mut w = w.clone();
        let (o, _) = arrives(&mut w, 9, b, anew(place), found);
        assert!(made(&o) || no_room(&o, keys.key(m)), "{o:?}");
        w.body_of(keys.key(m)).map(|b| feet(&w, b))
    };
    assert_eq!(stands(&mut admin, 0, Some(pos(300.0, 0.0)), Some(0)), Some(pos(300.0, 0.0)));
    assert_eq!(stands(&mut editor, 1, Some(by(0.9)), Some(0)), Some(by(0.9)));
    assert_eq!(stands(&mut editor, 1, Some(by(1.1)), Some(0)), None, "too far");
    let beside = stands(&mut admin, 0, Some(pos(300.0, 0.0)), Some(3)).expect("a place");
    let d = (beside - pos(300.0, 0.0)).length();
    assert!((0.5..2.0).contains(&d), "{d}");
    assert_eq!(stands(&mut editor, 1, None, None), Some(spot), "whatever is in the way");
    assert_eq!(stands(&mut editor, 1, Some(by(0.9)), None), None);
}

/// An away body that is named is here again under its own id, moved by at most a metre and only if there is a way; never gone.
/// Away and back in turn moves nobody.
#[test]
fn an_away_body_wakes() {
    let keys = keys();
    let (mut w, mut b) = (plane(), EntryBuilder::on_line(&keys, 1, LINE));
    let (who, s) = (keys.key(1), second(&w));
    let body = w.body_of(who).expect("a body");
    let at = feet(&w, body);
    let by = |x: f64| at.checked_add(Offset([0.0, 0.0, x])).expect("in range");
    let wakes = |place: Option<Pos>| Arrive::Wakes { body, place, heading: 5 };
    let (o, _) = arrives(&mut w, 1, &mut b, wakes(Some(by(0.5))), Some(0));
    assert!(matches!(&o, Outcome::Applied { notes, .. } if notes[..] == [Note::NoEffect { op: 0 }]), "not away: {o:?}");
    let away = |w: &World| w.store().get::<Player>(body).expect("a row").away;
    let mut f = 10;
    for (long, place, found, moved) in [
        (s, None, None, 0.0),
        (s, Some(by(0.9)), Some(0), 0.9),
        (s, Some(by(1.3)), Some(0), 1.3),
        (s, Some(by(2.6)), Some(0), 1.3),
        (s, Some(by(1.0)), None, 1.3),
        (s - 1, Some(by(1.0)), Some(0), 1.3),
        (1, Some(by(1.0)), Some(0), 1.3),
    ] {
        assert!(matches!(input(&mut w, f, &mut b, &Input::Away { body }).0, Outcome::Applied { .. }));
        assert_eq!(away(&w), 1);
        f += long;
        let (o, fp) = arrives(&mut w, f, &mut b, wakes(place), found);
        assert!(matches!(o, Outcome::Applied { .. }), "{o:?}");
        assert_eq!((away(&w), w.body_of(who), w.players().len()), (0, Some(body), 2));
        let z = (feet(&w, body) - at).0[2];
        assert!((z - moved).abs() < 1e-9, "{place:?} after {long}: {z}");
        assert_eq!(fp.placed.is_empty(), found.is_none() || long < s || place == Some(by(2.6)));
        f += 1;
    }
    assert!(w.arrivals().is_empty(), "it isn't a new one");
    let mut other = EntryBuilder::on_line(&keys, 0, LINE);
    input(&mut w, f, &mut b, &Input::Away { body });
    let (o, _) = arrives(&mut w, f + s, &mut other, wakes(None), Some(0));
    assert!(matches!(o, Outcome::Refused { reason: Reason::NotYourHand, .. }), "somebody else's: {o:?}");
}

/// Who came in when is a table that everybody has the same.
#[test]
fn who_came_in_when_is_common_to_all() {
    let keys = keys();
    let (mut w, mut b) = (plane(), EntryBuilder::on_line(&keys, 0, LINE));
    assert!(made(&arrives(&mut w, 5, &mut b, anew(None), Some(0)).0));
    let rows = w.table_entries(pe_world::tree::table::ARRIVED);
    assert_eq!((rows.len(), &rows[0].0[..]), (1, &keys.key(0).0[..]));
    let mut later = w.clone();
    assert!(made(&arrives(&mut later, 5 + APART_S * second(&w), &mut b, anew(None), Some(0)).0));
    assert_ne!(later.common_hash(), w.common_hash());
}
