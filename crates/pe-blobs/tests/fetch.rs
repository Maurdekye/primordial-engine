//! The fetcher between machines in memory: asks, answers, the serving rule, faults, timeouts, links and budgets.

use bytes::Bytes;
use pe_blobs::file::{self, CHUNK, FileError, MAX_FILE, Manifest};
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

/// (M3 A2, @voice-eng's files) Six 1 MiB chunks, a full batch, asked of one member at once share its link, so at the
/// slowest rate allowed for (`ask_rate`, 128 KiB/s) they all arrive near the 48th second. None is taken for lost: each
/// ask's wait counts all that member was asked for. Counting only its own length (13 s), all six ran out, and at two
/// players, with nobody else to ask, were parked in the end.
#[test]
fn a_batch_of_chunks_on_a_slow_link_is_waited_for_as_a_whole() {
    let mut ms = machines(2, &Params::default());
    let (a, store_b) = (ms[0].key, ms[1].store.clone());
    let chunks: Vec<Vec<u8>> = (0..6).map(|n| blob(1 << 20, n)).collect();
    let refs: Vec<BlobRef> = chunks.iter().map(|c| BlobRef::of(c)).collect();
    refs.iter().for_each(|r| ms[1].f.note(*r, Some(a), &store_b));
    let asks = ms[1].f.poll(t(0));
    let asked = |asks: &[(PeerId, Bytes)]| -> usize {
        asks.iter().map(|(_, b)| if let Ok(Msg::Want(w)) = Msg::decode(b) { w.len() } else { 0 }).sum()
    };
    assert_eq!(asked(&asks), 6, "the whole batch goes at once");
    assert_eq!(6 << 20, Params::default().ask_bytes_per_peer, "a full batch");
    for s in 1..48 {
        assert_eq!(asked(&ms[1].f.poll(t(s * 1_000))), 0, "asked again at {s} s");
    }
    for (r, c) in refs.iter().zip(&chunks) {
        let have = Msg::Have { r: *r, bytes: Bytes::from(c.clone()) }.encode();
        assert_eq!(ms[1].f.receive(a, &have, &store_b, t(48_000)), Ok(()));
        ms[1].f.poll(t(48_000));
    }
    assert!(refs.iter().all(|r| store_b.get(r).is_some()));
    assert_eq!((ms[1].f.stats().timeouts, ms[1].f.stats().duplicates), (0, 0));
}

/// A member that keeps answering some asks but never one of them can't hold that one for good: later asks put it off to
/// at most twice `ask_max`.
#[test]
fn an_ask_one_member_never_answers_runs_out_however_much_else_it_serves() {
    // Each later ask of 40,000 B puts `r` off by up to 45 s.
    let mut ms = machines(3, &Params { ask_rate: 1024, ..Params::default() });
    let (a, store_b) = (ms[0].key, ms[1].store.clone());
    let held = blob(1000, 1);
    let r = BlobRef::of(&held);
    ms[2].store.put(&held);
    let store_c = ms[2].store.clone();
    ms[2].f.note(r, None, &store_c);
    ms[1].f.note(r, Some(a), &store_b);
    let mut moved_at = None;
    for s in 0..200i64 {
        let next = Bytes::from(blob(40_000, s as u8 ^ 0x55));
        let n = BlobRef::of(&next);
        ms[1].f.note(n, Some(a), &store_b);
        for (to, b) in ms[1].f.poll(t(s * 1_000)) {
            let Ok(Msg::Want(w)) = Msg::decode(&b) else { continue };
            if to == ms_key(2) && w.contains(&r) && moved_at.is_none() {
                moved_at = Some(s);
            }
        }
        // A answers everything but `r`.
        let _ = ms[1].f.receive(a, &Msg::Have { r: n, bytes: next }.encode(), &store_b, t(s * 1_000));
    }
    assert!(moved_at.is_some_and(|s| (100..=121).contains(&s)), "asked of C at {moved_at:?} s");
}

/// Two members that want the same eight chunks of an author's at the same time ask for different ones first, so each soon
/// holds what the other lacks. From the lowest hash, both would ask for the same ones.
#[test]
fn members_that_want_the_same_chunks_start_at_different_ones() {
    let first = |start: [u8; 32]| -> BlobRef {
        let p = Params { ask_blobs_per_peer: 1, ..Params::default() };
        let mut f = Fetcher::new(p);
        f.start_from(start);
        f.link_up(key(1));
        let store = BlobStore::default();
        (0..8).for_each(|n| f.note(BlobRef::of(&blob(1000, n)), Some(key(1)), &store));
        let asks = f.poll(t(0));
        let Ok(Msg::Want(w)) = Msg::decode(&asks[0].1) else { panic!("a want") };
        w[0]
    };
    let mut hashes: Vec<[u8; 32]> = (0..8).map(|n| BlobRef::of(&blob(1000, n)).hash).collect();
    hashes.sort();
    assert_eq!(first([0; 32]).hash, hashes[0]);
    assert_eq!(first(hashes[4]).hash, hashes[4], "from its own start up");
    assert_eq!(first([0xff; 32]).hash, hashes[0], "and around");
}

/// All askers share one serving budget, whatever each has left of its own: a machine's links share one uplink.
#[test]
fn every_asker_together_is_served_within_one_budget() {
    let p = Params { serve_total_rate: 1 << 20, serve_total_burst: 2 << 20, tick_bytes: 64 << 20, ..Params::default() };
    let mut ms = machines(5, &p);
    let bytes = blob(1 << 20, 3);
    let r = ms[0].store.put(&bytes);
    let store = ms[0].store.clone();
    ms[0].f.note(r, None, &store);
    let want = Msg::Want(vec![r]).encode();
    let served = |ms: &mut Vec<M>, now: i64| -> usize {
        for k in 1..5 {
            ms[0].f.receive(ms_key(k), &want, &store, t(now)).unwrap();
        }
        let out = ms[0].f.poll(t(now));
        out.iter().filter(|(_, b)| matches!(Msg::decode(b), Ok(Msg::Have { .. }))).count()
    };
    assert_eq!(served(&mut ms, 0), 2, "the burst, over four askers");
    assert_eq!(served(&mut ms, 1_000), 1, "a second's worth");
}

/// One asker that asks for everything every tick can't use up the machine's budget: another, asking as a member does, once
/// each `busy_retry`, still gets about its share. With each allowed the machine's whole rate, the first took every
/// refill and the other got nothing.
#[test]
fn a_greedy_asker_leaves_the_others_their_share() {
    let mib = 1u64 << 20;
    let p = Params {
        serve_rate: mib,
        serve_burst: mib,
        serve_total_rate: mib,
        serve_total_burst: mib,
        ..Params::default()
    };
    let mut ms = machines(3, &p);
    let store = ms[0].store.clone();
    let refs: Vec<BlobRef> = (0..32).map(|n| store.put(&blob(128 * 1024, n))).collect();
    refs.iter().for_each(|r| ms[0].f.note(*r, None, &store));
    let (greedy, all) = (ms_key(1), Msg::Want(refs.clone()).encode());
    // Eight blobs each 2 s: its half of the machine's 1 MiB/s.
    let (fair, some) = (ms_key(2), Msg::Want(refs[..8].to_vec()).encode());
    let mut got = std::collections::BTreeMap::<PeerId, usize>::new();
    for tick in 0..600i64 {
        let now = t(tick * 100);
        ms[0].f.receive(greedy, &all, &store, now).unwrap();
        if tick % 20 == 0 {
            ms[0].f.receive(fair, &some, &store, now).unwrap();
        }
        for (to, b) in ms[0].f.poll(now) {
            if let Ok(Msg::Have { .. }) = Msg::decode(&b) {
                *got.entry(to).or_default() += 1;
            }
        }
    }
    let (g, f) = (got[&greedy], got.get(&fair).copied().unwrap_or(0));
    eprintln!("served in 60 s: {g} blobs to the greedy asker, {f} to the other, which asked for 240");
    assert!(f * 5 >= 240 * 4, "the other got {f} of the 240 it asked for, the greedy one {g}");
}

/// `n` machines on links of 128 KiB/s up, each machine's shared by all it serves, and one file of 100 chunks of 64 KiB
/// that the first holds and every other wants at once. Runs until all hold it: how many chunks the author served of all
/// that were, and the seconds it took. Limits are the defaults over 16, the chunk's size against a real 1 MiB one.
fn swarm(n: u8) -> (u64, u64, f64) {
    const CHUNK: usize = 64 * 1024;
    const STEP_MS: i64 = 100;
    let d = Params::default();
    let p = Params { ask_bytes_per_peer: d.ask_bytes_per_peer / 16, ask_rate: d.ask_rate / 16, ..d };
    let mut ms = machines(n, &p);
    let chunks: Vec<Bytes> = (0..100u8).map(|k| Bytes::from(blob(CHUNK, k))).collect();
    let refs: Vec<BlobRef> = chunks.iter().map(|c| BlobRef::of(c)).collect();
    let author = ms[0].key;
    for (i, m) in ms.iter_mut().enumerate() {
        m.f.start_from([(i * 255 / n as usize) as u8; 32]);
        if i == 0 {
            for c in &chunks {
                m.store.put(c);
            }
        }
        refs.iter().for_each(|r| m.f.note(*r, Some(author), &m.store));
    }
    // Each machine's `Have`s wait their turn on its uplink; the small messages arrive a step later.
    let mut up: Vec<std::collections::VecDeque<(PeerId, Bytes)>> = vec![Default::default(); n as usize];
    let mut credit = vec![0i64; n as usize];
    let mut small: Vec<(PeerId, PeerId, Bytes)> = Vec::new();
    for step in 0..6_000i64 {
        let now = t(step * STEP_MS);
        let mut arrive = std::mem::take(&mut small);
        for (i, q) in up.iter_mut().enumerate() {
            credit[i] = if q.is_empty() { 0 } else { credit[i] + 128 * 1024 * STEP_MS / 1000 };
            while q.front().is_some_and(|(_, b)| credit[i] >= b.len() as i64) {
                let (to, b) = q.pop_front().expect("present");
                credit[i] -= b.len() as i64;
                arrive.push((ms_key(i), to, b));
            }
        }
        for (from, to, b) in arrive {
            let m = ms.iter_mut().find(|m| m.key == to).expect("a machine");
            assert_eq!(m.f.receive(from, &b, &m.store, now), Ok(()));
        }
        for (i, m) in ms.iter_mut().enumerate() {
            for (to, b) in m.f.poll(now) {
                if b.len() > CHUNK { up[i].push_back((to, b)) } else { small.push((m.key, to, b)) }
            }
        }
        if ms.iter().all(|m| m.f.wanted().0 == 0) {
            assert!(ms.iter().all(|m| refs.iter().all(|r| m.store.get(r).is_some())), "a chunk was given up");
            let served = ms.iter().map(|m| m.f.stats().served).sum();
            return (ms[0].f.stats().served, served, (step * STEP_MS) as f64 / 1000.0);
        }
    }
    panic!("not everyone held the file after 600 s: {:?}", ms.iter().map(|m| m.f.wanted()).collect::<Vec<_>>());
}

/// (M3 A2; @design-reviewer) Members that want one file at once get a good share of it from each other, not all of it from
/// its author. A member that lacked a chunk early on is asked again, since by then it may have it: ruled out for the
/// whole round, the author served nearly every copy (100 s for two, 200 s for four, at its link's rate).
#[test]
fn members_that_want_one_file_serve_each_other() {
    let two = swarm(3);
    let four = swarm(5);
    eprintln!("author's chunks, all served, seconds: two receivers {two:?}, four {four:?}");
    assert!(two.0 * 4 <= two.1 * 3 && two.2 < 80.0, "two receivers: {two:?}");
    assert!(four.0 * 5 <= four.1 * 3 && four.2 < 120.0, "four receivers: {four:?}");
}

/// A reference the world only knows (this machine had no room for it) is served if held, and never asked for until it is
/// noted.
#[test]
fn a_known_blob_is_served_but_not_fetched_until_it_is_noted() {
    let mut ms = machines(2, &Params::default());
    let bytes = blob(5000, 7);
    let r = ms[0].store.put(&bytes);
    let (a, store_b) = (ms[0].key, ms[1].store.clone());
    ms[0].f.know(r);
    ms[1].f.know(r);
    assert!(ms[1].f.serves(&r) && !ms[1].f.is_wanted(&r));
    assert_eq!(run(&mut ms, t(0), None), vec![]);
    assert!(store_b.get(&r).is_none(), "known, not fetched");
    ms[1].f.note(r, Some(a), &store_b);
    assert_eq!(run(&mut ms, t(1_000), None), vec![]);
    assert!(store_b.get(&r).is_some(), "fetched once noted, from a member that only knows it");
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
    ms[1].f.recheck([], |h| *h == other.hash, t(0));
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
    ms[0].f.recheck([], |h| *h == lost.hash, t(0));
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

/// After an import, what was parked is asked of everyone again, though its name was there before.
#[test]
fn a_parked_blob_is_asked_again_after_an_import() {
    let mut ms = machines(2, &Params::default());
    let bytes = blob(900, 91);
    let r = BlobRef::of(&bytes);
    let (store_a, store_b) = (ms[0].store.clone(), ms[1].store.clone());
    ms[1].f.note(r, None, &store_b);
    rounds(&mut ms, 0);
    assert!(ms[1].f.is_parked(&r));
    // A has it by now; nothing tells B.
    store_a.put(&bytes);
    ms[0].f.note(r, None, &store_a);
    run(&mut ms, t(50_000), None);
    assert!(store_b.get(&r).is_none(), "parked: not asked");
    ms[1].f.ask_parked_again();
    run(&mut ms, t(60_000), None);
    assert!(store_b.get(&r).is_some());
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
    ms[1].f.recheck([], |h| [[101; 32], [102; 32]].contains(h), t(0));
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

/// `n` bytes whose every chunk differs.
fn long(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i * 31 + i / 251 + (i >> 20) * 7) as u8).collect()
}

/// A file of `n` bytes, taken in by the machine `m`.
fn taken_in(m: &M, n: usize) -> (Vec<u8>, BlobRef) {
    let bytes = long(n);
    let (r, len) = file::take_in(&mut &bytes[..], &m.store).expect("taken in");
    assert_eq!(len, n as u64);
    (bytes, r)
}

#[test]
fn a_manifest_has_one_encoding_and_refuses_the_rest() {
    let store = BlobStore::default();
    for n in [0, 1, CHUNK as usize - 1, CHUNK as usize, CHUNK as usize + 1, 3 * CHUNK as usize + 7] {
        let bytes = long(n);
        let (r, _) = file::take_in(&mut &bytes[..], &store).expect("taken in");
        let raw = store.get(&r).expect("its manifest");
        let m = Manifest::decode(&raw, MAX_FILE).expect("reads");
        assert_eq!((m.len(), m.encode()), (n as u64, raw.to_vec()));
        assert_eq!(m.chunks().map(|c| c.len).sum::<u64>(), n as u64);
        assert_eq!(m.held(&store), n as u64);
        let mut out = Vec::new();
        m.write_to(&store, &mut out).expect("all here");
        assert!(out == bytes, "the same bytes, {n} of them");
        assert!(Manifest::decode(&raw[..raw.len() - 1], MAX_FILE).is_none(), "cut short");
        assert!(Manifest::decode(&[&raw[..], &[0]].concat(), MAX_FILE).is_none(), "a byte left over");
        assert!(Manifest::decode(&[&raw[..], &[0; 32]].concat(), MAX_FILE).is_none(), "a chunk too many");
        assert!(n == 0 || Manifest::decode(&raw, n as u64 - 1).is_none(), "over the limit");
    }
    assert!(Manifest::decode(b"PEF2\0\0\0\0\0\0\0\0", MAX_FILE).is_none());
    // A length no number of chunks could match.
    assert!(Manifest::decode(&[&b"PEF1"[..], &[0xff; 8]].concat(), u64::MAX).is_none());
}

#[test]
fn a_file_over_the_limit_is_not_read_to_its_end_and_leaves_nothing() {
    struct Endless(u64);
    impl std::io::Read for Endless {
        fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
            self.0 += b.len() as u64;
            b.fill(7);
            Ok(b.len())
        }
    }
    let store = BlobStore::default();
    let mut f = Endless(0);
    assert!(matches!(file::take_in(&mut f, &store), Err(FileError::TooLarge(MAX_FILE))));
    assert!(f.0 <= MAX_FILE + 2 * CHUNK, "read {}", f.0);
    assert!(store.get(&BlobRef::of(&[7u8; CHUNK as usize])).is_none(), "nothing kept");
}

/// The manifest first, then every chunk it names, from the member that has the file.
#[test]
fn a_file_one_member_named_arrives_whole_at_another() {
    let mut ms = machines(2, &Params::default());
    let (bytes, r) = taken_in(&ms[0], 3 * CHUNK as usize + 1234);
    for m in &mut ms {
        let store = m.store.clone();
        m.f.note_file(r, Some(key(1)), &store);
    }
    assert_eq!(run(&mut ms, t(0), None), vec![]);
    let m = Manifest::of(&ms[1].store, &r).expect("the manifest arrived");
    assert_eq!(m.held(&ms[1].store), bytes.len() as u64);
    let mut out = Vec::new();
    m.write_to(&ms[1].store, &mut out).expect("whole");
    assert!(out == bytes);
    assert_eq!((ms[1].f.wanted(), ms[1].f.stats().fetched), ((0, 0), 5), "the manifest and four chunks");
}

/// A manifest that came with its entry is in the store already, so its chunks are wanted at once.
#[test]
fn a_file_whose_manifest_is_here_wants_its_chunks_at_once() {
    let mut ms = machines(2, &Params::default());
    let (_, r) = taken_in(&ms[0], 2 * CHUNK as usize);
    let raw = ms[0].store.get(&r).unwrap();
    let store = ms[1].store.clone();
    store.put(&raw);
    ms[1].f.note_file(r, Some(key(1)), &store);
    assert_eq!(ms[1].f.wanted(), (2, 2 * CHUNK));
}

/// While an object names the file, a recheck keeps its chunks wanted and served; once none does, both end.
#[test]
fn a_recheck_keeps_a_named_file_s_chunks() {
    let mut ms = machines(2, &Params::default());
    let (_, r) = taken_in(&ms[0], CHUNK as usize + 9);
    let raw = ms[0].store.get(&r).unwrap();
    let chunks: Vec<BlobRef> = Manifest::decode(&raw, MAX_FILE).unwrap().chunks().collect();
    let store = ms[1].store.clone();
    store.put(&raw);
    ms[1].f.note_file(r, None, &store);
    let f = &mut ms[1].f;
    f.recheck([], |h| *h == r.hash, t(1));
    assert!(chunks.iter().all(|c| f.is_wanted(c) && f.serves(c)), "still wanted");
    assert_eq!(f.stats().retired, 0);
    f.recheck([r.hash], |_| false, t(2));
    assert!(chunks.iter().all(|c| !f.is_wanted(c) && !f.serves(c)), "nothing names the file any more");
    assert_eq!(f.stats().retired, 2);
}

/// A blob known as a file's chunk is named as a file itself, and then no more (its edit was rolled back): its own chunks
/// go, and it stays for as long as the first file does.
#[test]
fn a_chunk_that_was_named_as_a_file_for_a_while_brings_nothing_that_stays() {
    let mut ms = machines(2, &Params::default());
    let (_, inner) = taken_in(&ms[0], 9);
    let raw = ms[0].store.get(&inner).unwrap();
    // A file whose one chunk is the other file's manifest.
    let (outer, _) = pe_world::file::take_in(&mut &raw[..], &ms[0].store).unwrap();
    let store = ms[1].store.clone();
    store.put(&ms[0].store.get(&outer).unwrap());
    store.put(&raw);
    let own: Vec<BlobRef> = Manifest::decode(&raw, MAX_FILE).unwrap().chunks().collect();
    let f = &mut ms[1].f;
    f.note_file(outer, None, &store);
    f.recheck([], |h| *h == outer.hash, t(1));
    assert!(f.serves(&inner) && !own.iter().any(|c| f.serves(c)), "a chunk, and nothing of what it holds");
    f.note_file(inner, None, &store);
    assert!(own.iter().all(|c| f.is_wanted(c)));
    f.recheck([], |h| *h == outer.hash, t(2));
    assert!(f.serves(&inner) && !own.iter().any(|c| f.is_wanted(c) || f.serves(c)));
}

/// Bytes that aren't a manifest bring nothing, and a plain blob is never read as one.
#[test]
fn only_a_file_s_field_makes_a_manifest() {
    let mut ms = machines(1, &Params::default());
    let raw = [&b"PEF1"[..], &1u64.to_le_bytes(), &[3; 32]].concat();
    assert!(Manifest::decode(&raw, MAX_FILE).is_some());
    let store = ms[0].store.clone();
    let plain = store.put(&raw);
    ms[0].f.note(plain, None, &store);
    assert_eq!(ms[0].f.wanted(), (0, 0), "a plain blob that reads as a manifest");
    let junk = store.put(b"PEF1 but not really a manifest");
    ms[0].f.note_file(junk, None, &store);
    assert_eq!((ms[0].f.wanted(), ms[0].f.stats().bad_files), ((0, 0), 1));
}

/// (Regions) Whoever gave a place is asked first for what is named there, also for what was wanted already and what they lacked before; and
/// it isn't charged to them, who only handed it on.
#[test]
fn whoever_gave_a_place_is_asked_first_and_not_charged() {
    let p = Params { max_wanted_per_author: 1, ..Params::default() };
    let mut ms = machines(4, &p);
    let bytes: Vec<Vec<u8>> = (0..3).map(|k| blob(3_000, k)).collect();
    let refs: Vec<BlobRef> = bytes.iter().map(|b| ms[3].store.put(b)).collect();
    refs.iter().for_each(|r| ms[3].f.know(*r));
    let store = ms[0].store.clone();
    // Asked of somebody who lacks it at first.
    ms[0].f.note(refs[0], None, &store);
    refs.iter().for_each(|r| ms[0].f.note_given(*r, false, key(4), &store));
    let asked: Vec<PeerId> = ms[0].f.poll(t(0)).into_iter().map(|(to, _)| to).collect();
    assert_eq!(asked, [key(4)], "all three of whoever gave them");
    assert_eq!(ms[0].f.stats().over, 0, "nobody named them, so nobody's share is used up");
}
