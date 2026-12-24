use bytes::Bytes;

use super::*;
use crate::agree::LEAVE;
use crate::entry::Class;
use crate::gov::{GovReport, MAX_PROOF_STEPS, giving, with_proof};
use crate::gov::{MAX_MEMBERS, ROLE_ADMIN, Voter, lets_in};
use crate::table::{GUEST_RIGHTS, KeptOut, Why};
use crate::test_util::{EntryBuilder, TestKeys};

const ADMIN: u32 = ROLE_ADMIN | 1;
const PLAIN: u32 = 1;

fn admit(key: MemberKey, role: u32) -> Bytes {
    Admit::new(key, role).encode()
}

fn kick(key: MemberKey) -> Bytes {
    Remove { key, reason: RemoveReason::Admin }.encode()
}

fn back(key: MemberKey) -> Bytes {
    Return::of_member(key).encode()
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

/// The fold is a function of the set of entries it holds, not of their arrival order: every frame's table, and where each
/// membership last opened, is the same over shuffles of streams of admits, leaves, kicks, departures and returns by five
/// keys, members or not.
#[test]
fn any_arrival_order_gives_the_same_table_at_every_frame() {
    let keys = TestKeys::new(3, 5);
    let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut rnd = |n: u64| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x % n
    };
    let (mut changed, mut returned) = (0, 0);
    // Few returns find their player and an admin still in, and stand as the last opening: so many streams.
    for _ in 0..200 {
        let mut builders: Vec<EntryBuilder> = (0..5).map(|i| EntryBuilder::new(&keys, i)).collect();
        let mut stream = Vec::new();
        for _ in 0..60 {
            let author = rnd(5) as usize;
            let target = keys.key(rnd(5) as usize);
            let stamp = Frame(rnd(40));
            let payload = match rnd(6) {
                0 => leave(),
                1 => admit(target, if rnd(2) == 0 { ADMIN } else { PLAIN }),
                2 => kick(target),
                3 => Remove { key: target, reason: RemoveReason::Departed }.encode(),
                4 => back(target),
                _ => Bytes::from_static(b"not a membership entry"),
            };
            // Stamps within one chain needn't be ordered for the fold; the builder keeps seqs distinct.
            stream.push(builders[author].next(Class::Protocol, stamp, payload));
        }
        let read = |order: &[SignedEntry]| {
            let mut m = genesis(&keys);
            for e in order {
                m.insert(e);
            }
            let openings: Vec<_> = (0..5).map(|i| m.opening(&keys.key(i))).collect();
            ((0..=41).map(|f| m.table_at(Frame(f))).collect::<Vec<_>>(), openings)
        };
        let want = read(&stream);
        returned += usize::from(want.1.iter().any(|o| o.is_some_and(|o| o.by_return)));
        changed += usize::from(want.0.windows(2).any(|w| w[0] != w[1]));
        for _ in 0..10 {
            let mut order = stream.clone();
            for i in (1..order.len()).rev() {
                order.swap(i, rnd(i as u64 + 1) as usize);
            }
            assert_eq!(read(&order), want);
        }
    }
    assert!(changed > 150, "only {changed} of 200 streams change the members");
    assert!(returned > 3, "a return is the last opening in only {returned} of 200 streams");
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
        // M2 F4b, option A: a plain member's `Admit` is a forged claim. The joiner isn't admitted by it, and its
        // author goes.
        assert_eq!(m.takes_effect(&by_plain), Some(true), "a plain member's Admit takes its author out");
        assert!(!m.is_member_at(&keys.key(2), Frame(4)), "the claimant is out after its claim");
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

/// An admin's kick of itself or of a non-member does nothing; a key with no row kicking, leaving or departing someone
/// does nothing; a silence vote, a `Voter` and malformed payloads are no
/// membership actions at all. (A plain member's kick is a forged claim since M2 F4b: see the option A row.)
#[test]
fn actions_that_do_nothing_and_entries_that_are_none() {
    let keys = TestKeys::new(3, 5);
    let stranger = keys.key(4);
    let mut b0 = EntryBuilder::new(&keys, 0);
    let mut b4 = EntryBuilder::new(&keys, 4);
    let nothing = [
        b4.next(Class::Protocol, Frame(1), kick(keys.key(1))),
        b0.next(Class::Protocol, Frame(2), kick(keys.key(0))),
        b0.next(Class::Protocol, Frame(3), kick(stranger)),
        b4.next(Class::Protocol, Frame(4), leave()),
        b4.next(Class::Protocol, Frame(5), Remove { key: keys.key(2), reason: RemoveReason::Departed }.encode()),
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

/// F4a's fold, uncached: the reference the cache must equal (M2 F4b). Steps the starting table by every held action
/// whose (place, id) satisfies `before`, in order.
fn uncached(m: &Membership, before: impl Fn(&(GovPlace, EntryRef)) -> bool) -> GovTable {
    let mut table = m.start.clone();
    for (_, act) in m.ops.iter().take_while(|(k, _)| before(k)) {
        table.step(act);
    }
    table
}

/// Every answer of `m` against the uncached fold: `table_at` and `is_member_at` at every frame up to `frames`,
/// `table_before`, `takes_effect` and `is_member_at_place` at every held action's place, a hand input's question at
/// every frame, and the whole fold against a fresh one built from the same entries (so a stale cached table fails
/// even at a frame no query reaches).
fn same_as_uncached(m: &Membership, held: &[SignedEntry], keys: &[MemberKey], frames: u64) {
    for f in (0..=frames).map(Frame) {
        let want = uncached(m, |(p, _)| p.0 < f);
        assert_eq!(*m.gov_at(f), want, "gov_at {f:?}");
        for k in keys {
            assert_eq!(m.is_member_at(k, f), want.contains(k), "is_member_at {f:?}");
            assert_eq!(m.is_member_at_place(k, f, None), want.contains(k), "a hand input at {f:?}");
        }
    }
    for e in held {
        let k = (gov_place(e), e.id());
        let Some(act) = m.ops.get(&k).cloned() else {
            assert_eq!(m.takes_effect(e), None);
            continue;
        };
        let before = uncached(m, |(q, _)| q < &k.0);
        assert_eq!(*m.gov_before(&k.0), before, "gov_before {:?}", k.0);
        for key in keys {
            assert_eq!(m.is_member_at_place(key, k.0.0, Some(&k.0)), before.contains(key), "at place {:?}", k.0);
        }
        let mut t = uncached(m, |q| q < &k);
        assert_eq!(m.takes_effect(e), Some(t.step(&act).has_effect()), "takes_effect {:?}", k.0);
    }
    let mut fresh = Membership::on(m.base, m.start.clone());
    for e in held {
        fresh.insert(e);
    }
    assert_eq!(m, &fresh, "the cache equals a fresh fold's");
}

/// M2 F4b's cache (world-chunks/f4b-plan.md, "The fold's cache"): over shuffled streams of admits, leaves, kicks and
/// departures by six keys, with forks at one place and removes interleaved (a re-insert later), every answer equals
/// the uncached fold's after every insert and remove.
#[test]
fn cached_answers_equal_the_uncached_fold_over_shuffled_streams_with_removes() {
    let keys = TestKeys::new(3, 6);
    let all: Vec<MemberKey> = (0..6).map(|i| keys.key(i)).collect();
    let mut builders: Vec<EntryBuilder> = (0..6).map(|i| EntryBuilder::new(&keys, i)).collect();
    let mut x: u64 = 0x2545_f491_4f6c_dd1d;
    let mut rnd = |n: u64| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x % n
    };
    let mut stream = Vec::new();
    for i in 0..90 {
        let author = rnd(6) as usize;
        let target = keys.key(rnd(6) as usize);
        // Few frames, so a frame often holds several actions and places within it matter.
        let stamp = Frame(rnd(24));
        let payload = match rnd(5) {
            0 => leave(),
            1 => admit(target, if rnd(2) == 0 { ADMIN } else { PLAIN }),
            2 => kick(target),
            3 => Remove { key: target, reason: RemoveReason::Departed }.encode(),
            _ => Bytes::from_static(b"not a membership entry"),
        };
        if i % 15 == 0 {
            // A fork: two entries at one place, ordered by id.
            let one = builders[author].next_unsigned(Class::Protocol, stamp, kick(target));
            let mut two = one.clone();
            two.payload = admit(target, ADMIN);
            stream.push(builders[author].sign(one));
            stream.push(builders[author].sign(two));
        } else {
            stream.push(builders[author].next(Class::Protocol, stamp, payload));
        }
    }
    let mut changed = false;
    for _ in 0..4 {
        let mut order = stream.clone();
        for i in (1..order.len()).rev() {
            order.swap(i, rnd(i as u64 + 1) as usize);
        }
        let mut m = genesis(&keys);
        let mut held: Vec<SignedEntry> = Vec::new();
        let mut out: Vec<SignedEntry> = Vec::new();
        for (n, e) in order.into_iter().enumerate() {
            m.insert(&e);
            held.push(e);
            if n % 3 == 2 {
                let gone = held.swap_remove(rnd(held.len() as u64) as usize);
                m.remove(&gone);
                out.push(gone);
            }
            if n % 7 == 6
                && let Some(back) = out.pop()
            {
                m.insert(&back);
                held.push(back);
            }
            same_as_uncached(&m, &held, &all, 26);
        }
        for e in out.drain(..) {
            m.insert(&e);
            held.push(e);
        }
        same_as_uncached(&m, &held, &all, 26);
        changed |= (0..26).any(|f| m.table_at(Frame(f)) != m.table_at(Frame(f + 1)));
    }
    assert!(changed, "the streams change the members somewhere");
}

/// The cache's cost on the hot path (M2 F4b): 10,000 actions by 64 keys, inserted in stamp order, then the filter's
/// question at random places and frames. Prints the rates; asserts only that the answers are the uncached fold's on
/// a sample, so a slow machine can't fail it.
#[test]
fn the_cache_answers_the_filter_s_question_quickly_on_10k_actions() {
    use std::time::Instant;
    let keys = TestKeys::new(5, 64);
    let mut builders: Vec<EntryBuilder> = (0..64).map(|i| EntryBuilder::new(&keys, i)).collect();
    let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut rnd = |n: u64| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x % n
    };
    let start: Vec<(MemberKey, u32)> = (0..64).map(|i| (keys.key(i), if i % 2 == 0 { ADMIN } else { PLAIN })).collect();
    let mut stream: Vec<SignedEntry> = (0..10_000)
        .map(|_| {
            let author = rnd(64) as usize;
            let target = keys.key(rnd(64) as usize);
            let payload = match rnd(3) {
                0 => leave(),
                1 => admit(target, ADMIN),
                _ => kick(target),
            };
            builders[author].next(Class::Protocol, Frame(rnd(20_000)), payload)
        })
        .collect();
    stream.sort_by_key(gov_place);
    let mut m = Membership::at(Frame(0), start);
    let t = Instant::now();
    for e in &stream {
        m.insert(e);
    }
    let insert_s = t.elapsed().as_secs_f64();
    let places: Vec<GovPlace> = stream.iter().map(gov_place).collect();
    const Q: usize = 200_000;
    let t = Instant::now();
    let mut members = 0usize;
    for i in 0..Q {
        let key = keys.key(rnd(64) as usize);
        let member = if i % 2 == 0 {
            let p = &places[rnd(places.len() as u64) as usize];
            m.is_member_at_place(&key, p.0, Some(p))
        } else {
            m.is_member_at_place(&key, Frame(rnd(20_001)), None)
        };
        members += usize::from(member);
    }
    let query_s = t.elapsed().as_secs_f64();
    let late = EntryBuilder::new(&keys, 0).next(Class::Protocol, Frame(1), kick(keys.key(1)));
    let t = Instant::now();
    m.insert(&late);
    let late_s = t.elapsed().as_secs_f64();
    println!(
        "MEASURED membership cache, 10k actions by 64 keys: {:.0} in-order inserts/s, {:.0} filter queries/s \
         ({members} of {Q} members), a late insert below every action in {:.1} ms",
        stream.len() as f64 / insert_s,
        Q as f64 / query_s,
        late_s * 1e3
    );
    for p in places.iter().step_by(997) {
        let want = uncached(&m, |(q, _)| q < p);
        for k in (0..64).step_by(9).map(|i| keys.key(i)) {
            assert_eq!(m.is_member_at_place(&k, p.0, Some(p)), want.contains(&k));
        }
    }
}

/// `first_at`'s scan starts at each id type's `Default`, so that must be its least value (@engine-architect's nit on
/// the cache): all-zero bytes, under or equal to an all-0xFF id.
#[test]
fn the_id_types_defaults_are_their_least_values() {
    use crate::ids::Hash;
    assert_eq!(MemberKey::default(), MemberKey([0; 32]));
    assert_eq!(ChainId::default(), ChainId(Hash([0; 32])));
    assert_eq!(EntryRef::default(), EntryRef(Hash([0; 32])));
    assert!(MemberKey::default() <= MemberKey([0xff; 32]));
    assert!(ChainId::default() <= ChainId(Hash([0xff; 32])));
    assert!(EntryRef::default() <= EntryRef(Hash([0xff; 32])));
    let s = Frame(7);
    let least = ((s, 0, MemberKey([0; 32]), ChainId(Hash([0; 32])), 0), EntryRef(Hash([0; 32])));
    assert_eq!(first_at(s), least);
}

/// Option A (the user's ruling of 2026-12-08, M2 F4b): a forged admin claim, an `Admit` or a kick whose author has a
/// row without ADMIN at its place, has no effect of its own, and its author's row closes there, as if it had left.
/// Genesis: keys 0 and 1 admins, key 2 a plain member; keys 3 and 4 have no row.
#[test]
fn a_forged_admin_claim_removes_its_author_at_its_place_and_nothing_else() {
    let keys = TestKeys::new(3, 5);
    let fold_of = |e: &SignedEntry| {
        let mut m = genesis(&keys);
        m.insert(e);
        m
    };
    let k = |i: usize| keys.key(i);
    let sorted = |mut v: Vec<MemberKey>| {
        v.sort();
        v
    };
    // B (key 2) kicks A (key 0) at 10: A stays, B is out from 11.
    let claim = EntryBuilder::new(&keys, 2).next(Class::Protocol, Frame(10), kick(k(0)));
    let m = fold_of(&claim);
    assert_eq!(m.takes_effect(&claim), Some(true), "a claim changes the table: its author goes");
    assert_eq!(members(&m, 10), sorted(vec![k(0), k(1), k(2)]), "frame 10's own table is before the claim");
    assert_eq!(members(&m, 11), sorted(vec![k(0), k(1)]), "B out, A stays");
    // Twin: B admits D (key 3) as an admin: D gets no row, and B is out.
    let claim = EntryBuilder::new(&keys, 2).next(Class::Protocol, Frame(10), admit(k(3), ADMIN));
    assert_eq!(members(&fold_of(&claim), 11), sorted(vec![k(0), k(1)]), "no D, and B out");
    // B kicks itself: the ADMIN check comes first, so it's a claim, and B is out (as by its own `Leave`).
    let claim = EntryBuilder::new(&keys, 2).next(Class::Protocol, Frame(10), kick(k(2)));
    assert_eq!(members(&fold_of(&claim), 11), sorted(vec![k(0), k(1)]), "B out by its self-kick");
    // Not claims, and nobody goes: an admin's kick of itself, and a key with no row admitting or kicking.
    for (i, payload) in [(0, kick(k(0))), (4, admit(k(3), ADMIN)), (4, kick(k(0)))] {
        let e = EntryBuilder::new(&keys, i).next(Class::Protocol, Frame(10), payload);
        let m = fold_of(&e);
        assert_eq!(m.takes_effect(&e), Some(false), "author {i}");
        assert_eq!(members(&m, 11), sorted(vec![k(0), k(1), k(2)]), "author {i}");
    }
    // (Ruling (a), 2026-12-10, and the coordinator's ruling on its review) A plain member's `Departed` of another key
    // is a forged admin claim: no effect on that key, and its author is out. Its own departure takes it out, and an
    // admin's departure of another key takes that key out.
    let departed = |by: usize, of: usize| {
        let e = EntryBuilder::new(&keys, by).next(
            Class::Protocol,
            Frame(10),
            Remove { key: k(of), reason: RemoveReason::Departed }.encode(),
        );
        let m = fold_of(&e);
        (m.takes_effect(&e), members(&m, 11))
    };
    assert_eq!(departed(2, 1), (Some(true), sorted(vec![k(0), k(1)])), "B's Departed of key 1: key 1 stays, B is out");
    assert_eq!(departed(2, 2), (Some(true), sorted(vec![k(0), k(1)])), "B's own departure takes B out");
    assert_eq!(departed(0, 2), (Some(true), sorted(vec![k(0), k(1)])), "an admin's departure of B takes B out");
    // Whose membership each ends.
    let departs = |i: usize| Remove { key: k(i), reason: RemoveReason::Departed }.encode();
    for (by, payload, whose) in [
        (2, kick(k(0)), Some(2)),
        (2, kick(k(2)), Some(2)),
        (2, admit(k(3), ADMIN), Some(2)),
        (2, departs(1), Some(2)),
        (2, departs(2), Some(2)),
        (2, leave(), Some(2)),
        (0, departs(2), Some(2)),
        (0, kick(k(1)), Some(1)),
        (0, kick(k(0)), None),
        (0, admit(k(3), ADMIN), None),
        (0, kick(k(3)), None),
        (4, kick(k(0)), None),
    ] {
        let e = EntryBuilder::new(&keys, by).next(Class::Protocol, Frame(10), payload);
        assert_eq!(fold_of(&e).closes(&gov_place(&e)), whose.map(k), "{by}'s {:?}", GovOp::of(&e));
    }
}

/// (M2, join alignment C1, the user's choice (a)) The cap: an `Admit` of a new key into a table of [`MAX_MEMBERS`]
/// opens nothing. Two admins each admit a key at the same frame with one place left: the first in the agreed order
/// opens, the other is void, in either arrival order, and the per-place reading agrees with the table's.
/// A place freed by a `Leave` takes the next new key.
#[test]
fn an_admit_past_the_cap_is_void_in_either_arrival_order() {
    let keys = TestKeys::new(7, 3 + MAX_MEMBERS as u32);
    let mut b0 = EntryBuilder::new(&keys, 0);
    let mut b1 = EntryBuilder::new(&keys, 1);
    let mut b2 = EntryBuilder::new(&keys, 2);
    // Fill to one short of the cap: genesis holds 3, admin 0 admits keys 3..MAX_MEMBERS-1 at frame 5.
    let mut fill: Vec<SignedEntry> =
        (3..MAX_MEMBERS - 1).map(|i| b0.next(Class::Protocol, Frame(5), admit(keys.key(i), PLAIN))).collect();
    let (x, y) = (keys.key(MAX_MEMBERS - 1), keys.key(MAX_MEMBERS));
    let ax = b0.next(Class::Protocol, Frame(10), admit(x, PLAIN));
    let ay = b1.next(Class::Protocol, Frame(10), admit(y, PLAIN));
    let (first, second) = if gov_place(&ax) < gov_place(&ay) { ((&ax, x), (&ay, y)) } else { ((&ay, y), (&ax, x)) };
    // A Leave that frees a place for the void key's retry.
    let left = b2.next(Class::Protocol, Frame(14), leave());
    let retry_author = if second.1 == y { &mut b1 } else { &mut b0 };
    let retry = retry_author.next(Class::Protocol, Frame(16), admit(second.1, PLAIN));
    fill.extend([ax.clone(), ay.clone(), left.clone(), retry.clone()]);
    let mut tables = Vec::new();
    for order in [false, true] {
        let mut m = genesis(&keys);
        let mut es = fill.clone();
        if order {
            es.reverse();
        }
        for e in &es {
            m.insert(e);
        }
        assert_eq!(m.table_at(Frame(11)).len(), MAX_MEMBERS, "the cap is reached at 10");
        assert!(m.is_member_at(&first.1, Frame(11)), "the first in the agreed order opens");
        assert!(!m.is_member_at(&second.1, Frame(11)), "the second is past the cap");
        assert_eq!(m.takes_effect(first.0), Some(true));
        assert_eq!(m.takes_effect(second.0), Some(false), "the Admit past the cap is void");
        assert!(m.is_member_at(&second.1, Frame(17)), "a place freed by a Leave takes the retried key");
        assert_eq!(m.table_at(Frame(17)).len(), MAX_MEMBERS);
        // The per-place reading agrees: the void key's input at 11 is no member's.
        assert!(!m.is_member_at_place(&second.1, Frame(11), None));
        assert!(m.is_member_at_place(&first.1, Frame(11), None));
        tables.push((0..20).map(|f| m.table_at(Frame(f))).collect::<Vec<_>>());
    }
    assert_eq!(tables[0], tables[1], "both arrival orders fold alike");
}

/// (The split-on-proof item) `Remove{k, Split}` is an admin's kick in every rule: an admin's takes k out, and its
/// `GovOp` carries the reason so it is told as a split; a plain member's is a forged admin claim that takes its author
/// out, k staying.
#[test]
fn a_split_is_a_kick_from_an_admin_and_a_forged_claim_from_anyone_else() {
    let keys = TestKeys::new(3, 5);
    let k = |i: usize| keys.key(i);
    let split = |key: MemberKey| Remove { key, reason: RemoveReason::Split }.encode();
    let e = EntryBuilder::new(&keys, 0).next(Class::Protocol, Frame(10), split(k(2)));
    assert_eq!(GovOp::of(&e), Some(GovOp::Kick { key: k(2), reason: RemoveReason::Split }));
    let mut m = genesis(&keys);
    m.insert(&e);
    assert_eq!(m.takes_effect(&e), Some(true));
    assert!(m.is_member_at(&k(2), Frame(10)) && !m.is_member_at(&k(2), Frame(11)), "out from its stamp on");
    let e = EntryBuilder::new(&keys, 2).next(Class::Protocol, Frame(10), split(k(0)));
    let mut m = genesis(&keys);
    m.insert(&e);
    assert!(m.is_member_at(&k(0), Frame(11)) && !m.is_member_at(&k(2), Frame(11)), "A stays, B out by its claim");
}

/// (M3 A8, 1i) A `Return` by an admin for another member opens its membership again where it lies: the table stays as it
/// was, the role too, and the opening moves. For a key kicked before it, by the key itself, or by a stranger it does
/// nothing. A plain member's is a forged claim: its author goes, and the key's opening stays where it was
/// (@engine-architect).
#[test]
fn a_return_opens_a_member_s_membership_again_and_nothing_else_does() {
    let keys = TestKeys::new(3, 6);
    let (a, b, plain) = (keys.key(0), keys.key(1), keys.key(2));
    let ret = EntryBuilder::new(&keys, 0).next(Class::Protocol, Frame(9), back(plain));
    assert_eq!((GovOp::of(&ret), lets_in(&ret)), (Some(GovOp::Return { key: plain, asked: None }), Some(plain)));
    let mut m = genesis(&keys);
    assert_eq!(m.opening(&plain), None, "a member since genesis");
    let before = m.table_at(Frame(40));
    assert_eq!(m.insert(&ret), Some(Frame(9)));
    assert_eq!(m.takes_effect(&ret), Some(true));
    assert_eq!(m.opening(&plain), Some(Opening { at: gov_place(&ret), by_return: true }));
    assert_eq!(m.table_at(Frame(40)), before, "the same table, its role included");
    // Kicked before it, though the kick comes later: it does nothing, and the key stays out.
    let late = EntryBuilder::new(&keys, 1).next(Class::Protocol, Frame(5), kick(plain));
    m.insert(&late);
    assert_eq!((m.takes_effect(&ret), m.opening(&plain)), (Some(false), None));
    assert!(!m.is_member_at(&plain, Frame(40)), "kicked before its return: out");
    m.remove(&late);
    assert_eq!(m.opening(&plain).map(|o| o.at), Some(gov_place(&ret)), "the kick undone");
    // By itself, by a stranger, and forged by a plain member.
    let own = EntryBuilder::new(&keys, 1).next(Class::Protocol, Frame(12), back(b));
    let stranger = EntryBuilder::new(&keys, 4).next(Class::Protocol, Frame(12), back(b));
    let own_plain = EntryBuilder::new(&keys, 2).next(Class::Protocol, Frame(12), back(plain));
    let forged = EntryBuilder::new(&keys, 2).next(Class::Protocol, Frame(14), back(a));
    for e in [&own, &stranger, &own_plain, &forged] {
        m.insert(e);
    }
    for (e, why) in [(&own, "its own"), (&stranger, "a stranger's"), (&own_plain, "a plain member's own")] {
        assert_eq!(m.takes_effect(e), Some(false), "{why}");
    }
    assert_eq!(m.takes_effect(&forged), Some(true), "a forged claim takes its author out");
    assert!(!m.is_member_at(&plain, Frame(15)));
    assert_eq!((m.opening(&a), m.opening(&b)), (None, None), "no opening is moved");
    // Malformed: none.
    let mut long = back(b).to_vec();
    long.push(0);
    assert_eq!(Return::decode(&long), Some(None));
    let bad = EntryBuilder::new(&keys, 0).next(Class::Protocol, Frame(16), Bytes::from(long));
    assert_eq!((GovOp::of(&bad), lets_in(&bad)), (None, None));
}

/// (M3 A8, 1i) An opening at the last frame opens nothing, and a key let in again after a kick opens at its new `Admit`.
#[test]
fn an_opening_is_the_newest_that_took_effect() {
    let keys = TestKeys::new(3, 6);
    let (joiner, other) = (keys.key(4), keys.key(5));
    let mut a = EntryBuilder::new(&keys, 0);
    let first = a.next(Class::Protocol, Frame(3), admit(joiner, PLAIN));
    let out = a.next(Class::Protocol, Frame(6), kick(joiner));
    let again = a.next(Class::Protocol, Frame(8), admit(joiner, PLAIN));
    let noop = a.next(Class::Protocol, Frame(9), admit(joiner, ADMIN));
    let last = a.next(Class::Protocol, Frame(u64::MAX), admit(other, PLAIN));
    let mut m = genesis(&keys);
    for (e, want) in [(&first, &first), (&out, &first), (&again, &again), (&noop, &again), (&last, &again)] {
        m.insert(e);
        assert_eq!(m.opening(&joiner), Some(Opening { at: gov_place(want), by_return: false }));
    }
    assert_eq!(m.opening(&other), None, "no frame follows the last one");
}

/// Whether an admin let a key in at a frame, though it opened nothing there: of two admins who let one player in, the second.
/// Not the key itself (that counts as none held), nor an admin that was kicked just before.
#[test]
fn an_admin_s_admit_lets_a_key_in_even_where_it_opens_nothing() {
    let keys = TestKeys::new(4, 6);
    let joiner = keys.key(4);
    let mut b: Vec<EntryBuilder> = (0..5).map(|i| EntryBuilder::new(&keys, i)).collect();
    let mut m = genesis(&keys);
    m.insert(&b[0].next(Class::Protocol, Frame(3), admit(joiner, PLAIN)));
    m.insert(&b[1].next(Class::Protocol, Frame(5), admit(joiner, PLAIN)));
    m.insert(&b[4].next(Class::Protocol, Frame(6), admit(joiner, PLAIN)));
    assert_eq!(m.opening(&joiner).map(|o| o.at.0), Some(Frame(3)));
    for (f, want) in [(3, Some(true)), (4, None), (5, Some(true)), (6, None)] {
        assert_eq!(m.let_in_at(&joiner, Frame(f)), want, "at {f}");
    }
    let k1 = keys.key(1);
    m.insert(&b[0].next(Class::Protocol, Frame(4), kick(k1)));
    assert_eq!(m.let_in_at(&joiner, Frame(5)), Some(false), "its author was no admin any more");
}

/// The rule as it stood in two places before [`GovTable::judge`], for the actions there were then: this fold's step, and what pe-replica's world decided for
/// itself, by its outcome.
mod before {
    use super::*;

    fn role(held: Option<Held>) -> u32 {
        held.and_then(|h| h.own).expect("each names its rights")
    }

    pub fn step(op: &GovOp, author: MemberKey, t: &mut BTreeMap<MemberKey, u32>) -> bool {
        fn take(t: &mut BTreeMap<MemberKey, u32>, k: MemberKey) -> bool {
            t.remove(&k).is_some()
        }
        let admin = t.get(&author).is_some_and(|r| r & ROLE_ADMIN != 0);
        let member = t.contains_key(&author);
        match op.clone() {
            GovOp::Leave => take(t, author),
            GovOp::Admit { key, held, .. } if admin && !t.contains_key(&key) && t.len() < MAX_MEMBERS => {
                t.insert(key, role(held));
                true
            }
            GovOp::Kick { key, .. } if admin && key != author => take(t, key),
            GovOp::Departed { key } if member && (key == author || admin) => take(t, key),
            GovOp::Return { key, .. } if admin && key != author => t.contains_key(&key),
            GovOp::Admit { .. } | GovOp::Kick { .. } if !admin && member => take(t, author),
            GovOp::Return { key, .. } if !admin && key != author && member => take(t, author),
            GovOp::Departed { key } if key != author && !admin && member => take(t, author),
            _ => false,
        }
    }

    #[derive(Debug, PartialEq, Eq)]
    pub enum World {
        NoPermission,
        Full,
        NoOp,
        /// The key leaves; whether for cause.
        Leaves(MemberKey, bool),
        Admits(MemberKey, u32),
        ComesBack(MemberKey, u32),
        Forged,
    }

    pub fn world(op: &GovOp, author: MemberKey, t: &BTreeMap<MemberKey, u32>) -> World {
        let (admin, member) = (t.get(&author).is_some_and(|r| r & ROLE_ADMIN != 0), t.contains_key(&author));
        let leave =
            |k: MemberKey, cause| if t.contains_key(&k) { World::Leaves(k, cause) } else { World::NoPermission };
        match op.clone() {
            GovOp::Leave => leave(author, false),
            GovOp::Kick { .. } if !admin => {
                if member {
                    World::Forged
                } else {
                    World::NoPermission
                }
            }
            GovOp::Kick { key, .. } if key == author => World::NoPermission,
            GovOp::Kick { key, .. } => leave(key, true),
            GovOp::Departed { .. } if !member => World::NoPermission,
            GovOp::Departed { key } if key != author && !admin => World::Forged,
            GovOp::Departed { key } => {
                if t.contains_key(&key) {
                    World::Leaves(key, false)
                } else {
                    World::NoOp
                }
            }
            GovOp::Return { key, .. } if key == author || !member => World::NoPermission,
            GovOp::Return { .. } if !admin => World::Forged,
            GovOp::Return { key, .. } => t.get(&key).map_or(World::NoPermission, |r| World::ComesBack(key, *r)),
            GovOp::Admit { .. } if !admin => {
                if member {
                    World::Forged
                } else {
                    World::NoPermission
                }
            }
            GovOp::Admit { key, .. } if t.len() >= MAX_MEMBERS && !t.contains_key(&key) => World::Full,
            // pe-world keeps a member's own role.
            GovOp::Admit { key, held, .. } => World::Admits(key, t.get(&key).copied().unwrap_or_else(|| role(held))),
            _ => unreachable!("there was no such action"),
        }
    }
}

/// One rule in place of two: over every action, by and about a key that is no member, a plain one or an admin, in a
/// session with room and in a full one, [`GovTable::judge`] steps the members as the fold did and tells the world what
/// it decided for itself.
#[test]
fn one_rule_says_what_the_fold_and_the_world_said_apart() {
    let keys = TestKeys::new(3, 12);
    let (author, other) = (keys.key(0), keys.key(1));
    let mut seen = 0;
    let states = [None, Some(PLAIN), Some(ADMIN)];
    for (by, of) in states.iter().flat_map(|a| states.iter().map(move |b| (*a, *b))) {
        for fill in 0..=MAX_MEMBERS {
            let rows = [(author, by), (other, of)].into_iter().filter_map(|(k, r)| Some((k, r?)));
            let mut table: BTreeMap<MemberKey, u32> = rows.collect();
            for i in 2..12 {
                if table.len() < fill {
                    table.insert(keys.key(i), PLAIN);
                }
            }
            for key in [author, other] {
                let mut ops = vec![GovOp::Leave, GovOp::Departed { key }, GovOp::Return { key, asked: None }];
                let relation = Relation::Stranger;
                ops.extend([PLAIN, ADMIN].map(|r| GovOp::Admit { key, held: Some(Held::of_rights(r)), relation }));
                ops.extend([RemoveReason::Admin, RemoveReason::Split].map(|reason| GovOp::Kick { key, reason }));
                for op in ops {
                    let case = format!("{op:?} by {by:?} about {of:?}, {} members", table.len());
                    let (mut now, mut was) = (GovTable::of_rights(Frame(0), table.clone()), table.clone());
                    let act = Act { by: author, at: Frame(5), op: op.clone(), proof: Vec::new() };
                    let verdict = now.judge(&act);
                    assert_eq!(now.step(&act), verdict, "{case}");
                    assert_eq!(verdict.has_effect(), before::step(&op, author, &mut was), "{case}");
                    assert_eq!(now.all_rights().collect::<BTreeMap<_, _>>(), was, "{case}");
                    let world = match verdict {
                        Verdict::Nothing(Why::NotAllowed | Why::NoMember) => before::World::NoPermission,
                        Verdict::Nothing(Why::Full) => before::World::Full,
                        Verdict::Nothing(Why::GoneAlready) => before::World::NoOp,
                        Verdict::Present { key } => before::World::Admits(key, table[&key]),
                        Verdict::Opens { key, rights } => before::World::Admits(key, rights),
                        Verdict::Reopens { key, rights } => before::World::ComesBack(key, rights),
                        Verdict::Closes { key, for_cause } => before::World::Leaves(key, for_cause),
                        Verdict::Forged => before::World::Forged,
                        v => panic!("{case}: {v:?}"),
                    };
                    assert_eq!(world, before::world(&op, author, &table), "{case}");
                    seen += 1;
                }
            }
        }
    }
    assert_eq!(seen, 9 * (MAX_MEMBERS + 1) * 2 * 7);
}

/// A player's own request in a `Return` counts for the member it asks, on its line, and for nobody else: in another's hands
/// it is no request, so the `Return` stands or falls by its author's own right.
#[test]
fn a_request_counts_only_for_the_member_and_the_line_it_names() {
    use crate::entry::Signature;
    use crate::gov::BackRequest;
    use crate::ids::{Hash, LineId};
    let keys = TestKeys::new(3, 5);
    let (admin, guest) = (keys.key(0), keys.key(2));
    let mut b = EntryBuilder::new(&keys, 2);
    let line = b.next(Class::Protocol, Frame(1), leave()).entry.line;
    let mut write = |asked: MemberKey, line: LineId| {
        let request =
            Some(BackRequest { line, tag: [1; 4], asked, since: Frame(5), until: Frame(60), sig: Signature([0; 64]) });
        b.next(Class::Protocol, Frame(9), Return { key: admin, request }.encode())
    };
    let good = write(guest, line);
    let others = [write(keys.key(1), line), write(guest, LineId(Hash([9; 32])))];
    let mut m = genesis(&keys);
    m.insert(&good);
    assert_eq!(m.opening(&admin), Some(Opening { at: gov_place(&good), by_return: true }));
    assert!(m.is_member_at(&guest, Frame(40)) && m.gov_at(Frame(40)).is_admin(&admin));
    for e in &others {
        let mut m = genesis(&keys);
        m.insert(e);
        assert_eq!((m.opening(&admin), m.is_member_at(&guest, Frame(40))), (None, false), "{:?}", GovOp::of(e));
    }
}

/// Every entry that changes the table of roles, in random order, some taken out again: whatever came first, each frame's
/// whole table is that of a fresh fold over what is held.
#[test]
fn the_whole_table_is_the_same_in_any_arrival_order() {
    let keys = TestKeys::new(3, 5);
    let all: Vec<MemberKey> = (0..5).map(|i| keys.key(i)).collect();
    let mut x: u64 = 0x5851_f42d_4c95_7f2d;
    let mut rnd = |n: u64| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x % n
    };
    for _ in 0..40 {
        let mut builders: Vec<EntryBuilder> = (0..5).map(|i| EntryBuilder::new(&keys, i)).collect();
        let line = builders[0].next_unsigned(Class::Protocol, Frame(0), Bytes::new()).line;
        let mut stream = Vec::new();
        for _ in 0..60 {
            let (author, stamp) = (rnd(5) as usize, Frame(rnd(24)));
            let payload = crate::test_util::gov_payload(&keys, 5, author, line, stamp, &stream, &mut rnd);
            stream.push(builders[author].next(Class::Protocol, stamp, payload));
            assert!(stream.last().is_some_and(|e| !GovOp::is_malformed(e) && e.verify(&keys)));
        }
        let read = |m: &Membership| (0..=26).map(|f| m.gov_at(Frame(f)).clone()).collect::<Vec<_>>();
        let mut want = genesis(&keys);
        stream.iter().for_each(|e| {
            want.insert(e);
        });
        for _ in 0..4 {
            let mut order = stream.clone();
            for i in (1..order.len()).rev() {
                order.swap(i, rnd(i as u64 + 1) as usize);
            }
            let mut m = genesis(&keys);
            let mut out = Vec::new();
            for (n, e) in order.iter().enumerate() {
                m.insert(e);
                if n % 5 == 4 {
                    m.remove(e);
                    out.push(e.clone());
                }
                if n == 40 {
                    let held: Vec<_> = order[..=n].iter().filter(|e| !out.contains(e)).cloned().collect();
                    same_as_uncached(&m, &held, &all, 26);
                }
            }
            out.iter().for_each(|e| {
                m.insert(e);
            });
            assert_eq!(m, want);
            assert_eq!(read(&m), read(&want));
        }
    }
}

/// The claims of one player on another, one built on the next: member 0, an admin, has made key 1 one, key 1 key 2, and so on,
/// while nobody but the players themselves has any of it. `steps` of them, then the last one kicks `target`.
fn built_on(keys: &TestKeys, steps: usize, target: MemberKey) -> (Vec<SignedEntry>, SignedEntry) {
    let mut gave: Vec<SignedEntry> = Vec::new();
    for i in 0..steps {
        let to = Admit { gives: true, ..Admit::by(keys.key(i + 1), Relation::Confidant) }.encode();
        let payload = gave.last().map_or(to.clone(), |g| with_proof(&to, g).expect("it fits"));
        gave.push(EntryBuilder::new(keys, i).next(Class::Protocol, Frame(2 + i as u64), payload));
    }
    let claim = with_proof(&kick(target), gave.last().expect("one")).expect("it fits");
    let kick = EntryBuilder::new(keys, steps).next(Class::Protocol, Frame(20), claim);
    (gave, kick)
}

/// (Section 5 of the note) Ana makes Sam an admin, Sam kicks Tim, and it turns out that Ana had been removed before. Sam can't
/// have known: the kick carries Ana's entry, so it does nothing and Sam stays. Whichever arrived first, and for whoever never
/// got Ana's entry by itself. Without the proof, Sam goes as a forger.
#[test]
fn a_claim_carries_the_entry_that_gave_the_right_for_it() {
    let keys = TestKeys::new(3, 5);
    let [ana, bea, tim, sam] = [0, 1, 2, 4].map(|i| keys.key(i));
    let start = || {
        let mut t = GovTable::of_rights(Frame(0), [(ana, ADMIN), (bea, ADMIN), (tim, PLAIN), (sam, PLAIN)]);
        t.set_rights(sam, GUEST_RIGHTS, Frame(0));
        Membership::on(Frame(0), t)
    };
    let admin = SetStanding { chosen: Some(Held::ADMIN), ..SetStanding::about(sam) };
    let gave = EntryBuilder::new(&keys, 0).next(Class::Protocol, Frame(9), admin.encode());
    let removed = EntryBuilder::new(&keys, 1).next(Class::Protocol, Frame(5), kick(ana));
    let mut sams = EntryBuilder::new(&keys, 4);
    let proven = sams.next(Class::Protocol, Frame(12), with_proof(&kick(tim), &gave).expect("it fits"));
    let bare = sams.next(Class::Protocol, Frame(14), kick(tim));
    assert!(proven.verify(&keys));
    let fold = |order: &[&SignedEntry]| {
        let mut m = start();
        order.iter().for_each(|e| {
            m.insert(e);
        });
        m
    };
    let m = fold(&[&gave, &proven]);
    assert_eq!(m.takes_effect(&proven), Some(true));
    assert!(!m.is_member_at(&tim, Frame(13)), "with the right, the kick counts");
    for order in [[&removed, &gave, &proven], [&gave, &proven, &removed], [&proven, &removed, &gave]] {
        let m = fold(&order);
        assert_eq!(m.action_at(&gov_place(&proven)).map(|(_, v)| v), Some(Verdict::Proven));
        assert!(m.is_member_at(&tim, Frame(40)) && m.is_member_at(&sam, Frame(40)));
        assert!(m.gov_at(Frame(13)).standing(&sam).named, "from then on known to have held it");
    }
    let mut m = fold(&[&removed, &proven, &bare]);
    assert!(m.is_member_at(&sam, Frame(40)), "a second claim needs no proof any more");
    m.remove(&proven);
    assert_eq!(m.action_at(&gov_place(&bare)).map(|(_, v)| v), Some(Verdict::Forged));
}

/// What proves nothing: an entry by somebody who never held the right here, one about somebody else, by the claimer itself, one
/// that gave no right, one stamped after the claim, or on another line. A proof may be built on others, up to
/// [`MAX_PROOF_STEPS`].
#[test]
fn a_proof_counts_only_from_somebody_who_held_the_right_here() {
    let keys = TestKeys::new(3, 9);
    let (sam, tim) = (keys.key(4), keys.key(7));
    let start = GovTable::of_rights(Frame(0), [(keys.key(0), ADMIN), (sam, PLAIN), (tim, PLAIN)]);
    let verdict = |claim: &SignedEntry, start: &GovTable| {
        let mut m = Membership::on(Frame(0), start.clone());
        m.insert(claim);
        assert!(claim.verify(&keys));
        m.action_at(&gov_place(claim)).map(|(_, v)| v).expect("held")
    };
    let claim_on = |by: usize, at: u64, payload: Bytes| {
        let g = EntryBuilder::new(&keys, by).next(Class::Protocol, Frame(at), payload);
        EntryBuilder::new(&keys, 4).next(Class::Protocol, Frame(12), with_proof(&kick(tim), &g).expect("it fits"))
    };
    let to =
        |key: MemberKey, r: u32| SetStanding { chosen: Some(Held::of_rights(r)), ..SetStanding::about(key) }.encode();
    let let_in = |gives: bool| Admit { gives, ..Admit::by(sam, Relation::Friend) }.encode();
    let report = |gives: bool| GovReport { key: sam, relation: Relation::Friend, gives }.encode();
    // With a role of the domain's own, whose rights only its author can tell.
    let helper = |gives: bool| {
        let held = Some(Held { role: 40, own: None });
        Admit { held, gives, ..Admit::by(sam, Relation::Friend) }.encode()
    };
    for good in [to(sam, ADMIN), to(sam, 1 << 4), let_in(true), helper(true), report(true), admit(sam, ADMIN)] {
        assert_eq!(verdict(&claim_on(0, 12, good.clone()), &start), Verdict::Proven, "{good:?}");
        assert_eq!(verdict(&claim_on(3, 12, good.clone()), &start), Verdict::Forged, "a made-up player's: {good:?}");
        assert_eq!(verdict(&claim_on(4, 12, good.clone()), &start), Verdict::Forged, "its own: {good:?}");
        assert_eq!(verdict(&claim_on(0, 13, good.clone()), &start), Verdict::Forged, "from later: {good:?}");
    }
    let kept_out = SetStanding { kept_out: Some(KeptOut::No), ..SetStanding::about(sam) }.encode();
    let nothing = [to(tim, ADMIN), to(sam, PLAIN), let_in(false), helper(false), report(false), admit(sam, PLAIN)];
    for bad in nothing.into_iter().chain([kept_out, kick(sam)]) {
        assert_eq!(verdict(&claim_on(0, 12, bad.clone()), &start), Verdict::Forged, "{bad:?}");
    }
    // Another line's.
    let mut far = EntryBuilder::on_line(&keys, 0, crate::ids::LineId(crate::ids::Hash([9; 32])));
    let far = far.next(Class::Protocol, Frame(3), to(sam, ADMIN));
    let claim = with_proof(&kick(tim), &far).expect("it fits");
    let claim = EntryBuilder::new(&keys, 4).next(Class::Protocol, Frame(12), claim);
    assert_eq!(verdict(&claim, &start), Verdict::Forged);
    // A role's changed rights prove it for whoever has that role, and for nobody else.
    let rights = SetMatrix::Rights { role: 1, rights: 1 << 4 }.encode();
    let mut guest = start.clone();
    assert_eq!(verdict(&claim_on(0, 9, rights.clone()), &start), Verdict::Forged, "with rights of their own");
    let step = |t: &mut GovTable, op| {
        t.step(&Act { by: keys.key(0), at: Frame(1), op, proof: Vec::new() });
    };
    step(&mut guest, GovOp::Standing(SetStanding { chosen: Some(Held::GUEST), ..SetStanding::about(sam) }));
    assert_eq!(verdict(&claim_on(0, 9, rights), &guest), Verdict::Proven);
    // Built on others.
    for steps in 1..=MAX_PROOF_STEPS + 2 {
        let (_, kick) = built_on(&keys, steps, tim);
        let mut t = start.clone();
        t.set_rights(keys.key(steps), PLAIN, Frame(0));
        let want = if steps <= MAX_PROOF_STEPS { Verdict::Proven } else { Verdict::Forged };
        assert_eq!(verdict(&kick, &t), want, "{steps} steps");
    }
}

/// An entry that carries something somebody else didn't sign is refused like one with a bad signature of its own, whichever
/// step it is in; and a proof is never carried by one that has one already, nor past the limit.
#[test]
fn what_an_entry_carries_has_to_be_signed() {
    let keys = TestKeys::new(3, 9);
    let (gave, kick_2) = built_on(&keys, 2, keys.key(7));
    assert!(kick_2.verify(&keys));
    for (i, g) in gave.iter().enumerate() {
        let mut forged = g.clone();
        forged.sig.0[3] ^= 1;
        let outer = if i == 0 {
            let to = Admit { gives: true, ..Admit::by(keys.key(2), Relation::Confidant) }.encode();
            EntryBuilder::new(&keys, 1).next(Class::Protocol, Frame(3), with_proof(&to, &forged).expect("it fits"))
        } else {
            forged
        };
        let claim = with_proof(&kick(keys.key(7)), &outer).expect("it fits");
        let e = EntryBuilder::new(&keys, 2).next(Class::Protocol, Frame(20), claim);
        assert!(e.verify_itself(&keys) && !e.verify(&keys), "step {i}");
    }
    assert_eq!(with_proof(&kick_2.entry.payload, &gave[0]), None, "one proof is enough");
    let long = Admit { request: Bytes::from(vec![0; 9 << 10]), ..Admit::by(keys.key(1), Relation::Friend) };
    let long = EntryBuilder::new(&keys, 0).next(Class::Protocol, Frame(2), long.encode());
    assert_eq!(with_proof(&kick(keys.key(7)), &long), None, "too long");
    // Cut anywhere past the tag, it is malformed.
    let p = &kick_2.entry.payload;
    for n in [20, 60, p.len() - 10] {
        let e = EntryBuilder::new(&keys, 2).next(Class::Protocol, Frame(20), p.slice(..n));
        assert!(GovOp::of(&e).is_none() && GovOp::is_malformed(&e), "cut at {n}");
    }
    // A player's request in a `Return`, by anybody but them.
    let mut q = crate::gov::BackRequest {
        line: gave[0].entry.line,
        tag: [1; 4],
        asked: keys.key(2),
        since: Frame(1),
        until: Frame(60),
        sig: gave[0].sig,
    };
    let write = |q| {
        let r = Return { key: keys.key(0), request: Some(q) };
        EntryBuilder::new(&keys, 2).next(Class::Protocol, Frame(20), r.encode())
    };
    assert!(!write(q).verify(&keys));
    use crate::entry::Signer;
    q.sig = keys.signer(0).sign(&q.signed_bytes(&keys.key(0)));
    assert!(write(q).verify(&keys));
}

/// Only what doesn't tell by itself says that it gives a right.
#[test]
fn an_entry_says_that_it_gives_a_right_where_nothing_else_tells() {
    let key = MemberKey([7; 32]);
    let builder = Held { role: 40, own: None };
    let by_matrix = Admit::by(key, Relation::Friend);
    assert_eq!(giving(&by_matrix.encode()), Some(Admit { gives: true, ..by_matrix }.encode()));
    assert_eq!(giving(&admit(key, ADMIN)), None);
    let named = Admit { held: Some(builder), ..Admit::by(key, Relation::Friend) };
    assert_eq!(giving(&named.encode()), Some(Admit { gives: true, ..named }.encode()));
    let chosen = |h| SetStanding { chosen: Some(h), ..SetStanding::about(key) };
    assert_eq!(giving(&chosen(builder).encode()), Some(SetStanding { gives: true, ..chosen(builder) }.encode()));
    for h in [Held::ADMIN, Held::of_rights(1 << 4)] {
        assert_eq!(giving(&chosen(h).encode()), None);
    }
    assert_eq!(giving(&kick(key)), None);
}
