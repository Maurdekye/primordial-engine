//! The fetcher between machines in memory: asks, answers, the serving rule, faults, timeouts, links and budgets.

use bytes::Bytes;
use pe_blobs::{Fault, Fetcher, Msg, Params};
use pe_seams::{HostTime, PeerId};
use pe_world::{BlobRef, BlobStore};

fn key(n: u8) -> PeerId {
    pe_seams::MemberKey([n; 32])
}

fn t(t: i64) -> HostTime {
    HostTime::from_millis(t)
}

/// One machine: its key, fetcher and store.
struct M {
    key: PeerId,
    f: Fetcher,
    store: BlobStore,
}

fn machines(n: u8, p: &Params) -> Vec<M> {
    let mut ms: Vec<M> =
        (1..=n).map(|k| M { key: key(k), f: Fetcher::new(p.clone()), store: BlobStore::default() }).collect();
    let keys: Vec<PeerId> = ms.iter().map(|m| m.key).collect();
    for m in &mut ms {
        keys.iter().filter(|k| **k != m.key).for_each(|k| m.f.link_up(*k));
    }
    ms
}

/// Polls every machine at `now` and delivers what it sends, until nothing moves. `drop` loses messages from it.
/// Returns the faults, by receiver.
fn run(ms: &mut [M], now: HostTime, drop_from: Option<PeerId>) -> Vec<(PeerId, Fault)> {
    let mut faults = Vec::new();
    for _ in 0..16 {
        let mut sent: Vec<(PeerId, PeerId, Bytes)> = Vec::new();
        for m in ms.iter_mut() {
            sent.extend(m.f.poll(now).into_iter().map(|(to, b)| (m.key, to, b)));
        }
        if sent.is_empty() {
            break;
        }
        for (from, to, b) in sent {
            if Some(from) == drop_from {
                continue;
            }
            let m = ms.iter_mut().find(|m| m.key == to).expect("a machine");
            if let Err(e) = m.f.receive(from, &b, &m.store, now) {
                faults.push((to, e));
            }
        }
    }
    faults
}

fn blob(n: usize, seed: u8) -> Vec<u8> {
    (0..n).map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed)).collect()
}

#[test]
fn a_machine_gets_the_bytes_of_a_blob_its_world_names_from_the_member_that_made_it() {
    let mut ms = machines(2, &Params::default());
    let bytes = blob(1 << 20, 1);
    let r = ms[0].store.put(&bytes);
    let a = ms[0].key;
    let store_a = ms[0].store.clone();
    ms[0].f.note(r, None, &store_a);
    let store_b = ms[1].store.clone();
    ms[1].f.note(r, Some(a), &store_b);
    assert!(ms[1].f.is_wanted(&r));
    assert_eq!(run(&mut ms, t(0), None), vec![]);
    assert_eq!(ms[1].store.get(&r).as_deref(), Some(&bytes[..]));
    assert_eq!(ms[1].f.take_arrived(), vec![r]);
    assert!(!ms[1].f.is_wanted(&r));
    assert_eq!((ms[1].f.stats().fetched, ms[1].f.stats().fetched_bytes), (1, 1 << 20));
    assert_eq!((ms[0].f.stats().served, ms[0].f.stats().served_bytes), (1, 1 << 20));
}

#[test]
fn a_member_serves_only_blobs_its_world_named() {
    // A holds the bytes (another world on the machine put them) but its world never named them; C's did.
    let mut ms = machines(3, &Params::default());
    let bytes = blob(5000, 2);
    let r = ms[0].store.put(&bytes);
    ms[2].store.put(&bytes);
    let store_c = ms[2].store.clone();
    ms[2].f.note(r, None, &store_c);
    let (a, store_b) = (ms[0].key, ms[1].store.clone());
    ms[1].f.note(r, Some(a), &store_b);
    assert_eq!(run(&mut ms, t(0), None), vec![]);
    assert!(ms[1].store.get(&r).is_some());
    assert_eq!(ms[0].f.stats().served, 0);
    assert_eq!(ms[0].f.stats().lacked, 1);
    assert_eq!(ms[2].f.stats().served, 1);
}

#[test]
fn wrong_bytes_are_the_sender_s_fault_and_the_next_member_is_asked() {
    let mut ms = machines(3, &Params::default());
    let bytes = blob(1000, 3);
    let r = BlobRef::of(&bytes);
    ms[2].store.put(&bytes);
    let store_c = ms[2].store.clone();
    ms[2].f.note(r, None, &store_c);
    let (a, c, store_b) = (ms[0].key, ms[2].key, ms[1].store.clone());
    ms[1].f.note(r, Some(a), &store_b);
    // B asks A first (the hint); A answers with bytes of the right length that are not the blob.
    let asks = ms[1].f.poll(t(0));
    assert_eq!(asks.iter().map(|(to, _)| *to).collect::<Vec<_>>(), vec![a]);
    let liar = Msg::Have { r, bytes: Bytes::from(blob(1000, 9)) }.encode();
    assert_eq!(ms[1].f.receive(a, &liar, &store_b, t(1)), Err(Fault::WrongBytes));
    assert!(ms[1].store.get(&r).is_none());
    let asks = ms[1].f.poll(t(2));
    assert_eq!(asks.iter().map(|(to, _)| *to).collect::<Vec<_>>(), vec![c]);
    let m = ms.iter_mut().find(|m| m.key == c).unwrap();
    m.f.receive(ms_key(1), &asks[0].1, &m.store.clone(), t(2)).unwrap();
    for (to, b) in m.f.poll(t(2)) {
        assert_eq!(to, ms_key(1));
        ms[1].f.receive(c, &b, &store_b, t(3)).unwrap();
    }
    assert!(ms[1].store.get(&r).is_some());
    assert_eq!(ms[1].f.stats().faults, 1);
}

fn ms_key(i: usize) -> PeerId {
    key(i as u8 + 1)
}

#[test]
fn bytes_nobody_asked_for_are_a_fault_and_a_late_answer_is_not() {
    let mut ms = machines(2, &Params::default());
    let bytes = Bytes::from(blob(300, 4));
    let r = BlobRef::of(&bytes);
    let have = Msg::Have { r, bytes: bytes.clone() }.encode();
    let (a, store_b) = (ms[0].key, ms[1].store.clone());
    assert_eq!(ms[1].f.receive(a, &have, &store_b, t(0)), Err(Fault::Unasked));
    assert!(store_b.get(&r).is_none());
    ms[0].store.put(&bytes);
    let store_a = ms[0].store.clone();
    ms[0].f.note(r, None, &store_a);
    ms[1].f.note(r, Some(a), &store_b);
    run(&mut ms, t(0), None);
    assert!(store_b.get(&r).is_some());
    assert_eq!(ms[1].f.receive(a, &have, &store_b, t(1)), Ok(()));
    assert_eq!(ms[1].f.stats().duplicates, 1);
}

#[test]
fn an_ask_that_runs_out_goes_to_the_next_member() {
    let p = Params::default();
    let mut ms = machines(3, &p);
    let bytes = blob(128 * 1024, 5);
    let r = BlobRef::of(&bytes);
    for i in [0, 2] {
        ms[i].store.put(&bytes);
        let s = ms[i].store.clone();
        ms[i].f.note(r, None, &s);
    }
    let (a, store_b) = (ms[0].key, ms[1].store.clone());
    ms[1].f.note(r, Some(a), &store_b);
    // A's answers are lost.
    run(&mut ms, t(0), Some(a));
    assert!(store_b.get(&r).is_none());
    // 128 KiB at 128 KiB/s is 1 s, plus 5 s: not yet at 5.9 s, then C at 6 s.
    run(&mut ms, t(5_900), Some(a));
    assert!(store_b.get(&r).is_none());
    run(&mut ms, t(6_000), Some(a));
    assert!(store_b.get(&r).is_some());
    assert_eq!(ms[1].f.stats().timeouts, 1);
}

#[test]
fn a_link_going_down_moves_its_asks_to_another_member() {
    let mut ms = machines(3, &Params::default());
    let bytes = blob(2000, 6);
    let r = BlobRef::of(&bytes);
    for i in [0, 2] {
        ms[i].store.put(&bytes);
        let s = ms[i].store.clone();
        ms[i].f.note(r, None, &s);
    }
    let (a, c, store_b) = (ms[0].key, ms[2].key, ms[1].store.clone());
    ms[1].f.note(r, Some(a), &store_b);
    assert_eq!(ms[1].f.poll(t(0)).iter().map(|(to, _)| *to).collect::<Vec<_>>(), vec![a]);
    ms[1].f.link_down(a);
    assert_eq!(ms[1].f.poll(t(1)).iter().map(|(to, _)| *to).collect::<Vec<_>>(), vec![c]);
}

#[test]
fn an_asker_over_its_budget_is_told_busy_and_served_later() {
    let p = Params { serve_burst: 1000, serve_rate: 1000, ..Params::default() };
    let mut ms = machines(2, &p);
    let (x, y) = (blob(1000, 7), blob(1000, 8));
    let a = ms[0].key;
    let store_a = ms[0].store.clone();
    let store_b = ms[1].store.clone();
    let refs: Vec<BlobRef> = [&x, &y].iter().map(|b| store_a.put(b)).collect();
    for r in &refs {
        ms[0].f.note(*r, None, &store_a);
        ms[1].f.note(*r, Some(a), &store_b);
    }
    run(&mut ms, t(0), None);
    // The first spends the budget (1000 B); the second is busy.
    assert_eq!(refs.iter().filter(|r| store_b.get(r).is_some()).count(), 1);
    assert_eq!(ms[0].f.stats().busy, 1);
    // Asked again after busy_retry (2 s), when the budget has refilled.
    run(&mut ms, t(1_000), None);
    assert_eq!(refs.iter().filter(|r| store_b.get(r).is_some()).count(), 1);
    run(&mut ms, t(2_000), None);
    assert!(refs.iter().all(|r| store_b.get(r).is_some()));
}

#[test]
fn when_every_member_lacks_a_blob_it_is_asked_again_after_the_retry() {
    let p = Params::default();
    let mut ms = machines(2, &p);
    let bytes = blob(900, 10);
    let r = BlobRef::of(&bytes);
    let store_b = ms[1].store.clone();
    ms[1].f.note(r, None, &store_b);
    run(&mut ms, t(0), None);
    assert_eq!(ms[0].f.stats().lacked, 1);
    // A gets the blob later (an entry it applies names it).
    let store_a = ms[0].store.clone();
    store_a.put(&bytes);
    ms[0].f.note(r, None, &store_a);
    run(&mut ms, t(9_000), None);
    assert!(store_b.get(&r).is_none());
    run(&mut ms, t(10_000), None);
    assert!(store_b.get(&r).is_some());
}

#[test]
fn a_blob_too_long_for_one_bulk_message_is_never_asked_for() {
    let p = Params { max_blob: 1000, ..Params::default() };
    let mut f = Fetcher::new(p);
    let store = BlobStore::default();
    f.link_up(key(2));
    let r = BlobRef { hash: [7; 32], len: 1001 };
    f.note(r, None, &store);
    assert!(!f.is_wanted(&r));
    assert_eq!(f.stats().too_large, 1);
    assert!(f.poll(t(0)).is_empty());
}

#[test]
fn a_want_naming_too_many_blobs_is_a_fault() {
    let p = Params { max_want: 2, ..Params::default() };
    let mut f = Fetcher::new(p);
    let refs = (0..3u8).map(|i| BlobRef::of(&[i; 300])).collect();
    let want = Msg::Want(refs).encode();
    assert_eq!(f.receive(key(2), &want, &BlobStore::default(), t(0)), Err(Fault::TooMany));
    assert!(f.poll(t(0)).is_empty());
}

#[test]
fn asks_are_spread_within_each_member_s_limit() {
    // 40 blobs, both A and C hold them, at most 16 asked of one member at once.
    let p = Params { ask_blobs_per_peer: 16, ..Params::default() };
    let mut ms = machines(3, &p);
    let blobs: Vec<Vec<u8>> = (0..40).map(|i| blob(400, i)).collect();
    let store_b = ms[1].store.clone();
    let mut refs = Vec::new();
    for b in &blobs {
        for i in [0, 2] {
            let s = ms[i].store.clone();
            let r = s.put(b);
            ms[i].f.note(r, None, &s);
        }
        let r = BlobRef::of(b);
        ms[1].f.note(r, None, &store_b);
        refs.push(r);
    }
    let first = ms[1].f.poll(t(0));
    let mut per: std::collections::BTreeMap<PeerId, usize> = Default::default();
    for (to, b) in &first {
        let Ok(Msg::Want(rs)) = Msg::decode(b) else { panic!("a want") };
        *per.entry(*to).or_default() += rs.len();
    }
    assert_eq!(per.values().copied().collect::<Vec<_>>(), vec![16, 16]);
    // Deliver those, then the rest follow.
    for (to, b) in first {
        let m = ms.iter_mut().find(|m| m.key == to).unwrap();
        m.f.receive(ms_key(1), &b, &m.store.clone(), t(0)).unwrap();
    }
    run(&mut ms, t(1), None);
    assert!(refs.iter().all(|r| store_b.get(r).is_some()));
    assert_eq!(ms[1].f.wanted(), (0, 0));
}

#[test]
fn the_hold_lasts_until_every_blob_it_names_is_held() {
    let mut ms = machines(2, &Params::default());
    let archive = blob(20_000, 11);
    let store_a = ms[0].store.clone();
    let r = store_a.put(&archive);
    ms[0].f.note(r, None, &store_a);
    let store_b = ms[1].store.clone();
    assert_eq!(ms[1].f.missing(&[r], &store_b), vec![r]);
    run(&mut ms, t(0), None);
    assert_eq!(ms[1].f.missing(&[r], &store_b), vec![]);
}

#[test]
fn the_members_set_up_replaces_the_links_and_moves_asks_off_a_member_that_left_it() {
    let mut f = Fetcher::new(Params::default());
    let store = BlobStore::default();
    let r = BlobRef::of(&blob(500, 12));
    f.set_up(&[key(2)].into_iter().collect());
    f.note(r, None, &store);
    assert_eq!(f.poll(t(0)).iter().map(|(to, _)| *to).collect::<Vec<_>>(), vec![key(2)]);
    // 2's link is down and 3's up: the ask goes to 3 at once.
    f.set_up(&[key(3)].into_iter().collect());
    assert_eq!(f.poll(t(1)).iter().map(|(to, _)| *to).collect::<Vec<_>>(), vec![key(3)]);
    // Nobody up: nothing is asked.
    f.set_up(&Default::default());
    assert!(f.poll(t(2)).is_empty());
}

/// One round at each `retry` (10 s) until every member has lacked it `park_rounds` (3) times.
fn rounds(ms: &mut [M], from: i64) {
    for k in 0..3 {
        run(ms, t(from + k * 10_000), None);
    }
}

#[test]
fn a_want_the_world_no_longer_names_is_retired_at_the_recheck() {
    let mut ms = machines(2, &Params::default());
    let r = BlobRef::of(&blob(900, 20));
    let store_b = ms[1].store.clone();
    let a = ms[0].key;
    ms[1].f.note(r, Some(a), &store_b);
    assert!(!ms[1].f.recheck_due(t(0)));
    run(&mut ms, t(0), None);
    // A lacked it: one round, so the set is due a recheck.
    assert!(ms[1].f.recheck_due(t(0)));
    // The field was overwritten: the world names something else now.
    let other = BlobRef::of(&blob(900, 21));
    ms[1].f.recheck(&[other.hash].into_iter().collect(), t(0));
    assert!(!ms[1].f.is_wanted(&r));
    assert_eq!((ms[1].f.wanted(), ms[1].f.stats().retired), ((0, 0), 1));
    // Nothing more is asked, and no recheck is due until another round.
    assert!(run(&mut ms, t(10_000), None).is_empty());
    assert_eq!(ms[0].f.stats().lacked, 1);
    assert!(!ms[1].f.recheck_due(t(20_000)));
}

#[test]
fn a_recheck_comes_at_most_once_a_retry_and_stops_serving_what_the_world_dropped() {
    let mut ms = machines(2, &Params::default());
    let bytes = blob(700, 22);
    let r = BlobRef::of(&bytes);
    let store_a = ms[0].store.clone();
    store_a.put(&bytes);
    ms[0].f.note(r, None, &store_a);
    // A's own wanted set goes a round on another blob, and at the recheck its world names only that one.
    let lost = BlobRef::of(&blob(500, 23));
    ms[0].f.note(lost, None, &store_a);
    run(&mut ms, t(0), None);
    assert!(ms[0].f.recheck_due(t(0)));
    ms[0].f.recheck(&[lost.hash].into_iter().collect(), t(0));
    run(&mut ms, t(0), None);
    assert!(!ms[0].f.recheck_due(t(9_999)), "the last recheck was at 0 s");
    run(&mut ms, t(10_000), None);
    assert!(ms[0].f.recheck_due(t(10_000)));
    // B wants r: A no longer serves it.
    let store_b = ms[1].store.clone();
    let a = ms[0].key;
    ms[1].f.note(r, Some(a), &store_b);
    run(&mut ms, t(10_000), None);
    assert!(store_b.get(&r).is_none());
    assert_eq!(ms[0].f.stats().served, 0);
}

#[test]
fn a_blob_every_member_lacked_three_rounds_is_parked_and_a_new_member_s_link_re_arms_it() {
    let p = Params::default();
    let mut ms = machines(3, &p);
    let (a, b, c) = (ms[0].key, ms[1].key, ms[2].key);
    // C is away: only A is up for B.
    ms[1].f.link_down(c);
    let bytes = blob(1500, 24);
    let r = BlobRef::of(&bytes);
    let store_c = ms[2].store.clone();
    store_c.put(&bytes);
    ms[2].f.note(r, None, &store_c);
    let store_b = ms[1].store.clone();
    ms[1].f.note(r, Some(a), &store_b);
    rounds(&mut ms, 0);
    assert!(ms[1].f.is_parked(&r));
    assert_eq!((ms[0].f.stats().lacked, ms[1].f.stats().parked), (3, 1));
    // Parked: nothing is asked, however long.
    assert!(ms[1].f.poll(t(100_000)).is_empty());
    // The hold's check each tick doesn't re-arm it.
    assert_eq!(ms[1].f.missing(&[r], &store_b), vec![r]);
    assert!(ms[1].f.poll(t(100_001)).is_empty());
    // C comes back: it alone is asked, and has it.
    ms[1].f.link_up(c);
    let sent = ms[1].f.poll(t(100_002));
    assert_eq!(sent.iter().map(|(to, _)| *to).collect::<Vec<_>>(), vec![c]);
    for (_, m) in sent {
        ms[2].f.receive(b, &m, &store_c, t(100_002)).expect("a want");
    }
    run(&mut ms, t(100_002), None);
    assert_eq!(store_b.get(&r).as_deref(), Some(&bytes[..]));
}

#[test]
fn a_re_armed_blob_the_new_member_lacks_too_is_parked_again_after_one_ask() {
    let mut ms = machines(2, &Params::default());
    let r = BlobRef::of(&blob(800, 25));
    let store_b = ms[1].store.clone();
    let a = ms[0].key;
    ms[1].f.note(r, Some(a), &store_b);
    rounds(&mut ms, 0);
    assert!(ms[1].f.is_parked(&r));
    let lacked = ms[0].f.stats().lacked;
    // A's link flaps: one more ask, then parked again.
    ms[1].f.link_down(a);
    ms[1].f.link_up(a);
    run(&mut ms, t(40_000), None);
    assert_eq!(ms[0].f.stats().lacked, lacked + 1);
    assert!(ms[1].f.is_parked(&r));
    // Named again by a new entry: asked again, for full rounds.
    ms[1].f.note(r, None, &store_b);
    assert!(!ms[1].f.is_parked(&r));
}

#[test]
fn one_author_over_its_cap_doesn_t_stop_another_author_s_blob() {
    let p = Params { max_wanted_per_author: 2, ..Params::default() };
    let mut ms = machines(3, &p);
    let (a, x) = (ms[0].key, ms[2].key);
    let store_b = ms[1].store.clone();
    // X names three hashes nobody holds: the third is over its cap.
    for i in 0..3u8 {
        ms[1].f.note(BlobRef { hash: [100 + i; 32], len: 1000 }, Some(x), &store_b);
    }
    assert_eq!((ms[1].f.wanted().0, ms[1].f.stats().over), (2, 1));
    // A's real blob is still wanted, and arrives.
    let bytes = blob(1200, 26);
    let r = BlobRef::of(&bytes);
    let store_a = ms[0].store.clone();
    store_a.put(&bytes);
    ms[0].f.note(r, None, &store_a);
    ms[1].f.note(r, Some(a), &store_b);
    run(&mut ms, t(0), None);
    assert!(store_b.get(&r).is_some());
    // Retiring one of X's frees a place for X.
    ms[1].f.recheck(&[[101; 32], [102; 32]].into_iter().collect(), t(0));
    ms[1].f.note(BlobRef { hash: [102; 32], len: 1000 }, Some(x), &store_b);
    assert_eq!(ms[1].f.wanted().0, 2);
}

#[test]
fn the_bytes_one_author_and_the_machine_may_make_it_fetch_are_capped() {
    let p = Params { author_bytes: 3000, machine_bytes: 5000, ..Params::default() };
    let mut ms = machines(3, &p);
    let (a, c) = (ms[0].key, ms[2].key);
    let store_a = ms[0].store.clone();
    let store_b = ms[1].store.clone();
    let blobs: Vec<Vec<u8>> = (0..3).map(|i| blob(1400, 30 + i)).collect();
    let refs: Vec<BlobRef> = blobs.iter().map(|b| store_a.put(b)).collect();
    refs.iter().for_each(|r| ms[0].f.note(*r, None, &store_a));
    // A's first two fit its 3000 B; the third is over, even once the first two are fetched (the store keeps them).
    ms[1].f.note(refs[0], Some(a), &store_b);
    ms[1].f.note(refs[1], Some(a), &store_b);
    run(&mut ms, t(0), None);
    assert!(refs[..2].iter().all(|r| store_b.get(r).is_some()));
    ms[1].f.note(refs[2], Some(a), &store_b);
    assert_eq!((ms[1].f.is_wanted(&refs[2]), ms[1].f.stats().over), (false, 1));
    // The machine's 5000 B: one 1400 B blob of C's fits (2800 + 1400), a second doesn't.
    ms[1].f.note(BlobRef { hash: [40; 32], len: 1400 }, Some(c), &store_b);
    ms[1].f.note(BlobRef { hash: [41; 32], len: 1400 }, Some(c), &store_b);
    assert_eq!((ms[1].f.wanted().0, ms[1].f.stats().over), (1, 2));
}

#[test]
fn a_tick_serves_at_most_its_budget_and_one_larger_blob_still_goes_alone() {
    let p = Params { tick_bytes: 1000, ..Params::default() };
    let mut ms = machines(2, &p);
    let (a, b) = (ms[0].key, ms[1].key);
    let store_a = ms[0].store.clone();
    let store_b = ms[1].store.clone();
    let blobs: Vec<Vec<u8>> = [600, 600, 1500].iter().enumerate().map(|(i, n)| blob(*n, 50 + i as u8)).collect();
    let refs: Vec<BlobRef> = blobs.iter().map(|x| store_a.put(x)).collect();
    for r in &refs {
        ms[0].f.note(*r, None, &store_a);
        ms[1].f.note(*r, Some(a), &store_b);
    }
    // B asks for all three in one Want; A serves the first 600 B this tick and is busy for the rest.
    let want = ms[1].f.poll(t(0));
    for (_, m) in &want {
        ms[0].f.receive(b, m, &store_a, t(0)).expect("a want");
    }
    assert_eq!((ms[0].f.stats().served, ms[0].f.stats().busy), (1, 2));
    // Asked again after busy_retry, one a tick: the 1500 B blob goes alone.
    for k in 1..4 {
        run(&mut ms, t(k * 2_000), None);
    }
    assert!(refs.iter().all(|r| store_b.get(r).is_some()), "{:?}", ms[0].f.stats());
}

#[test]
fn a_tick_checks_at_most_its_budget_of_arriving_bytes_and_the_rest_wait_for_the_next_poll() {
    let p = Params { tick_bytes: 1000, ..Params::default() };
    let store = BlobStore::default();
    let mut f = Fetcher::new(p);
    f.link_up(key(1));
    let blobs: Vec<Vec<u8>> = (0..2).map(|i| blob(600, 55 + i)).collect();
    let refs: Vec<BlobRef> = blobs.iter().map(|x| BlobRef::of(x)).collect();
    refs.iter().for_each(|r| f.note(*r, Some(key(1)), &store));
    f.poll(t(0));
    for (r, x) in refs.iter().zip(&blobs) {
        let have = Msg::Have { r: *r, bytes: Bytes::copy_from_slice(x) }.encode();
        f.receive(key(1), &have, &store, t(0)).expect("wanted");
    }
    assert_eq!((store.get(&refs[0]).is_some(), store.get(&refs[1]).is_some(), f.stats().deferred), (true, false, 1));
    f.poll(t(1));
    assert!(store.get(&refs[1]).is_some());
    assert_eq!((f.stats().fetched, f.stats().faults, f.take_arrived()), (2, 0, refs));
}

#[test]
fn an_ask_s_wait_is_capped_at_ask_max() {
    let p = Params { ask_rate: 1, ask_max: std::time::Duration::from_secs(60), ..Params::default() };
    let mut ms = machines(3, &p);
    let bytes = blob(4000, 60);
    let r = BlobRef::of(&bytes);
    for i in [0, 2] {
        ms[i].store.put(&bytes);
        let s = ms[i].store.clone();
        ms[i].f.note(r, None, &s);
    }
    let (a, store_b) = (ms[0].key, ms[1].store.clone());
    ms[1].f.note(r, Some(a), &store_b);
    // 4000 B at 1 B/s would be over an hour; the next member is asked at 60 s.
    run(&mut ms, t(0), Some(a));
    run(&mut ms, t(59_999), Some(a));
    assert!(store_b.get(&r).is_none());
    run(&mut ms, t(60_000), Some(a));
    assert!(store_b.get(&r).is_some());
}

/// The work one tick does for the largest blob, in release (@engine-architect): copying a
/// `MAX_BLOB` blob into a `Have` to serve it, and checking and storing one on arrival.
#[test]
#[cfg_attr(debug_assertions, ignore = "a timing; run in release")]
fn the_largest_blob_s_copy_and_check_take_about_a_frame() {
    let p = Params::default();
    let bytes: Vec<u8> = (0..pe_blobs::MAX_BLOB as usize).map(|i| (i * 13 + i / 4093) as u8).collect();
    let store_a = BlobStore::default();
    let r = store_a.put(&bytes);
    let mut a = Fetcher::new(p.clone());
    a.note(r, None, &store_a);
    let mut b = Fetcher::new(p);
    let store_b = BlobStore::default();
    b.link_up(key(1));
    b.note(r, Some(key(1)), &store_b);
    let want = b.poll(t(0)).pop().expect("a want").1;
    let t0 = std::time::Instant::now();
    a.receive(key(2), &want, &store_a, t(0)).expect("a want");
    let have = a.poll(t(0)).pop().expect("a have").1;
    let serve = t0.elapsed();
    let t1 = std::time::Instant::now();
    b.receive(key(1), &have, &store_b, t(0)).expect("wanted");
    let check = t1.elapsed();
    println!("{} B: serve {serve:?}, check and store {check:?}", r.len);
    assert!(store_b.get(&r).is_some());
    assert!(serve + check < std::time::Duration::from_millis(250), "serve {serve:?} + check {check:?}");
}

#[test]
fn a_have_already_waiting_isn_t_queued_twice_and_at_most_twice_a_tick_s_budget_waits() {
    let p = Params { tick_bytes: 1000, ..Params::default() };
    let store = BlobStore::default();
    let mut f = Fetcher::new(p);
    f.link_up(key(1));
    let blobs: Vec<Vec<u8>> = (0..4).map(|i| blob(900, 70 + i)).collect();
    let refs: Vec<BlobRef> = blobs.iter().map(|x| BlobRef::of(x)).collect();
    refs.iter().for_each(|r| f.note(*r, Some(key(1)), &store));
    f.poll(t(0));
    let have = |i: usize| Msg::Have { r: refs[i], bytes: Bytes::copy_from_slice(&blobs[i]) }.encode();
    // The first is checked; the second waits, and the same Have again is only a duplicate.
    for i in [0, 1, 1, 1] {
        f.receive(key(1), &have(i), &store, t(0)).expect("wanted");
    }
    assert_eq!((f.stats().deferred, f.stats().duplicates), (1, 2));
    // The third waits too (1,800 B of 2,000); the fourth would pass twice the budget, and is dropped.
    f.receive(key(1), &have(2), &store, t(0)).expect("wanted");
    f.receive(key(1), &have(3), &store, t(0)).expect("wanted");
    assert_eq!((f.stats().deferred, f.stats().over), (2, 1));
    // One a poll, within its budget.
    f.poll(t(1));
    assert_eq!(f.stats().fetched, 2);
    f.poll(t(2));
    assert_eq!(f.stats().fetched, 3);
    assert!(f.is_wanted(&refs[3]) && store.get(&refs[3]).is_none());
}
