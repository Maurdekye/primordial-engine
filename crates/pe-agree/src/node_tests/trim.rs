//! The trim (pe-log's in-memory chains, world-chunks' log-trim design, agreement.md 5): linked entries leave memory once
//! they're on disk, and what is asked of them below a chain's floor is answered as before.

use super::*;
use pe_seams::SignedEntry;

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
    // Member 2 stops authoring for 4 s (4 x keep_s), connected throughout.
    s.per_frame[2] = None;
    let before = s.final_frame(0);
    s.run(5_000);
    let during = s.final_frame(0);
    assert!(
        during.0 > before.0 + 120,
        "member 0's settled frame stood still while member 2 was silent: {before:?} -> {during:?}"
    );
    let k = s.submitted[2].len();
    s.per_frame[2] = Some((1, 0));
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

/// (The trim; @engine-architect's High on draft 1) Past a head below a chain's floor, `entries_past` reports one item at
/// a stamp at or below every pruned entry's from that seq on, so an import errs toward lacking.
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
    let past = crate::node::past_by_chain(&log, &[head], Frame(700), |_| true);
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
/// its kept frame. Under F6 nothing is final, so `final_bytes` never grows and the byte cap never trims [V: node.rs only
/// resets or lowers it]: a member with a tiny `keep_bytes` refolds a copy inside the window like the others. Should the
/// byte cap come back, its member cuts off at its kept frame (`past_refork_cutoff`), the known split the ladder cures.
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
    let table = Agreement::present_roles(&s.nodes[0]);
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
