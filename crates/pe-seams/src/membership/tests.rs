use bytes::Bytes;

use super::*;
use crate::agree::LEAVE;
use crate::entry::Class;
use crate::gov::Voter;
use crate::test_util::{EntryBuilder, TestKeys};

const ADMIN: u32 = ROLE_ADMIN | 1;
const PLAIN: u32 = 1;

fn admit(key: MemberKey, role: u32) -> Bytes {
    Admit::new(key, role).encode()
}

fn kick(key: MemberKey) -> Bytes {
    Remove { key, reason: RemoveReason::Admin }.encode()
}

fn leave() -> Bytes {
    Bytes::from_static(LEAVE)
}

/// A fold whose genesis has keys 0 and 1 as admins and key 2 as a plain member.
fn genesis(keys: &TestKeys) -> Membership {
    Membership::at(Frame(0), [(keys.key(0), ADMIN), (keys.key(1), ADMIN), (keys.key(2), PLAIN)])
}

fn members(m: &Membership, f: u64) -> Vec<MemberKey> {
    m.table_at(Frame(f)).into_keys().collect()
}

/// The fold is a function of the set of entries it holds, not of their arrival order: every frame's table is the
/// same over shuffles of a stream of admits, leaves, kicks and departures by five keys, members or not.
#[test]
fn any_arrival_order_gives_the_same_table_at_every_frame() {
    let keys = TestKeys::new(3, 5);
    let mut builders: Vec<EntryBuilder> = (0..5).map(|i| EntryBuilder::new(&keys, i)).collect();
    let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut rnd = |n: u64| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x % n
    };
    let mut stream = Vec::new();
    for _ in 0..60 {
        let author = rnd(5) as usize;
        let target = keys.key(rnd(5) as usize);
        let stamp = Frame(rnd(40));
        let payload = match rnd(5) {
            0 => leave(),
            1 => admit(target, if rnd(2) == 0 { ADMIN } else { PLAIN }),
            2 => kick(target),
            3 => Remove { key: target, reason: RemoveReason::Departed }.encode(),
            _ => Bytes::from_static(b"not a membership entry"),
        };
        // Stamps within one chain needn't be ordered for the fold; the builder keeps seqs distinct.
        stream.push(builders[author].next(Class::Protocol, stamp, payload));
    }
    let tables = |order: &[SignedEntry]| {
        let mut m = genesis(&keys);
        for e in order {
            m.insert(e);
        }
        (0..=41).map(|f| m.table_at(Frame(f))).collect::<Vec<_>>()
    };
    let want = tables(&stream);
    assert!(want.windows(2).any(|w| w[0] != w[1]), "the stream changes the members somewhere");
    for _ in 0..50 {
        let mut order = stream.clone();
        for i in (1..order.len()).rev() {
            order.swap(i, rnd(i as u64 + 1) as usize);
        }
        assert_eq!(tables(&order), want);
    }
}

/// Only an admin's `Admit` has an effect, and an `Admit` of a member does nothing: of two admins admitting one key,
/// the earlier stamp's role stands, whichever arrived first.
#[test]
fn an_admit_takes_effect_only_from_an_admin_and_only_for_a_non_member() {
    let keys = TestKeys::new(3, 5);
    let joiner = keys.key(4);
    let by_plain = EntryBuilder::new(&keys, 2).next(Class::Protocol, Frame(3), admit(joiner, ADMIN));
    let first = EntryBuilder::new(&keys, 0).next(Class::Protocol, Frame(5), admit(joiner, PLAIN));
    let second = EntryBuilder::new(&keys, 1).next(Class::Protocol, Frame(7), admit(joiner, ADMIN));
    for order in [[&by_plain, &first, &second], [&second, &first, &by_plain]] {
        let mut m = genesis(&keys);
        for e in order {
            assert_eq!(m.insert(e), Some(e.entry.stamp));
        }
        assert_eq!(m.takes_effect(&by_plain), Some(false), "a plain member's Admit");
        assert_eq!(m.takes_effect(&first), Some(true));
        assert_eq!(m.takes_effect(&second), Some(false), "an Admit of a member");
        assert!(!m.is_member_at(&joiner, Frame(5)), "not yet at its own stamp's frame");
        assert_eq!(m.table_at(Frame(6)).get(&joiner), Some(&PLAIN));
        assert_eq!(m.table_at(Frame(40)).get(&joiner), Some(&PLAIN), "the earlier stamp's role stands");
    }
}

/// Two admins kick each other in one frame: the fixed order decides. The kick that sorts first takes its target out,
/// so the target's own kick, after it, has no author among the members and does nothing.
#[test]
fn two_admins_kicking_each_other_in_one_frame_are_decided_by_place() {
    let keys = TestKeys::new(3, 5);
    let a = EntryBuilder::new(&keys, 0).next(Class::Protocol, Frame(9), kick(keys.key(1)));
    let b = EntryBuilder::new(&keys, 1).next(Class::Protocol, Frame(9), kick(keys.key(0)));
    let mut m = genesis(&keys);
    m.insert(&b);
    m.insert(&a);
    let (won, lost, out) = if gov_place(&a) < gov_place(&b) { (&a, &b, 1) } else { (&b, &a, 0) };
    assert_eq!((m.takes_effect(won), m.takes_effect(lost)), (Some(true), Some(false)));
    assert_eq!(members(&m, 10), {
        let mut v = vec![keys.key(0), keys.key(1), keys.key(2)];
        v.retain(|k| *k != keys.key(out));
        v
    });
}

/// A kick by a non-admin, of oneself, or of a non-member does nothing; a `Leave` by a non-member does nothing; a
/// departure needs a member as its author; a silence vote, a `Voter` and malformed payloads are no membership
/// actions at all.
#[test]
fn actions_that_do_nothing_and_entries_that_are_none() {
    let keys = TestKeys::new(3, 5);
    let stranger = keys.key(4);
    let mut b0 = EntryBuilder::new(&keys, 0);
    let mut b2 = EntryBuilder::new(&keys, 2);
    let mut b4 = EntryBuilder::new(&keys, 4);
    let nothing = [
        b2.next(Class::Protocol, Frame(1), kick(keys.key(1))),
        b0.next(Class::Protocol, Frame(2), kick(keys.key(0))),
        b0.next(Class::Protocol, Frame(3), kick(stranger)),
        b4.next(Class::Protocol, Frame(4), leave()),
        b4.next(Class::Protocol, Frame(5), Remove { key: keys.key(2), reason: RemoveReason::Departed }.encode()),
        b0.next(Class::Protocol, Frame(6), admit(stranger, 0)),
    ];
    let none = [
        b0.next(Class::Protocol, Frame(7), Remove { key: keys.key(2), reason: RemoveReason::Silent }.encode()),
        b0.next(Class::Protocol, Frame(8), Voter { key: keys.key(2), votes: false }.encode()),
        b0.next(Class::Protocol, Frame(9), Bytes::from_static(b"pe.agree.remove/short")),
        b0.next(Class::Protocol, Frame(10), Bytes::from([ADMIT_TAG, &[1]].concat())),
        b0.next(Class::Edit, Frame(11), leave()),
    ];
    let mut m = genesis(&keys);
    for e in &nothing {
        assert!(m.insert(e).is_some());
        assert_eq!(m.takes_effect(e), Some(false), "{:?}", GovOp::of(e));
    }
    for e in &none {
        assert_eq!(m.insert(e), None, "{e:?}");
    }
    assert_eq!(members(&m, 40), members(&genesis(&keys), 40));
}

const ADMIT_TAG: &[u8] = crate::gov::ADMIT;

/// After a member leaves or is kicked, its later actions do nothing; a `Leave` and a kick of the same key: only the
/// first takes effect.
#[test]
fn a_key_out_by_leave_or_kick_acts_no_more() {
    let keys = TestKeys::new(3, 5);
    let mut b0 = EntryBuilder::new(&keys, 0);
    let mut b1 = EntryBuilder::new(&keys, 1);
    let out = b1.next(Class::Protocol, Frame(4), leave());
    let late_admit = b1.next(Class::Protocol, Frame(6), admit(keys.key(4), ADMIN));
    let kick_after = b0.next(Class::Protocol, Frame(8), kick(keys.key(1)));
    let mut m = genesis(&keys);
    for e in [&kick_after, &late_admit, &out] {
        m.insert(e);
    }
    assert_eq!(m.takes_effect(&out), Some(true));
    assert_eq!(m.takes_effect(&late_admit), Some(false), "its author left at 4");
    assert_eq!(m.takes_effect(&kick_after), Some(false), "a kick of a key already out");
    assert!(m.is_member_at(&keys.key(1), Frame(4)) && !m.is_member_at(&keys.key(1), Frame(5)));
}

/// The frame convention: an action stamped f is in the table at f + 1, not at f. A fold started at a frame takes no
/// entry stamped below it, and `remove` undoes `insert`.
#[test]
fn the_table_at_a_frame_has_stepped_the_frames_below_it_and_a_base_takes_nothing_below() {
    let keys = TestKeys::new(3, 5);
    let mut b0 = EntryBuilder::new(&keys, 0);
    let below = b0.next(Class::Protocol, Frame(9), kick(keys.key(2)));
    let at = b0.next(Class::Protocol, Frame(10), kick(keys.key(1)));
    let mut m = Membership::at(Frame(10), genesis(&keys).table_at(Frame(0)));
    assert_eq!(m.insert(&below), None, "below the base");
    assert_eq!(m.insert(&at), Some(Frame(10)));
    assert_eq!(m.insert(&at), None, "held already");
    assert!(m.is_member_at(&keys.key(1), Frame(10)) && !m.is_member_at(&keys.key(1), Frame(11)));
    assert!(m.is_member_at(&keys.key(2), Frame(11)), "the kick below the base isn't in this fold");
    assert_eq!(m.remove(&at), Some(Frame(10)));
    assert!(m.is_member_at(&keys.key(1), Frame(11)));
    assert_eq!(m.remove(&at), None);
}

/// Two different entries at one (author, chain, seq) with one stamp, an equivocating fork, are both held, ordered by
/// entry id (engine-architect's review of F4a): the table is the same in either arrival order, and removing one
/// leaves the other. Which branch counts is F4b's fork rule, not the seam's.
#[test]
fn a_fork_at_one_place_is_held_whole_in_either_order_and_removing_one_leaves_the_other() {
    let keys = TestKeys::new(3, 5);
    let mut b0 = EntryBuilder::new(&keys, 0);
    let one = b0.next_unsigned(Class::Protocol, Frame(5), kick(keys.key(1)));
    let mut two = one.clone();
    two.payload = kick(keys.key(2));
    let (one, two) = (b0.sign(one), b0.sign(two));
    assert_eq!(gov_place(&one), gov_place(&two));
    let fold = |order: [&SignedEntry; 2]| {
        let mut m = genesis(&keys);
        for e in order {
            assert_eq!(m.insert(e), Some(Frame(5)), "each branch is new to the fold");
        }
        m
    };
    let (ab, ba) = (fold([&one, &two]), fold([&two, &one]));
    assert_eq!(ab, ba);
    assert_eq!(members(&ab, 6), vec![keys.key(0)], "the seam holds and steps both branches' kicks");
    let mut m = ab;
    assert_eq!(m.remove(&one), Some(Frame(5)));
    assert!(m.is_member_at(&keys.key(1), Frame(6)), "the removed branch's kick is gone");
    assert!(!m.is_member_at(&keys.key(2), Frame(6)), "the other branch's kick stays");
    assert_eq!(m.takes_effect(&two), Some(true));
    assert_eq!(m.takes_effect(&one), None);
}
