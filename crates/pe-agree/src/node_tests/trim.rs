//! The trim (pe-log's in-memory chains, world-chunks' log-trim design, agreement.md 5): linked entries leave memory
//! once they're on disk, and what is asked of them below a chain's floor is answered as before.

use super::*;
use pe_seams::{RemoveReason, SignedEntry};

/// Spill to disk for the members `mask` names (the others keep everything in memory: floor 0).
fn spill_some(s: &mut Sim, mask: &[bool]) {
    let nodes = std::mem::take(&mut s.nodes);
    s.nodes = nodes
        .into_iter()
        .zip(mask)
        .map(|(n, on)| {
            if !*on {
                return n;
            }
            let spill = crate::spill::Spill::create(
                crate::store::SimFs::new(),
                std::path::Path::new("spill"),
                crate::spill::DEFAULT_CAP_BYTES,
            )
            .unwrap();
            n.with_spill(Box::new(spill))
        })
        .collect();
}

/// (The hostile-hole item; @fable-reviewer's case, 2026-12-17) A back-stamped entry whose author signs on past it. It
/// is never served, so the trim never prunes it, while its served neighbours are pruned once on disk: it sits below
/// the floor with its predecessor gone, and the past reads still reach it (they read on below the floor by seq). The
/// node's slot for the entry itself (`path_high`: the high it was judged against) still judges it, and neither read
/// lists it. n = 3 (seed 9120, a 1 s keep window, every member spilling): member 2 goes idle; a twin of its chain signs
/// an entry 40 frames ahead, one 20 frames ahead (back-stamped), and 60 more from 41 frames ahead, handed to member 0.
/// Red on 11e38f3fb (its predecessor's high alone): listed once the trim pruned around it.
#[test]
fn a_back_stamped_entry_its_author_signs_past_stays_unlisted_once_the_trim_prunes_around_it() {
    use pe_seams::EntrySource;
    let mut s = Sim::with(3, 9120, |c| c.keep_s = 1.0);
    s.clock = Clock(60);
    s.per_frame = vec![Some((1, 0)); 3];
    spill_some(&mut s, &[true, true, true]);
    s.run(1_000);
    (s.per_frame[2], s.every_ms[2]) = (None, 0);
    let t = s.now / MS;
    s.run(t + 300);
    let k2 = s.keys.key(2);
    let chain = pe_log::ChainKey { author: k2, chain: s.builders[2].chain() };
    let head = s.nodes[0].linked_seq(&chain);
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    let mut twin = s.builders[2].clone();
    let at = |d: u64| Frame(present.0 + d);
    let mut es = vec![twin.next(Class::Input, at(40), Bytes::from(vec![1u8; 8]))];
    let void = twin.next(Class::Input, at(20), Bytes::from(vec![2u8; 8]));
    es.push(void.clone());
    es.extend((0..60).map(|i| twin.next(Class::Input, at(41 + i), Bytes::from(vec![3u8; 8]))));
    assert_eq!((es[0].entry.seq, void.entry.seq), (head + 1, head + 2), "past member 2's linked head");
    let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(es.clone())));
    s.nodes[0].receive(k2, Lane::Action, &bytes, HostTime(s.now)).expect("taken");
    let t = s.now / MS;
    s.run(t + 6_000);
    let n = &s.nodes[0];
    let (prev_held, void_held, next_held) =
        (n.holds_entry(&chain, &es[0].id()), n.holds_entry(&chain, &void.id()), n.holds_entry(&chain, &es[2].id()));
    let reason = EntrySource::void_reason(n, &void.id());
    let heads: Vec<pe_seams::ChainHead> = (0..3)
        .map(|m| {
            let key = pe_log::ChainKey { author: s.keys.key(m), chain: s.builders[m].chain() };
            let seq = if m == 2 { head } else { n.linked_seq(&key) };
            pe_seams::ChainHead { chain: key.chain, author: key.author, seq, entry: void.id() }
        })
        .collect();
    let below = Frame(present.0 + 200);
    let past = EntrySource::entries_past(n, &heads, below).expect("a past read");
    let reads: Vec<pe_seams::ChainRead> = (heads.iter())
        .map(|h| pe_seams::ChainRead { chain: h.chain, author: h.author, after: h.seq, holes: Vec::new() })
        .collect();
    let from = EntrySource::entries_past_from(n, &reads, below).expect("a read from");
    let listed = past.iter().any(|(c, q, _)| *c == chain.chain && *q == void.entry.seq);
    let listed_from = from.iter().any(|(_, c, q, _)| *c == chain.chain && *q == void.entry.seq);
    eprintln!(
        "void seq {} at {:?}: linked {}, reason {reason:?}; held: before {prev_held}, it {void_held}, after \
         {next_held}; listed {listed}, {listed_from}",
        void.entry.seq,
        void.entry.stamp,
        n.linked_seq(&chain)
    );
    assert!(n.linked_seq(&chain) >= es[61].entry.seq, "the twin's chain linked through");
    assert!(!prev_held && !next_held, "the trim pruned both neighbours (before {prev_held}, after {next_held})");
    assert!(void_held, "the void entry stays in the log, below the floor");
    assert!(!listed, "entries_past lists the back-stamped entry below the floor");
    assert!(!listed_from, "entries_past_from lists the back-stamped entry below the floor");
}

/// What a fork copy of an old entry, delivered to every member, did at each: whether it serves the copy anywhere, its
/// served ids at a recent frame of the forking author, and its voids.
fn fork_copy_below_floor(seed: u64, mask: &[bool]) -> Vec<(bool, Vec<EntryRef>, usize)> {
    let mut s = Sim::with(3, seed, |c| c.keep_s = 1.0);
    s.clock = Clock(60);
    s.per_frame = vec![Some((1, 0)); 3];
    spill_some(&mut s, mask);
    s.run(1_000);
    let mut twin = s.builders[1].clone();
    let k = s.submitted[1].len();
    while s.submitted[1].len() <= k {
        let next = s.now / MS + 1;
        s.run(next);
    }
    let stamp = s.submitted_at[1][k];
    s.run(4_000);
    let unsigned = twin.next_unsigned(Class::Input, stamp, Bytes::from(vec![9u8; 8]));
    let fork = twin.sign(unsigned);
    let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(vec![fork.clone()])));
    for i in 0..3 {
        let _ = s.nodes[i].receive(s.keys.key(1), Lane::Action, &bytes, HostTime(s.now));
    }
    s.run(6_000);
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    let recent = Frame(present.0 - 20);
    let author = s.keys.key(1);
    (0..3)
        .map(|i| {
            let n = &s.nodes[i];
            let at_stamp: Vec<SignedEntry> = [
                n.entries_at(stamp).map(|v| v.to_vec()),
                pe_seams::EntrySource::entries_spilled(n, stamp),
                pe_seams::EntrySource::entries_held(n, stamp),
            ]
            .into_iter()
            .flatten()
            .flatten()
            .collect();
            let serves_fork = at_stamp.iter().any(|e| e.id() == fork.id());
            let mut recent_ids: Vec<EntryRef> = (n.entries_at(recent).unwrap_or(&[]).iter())
                .filter(|e| e.entry.author == author)
                .map(|e| e.id())
                .collect();
            recent_ids.sort();
            (serves_fork, recent_ids, s.voids(i).len())
        })
        .collect()
}

/// (The trim; the coordinator's condition 1 on the fork line) A fork copy of an old entry, below the members' floors,
/// leaves every member's served set equal: nobody serves the copy, and the forking author's recent entries are served
/// alike. Also with one member keeping everything in memory (its floor 0).
#[test]
fn a_fork_copy_below_the_floor_leaves_every_member_s_served_set_equal() {
    for (seed, mask) in [(9101u64, [true, true, true]), (9102, [true, true, false])] {
        let seen = fork_copy_below_floor(seed, &mask);
        eprintln!(
            "seed {seed} spill {mask:?}: {:?}",
            seen.iter().map(|(f, r, v)| (*f, r.len(), *v)).collect::<Vec<_>>()
        );
        for (i, (fork, recent, voids)) in seen.iter().enumerate() {
            assert!(!fork, "seed {seed} {mask:?}: member {i} serves the fork copy");
            assert_eq!(*recent, seen[0].1, "seed {seed} {mask:?}: member {i}'s recent entries of the author differ");
            assert_eq!(*voids, 0, "seed {seed} {mask:?}: member {i} voided entries");
        }
    }
}

/// (The trim; @fable-reviewer's High on draft 2) An author silent for longer than `keep_s`, still connected, has its
/// linked head on disk but never out of memory: its next entry links at every member, and the settled frame kept
/// moving while it was silent.
#[test]
fn an_author_silent_past_keep_s_writes_again_and_links_and_h_kept_moving() {
    let mut s = Sim::with(3, 9111, |c| c.keep_s = 1.0);
    s.clock = Clock(60);
    s.per_frame = vec![Some((1, 0)); 3];
    spill_some(&mut s, &[true, true, true]);
    s.run(1_000);
    // Member 2 stops authoring for 4 s (4 x keep_s), connected throughout: neither hands nor timed entries.
    let every = s.every_ms[2];
    (s.per_frame[2], s.every_ms[2]) = (None, 0);
    let before = s.final_frame(0);
    s.run(5_000);
    let during = s.final_frame(0);
    assert!(
        during.0 > before.0 + 120,
        "member 0's settled frame stood still while member 2 was silent: {before:?} -> {during:?}"
    );
    let k = s.submitted[2].len();
    (s.per_frame[2], s.every_ms[2]) = (Some((1, 0)), every);
    s.run(7_000);
    assert!(s.submitted[2].len() > k, "member 2 wrote nothing again");
    let id = s.submitted[2][k];
    let stamp = s.submitted_at[2][k];
    for i in 0..3 {
        let served = [
            s.nodes[i].entries_at(stamp).map(|v| v.to_vec()),
            pe_seams::EntrySource::entries_spilled(&s.nodes[i], stamp),
        ]
        .into_iter()
        .flatten()
        .flatten()
        .any(|e| e.id() == id);
        assert!(served, "member {i} never linked member 2's first entry after its silence");
    }
}

/// (The trim; the coordinator's ruling on log-trim section 4) Two different entries one author signed at one place at
/// or below a member's floor, in one message, are its equivocation, proven by the message alone; neither is kept. A
/// lone copy there is only dropped and counted.
#[test]
fn two_copies_below_the_floor_in_one_message_are_an_equivocation_and_a_lone_one_is_dropped() {
    let mut s = Sim::with(3, 9112, |c| c.keep_s = 1.0);
    s.clock = Clock(60);
    s.per_frame = vec![Some((1, 0)); 3];
    spill_some(&mut s, &[true, true, true]);
    s.run(1_000);
    let (mut a, mut b) = (s.builders[1].clone(), s.builders[1].clone());
    let k = s.submitted[1].len();
    while s.submitted[1].len() <= k {
        let next = s.now / MS + 1;
        s.run(next);
    }
    let stamp = s.submitted_at[1][k];
    s.run(4_000);
    let ua = a.next_unsigned(Class::Input, stamp, Bytes::from(vec![7u8; 8]));
    let ub = b.next_unsigned(Class::Input, stamp, Bytes::from(vec![8u8; 8]));
    let (fa, fb) = (a.sign(ua), b.sign(ub));
    let key = pe_log::ChainKey { author: s.keys.key(1), chain: fa.entry.chain };
    assert!(s.nodes[0].chain_floor(&key) >= fa.entry.seq, "the place isn't below member 0's floor yet");
    let dropped = s.nodes[0].stats().below_floor;
    let lone = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(vec![fa.clone()])));
    let _ = s.nodes[0].receive(s.keys.key(2), Lane::Action, &lone, HostTime(s.now));
    let eq = |s: &Sim| s.events[0].iter().filter(|e| matches!(e, AgreeEvent::Equivocation { .. })).count();
    s.events[0].extend(s.nodes[0].events());
    assert_eq!(eq(&s), 0, "a lone copy faults nobody");
    assert_eq!(s.nodes[0].stats().below_floor, dropped + 1, "the lone copy is counted");
    let both = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(vec![fa.clone(), fb.clone()])));
    let _ = s.nodes[0].receive(s.keys.key(2), Lane::Action, &both, HostTime(s.now));
    s.events[0].extend(s.nodes[0].events());
    assert_eq!(eq(&s), 1, "two copies in one message are the author's equivocation");
    assert!(!s.nodes[0].holds_entry(&key, &fa.id()) && !s.nodes[0].holds_entry(&key, &fb.id()), "neither is kept");
}

/// (@chunks-reviewer) Each action of somebody else's that comes counts, one by one, though what is on disk leaves memory soon after; one's own don't. Red with what is in memory in its place: that is less than it once was, so nothing
/// that still comes over a slow line would be news.
#[test]
fn what_was_heard_only_rises_though_it_leaves_memory() {
    let mut s = Sim::with(2, 9131, |c| c.keep_s = 1.0);
    s.clock = Clock(60);
    s.per_frame = vec![Some((1, 0)); 2];
    spill_some(&mut s, &[true, true]);
    s.run(4_000);
    let of = |s: &Sim| (s.nodes[0].counts().heard, s.nodes[0].stats().log_entries);
    let (_, most) = of(&s);
    // Member 1 does nothing any more, and member 0 goes on.
    (s.per_frame[1], s.every_ms[1]) = (None, 0);
    s.run(7_000);
    let (heard, left) = of(&s);
    assert!(left < most, "it tests nothing: {left} of {most} in memory");
    assert!(heard > 180, "what has left memory counts: {heard}, {left} in memory");
    let k1 = s.keys.key(1);
    for n in 1..=5u64 {
        let present = s.clock.frame_at(HostTime(s.now)).unwrap();
        let e = s.builders[1].next(Class::Input, Frame(present.0 + 1), Bytes::from(vec![7u8; 8]));
        let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(vec![e])));
        s.nodes[0].receive(k1, Lane::Action, &bytes, HostTime(s.now)).expect("taken");
        // A second copy is no news.
        s.nodes[0].receive(k1, Lane::Action, &bytes, HostTime(s.now)).expect("taken");
        let t = s.now / MS;
        s.run(t + 3_000);
        let (now, held) = of(&s);
        assert_eq!(now, heard + n);
        assert!(held < most, "{held} of {most}");
    }
}

/// (The trim) Without a spill nothing leaves memory: the chain log keeps growing, as before the trim.
#[test]
fn without_a_spill_nothing_is_pruned() {
    let mut s = Sim::with(2, 9113, |c| c.keep_s = 1.0);
    s.clock = Clock(60);
    s.per_frame = vec![Some((1, 0)); 2];
    s.run(4_000);
    let st = s.nodes[0].stats();
    assert!(st.log_entries > 2 * 3 * 60, "member 0 pruned without a spill: {} entries", st.log_entries);
}

/// (The trim; @engine-architect's High on draft 1) Past a head below a chain's floor, `entries_past` reports one item
/// at a stamp at or below every pruned entry's from that seq on, so an import errs toward lacking.
#[test]
fn past_a_head_below_the_floor_entries_past_reports_a_lower_bound() {
    let keys = pe_seams::test_util::TestKeys::new(7, 2);
    let mut b = EntryBuilder::new(&keys, 1);
    let mut log = pe_log::ChainLog::new(LineId::origin());
    let es: Vec<SignedEntry> =
        (1..=600u64).map(|s| b.next(Class::Input, Frame(10 + s), Bytes::from_static(b"x"))).collect();
    let key = pe_log::ChainKey::of(&es[0]);
    for e in &es {
        log.insert(e.clone(), &keys).unwrap();
    }
    for e in &es[..500] {
        log.prune(&key, &e.id());
    }
    // An image whose head is seq 300 (stamp 310): what this machine linked past it, below frame 700.
    let head = pe_seams::ChainHead { chain: key.chain, author: key.author, seq: 300, entry: es[299].id() };
    let past = crate::node::past_by_chain(&log, &[head], Frame(700), |_| u64::MAX, |_, _, _| None, |_| true);
    let first = past.first().copied().expect("an item below the floor");
    assert_eq!((first.0, first.1), (key.chain, 301));
    assert!(
        first.2 <= es[300].entry.stamp,
        "the item's stamp {:?} is above seq 301's {:?}",
        first.2,
        es[300].entry.stamp
    );
    assert!(past.iter().any(|(_, seq, _)| *seq == 501), "the held entries above the floor are listed too");
}

/// A fork copy of member 1's entry stamped `age_ms` before `at_ms`, delivered to every member at `at_ms`: whether each
/// serves the copy, and its voids, with each member's `keep_s` and `keep_bytes` as given.
fn fork_copy_at(seed: u64, keep: &[(f64, usize)], age_ms: i64, at_ms: i64) -> Vec<(bool, usize)> {
    let mut s = Sim::with(keep.len() as u32, seed, |c| c.keep_s = 65.0);
    for (i, (k, b)) in keep.iter().enumerate() {
        s.nodes[i].set_keep_for_test(*k, *b);
    }
    s.clock = Clock(60);
    s.per_frame = vec![Some((1, 0)); keep.len()];
    spill_some(&mut s, &vec![true; keep.len()]);
    s.run(at_ms - age_ms);
    let twin = s.builders[1].clone();
    let k = s.submitted[1].len();
    while s.submitted[1].len() <= k {
        let next = s.now / MS + 1;
        s.run(next);
    }
    let stamp = s.submitted_at[1][k];
    let original = s.submitted[1][k];
    s.run(at_ms);
    // A copy that wins the fork rule (the lower id), so a member that refolds serves it.
    let fork = (0u16..=u16::MAX)
        .map(|b| {
            let mut t = twin.clone();
            let unsigned = t.next_unsigned(Class::Input, stamp, Bytes::from(b.to_le_bytes().to_vec()));
            t.sign(unsigned)
        })
        .find(|f| f.id() < original)
        .expect("a lower-id copy");
    let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(vec![fork.clone()])));
    for i in 0..keep.len() {
        let _ = s.nodes[i].receive(s.keys.key(1), Lane::Action, &bytes, HostTime(s.now));
    }
    s.run(at_ms + 3_000);
    (0..keep.len())
        .map(|i| {
            let n = &s.nodes[i];
            let at: Vec<SignedEntry> =
                [n.entries_at(stamp).map(|v| v.to_vec()), pe_seams::EntrySource::entries_spilled(n, stamp)]
                    .into_iter()
                    .flatten()
                    .flatten()
                    .collect();
            (at.iter().any(|e| e.id() == fork.id()), s.voids(i).len())
        })
        .collect()
}

/// (The trim; the coordinator's rows on the refork window) Members with different `keep_s` cut off alike: a copy
/// older than the window is refolded by none, one inside it by all (lowest id), whatever memory each keeps.
#[test]
fn members_with_different_keep_s_cut_off_alike_away_from_the_window_s_edge() {
    let keep = [(65.0, usize::MAX), (65.0, usize::MAX), (120.0, usize::MAX)];
    let old = fork_copy_at(9121, &keep, 62_000, 70_000);
    eprintln!("62 s old: {old:?}");
    assert!(old.iter().all(|(served, voids)| !served && *voids == 0), "past the window, nobody refolds: {old:?}");
    let young = fork_copy_at(9122, &keep, 20_000, 70_000);
    eprintln!("20 s old: {young:?}");
    assert!(
        young.iter().all(|(served, _)| *served),
        "inside the window, every member refolds to the lower id: {young:?}"
    );
}

/// (The trim; the ruling's member-specific case) A member over `keep_bytes` would trim past the window and cut off at
/// its kept frame. Under F6 nothing is final, so `final_bytes` never grows and the byte cap never trims [V: node.rs
/// only resets or lowers it]: a member with a tiny `keep_bytes` refolds a copy inside the window like the others.
/// Should the byte cap come back, its member cuts off at its kept frame (`past_refork_cutoff`), the known split the
/// ladder cures.
#[test]
fn a_member_with_a_tiny_keep_bytes_refolds_like_the_others_under_f6() {
    let keep = [(65.0, usize::MAX), (65.0, usize::MAX), (65.0, 20_000)];
    let seen = fork_copy_at(9123, &keep, 20_000, 70_000);
    eprintln!("20 s old, member 2 with keep_bytes 20 kB: {seen:?}");
    assert!(seen.iter().all(|(served, _)| *served), "every member refolds inside the window: {seen:?}");
}

/// (The trim; the ruling's member-specific case) A member that just re-based (a joiner, or one that took a world) holds
/// nothing below its base, so its cut-off is its base until the window has passed since: a copy inside the window but
/// below that base is refolded by the others and not by it. The known split, raised as the author's equivocation, which
/// the ladder cures (agreement.md 2, the trim).
#[test]
fn a_member_that_just_re_based_cuts_off_at_its_base() {
    let mut s = Sim::with(3, 9124, |c| c.keep_s = 65.0);
    s.clock = Clock(60);
    s.per_frame = vec![Some((1, 0)); 3];
    spill_some(&mut s, &[true, true, true]);
    s.run(20_000);
    let twin = s.builders[1].clone();
    let k = s.submitted[1].len();
    while s.submitted[1].len() <= k {
        let next = s.now / MS + 1;
        s.run(next);
    }
    let (original, stamp) = (s.submitted[1][k], s.submitted_at[1][k]);
    s.run(30_000);
    // Member 2 re-bases 5 s back, above the copy's stamp (10 s before it).
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    let base = Frame(present.0 - 300);
    let table = Agreement::present_table(&s.nodes[0]);
    let heads = super::admission::heads_below(&s, &[0, 1, 2], base);
    s.nodes[2].rebase(crate::JoinBase { frame: base, table, heads });
    s.run(31_000);
    let fork = (0u16..=u16::MAX)
        .map(|b| {
            let mut t = twin.clone();
            let unsigned = t.next_unsigned(Class::Input, stamp, Bytes::from(b.to_le_bytes().to_vec()));
            t.sign(unsigned)
        })
        .find(|f| f.id() < original)
        .expect("a lower-id copy");
    let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(vec![fork.clone()])));
    for i in 0..3 {
        let _ = s.nodes[i].receive(s.keys.key(1), Lane::Action, &bytes, HostTime(s.now));
    }
    s.run(33_000);
    let key = pe_log::ChainKey { author: s.keys.key(1), chain: fork.entry.chain };
    for i in 0..2 {
        let served = [
            s.nodes[i].entries_at(stamp).map(|v| v.to_vec()),
            pe_seams::EntrySource::entries_spilled(&s.nodes[i], stamp),
        ]
        .into_iter()
        .flatten()
        .flatten()
        .any(|e| e.id() == fork.id());
        assert!(served, "member {i} refolds a copy inside the window");
    }
    assert!(!s.nodes[2].holds_entry(&key, &fork.id()), "member 2, cut off at its base, keeps no copy");
    assert!(s.voids(2).is_empty(), "member 2 voided entries: {:?}", s.voids(2).len());
}

// ---- The review delta on 458b47558 (log-trim-design.md 8): a row for each High, the conditions' rows ----

/// A range ask for member `author`'s chain from `from_seq`, of up to `count` entries.
fn range_ask(s: &Sim, author: usize, from_seq: u64, count: u32) -> Vec<u8> {
    let (key, _) = s.nodes[author].own_head().expect("an own chain");
    crate::codec::encode(&crate::codec::Wire::FetchRange { author: key.author, chain: key.chain, from_seq, count })
}

/// The entries of `author`'s chain in member `at`'s outgoing range answers to `asker` among `out`.
fn answered(s: &Sim, out: &[pe_seams::agree::Outgoing], asker: usize, author: usize) -> Vec<SignedEntry> {
    let (to, a) = (s.keys.key(asker), s.keys.key(author));
    (out.iter().filter(|o| o.to == to))
        .filter_map(|o| match crate::codec::decode(&o.bytes) {
            Ok(crate::codec::Wire::Entries(es)) => Some(es),
            _ => None,
        })
        .flatten()
        .filter(|e| e.entry.author == a)
        .collect()
}

/// Whether member `i` serves entry `id` at `stamp` (from memory or the spill).
fn serves(s: &Sim, i: usize, id: EntryRef, stamp: Frame) -> bool {
    [s.nodes[i].entries_at(stamp).map(|v| v.to_vec()), pe_seams::EntrySource::entries_spilled(&s.nodes[i], stamp)]
        .into_iter()
        .flatten()
        .flatten()
        .any(|e| e.id() == id)
}

/// (@neon-reviewer's High 1, @engine-architect's M2) Member 1 falls silent for 15 s, longer than the old 600-frame read
/// of a range ask, while member 2 is dark; member 2 comes back far below every floor and catches up by entries: its
/// range asks read across the silence (a checkpoint after it), so member 1's entries after it link.
#[test]
fn a_member_back_from_dark_reads_a_range_across_an_author_s_long_silence() {
    let mut s = Sim::with(3, 9131, |c| c.keep_s = 1.0);
    s.clock = Clock(60);
    s.per_frame = vec![Some((1, 0)); 3];
    spill_some(&mut s, &[true, true, true]);
    s.run(1_000);
    s.partition = Some((2, 1_000, 20_000));
    s.run(2_000);
    // Silent: neither its per-frame hands nor its timed entries.
    let every = s.every_ms[1];
    (s.per_frame[1], s.every_ms[1]) = (None, 0);
    s.run(17_000);
    assert!(s.submitted_at[1].iter().all(|f| f.0 < 2 * 60 + 2), "member 1 wasn't silent");
    (s.per_frame[1], s.every_ms[1]) = (Some((1, 0)), every);
    s.run(26_000);
    let after: Vec<(EntryRef, Frame)> = (s.submitted[1].iter().zip(&s.submitted_at[1]))
        .filter(|(_, f)| f.0 >= 17 * 60 && f.0 < 20 * 60)
        .map(|(e, f)| (*e, *f))
        .collect();
    assert!(after.len() > 100, "member 1 wrote {} entries after its silence", after.len());
    let fin: Vec<Frame> = (0..3).map(|i| s.final_frame(i)).collect();
    eprintln!("final frames at 26 s {fin:?}, member 2's range jobs capped {}", s.nodes[0].stats().range_capped);
    let missing = after.iter().filter(|(e, f)| !serves(&s, 2, *e, *f)).count();
    assert_eq!(missing, 0, "member 2 lacks {missing} of member 1's entries after its silence");
    assert!(fin[2].0 >= 24 * 60, "member 2's settled frame didn't catch up: {fin:?}");
    assert_eq!((0..3).map(|i| s.voids(i).len()).sum::<usize>(), 0, "voids");
}

/// (@neon-reviewer's High 3) A fork at the seq just above a member's floor, its predecessor pruned (the author was
/// silent past `keep_s`, then wrote one entry), is found and refolded by seq at every member, alike with a member that
/// still holds the predecessor (a larger `keep_s`): every member serves the lower-id copy and voids the same entries.
#[test]
fn a_fork_just_above_a_pruned_predecessor_is_refolded_alike() {
    for seed in [9141u64, 9142] {
        let mut s = Sim::with(3, seed, |c| c.keep_s = 1.0);
        s.nodes[2].set_keep_for_test(30.0, usize::MAX);
        s.clock = Clock(60);
        s.per_frame = vec![Some((1, 0)); 3];
        spill_some(&mut s, &[true, true, true]);
        s.run(1_000);
        // Silent for 0.5 s (below keep_s, so its last entry isn't the linked head when its frame goes to disk), then
        // one entry E; the fork copy comes when E's predecessor is pruned at members 0 and 1 and E is still kept.
        let every = s.every_ms[1];
        (s.per_frame[1], s.every_ms[1]) = (None, 0);
        s.run(1_500);
        let twin = s.builders[1].clone();
        let k = s.submitted[1].len();
        (s.per_frame[1], s.every_ms[1]) = (Some((1, 0)), every);
        while s.submitted[1].len() <= k {
            let next = s.now / MS + 1;
            s.run(next);
        }
        (s.per_frame[1], s.every_ms[1]) = (None, 0);
        let (original, stamp) = (s.submitted[1][k], s.submitted_at[1][k]);
        s.run(2_250);
        let key = pe_log::ChainKey { author: s.keys.key(1), chain: s.builders[1].chain() };
        let fork = (0u16..=u16::MAX)
            .map(|b| {
                let mut t = twin.clone();
                let unsigned = t.next_unsigned(Class::Input, stamp, Bytes::from(b.to_le_bytes().to_vec()));
                t.sign(unsigned)
            })
            .find(|f| f.id() < original)
            .expect("a lower-id copy");
        for i in 0..2 {
            let floor = s.nodes[i].chain_floor(&key);
            assert_eq!(floor + 1, fork.entry.seq, "seed {seed}: member {i}'s floor isn't the fork's predecessor");
        }
        assert!(
            s.nodes[2].chain_floor(&key) + 1 < fork.entry.seq,
            "seed {seed}: member 2 doesn't hold the predecessor"
        );
        let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(vec![fork.clone()])));
        for i in 0..3 {
            let _ = s.nodes[i].receive(s.keys.key(1), Lane::Action, &bytes, HostTime(s.now));
        }
        s.run(4_000);
        let seen: Vec<(bool, usize)> = (0..3).map(|i| (serves(&s, i, fork.id(), stamp), s.voids(i).len())).collect();
        eprintln!("seed {seed}: (serves the copy, voids) {seen:?}");
        for (i, (served, voids)) in seen.iter().enumerate() {
            assert!(served, "seed {seed}: member {i} doesn't serve the lower-id copy");
            assert_eq!(*voids, seen[2].1, "seed {seed}: member {i} voided other entries than member 2");
        }
    }
}

/// (@neon-reviewer's High 4; @engine-architect's row on neon's Q2) Member 0 kicks member 2, and a second branch at that
/// seq (a fork of member 0's chain, the higher id) admits a new key D instead. Once the seq is below the floors of
/// members 0 and 1: neither holds the losing Admit, the winning kick is in their tables, and D never is.
#[test]
fn a_losing_branch_admit_below_the_floor_is_not_held_and_the_winner_is_folded() {
    use pe_seams::{Remove, RemoveReason};
    let mut s = Sim::with(3, 9151, |c| c.keep_s = 1.0);
    s.clock = Clock(60);
    s.per_frame = vec![Some((1, 0)); 3];
    spill_some(&mut s, &[true, true, true]);
    s.run(1_000);
    let twin = s.builders[0].clone();
    let at = s.clock.frame_at(HostTime(s.now)).unwrap();
    let payload = Remove { key: s.keys.key(2), reason: RemoveReason::Admin }.encode();
    let unsigned = s.builders[0].next_unsigned(Class::Protocol, at, payload);
    let kick = s.nodes[0].submit(unsigned).expect("own kick refused");
    s.submitted[0].push(kick.id());
    s.submitted_at[0].push(at);
    let d = MemberKey([0xD1; 32]);
    let loser = (1u32..10_000)
        .map(|r| {
            let mut t = twin.clone();
            let u = t.next_unsigned(Class::Protocol, at, crate::node::Admit::new(d, r).encode());
            t.sign(u)
        })
        .find(|e| e.id() > kick.id())
        .expect("a higher-id Admit");
    let t = s.now / MS;
    s.run(t + 30);
    let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(vec![loser.clone()])));
    for i in 0..3 {
        let _ = s.nodes[i].receive(s.keys.key(0), Lane::Action, &bytes, HostTime(s.now));
    }
    s.run(6_000);
    let key = pe_log::ChainKey { author: s.keys.key(0), chain: loser.entry.chain };
    for i in 0..2 {
        assert!(s.nodes[i].chain_floor(&key) >= loser.entry.seq, "member {i}: the fork's seq isn't below the floor");
        assert!(!s.nodes[i].holds_entry(&key, &loser.id()), "member {i} still holds the losing Admit");
        let roles = Agreement::present_roles(&s.nodes[i]);
        assert!(roles.iter().all(|(k, _)| *k != s.keys.key(2)), "member {i}: the winning kick isn't folded: {roles:?}");
        assert!(roles.iter().all(|(k, _)| *k != d), "member {i}: the losing Admit is folded: {roles:?}");
    }
}

/// What a member still did after its kick, before it heard of it, is in everybody's log, and no world has stepped it. Once it has
/// left memory, a world that ends at the kick still lacks nothing, so it can be given to whoever joins. A world that ends before the
/// member's last action that counts lacks that one. Red with the item for all that has left memory: nobody gets in any more. Red with the
/// disk asked about the highest that left memory, not about the highest that counts: then a read finds one missing that came later.
#[test]
fn what_a_member_did_after_its_kick_is_lacked_by_no_world_once_it_left_memory() {
    use pe_seams::{EntrySource, Remove, RemoveReason};
    let mut s = Sim::with(3, 9152, |c| c.keep_s = 1.0);
    s.clock = Clock(60);
    s.per_frame = vec![Some((1, 0)); 3];
    spill_some(&mut s, &[true, true, true]);
    s.run(1_000);
    (s.per_frame[2], s.every_ms[2]) = (None, 0);
    let t = s.now / MS;
    s.run(t + 300);
    let key = pe_log::ChainKey { author: s.keys.key(2), chain: s.builders[2].chain() };
    let mut twin = s.builders[2].clone();
    let last = s.nodes[0].linked_seq(&key);
    let at = s.clock.frame_at(HostTime(s.now)).unwrap();
    let payload = Remove { key: key.author, reason: RemoveReason::Admin }.encode();
    let unsigned = s.builders[0].next_unsigned(Class::Protocol, at, payload);
    let kick = s.nodes[0].submit(unsigned).expect("own kick refused");
    s.submitted[0].push(kick.id());
    s.submitted_at[0].push(at);
    let after: Vec<SignedEntry> =
        (1..=30).map(|i| twin.next(Class::Input, Frame(at.0 + i), Bytes::from_static(b"late"))).collect();
    let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(after.clone())));
    for i in 0..2 {
        s.nodes[i].receive(key.author, Lane::Action, &bytes, HostTime(s.now)).expect("taken");
    }
    let t = s.now / MS;
    s.run(t + 6_000);
    let now = s.clock.frame_at(HostTime(s.now)).unwrap();
    for i in 0..2 {
        assert!(s.nodes[i].chain_floor(&key) > last, "member {i} has all of it in memory still: it tests nothing");
        let past = |seq: u64| {
            let head = pe_seams::ChainHead { chain: key.chain, author: key.author, seq, entry: after[0].id() };
            let past = s.nodes[i].entries_past(&[head], now).expect("answered");
            past.into_iter().filter(|(c, ..)| *c == key.chain).count()
        };
        assert_eq!((past(last), past(last - 1)), (0, 1), "member {i}");
        // The replica's own read says it to the frame.
        let of = *s.submitted_at[2].last().expect("it did something");
        let read = |after: u64, below: Frame| {
            let read = pe_seams::ChainRead { chain: key.chain, author: key.author, after, holes: Vec::new() };
            let past = s.nodes[i].entries_past_from(&[read], below).expect("answered");
            past.into_iter().filter(|(_, c, ..)| *c == key.chain).count()
        };
        let reads = (read(last - 1, of), read(last - 1, of.next()), read(last, now));
        assert_eq!(reads, (0, 1, 0), "member {i}, from where a read stopped");
    }
}

/// Whether a world that ends with action `seq` of chain `key` lacks the next one, as member `i` says now (0 or 1).
fn lacked(s: &Sim, i: usize, key: &pe_log::ChainKey, seq: u64) -> usize {
    use pe_seams::EntrySource;
    let now = s.clock.frame_at(HostTime(s.now)).unwrap();
    let head = pe_seams::ChainHead { chain: key.chain, author: key.author, seq, entry: s.submitted[2][0] };
    let past = s.nodes[i].entries_past(&[head], now).expect("answered");
    past.into_iter().filter(|(c, q, _)| *c == key.chain && *q == seq + 1).count()
}

/// The last action of member 2 that counts if it's taken out at `at`: a hand input at that very frame still does.
fn last_by(s: &Sim, at: Frame) -> u64 {
    s.submitted_at[2].iter().filter(|f| **f <= at).count() as u64
}

/// Member 3 kicks member 2 while it's cut off, and is back once what member 2 did after that has left the others' memory, as if
/// it counted. From then on a world that ends at the kick lacks nothing, and one that ends before it still does. Red with what
/// counts judged only as it leaves memory: nobody gets in any more.
#[test]
fn a_kick_that_comes_after_what_followed_it_left_memory_still_ends_what_counts() {
    let mut s = Sim::with(4, 9153, |c| c.keep_s = 1.0);
    s.clock = Clock(60);
    s.per_frame = vec![Some((1, 0)); 4];
    spill_some(&mut s, &[true; 4]);
    s.partition = Some((3, 1_000, 6_000));
    s.run(1_500);
    let at = s.clock.frame_at(HostTime(s.now)).unwrap();
    super::remove::remove(&mut s, 3, 2, RemoveReason::Admin);
    let key = pe_log::ChainKey { author: s.keys.key(2), chain: s.builders[2].chain() };
    s.run(5_900);
    let last = last_by(&s, at);
    for i in 0..2 {
        assert!(s.nodes[i].chain_floor(&key) > last, "member {i} has all of it in memory still: it tests nothing");
        assert_eq!(lacked(&s, i, &key, last), 1, "member {i}, before the kick is here");
    }
    s.run(8_000);
    for i in 0..2 {
        assert!(
            !pe_seams::Agreement::present(&s.nodes[i]).contains(&key.author),
            "member {i} knows nothing of the kick"
        );
        assert_eq!((lacked(&s, i, &key, last), lacked(&s, i, &key, last - 1)), (0, 1), "member {i}");
    }
}

/// Member 0 lacks member 3's kick of member 2 and only knows it from others' word. What member 2 did after it is missing in no world
/// that has the kick, whether it's in memory still or has left it; what it did before it is. In a world without the kick all
/// of it is missing. It's the same if member 2 has left since, or if member 3 has been kicked by then. Red with the reported kick
/// ignored: whoever has the kick has no world that member 0 would ever take. Red with only today's members looked at: the same once
/// member 2 has left. Red with only today's admins' kicks looked at: the same once member 3 is out.
#[test]
fn what_followed_a_kick_that_others_report_is_lacked_by_no_world_that_has_it() {
    let gone_since: [fn(&mut Sim) -> Option<usize>; 3] = [
        |_| None,
        |s| {
            let _ = leave(s, 2);
            Some(2)
        },
        |s| {
            super::remove::remove(s, 1, 3, RemoveReason::Admin);
            Some(3)
        },
    ];
    let rows = gone_since.into_iter().flat_map(|then| [5_900, 1_900].map(|until| (then, until)));
    for (seed, (then, until)) in (9155..).zip(rows) {
        let mut s = Sim::with(4, seed, |c| c.keep_s = 1.0);
        s.clock = Clock(60);
        s.per_frame = vec![Some((1, 0)); 4];
        spill_some(&mut s, &[true; 4]);
        s.partition = Some((3, 1_000, 6_000));
        s.run(1_500);
        let at = s.clock.frame_at(HostTime(s.now)).unwrap();
        let kick = super::remove::remove(&mut s, 3, 2, RemoveReason::Admin);
        let of = |s: &Sim, i: usize| pe_log::ChainKey { author: s.keys.key(i), chain: s.builders[i].chain() };
        let (key, by) = (of(&s, 2), of(&s, 3));
        let kick = s.nodes[3].entry_for_test(&by, &kick).expect("it wrote it");
        s.run(1_700);
        let since = then(&mut s).map(|i| s.keys.key(i));
        s.run(until);
        let present = pe_seams::Agreement::present(&s.nodes[0]);
        assert!([2, 3].map(|i| s.keys.key(i)).iter().all(|k| present.contains(k) != (Some(*k) == since)), "{since:?}");
        let last = last_by(&s, at);
        let gone = s.nodes[0].chain_floor(&key) > last;
        assert_eq!(gone, until > 5_000, "what the row is about");
        let now = Frame(s.clock.frame_at(HostTime(s.now)).unwrap().0 - 10);
        let mut heads = super::admission::heads_below(&s, &[0, 1, 2, 3], now);
        let mut lacks = |s: &Sim, last: u64, has_it: bool| {
            for h in &mut heads {
                match h.author {
                    a if a == key.author => h.seq = last,
                    a if a == by.author => h.seq = kick.entry.seq - u64::from(!has_it),
                    _ => {}
                }
            }
            let n = &s.nodes[0];
            let past = pe_seams::EntrySource::entries_past(n, &heads, now).expect("answered");
            let past = past.iter().any(|(c, ..)| *c == key.chain);
            let lost = pe_seams::Agreement::lost_with(n, now, &heads, None, true);
            assert_eq!(past, lost.is_some_and(|l| l.chain == key.chain), "both say the same");
            past
        };
        assert!(lacks(&s, last, true), "nobody told member 0 of the kick");
        s.nodes[0].hear_of_members(vec![kick.clone()]);
        assert_eq!([lacks(&s, last, true), lacks(&s, last - 2, true), lacks(&s, last, false)], [false, true, true]);
        s.nodes[0].hear_of_members(Vec::new());
        assert!(lacks(&s, last, true), "the word no longer counts");
    }
}

/// Member 0 takes a world that has member 3's kick of member 2, which it only knows from others' word, or has got late itself.
/// Nothing that member 2 did after it is told of as missing in there, nor asked for, whether member 0's chains stay linked or are
/// all linked anew; also if they were kicked twice, and in the next world too, when nobody speaks of the kick any more. What it
/// did before the kick, and the world lacks, is told of. No frame below the world is said to have changed otherwise. Member 2 is
/// out, and nothing waits to be linked. Red with whoever was kicked still counted among those whose actions are taken: the game
/// fetches a history nobody has for them, and is out of sync in the end.
#[test]
fn a_world_with_a_kick_lacks_nothing_of_what_followed_it() {
    use pe_seams::Agreement;
    let rows = [(0, 1, false), (3, 1, false), (0, 2, false), (0, 1, true)];
    let rows = rows.into_iter().flat_map(|row| [false, true].map(|whole| (whole, row)));
    // Whoever links all anew doesn't look for what came before the kick: that was asked before the world was taken.
    let rows = rows.filter(|(whole, (short, ..))| !*whole || *short == 0);
    for (seed, (whole, (short, kicks, known))) in (9161..).zip(rows) {
        let what = format!("whole: {whole}, {short} short, {kicks} kicks, known: {known}");
        let mut s = Sim::with(4, seed, |c| c.keep_s = 30.0);
        s.clock = Clock(60);
        s.per_frame = vec![Some((1, 0)); 4];
        s.partition = Some((3, 1_000, if known { 3_000 } else { 60_000 }));
        s.run(1_500);
        let at = s.clock.frame_at(HostTime(s.now)).unwrap();
        let of = |s: &Sim, i: usize| pe_log::ChainKey { author: s.keys.key(i), chain: s.builders[i].chain() };
        let (key, by) = (of(&s, 2), of(&s, 3));
        let mut told_of = Vec::new();
        for n in 0..kicks {
            s.run(1_500 + 500 * n);
            let kick = super::remove::remove(&mut s, 3, 2, RemoveReason::Admin);
            told_of.push(s.nodes[3].entry_for_test(&by, &kick).expect("it wrote it"));
        }
        s.run(4_000);
        let last = last_by(&s, at);
        assert!(s.nodes[0].linked_seq(&key) > last, "{what}: it has nothing from after the kick");
        for again in [false, true] {
            if again && short > 0 {
                continue;
            }
            let frame = Frame(s.clock.frame_at(HostTime(s.now)).unwrap().0 - 20);
            let mut heads = super::admission::heads_below(&s, &[0, 1, 2, 3], frame);
            for h in heads.iter_mut().filter(|h| h.author == key.author) {
                h.seq = last - short;
                h.entry = s.submitted[2][h.seq as usize - 1];
            }
            if !known && !again {
                s.nodes[0].hear_of_members(told_of.clone());
            }
            let table = Agreement::present_table(&s.nodes[3]);
            assert!(!table.contains(&key.author), "{what}");
            s.events[0].clear();
            s.nodes[0].whole_rebases = whole;
            let _ = s.nodes[0].take_changed_from();
            s.nodes[0].rebase_live(crate::JoinBase { frame, table, heads });
            let below = s.nodes[0].take_changed_from().filter(|f| *f < frame);
            assert_eq!(below.is_some(), short > 0, "{what}, again: {again}: {below:?} changed below {frame:?}");
            let linked = s.nodes[0].linked_seq(&key);
            s.nodes[0].hear_of_members(Vec::new());
            let t = s.now / MS;
            s.run(t + 2_000);
            let told = |e: &AgreeEvent| matches!(e, AgreeEvent::BelowBase { author, .. } if *author == key.author);
            assert_eq!(s.events[0].iter().any(told), short > 0, "{what}, again: {again}");
            // Member 2 plays on.
            assert!(known || s.nodes[0].linked_seq(&key) == linked, "{what}, again: {again}: more of it is taken");
            assert!(!Agreement::present(&s.nodes[0]).contains(&key.author), "{what}, again: {again}");
            assert!(!s.nodes[0].membership_unknown(), "{what}, again: {again}");
        }
    }
}

/// The other way round: member 3 kicks member 2, and what that one did before it heard of it leaves memory without counting.
/// Then member 4 is back, who had kicked member 3 before that. So the kick was no admin's, and what followed it counts after all.
/// Red with what counts judged only as it leaves memory: a world without it would be given. That goes too for member 1, which gets
/// no reads to find out, and for member 5, whose log is gone: red with the old judgement standing until then.
#[test]
fn what_followed_a_kick_that_turns_out_void_counts_again() {
    let mut s = Sim::with(6, 9154, |c| c.keep_s = 1.0);
    s.clock = Clock(60);
    s.per_frame = vec![Some((1, 0)); 6];
    spill_some(&mut s, &[true; 6]);
    s.partition = Some((4, 1_000, 6_000));
    s.run(1_200);
    super::remove::remove(&mut s, 4, 3, RemoveReason::Admin);
    s.run(1_500);
    let at = s.clock.frame_at(HostTime(s.now)).unwrap();
    super::remove::remove(&mut s, 3, 2, RemoveReason::Admin);
    let key = pe_log::ChainKey { author: s.keys.key(2), chain: s.builders[2].chain() };
    s.run(5_900);
    let last = last_by(&s, at);
    for i in [0, 1, 5] {
        assert!(s.nodes[i].chain_floor(&key) > last, "member {i} has all of it in memory still: it tests nothing");
        assert_eq!(lacked(&s, i, &key, last), 0, "member {i}, while the kick counts");
    }
    s.nodes[1].judge_with(true, 0);
    s.nodes[5].judge_with(false, 64);
    s.run(8_000);
    for i in [0, 1, 5] {
        assert!(
            pe_seams::Agreement::present(&s.nodes[i]).contains(&key.author),
            "member {i} still has member 2 kicked"
        );
        assert_eq!(lacked(&s, i, &key, last), 1, "member {i}");
    }
}

/// (@neon-reviewer's Medium 5) Past a head below the floor, an entry still held there (a GovOp below the first pruned
/// seq) is listed by `entries_past` beside the lower-bound item, not skipped.
#[test]
fn past_a_head_below_the_floor_entries_past_lists_an_entry_still_held_there() {
    let keys = pe_seams::test_util::TestKeys::new(7, 2);
    let mut b = EntryBuilder::new(&keys, 1);
    let mut log = pe_log::ChainLog::new(LineId::origin());
    let mut es: Vec<SignedEntry> = vec![b.next(Class::Protocol, Frame(100), Bytes::from_static(b"gov"))];
    es.extend((2..=20u64).map(|s| b.next(Class::Input, Frame(190 + s), Bytes::from_static(b"x"))));
    let key = pe_log::ChainKey::of(&es[0]);
    for e in &es {
        log.insert(e.clone(), &keys).unwrap();
    }
    for e in &es[1..10] {
        log.prune(&key, &e.id());
    }
    let past = crate::node::past_by_chain(&log, &[], Frame(150), |_| u64::MAX, |_, _, _| None, |_| true);
    assert!(past.contains(&(key.chain, 1, Frame(100))), "seq 1, held below the floor, isn't listed: {past:?}");
}

/// (@neon-reviewer's Medium 6, @fable-reviewer's condition 3) Below the floor the proof is two distinct copies that
/// each pass every check: a pair with one forged signature raises nothing (an honest author is never proven), and a
/// forged third copy beside a valid pair doesn't hide it.
#[test]
fn below_the_floor_a_forged_copy_neither_makes_nor_hides_an_equivocation() {
    let mut s = Sim::with(3, 9161, |c| c.keep_s = 1.0);
    s.clock = Clock(60);
    s.per_frame = vec![Some((1, 0)); 3];
    spill_some(&mut s, &[true, true, true]);
    s.run(1_000);
    let base = s.builders[1].clone();
    let k = s.submitted[1].len();
    while s.submitted[1].len() <= k {
        let next = s.now / MS + 1;
        s.run(next);
    }
    let stamp = s.submitted_at[1][k];
    s.run(4_000);
    let copy = |p: u8| {
        let mut t = base.clone();
        let u = t.next_unsigned(Class::Input, stamp, Bytes::from(vec![p; 8]));
        t.sign(u)
    };
    let (fa, fb, fc) = (copy(7), copy(8), copy(9));
    let mut forged = fc.clone();
    forged.sig.0[0] ^= 1;
    let mut forged_b = fb.clone();
    forged_b.sig.0[0] ^= 1;
    let key = pe_log::ChainKey { author: s.keys.key(1), chain: fa.entry.chain };
    assert!(s.nodes[0].chain_floor(&key) >= fa.entry.seq, "the place isn't below member 0's floor yet");
    let eq = |s: &mut Sim| {
        s.events[0].extend(s.nodes[0].events());
        s.events[0].iter().filter(|e| matches!(e, AgreeEvent::Equivocation { .. })).count()
    };
    let send = |s: &mut Sim, es: Vec<SignedEntry>| {
        let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(es)));
        let _ = s.nodes[0].receive(s.keys.key(2), Lane::Action, &bytes, HostTime(s.now));
    };
    send(&mut s, vec![fa.clone(), forged_b]);
    assert_eq!(eq(&mut s), 0, "a pair with a forged copy proved an equivocation");
    send(&mut s, vec![fa, fb, forged]);
    assert_eq!(eq(&mut s), 1, "a forged third copy hid a valid pair");
}

/// (@engine-architect's and @fable-reviewer's fairness condition on the range jobs) Two members ask member 0 for a
/// range far below its floor at once: both are answered, and member 1's answer comes within twice the ticks it takes
/// alone, also while member 2 asks again every tick one seq lower than before (each lower ask replacing its job, so it
/// never ends: the worst case once an ask from above an open job waits for it; @fable-reviewer).
#[test]
fn two_askers_far_below_the_floor_are_answered_in_turn_and_a_re_asker_slows_the_other_at_most_twofold() {
    let run = |spam: Option<bool>| -> (Option<usize>, Option<usize>, usize) {
        let mut s = Sim::with(3, 9171, |c| c.keep_s = 1.0);
        s.clock = Clock(60);
        // An entry every 30 frames: 16 entries span about 480 spilled frames, ten ticks of reading alone.
        s.per_frame = vec![None; 3];
        s.every_ms = vec![500; 3];
        spill_some(&mut s, &[true, true, true]);
        s.run(20_000);
        // Small asks, so the donor's serving budget (per requester and in all) grants both whole.
        let (a, b1) = (range_ask(&s, 2, 1, 16), range_ask(&s, 1, 1, 16));
        // The re-asker's asks, from seq 30 down by one a tick (all below member 0's floor), then from seq 1.
        let down: Vec<Vec<u8>> = (1..=30u64).rev().map(|q| range_ask(&s, 1, q, 16)).collect();
        let key1 = pe_log::ChainKey { author: s.keys.key(1), chain: s.builders[1].chain() };
        assert!(s.nodes[0].chain_floor(&key1) > 30, "member 1's chain isn't pruned past seq 30 at member 0");
        let clock = s.clock;
        let (k1, k2) = (s.keys.key(1), s.keys.key(2));
        let mut done: (Option<usize>, Option<usize>) = (None, None);
        let mut jobs = 0;
        for t in 0..400usize {
            let at = HostTime(s.now + t as i64 * MS);
            if t == 0 {
                s.nodes[0].receive(k1, Lane::Protocol, &a, at).unwrap();
            }
            match spam {
                Some(true) => s.nodes[0].receive(k2, Lane::Protocol, down.get(t).unwrap_or(&b1), at).unwrap(),
                Some(false) if t == 0 => s.nodes[0].receive(k2, Lane::Protocol, &b1, at).unwrap(),
                _ => {}
            }
            let out = s.nodes[0].tick(at, &clock);
            jobs = jobs.max(s.nodes[0].stats().range_jobs);
            if done.0.is_none() && answered(&s, &out, 1, 2).iter().any(|e| e.entry.seq == 1) {
                done.0 = Some(t + 1);
            }
            if done.1.is_none() && answered(&s, &out, 2, 1).iter().any(|e| e.entry.seq <= 2) {
                done.1 = Some(t + 1);
            }
        }
        (done.0, done.1, jobs)
    };
    let alone = run(None);
    let both = run(Some(false));
    let spammed = run(Some(true));
    eprintln!(
        "ticks to member 1's answer (and member 2's), most jobs: alone {alone:?}, both {both:?}, spam {spammed:?}"
    );
    let t1 = alone.0.expect("member 1 answered alone");
    assert!(t1 > 1, "the answer didn't take ticks: the job isn't exercised");
    assert!(both.0.is_some_and(|t| t <= 2 * t1 + 1), "member 1 waited for member 2's range: {both:?} vs {t1}");
    assert!(both.1.is_some(), "member 2 never answered beside member 1");
    assert!(spammed.0.is_some_and(|t| t <= 2 * t1 + 1), "member 2's re-asks slowed member 1: {spammed:?} vs {t1}");
    assert!(spammed.2 <= 2, "more than one job per (asker, chain): {}", spammed.2);
}

/// (Integration run 49787990516, the 3-min history-fetch row) An asker catching up a chain far below member 0's floor
/// asks, each round, its lowest gap and the next hole above what it holds, as `ask_gaps` does (`holes_above`). While the
/// chain's gap is long, there is a new hole above each round. The lowest gap is answered all the same: an ask for a hole
/// doesn't replace the lowest gap's job, which left it unanswered for good and the chain linking no further at the
/// asker (a joiner's settled frame stood at frame 573 for 6 min).
#[test]
fn an_asker_s_lowest_gap_is_answered_while_it_asks_for_holes_above_it_each_round() {
    let mut s = Sim::with(3, 9175, |c| c.keep_s = 1.0);
    s.clock = Clock(60);
    // An entry every 30 frames, about 240 of them; member 0's floor on member 2's chain is far above seq 100.
    s.per_frame = vec![None; 3];
    s.every_ms = vec![500; 3];
    spill_some(&mut s, &[true, true, true]);
    s.run(120_000);
    let key = pe_log::ChainKey { author: s.keys.key(2), chain: s.builders[2].chain() };
    assert!(s.nodes[0].chain_floor(&key) > 150, "member 2's chain isn't pruned past seq 150 at member 0");
    let clock = s.clock;
    let k1 = s.keys.key(1);
    let ask_low = range_ask(&s, 2, 1, 16);
    let (mut low, mut holes) = (None, 0usize);
    let mut next_hole = 20u64;
    for t in 0..300usize {
        let at = HostTime(s.now + t as i64 * MS);
        // A round every 20 ticks: the lowest gap first, then the next hole above what the asker holds.
        if t % 20 == 0 {
            if low.is_none() {
                s.nodes[0].receive(k1, Lane::Protocol, &ask_low, at).unwrap();
            }
            let ask_hole = range_ask(&s, 2, next_hole, 8);
            s.nodes[0].receive(k1, Lane::Protocol, &ask_hole, at).unwrap();
        }
        let out = s.nodes[0].tick(at, &clock);
        for e in answered(&s, &out, 1, 2) {
            if e.entry.seq == 1 && low.is_none() {
                low = Some(t + 1);
            }
            if e.entry.seq >= next_hole {
                holes += 1;
                next_hole = e.entry.seq + 1;
            }
        }
    }
    eprintln!(
        "the lowest gap answered after {low:?} ticks; {holes} entries above it answered, the next hole at {next_hole}"
    );
    assert!(low.is_some_and(|t| t <= 100), "the lowest gap went unanswered: each round's hole ask replaced its job");
    assert!(holes > 0, "no hole above the lowest gap was answered");
}

/// (@engine-architect's row 1) Entries member 2 made while dark reach member 0 stamped below what it keeps, and link
/// late. A range ask from far below the floor is answered with every one of them: the read merges what is final in
/// memory for frames already on disk.
#[test]
fn late_linked_entries_below_the_floor_are_in_a_range_answer() {
    let mut s = Sim::with(3, 9181, |c| c.keep_s = 1.0);
    s.clock = Clock(60);
    s.per_frame = vec![Some((1, 0)); 3];
    spill_some(&mut s, &[true, true, true]);
    s.run(1_000);
    s.partition = Some((2, 1_000, 5_000));
    s.run(9_000);
    let dark: Vec<EntryRef> = (s.submitted[2].iter().zip(&s.submitted_at[2]))
        .filter(|(_, f)| f.0 >= 70 && f.0 < 290)
        .map(|(e, _)| *e)
        .collect();
    assert!(dark.len() > 100);
    let key = pe_log::ChainKey { author: s.keys.key(2), chain: s.builders[2].chain() };
    assert!(s.nodes[0].chain_floor(&key) > 70, "member 2's chain isn't pruned past the dark window at member 0");
    let clock = s.clock;
    let k1 = s.keys.key(1);
    let mut got: std::collections::BTreeSet<EntryRef> = std::collections::BTreeSet::new();
    let mut next = 1u64;
    for t in 0..2_000usize {
        let at = HostTime(s.now + t as i64 * MS);
        if t % 50 == 0 {
            let ask = range_ask(&s, 2, next, crate::codec::MAX_FETCH as u32);
            s.nodes[0].receive(k1, Lane::Protocol, &ask, at).unwrap();
        }
        let out = s.nodes[0].tick(at, &clock);
        for e in answered(&s, &out, 1, 2) {
            next = next.max(e.entry.seq + 1);
            got.insert(e.id());
        }
        if dark.iter().all(|d| got.contains(d)) {
            break;
        }
    }
    let missing = dark.iter().filter(|d| !got.contains(d)).count();
    assert_eq!(missing, 0, "{missing} of member 2's {} late-linked entries never answered", dark.len());
}

/// (@engine-architect's row 2, @fable-reviewer's condition) A back-stamped seq of member 2's chain links, void, and is
/// never spilled. Member 1, dark meanwhile and back far below every floor, links across it: the entries after it are
/// served there, and it is void there too.
#[test]
fn a_member_back_from_dark_links_across_a_back_stamped_seq_below_the_floor() {
    let mut s = Sim::with(3, 9191, |c| c.keep_s = 1.0);
    s.clock = Clock(60);
    s.per_frame = vec![Some((1, 0)), Some((1, 0)), None];
    s.every_ms[2] = 0;
    spill_some(&mut s, &[true, true, true]);
    s.run(500);
    s.partition = Some((1, 500, 8_000));
    s.run(1_000);
    let p = s.clock.frame_at(HostTime(s.now)).unwrap();
    let mut es: Vec<SignedEntry> =
        (0..10u64).map(|i| s.builders[2].next(Class::Input, Frame(p.0 + i), Bytes::from_static(b"a"))).collect();
    es.push(s.builders[2].next(Class::Input, Frame(p.0 + 5), Bytes::from_static(b"back")));
    es.extend((0..10u64).map(|i| s.builders[2].next(Class::Input, Frame(p.0 + 20 + i), Bytes::from_static(b"b"))));
    let back = es[10].id();
    let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(es.clone())));
    for i in [0, 2] {
        let _ = s.nodes[i].receive(s.keys.key(2), Lane::Action, &bytes, HostTime(s.now));
    }
    s.run(12_000);
    // Void reasons are kept only for kept frames; the event says it.
    let back_void = |i: usize| s.voids(i).iter().any(|(id, r, _)| *id == back && *r == VoidReason::BackStamped);
    assert!(back_void(0), "member 0 didn't void the back-stamped seq");
    assert!(back_void(1), "member 1 didn't link the back-stamped seq");
    for e in &es[11..] {
        assert!(serves(&s, 1, e.id(), e.entry.stamp), "member 1 didn't link across to seq {}", e.entry.seq);
    }
}

/// (@neon-reviewer's Low 8) `validate` refuses a `keep_s` below the refork window and its margin.
#[test]
fn validate_refuses_a_keep_below_the_refork_window_and_its_margin() {
    let keys = TestKeys::new(3, 2);
    let mut c = NodeConfig::new(LineId::origin(), keys.sorted_keys(), genesis_cut());
    c.keep_s = crate::node::REFORK_WINDOW_S + crate::node::REFORK_MARGIN_S - 0.5;
    assert!(matches!(c.validate(), Err(crate::node::ConfigError::KeepBelowRefork { .. })));
    c.keep_s = crate::node::REFORK_WINDOW_S + crate::node::REFORK_MARGIN_S;
    assert_eq!(c.validate(), Ok(()));
    c.keep_s = f64::NAN;
    assert!(c.validate().is_err(), "a NaN keep refuses");
}

/// Two entries member 1 signs at its next seq under a predecessor X nobody holds (a fabricated prev), from `twin`
/// (member 1's builder cloned before that seq), stamped `stamp`.
fn fabricated_pair(twin: &EntryBuilder, stamp: Frame) -> (SignedEntry, SignedEntry) {
    let x = EntryRef(pe_seams::Hash([0x5A; 32]));
    let make = |p: u8| {
        let mut t = twin.clone();
        let mut u = t.next_unsigned(Class::Input, stamp, Bytes::from(vec![p; 8]));
        u.prev = Some(x);
        t.sign(u)
    };
    (make(1), make(2))
}

/// (@design-reviewer's H1 and @engine-architect's High on the delta) At an ordinary recent seq, well above every floor
/// and inside the refork window, two entries of member 1 sharing a predecessor nobody holds are no fork: nothing is
/// voided, and its real entry at that seq stays served at every member.
#[test]
fn a_pair_under_a_predecessor_nobody_holds_voids_nothing_at_a_recent_seq() {
    let mut s = Sim::with(3, 9201, |c| c.keep_s = 65.0);
    s.clock = Clock(60);
    s.per_frame = vec![Some((1, 0)); 3];
    spill_some(&mut s, &[true, true, true]);
    s.run(3_000);
    let twin = s.builders[1].clone();
    let k = s.submitted[1].len();
    while s.submitted[1].len() <= k {
        let next = s.now / MS + 1;
        s.run(next);
    }
    let (real, stamp) = (s.submitted[1][k], s.submitted_at[1][k]);
    s.run(4_000);
    let (a, b) = fabricated_pair(&twin, stamp);
    let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(vec![a, b])));
    for i in 0..3 {
        let _ = s.nodes[i].receive(s.keys.key(1), Lane::Action, &bytes, HostTime(s.now));
    }
    s.run(6_000);
    for i in 0..3 {
        assert!(s.nodes[i].unlinked_forks > 0, "member {i}: the pair never reached intake as two branches");
        assert_eq!(s.voids(i).len(), 0, "member {i} voided entries for a pair under an unknown predecessor");
        assert!(serves(&s, i, real, stamp), "member {i} doesn't serve member 1's real entry at that seq");
    }
}

/// (@engine-architect's row on the High) The same just above the floor: members 0 and 1 (keep_s 1) pruned member 1's
/// entry at the floor, member 2 (keep_s 30) holds it. A pair at the floor's next seq under a predecessor that isn't
/// the floor entry is no fork at any of them: the voids are equal (none), the real entry stays served.
#[test]
fn a_pair_just_above_the_floor_under_a_predecessor_that_isn_t_the_floor_entry_is_no_fork() {
    let mut s = Sim::with(3, 9202, |c| c.keep_s = 1.0);
    s.nodes[2].set_keep_for_test(30.0, usize::MAX);
    s.clock = Clock(60);
    s.per_frame = vec![Some((1, 0)); 3];
    spill_some(&mut s, &[true, true, true]);
    s.run(1_000);
    let every = s.every_ms[1];
    (s.per_frame[1], s.every_ms[1]) = (None, 0);
    s.run(1_500);
    let twin = s.builders[1].clone();
    let k = s.submitted[1].len();
    (s.per_frame[1], s.every_ms[1]) = (Some((1, 0)), every);
    while s.submitted[1].len() <= k {
        let next = s.now / MS + 1;
        s.run(next);
    }
    (s.per_frame[1], s.every_ms[1]) = (None, 0);
    let (real, stamp) = (s.submitted[1][k], s.submitted_at[1][k]);
    s.run(2_250);
    let (a, b) = fabricated_pair(&twin, stamp);
    let key = pe_log::ChainKey { author: s.keys.key(1), chain: a.entry.chain };
    for i in 0..2 {
        assert_eq!(
            s.nodes[i].chain_floor(&key) + 1,
            a.entry.seq,
            "member {i}'s floor isn't the pair's predecessor seq"
        );
    }
    let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(vec![a, b])));
    for i in 0..3 {
        let _ = s.nodes[i].receive(s.keys.key(1), Lane::Action, &bytes, HostTime(s.now));
    }
    s.run(4_000);
    for i in 0..3 {
        assert!(s.nodes[i].unlinked_forks > 0, "member {i}: the pair never reached intake as two branches");
        assert_eq!(s.voids(i).len(), 0, "member {i} voided entries for a pair under another predecessor");
        assert!(serves(&s, i, real, stamp), "member {i} doesn't serve member 1's real entry");
    }
}

/// (@neon-reviewer's High on the landed trim, cb1af1a86) A fork found past the refork cut-off is raised and forwarded
/// once per member, not again each time a copy comes back. n = 3 (seed 731): a twin of idle member 2's chain signs A at
/// seq 1, handed to node 0 at 1 s; 63 s later (past the 60 s window, and a silent chain's head is never pruned, so the
/// floor stays below it) the twin signs a variant B of seq 1, handed to node 0. Over the next 10 s every member records
/// one equivocation and forwards the pair once. Red before: each member dropped B and forwarded the pair, so B came
/// back from every peer, was taken in again as new, and was raised and forwarded again, without end (node 0: 2,631
/// equivocations and 5,262 entries forwarded in the 10 s [V]).
#[test]
fn a_past_cutoff_fork_is_raised_and_forwarded_once_per_member() {
    let mut s = Sim::new(3, 731);
    s.every_ms[2] = 0;
    s.run(1_000);
    let k1 = s.keys.key(1);
    let k2 = s.keys.key(2);
    let b = s.builders[2].clone();
    let present = s.clock.frame_at(HostTime(s.now)).unwrap();
    let a = b.clone().next(Class::Input, present, Bytes::from(vec![1u8; 8]));
    let give = |s: &mut Sim, e: &SignedEntry| {
        let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(vec![e.clone()])));
        s.nodes[0].receive(k1, Lane::Action, &bytes, HostTime(s.now)).expect("taken");
    };
    give(&mut s, &a);
    s.run(64_000);
    let late = s.clock.frame_at(HostTime(s.now)).unwrap();
    let bv = b.clone().next(Class::Input, late, Bytes::from(vec![2u8; 8]));
    assert_ne!(a.id(), bv.id());
    let before: Vec<u64> = s.nodes.iter().map(|n| n.forks_forwarded).collect();
    let eq_before: Vec<usize> = (0..3).map(|i| equivocations(&s, i, k2)).collect();
    give(&mut s, &bv);
    s.run(74_000);
    for i in 0..3 {
        let eq = equivocations(&s, i, k2) - eq_before[i];
        let fwd = s.nodes[i].forks_forwarded - before[i];
        eprintln!("node {i}: {eq} equivocation(s), {fwd} entries forwarded in 10 s");
        assert_eq!(eq, 1, "node {i} raised the past-cutoff fork more than once");
        assert_eq!(fwd, 2, "node {i} forwarded the pair more than once");
    }
    // The pair did come back: the honest members dropped the returning branch at the remembered place, before any
    // check. (Node 2, whose key the twin signs with, holds B as its chain's head; before remembered places stopped the
    // by-id ask for it (`take_progress`, @fable-reviewer) nodes 0 and 1 asked for B on each of its Progress reports and
    // dropped it, about 100 copies each in the 10 s [V]. Now a copy or two.)
    let dropped: Vec<u64> = s.nodes.iter().map(|n| n.past_fork_copies()).collect();
    eprintln!("returning branches dropped per node: {dropped:?}");
    assert!(dropped[0] >= 1 && dropped[1] >= 1, "no branch came back");
    // (@fable-reviewer) A copy that waited in the author's deferred queue, admitted after the place was remembered, is
    // dropped there too (the queue inserts without the intake), and raises nothing.
    let eq0 = equivocations(&s, 0, k2);
    s.nodes[0].defer_for_test(bv.clone(), k1, HostTime(s.now));
    let t = s.now / MS + 500;
    s.run(t);
    assert_eq!(s.nodes[0].past_fork_copies(), dropped[0] + 1, "the deferred copy wasn't dropped at the place");
    assert_eq!(equivocations(&s, 0, k2), eq0, "the deferred copy raised the fork again");
}

fn equivocations(s: &Sim, i: usize, who: MemberKey) -> usize {
    s.events[i].iter().filter(|e| matches!(e, AgreeEvent::Equivocation { author, .. } if *author == who)).count()
}

/// The kept-GovOp window of the trim's Medium (n = 3, seed 9191, keep_s 1 s, an entry a frame): member 0 kicks member 2
/// (G), and the run stops once G is below member 1's kept frame and G's next seq isn't pruned yet. With it, a twin of
/// member 0's chain from just before G, and G's chain key.
fn kept_govop_window() -> (Sim, SignedEntry, pe_seams::test_util::EntryBuilder, Frame, pe_log::ChainKey) {
    use pe_seams::{EntrySource, Remove, RemoveReason};
    let mut s = Sim::with(3, 9191, |c| c.keep_s = 1.0);
    s.clock = Clock(60);
    s.per_frame = vec![Some((1, 0)); 3];
    spill_some(&mut s, &[true, true, true]);
    s.run(1_000);
    let twin = s.builders[0].clone();
    let at = s.clock.frame_at(HostTime(s.now)).unwrap();
    let payload = Remove { key: s.keys.key(2), reason: RemoveReason::Admin }.encode();
    let unsigned = s.builders[0].next_unsigned(Class::Protocol, at, payload);
    let g = s.nodes[0].submit(unsigned).expect("own kick refused");
    assert!(g.entry.seq > 1, "G is member 0's first entry");
    s.submitted[0].push(g.id());
    s.submitted_at[0].push(at);
    let key = pe_log::ChainKey { author: s.keys.key(0), chain: g.entry.chain };
    // Until G is below member 1's kept frame (spilled, and kept there as a GovOp).
    let start = s.now / MS;
    while s.nodes[1].kept_from() <= g.entry.stamp && s.now / MS < start + 1_800 {
        let next = s.now / MS + 1;
        s.run(next);
    }
    assert!(s.nodes[1].kept_from() > g.entry.stamp, "G isn't below member 1's kept frame");
    assert!(s.nodes[1].chain_floor(&key) < g.entry.seq, "G's next seq is already pruned: no window");
    (s, g, twin, at, key)
}

/// Run until chain `key`'s seq past `seq` is pruned at member 1.
fn until_pruned_past(s: &mut Sim, key: &pe_log::ChainKey, seq: u64) {
    let start = s.now / MS;
    while s.nodes[1].chain_floor(key) <= seq && s.now / MS < start + 8_000 {
        let next = s.now / MS + 50;
        s.run(next);
    }
    assert!(s.nodes[1].chain_floor(key) > seq, "the next seq wasn't pruned");
}

/// (@neon-reviewer's Medium on the landed trim, cb1af1a86) An entry with a made-up predecessor at a kept GovOp's seq,
/// taken in after the GovOp went to the spill and before the next seq did, never keeps the GovOp off its linked path.
/// In [`kept_govop_window`], a twin of member 0's chain signs X at G's seq with a made-up predecessor, handed to the
/// second member. When G's next seq is pruned, G is still on that member's linked path and X is gone. Red before: X
/// stayed beside G for good, and the walk from the head into the pruned next seq left G off its path (out of the fold
/// at its next rebuild).
#[test]
fn a_made_up_branch_at_a_kept_govop_s_seq_never_takes_it_off_its_path() {
    let (mut s, g, twin, at, key) = kept_govop_window();
    let mut t = twin.clone();
    let mut u = t.next_unsigned(Class::Input, at, Bytes::from(vec![9u8; 8]));
    assert_eq!(u.seq, g.entry.seq);
    u.prev = Some(EntryRef(pe_seams::Hash([7; 32])));
    let x = t.sign(u);
    let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(vec![x.clone()])));
    let _ = s.nodes[1].receive(s.keys.key(0), Lane::Action, &bytes, HostTime(s.now));
    until_pruned_past(&mut s, &key, g.entry.seq);
    let dropped = s.nodes[1].kept_place_copies();
    eprintln!("member 1 holds X: {}; dropped at the kept place: {dropped}", s.nodes[1].holds_entry(&key, &x.id()));
    assert!(s.nodes[1].is_on_linked_path(&g), "the kept GovOp left its linked path");
    assert!(!s.nodes[1].holds_entry(&key, &x.id()), "the made-up branch is still held beside G");
    assert_eq!(dropped, 1, "X wasn't dropped at the kept place");
}

/// (@fable-reviewer's and @neon-reviewer's path on the Medium's fix) The same made-up branch X, but one that waited in
/// its author's deferred queue (over its budget when it arrived) and is admitted after G went to the spill: the queue
/// inserts without the intake's checks. It is dropped at admission, G stays on its path, and the floor-pass backstop
/// would remove it as well. Red with both taken out: X beside G, G off its path.
#[test]
fn a_made_up_branch_admitted_from_the_deferred_queue_never_takes_a_kept_govop_off_its_path() {
    let (mut s, g, twin, at, key) = kept_govop_window();
    let mut t = twin.clone();
    let mut u = t.next_unsigned(Class::Input, at, Bytes::from(vec![6u8; 8]));
    u.prev = Some(EntryRef(pe_seams::Hash([5; 32])));
    let x = t.sign(u);
    let k0 = s.keys.key(0);
    s.nodes[1].defer_for_test(x.clone(), k0, HostTime(s.now));
    until_pruned_past(&mut s, &key, g.entry.seq);
    eprintln!(
        "member 1 holds X: {}; dropped at the kept place: {}",
        s.nodes[1].holds_entry(&key, &x.id()),
        s.nodes[1].kept_place_copies()
    );
    assert!(s.nodes[1].is_on_linked_path(&g), "the kept GovOp left its linked path");
    assert!(!s.nodes[1].holds_entry(&key, &x.id()), "the deferred made-up branch is still held beside G");
    // It left the queue and was dropped at the kept place, not left waiting (@fable-reviewer).
    assert_eq!(s.nodes[1].kept_place_copies(), 1, "X wasn't admitted and dropped at the kept place");
}

/// (@engine-architect's Low on the Medium's fix) A real fork at a kept GovOp's seq, a branch under G's own predecessor
/// arriving after G went to the spill, is still raised on the member that receives it, and dropped; G stays on its path.
/// (Raised once by the fork rule; each peer's forwarded pair arriving after the floor passed the seq may raise it once
/// more, as below-the-floor proof.) Red before (at the Medium's fix, 05a4b0ba2): the kept place dropped it unraised, so members' equivocation
/// notices differed by when the branch reached them.
#[test]
fn a_real_fork_at_a_kept_govop_s_seq_is_raised_once_and_dropped() {
    let (mut s, g, twin, at, key) = kept_govop_window();
    let mut t = twin.clone();
    let u = t.next_unsigned(Class::Input, at, Bytes::from(vec![8u8; 8]));
    assert_eq!((u.seq, u.prev), (g.entry.seq, g.entry.prev));
    let y = t.sign(u);
    let k0 = s.keys.key(0);
    let before = equivocations(&s, 1, k0);
    let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(vec![y.clone()])));
    let _ = s.nodes[1].receive(k0, Lane::Action, &bytes, HostTime(s.now));
    until_pruned_past(&mut s, &key, g.entry.seq);
    // The branch again, as a peer's forward would bring it: dropped, not raised again.
    let _ = s.nodes[1].receive(k0, Lane::Action, &bytes, HostTime(s.now));
    let t2 = s.now / MS + 200;
    s.run(t2);
    let raised = equivocations(&s, 1, k0) - before;
    eprintln!("member 1 raised {raised}; holds Y: {}", s.nodes[1].holds_entry(&key, &y.id()));
    // Raised on arrival (the fork rule); a peer's forwarded pair arriving after the floor passed the seq is its own
    // proof and is raised again there (`equivocation_below_floor`, not forwarded), at most once per peer's forward.
    assert!((1..=3).contains(&raised), "the real fork at the kept place was raised {raised} times");
    assert!(!s.nodes[1].holds_entry(&key, &y.id()), "the branch is still held beside G");
    assert!(s.nodes[1].is_on_linked_path(&g), "the kept GovOp left its linked path");
}

/// (@neon-reviewer) A range job reads one frame for each entry of a chain that speaks every two seconds, whatever it is asked
/// for first: from the chain's start; from seq 0, which no entry has; and with the first entries gone from the log on disk.
/// Red with the first missing seq kept until it is found: every frame in between is read, 48 a tick.
#[test]
fn a_range_job_doesn_t_look_for_what_can_t_come() {
    let ticks = |from_seq: u64, gone: bool| {
        // Longer than from one entry to the next: a chain's newest one stays in memory for good.
        let mut s = Sim::with(3, 9176, |c| c.keep_s = 5.0);
        s.clock = Clock(60);
        s.per_frame = vec![None; 3];
        s.every_ms = vec![2_000; 3];
        let nodes = std::mem::take(&mut s.nodes);
        s.nodes = nodes.into_iter().map(own_chain::with_log).collect();
        s.run(120_000);
        let key = pe_log::ChainKey { author: s.keys.key(2), chain: s.builders[2].chain() };
        let floor = s.nodes[0].chain_floor(&key);
        assert!(floor > 50, "member 2's chain is pruned only up to seq {floor} at member 0");
        if gone {
            // Whole segments, up to the first that has none below 30 s.
            s.nodes[0].let_go_for_test(Frame(30 * 60));
            assert!(pe_seams::EntrySource::entries_spilled(&s.nodes[0], Frame(5 * 60)).is_none(), "nothing went");
        }
        let (k1, clock, ask) = (s.keys.key(1), s.clock, range_ask(&s, 2, from_seq, 16));
        s.nodes[0].receive(k1, Lane::Protocol, &ask, HostTime(s.now)).unwrap();
        for t in 1..200i64 {
            let out = s.nodes[0].tick(HostTime(s.now + t * MS), &clock);
            let got: Vec<u64> = answered(&s, &out, 1, 2).iter().map(|e| e.entry.seq).collect();
            if !got.is_empty() {
                return (t, got);
            }
        }
        panic!("no answer from seq {from_seq}, gone {gone}");
    };
    let (whole, seqs) = ticks(1, false);
    assert_eq!(seqs, (1..=16).collect::<Vec<_>>());
    let (zero, from_zero) = ticks(0, false);
    assert_eq!(from_zero, seqs);
    let (late, rest) = ticks(1, true);
    assert!(rest.len() == 16 && rest[0] > 1 && rest.windows(2).all(|w| w[1] == w[0] + 1), "{rest:?}");
    assert!([whole, zero, late].iter().all(|t| *t <= 3), "ticks: whole {whole}, from 0 {zero}, partly gone {late}");
}

/// (@design-reviewer) A joiner's base names an entry of member 1's as its chain's head, which it doesn't hold yet. Two others
/// that member 1 signed at that seq come first. They are a fork past the cut-off, so neither is kept; the head itself is
/// still taken in when it comes, and the chain goes on from it. Red with every entry at that seq dropped from then on: the
/// head is never held.
#[test]
fn a_base_s_head_is_taken_in_after_a_fork_at_its_place() {
    let (keys, mut node, _) = lone_node(9177);
    let mut b = EntryBuilder::new(&keys, 1);
    let made: Vec<SignedEntry> =
        (1..=4u64).map(|i| b.next(Class::Input, Frame(i * 10), Bytes::from_static(b"made"))).collect();
    let mut twins = [b.clone(), b.clone()];
    let head = b.next(Class::Input, Frame(50), Bytes::from_static(b"the head"));
    let after = b.next(Class::Input, Frame(130), Bytes::from_static(b"after it"));
    let key = pe_log::ChainKey { author: keys.key(1), chain: b.chain() };
    let named = pe_seams::ChainHead { chain: key.chain, author: key.author, seq: 5, entry: head.id() };
    let table = keys.sorted_keys().into_iter().map(|k| (k, pe_seams::ROLE_ADMIN));
    let table = pe_seams::GovTable::of_rights(Frame(0), table);
    let clock = Clock(60);
    let at = |ms: i64| HostTime(ms * MS);
    let _ = node.tick(at(2_500), &clock);
    node.rebase(crate::JoinBase { frame: Frame(100), table, heads: vec![named] });
    let give = |node: &mut Node, es: Vec<SignedEntry>, ms: i64| {
        let bytes = crate::codec::encode(&crate::codec::Wire::Entries(es));
        node.receive(keys.key(1), Lane::Action, &bytes, at(ms)).expect("taken in");
        let _ = node.tick(at(ms + 10), &clock);
    };
    give(&mut node, vec![made[3].clone()], 2_520);
    let odd: Vec<SignedEntry> = (twins.iter_mut().zip([b"one", b"two"]))
        .map(|(t, what)| t.next(Class::Input, Frame(50), Bytes::from_static(what)))
        .collect();
    give(&mut node, odd.clone(), 2_540);
    assert!(odd.iter().all(|e| !node.holds_entry(&key, &e.id())), "past the cut-off neither is kept");
    let told = Agreement::events(&mut node);
    assert!(
        told.iter().any(|e| matches!(e, AgreeEvent::Equivocation { seq: 5, .. })),
        "the row needs the fork: {told:?}"
    );
    give(&mut node, vec![head.clone(), after.clone()], 2_560);
    assert!(node.holds_entry(&key, &head.id()), "the base's head is held");
    assert_eq!(node.linked_seq(&key), 6);
    give(&mut node, vec![odd[0].clone()], 2_580);
    assert!(!node.holds_entry(&key, &odd[0].id()), "and the others stay out");
}
