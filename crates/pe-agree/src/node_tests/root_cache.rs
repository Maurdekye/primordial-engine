//! The root cache (`entries_for_cut` above the final cut): built once per cut and kept while nothing it was built
//! from moves. At two players with nothing final for minutes (a 5-minute absence, v0.1.3), it used to be rebuilt on
//! every inserted entry, over the whole unconfirmed span, so pe-replica's walk of a far cut read about a frame a tick
//! and finality never came back (diverge-eng's c9 run, 2026-12-04). Whatever it answers equals a fresh build.

use super::*;

/// `entries_for_cut` for every frame from member `i`'s final frame to the cut's, as ids.
fn answers(s: &Sim, i: usize, cut: &Cut) -> Vec<Option<Vec<EntryRef>>> {
    let from = s.nodes[i].final_cut().map_or(0, |c| c.cut.at.frame.0);
    (from..cut.at.frame.0)
        .map(|f| s.nodes[i].entries_for_cut(cut, Frame(f)).map(|v| v.iter().map(|e| e.id()).collect()))
        .collect()
}

/// The same from a fresh build (the cache left as it was).
fn fresh(s: &Sim, i: usize, cut: &Cut) -> Vec<Option<Vec<EntryRef>>> {
    s.nodes[i].with_fresh_root_cache(|n| {
        let from = n.final_cut().map_or(0, |c| c.cut.at.frame.0);
        (from..cut.at.frame.0)
            .map(|f| n.entries_for_cut(cut, Frame(f)).map(|v| v.iter().map(|e| e.id()).collect()))
            .collect()
    })
}

/// Runs `s` a millisecond at a time until member `i` holds a block above its final cut whose entries it holds (the
/// highest such), and returns its cut. (The simulated driver votes as soon as a root is wanted, so `wants_roots` is
/// empty between ticks.)
fn next_wanted(s: &mut Sim, i: usize) -> Cut {
    let until = s.now + 3_000 * MS;
    loop {
        let fin = s.nodes[i].final_cut().map_or(0, |c| c.cut.at.height);
        let mut held: Vec<Cut> =
            (s.nodes[i].core().held_blocks().into_iter()).map(|(_, b)| b.cut).filter(|c| c.at.height > fin).collect();
        held.sort_by_key(|c| std::cmp::Reverse(c.at.height));
        if let Some(c) = held.into_iter().find(|c| answers(s, i, c).iter().all(Option::is_some)) {
            return c;
        }
        assert!(s.now < until, "member {i} held no block above its final cut for 3 s");
        let next = s.now / MS + 1;
        s.run(next);
    }
}

/// Member 0's own next entry, stamped at `stamp`, submitted directly (no tick, so no other cut is asked about).
fn submit_own(s: &mut Sim, stamp: Frame) -> EntryRef {
    let e = s.builders[0].next_unsigned(Class::Input, stamp, Bytes::from(vec![0u8; 8]));
    let id = s.nodes[0].submit(e).expect("own entry").id();
    s.submitted[0].push(id);
    id
}

/// RED (5-min absence, C): at n = 2, the cache built for a cut above the final cut survives later entries: this
/// member's own, stamped at its present, and the other member's, stamped below the cut, which the cut doesn't include.
/// Each answer still equals a fresh build.
#[test]
fn the_root_cache_survives_entries_inserted_after_it() {
    let mut s = Sim::new(2, 71);
    s.run(1_000);
    let cut = next_wanted(&mut s, 0);
    let before = answers(&s, 0, &cut);
    assert!(before.iter().all(Option::is_some), "the cut's entries are held");
    let built = s.nodes[0].root_cache_builds();
    let present = Clock(60).frame_at(HostTime(s.now)).unwrap();
    for k in 0..20 {
        if k % 4 == 3 {
            // Member 1's next entry, stamped below the cut (and below its chain's last stamp): not in the cut.
            let unsigned =
                s.builders[1].next_unsigned(Class::Input, Frame(cut.at.frame.0 - 2), Bytes::from(vec![1u8; 8]));
            let e = s.builders[1].sign(unsigned);
            let (id, chain) = (e.id(), pe_log::ChainKey { author: s.keys.key(1), chain: e.entry.chain });
            let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(vec![e])));
            let key = s.keys.key(1);
            s.nodes[0].receive(key, Lane::Action, &bytes, HostTime(s.now)).expect("member 1's entry taken in");
            assert!(s.nodes[0].holds_entry(&chain, &id), "entry {k}: member 1's entry isn't held");
        } else {
            submit_own(&mut s, Frame(present.0 + k));
        }
        assert_eq!(answers(&s, 0, &cut), before, "entry {k}: the cut's entries changed");
    }
    assert_eq!(fresh(&s, 0, &cut), before, "a fresh build differs");
    assert_eq!(s.nodes[0].root_cache_builds(), built, "the cache was rebuilt after entries the cut doesn't include");
}

/// A fork of an entry the cut includes (an equivocation: the same chain and seq, other bytes) changes nothing in the
/// cut's entries, cached or fresh.
#[test]
fn a_fork_of_an_entry_the_cut_includes_leaves_its_entries_as_they_were() {
    let mut s = Sim::new(2, 73);
    s.run(1_000);
    // Member 1's next entry is the one forked below.
    let mut twin = s.builders[1].clone();
    let forked_seq = s.submitted[1].len();
    let original = loop {
        if let Some(e) = s.submitted[1].get(forked_seq) {
            break *e;
        }
        assert!(s.now < 3_000 * MS, "member 1 submitted nothing");
        let next = s.now / MS + 1;
        s.run(next);
    };
    let cut = loop {
        let c = next_wanted(&mut s, 0);
        if answers(&s, 0, &c).iter().flatten().flatten().any(|e| *e == original) {
            break c;
        }
        assert!(s.now < 6_000 * MS, "no wanted cut includes member 1's entry");
        let next = s.now / MS + 5;
        s.run(next);
    };
    let before = answers(&s, 0, &cut);
    assert!(before.iter().flatten().flatten().any(|e| *e == original), "the cut includes the forked entry");
    let stamp = Clock(60).frame_at(HostTime(s.now)).unwrap();
    let unsigned = twin.next_unsigned(Class::Input, stamp, Bytes::from(vec![9u8; 8]));
    let fork = twin.sign(unsigned);
    assert_ne!(fork.id(), original, "a fork, not the same entry");
    let (id, chain) = (fork.id(), pe_log::ChainKey { author: s.keys.key(1), chain: fork.entry.chain });
    let bytes = Bytes::from(crate::codec::encode(&crate::codec::Wire::Entries(vec![fork])));
    let key = s.keys.key(1);
    s.nodes[0].receive(key, Lane::Action, &bytes, HostTime(s.now)).expect("the fork taken in");
    assert!(s.nodes[0].holds_entry(&chain, &id), "the fork isn't held, so the row checks nothing");
    assert_eq!(answers(&s, 0, &cut), before, "the fork changed the cut's entries");
    assert_eq!(fresh(&s, 0, &cut), before, "a fresh build differs after the fork");
}

/// The carrier (@fable-reviewer, @shader-lang): once a second block with the same cut is held under another parent,
/// the cut names no one block, so `entries_for_cut` answers `None`, as a fresh build does, not the cached set.
#[test]
fn a_second_block_with_the_cut_under_another_parent_answers_none_not_the_cache() {
    let mut s = Sim::new(4, 79);
    s.run(1_000);
    // A held block above member 0's final cut whose cut isn't the votable proposal's (that one is answered first),
    // with its entries held.
    let (id, block) = loop {
        let fin = s.nodes[0].final_cut().map_or(0, |c| c.cut.at.height);
        let votable = s.nodes[0].core().votable().map(|p| p.block.cut.clone());
        let found = s.nodes[0].core().held_blocks().into_iter().find(|(_, b)| {
            b.cut.at.height > fin
                && Some(&b.cut) != votable.as_ref()
                && answers(&s, 0, &b.cut).iter().all(Option::is_some)
        });
        if let Some(f) = found {
            break f;
        }
        assert!(s.now < 6_000 * MS, "no held block above the final cut besides the votable one");
        let next = s.now / MS + 1;
        s.run(next);
    };
    let cut = block.cut.clone();
    assert!(answers(&s, 0, &cut).iter().all(Option::is_some), "cached");
    let other = s.nodes[0].core().held_blocks().into_iter().map(|(i, _)| i).find(|i| *i != block.parent && *i != id);
    let parent = other.unwrap_or(crate::core::BlockId(Hash([7; 32])));
    s.nodes[0].core_mut().hold_copy_under(&id, parent);
    let after = answers(&s, 0, &cut);
    assert_eq!(after, fresh(&s, 0, &cut), "the cache answers what a fresh build doesn't");
    assert!(after.iter().all(Option::is_none), "a cut under two parents answers None: {:?}", after.first());
}

/// The final block moving rebuilds: the next cut asked about after a final cut is built afresh, and the old cut's
/// answers equal a fresh build's.
#[test]
fn the_final_block_moving_rebuilds_the_cache() {
    let mut s = Sim::new(2, 83);
    s.run(1_000);
    let cut = next_wanted(&mut s, 0);
    let _ = answers(&s, 0, &cut);
    let (built, fin) = (s.nodes[0].root_cache_builds(), s.nodes[0].final_cut().map(|c| c.cut.at));
    while s.nodes[0].final_cut().map(|c| c.cut.at) == fin {
        assert!(s.now < 6_000 * MS, "nothing went final");
        let next = s.now / MS + 1;
        s.run(next);
    }
    let newer = next_wanted(&mut s, 0);
    let _ = answers(&s, 0, &newer);
    assert!(s.nodes[0].root_cache_builds() > built, "not rebuilt after the final block moved");
    assert_eq!(answers(&s, 0, &newer), fresh(&s, 0, &newer));
    assert_eq!(answers(&s, 0, &cut), fresh(&s, 0, &cut), "the older cut's answers differ from a fresh build");
}

/// Every cached answer equals a fresh build's, checked at each member every 5 ms through pipelines, view changes
/// that abandon cuts, and blocks arriving before their parents (the seeds of
/// `rooted_cuts_match_through_pipelines_abandoned_cuts_and_orphans`).
#[test]
fn the_cached_answers_equal_fresh_builds_through_abandoned_cuts_and_orphans() {
    let mut checked = 0u64;
    for seed in 1..=4u64 {
        let mut s = Sim::new(4, 400 + seed);
        s.delay[1] = (2, 180);
        s.stamp_lag[3] = 4;
        let start = 900 + 37 * seed as i64;
        s.partition = Some(((seed % 4) as usize, start, start + 500));
        while s.now < 3_000 * MS {
            let next = s.now / MS + 1;
            s.run(next);
            if next % 5 != 0 {
                continue;
            }
            for i in 0..4 {
                let Some(cut) = s.nodes[i].root_cache_cut() else { continue };
                assert_eq!(answers(&s, i, &cut), fresh(&s, i, &cut), "seed {seed}, member {i}, cut {:?}", cut.at);
                checked += 1;
            }
        }
    }
    assert!(checked > 500, "only {checked} checks");
}

// The fold's per-block memo (v0.1.3, the on-time pump ticks after a 5-min return): `entries_for_cut`, the candidate
// check and the leader's reconfiguring-cut check share one fold over the blocks above the final one, kept block by
// block, so a big block waiting there is judged once, whichever cut above it is asked about (@fable-reviewer's (a) and
// its widening). Whatever the memo answers equals a fresh fold.

/// What [`check_folds`] saw.
#[derive(Default, Debug)]
struct FoldStats {
    checks: u64,
    /// Folds that resumed from a kept block.
    resumed: u64,
    /// Folds that resumed above the block making a membership change effective (the change was in the kept prefix).
    resumed_over_change: u64,
    /// Folds that resumed below it (the change became effective in a judged block, after a kept prefix).
    resumed_into_change: u64,
    /// Folds that answered entries missing.
    missing: u64,
    /// Blocks judged, and blocks a fold with no memo would have judged.
    judged: u64,
    unmemoized: u64,
    /// Folds that dropped kept blocks above a fork point (a sibling or an abandoned branch asked about).
    truncations: u64,
    /// Of those, folds that kept blocks below the fork point and resumed there.
    truncated_resumes: u64,
}

impl FoldStats {
    fn add(&mut self, o: &FoldStats) {
        self.checks += o.checks;
        self.resumed += o.resumed;
        self.resumed_over_change += o.resumed_over_change;
        self.resumed_into_change += o.resumed_into_change;
        self.missing += o.missing;
        self.judged += o.judged;
        self.unmemoized += o.unmemoized;
        self.truncations += o.truncations;
        self.truncated_resumes += o.truncated_resumes;
    }
}

/// At member `i`, with the memo emptied first (the node's own folds have already covered its blocks, so nothing would
/// resume here), the fold over each held block above its final cut, lowest first, so children resume from their
/// parents: the memo's answer equals a fresh fold's, missing ids included, and a fold that misses entries keeps no
/// block from the first one missing on.
fn check_folds(s: &Sim, i: usize, st: &mut FoldStats) {
    s.nodes[i].clear_fold_memo();
    let cuts = s.nodes[i].fold_truncations();
    let fin = s.nodes[i].final_cut().map_or(0, |c| c.cut.at.height);
    let mut held: Vec<crate::core::Block> =
        s.nodes[i].core().held_blocks().into_iter().map(|(_, b)| b).filter(|b| b.cut.at.height > fin).collect();
    held.sort_by_key(|b| (b.cut.at.height, b.id()));
    for b in held {
        let Some(f) = s.nodes[i].fold_both(&b.cut) else { continue };
        assert_eq!(f.memo, f.fresh, "member {i}, cut {:?}: the memo's fold differs from a fresh one", b.cut.at);
        assert_eq!(
            f.memo_entries, f.fresh_entries,
            "member {i}, cut {:?}: the memo serves other entries than a fresh fold",
            b.cut.at
        );
        // Every fold resumes from the memo's last block in common with the ancestry, the fork point when it truncates
        // (a sibling or an abandoned branch), and judges exactly the blocks above it, not the whole ancestry again.
        if f.memo != Err(Vec::new()) {
            assert_eq!(
                f.judged as usize,
                f.len - f.prefix,
                "member {i}, cut {:?}: judged {} of {} with {} of the memo's {} blocks in common",
                b.cut.at,
                f.judged,
                f.len,
                f.prefix,
                f.had
            );
        }
        if f.prefix > 0 && f.prefix < f.had && f.prefix < f.len {
            st.truncated_resumes += 1;
        }
        st.checks += 1;
        st.judged += f.judged;
        st.unmemoized += f.len as u64;
        let kept_before = f.len - f.judged as usize;
        if f.judged > 0 && kept_before > 0 {
            st.resumed += 1;
            if let Ok(Some(e)) = &f.memo {
                if ((e.at.height - fin - 1) as usize) < kept_before {
                    st.resumed_over_change += 1;
                } else {
                    st.resumed_into_change += 1;
                }
            }
        }
        if let Err(m) = &f.memo
            && !m.is_empty()
        {
            st.missing += 1;
            assert!(f.kept < f.len, "member {i}, cut {:?}: a partly judged block was kept", b.cut.at);
        }
    }
    st.truncations += s.nodes[i].fold_truncations() - cuts;
}

/// Runs `s` to `until_ms`, checking the folds of members `who` every 5 ms.
fn run_checking(s: &mut Sim, who: &[usize], until_ms: i64, st: &mut FoldStats) {
    while s.now < until_ms * MS {
        let next = s.now / MS + 1;
        s.run(next);
        if next % 5 == 0 {
            for &i in who {
                check_folds(s, i, st);
            }
        }
    }
}

/// A Leave inside the kept prefix: member 2 of 3 leaves, and keeps signing entries after its Leave (by hand, one each
/// 25 ms for 1.2 s), which reach the others, so blocks above the Leave's carry them and judge them against the change
/// (void as `AfterLeave`; a fold resuming without the kept changes would serve them). The links are slow, so several
/// blocks wait above the final one.
#[test]
fn the_fold_memo_equals_a_fresh_fold_across_a_leave_in_a_kept_block() {
    let mut total = FoldStats::default();
    for seed in [601u64, 602] {
        let mut s = Sim::new(3, seed);
        s.delay = vec![(60, 140); 3];
        let mut st = FoldStats::default();
        run_checking(&mut s, &[0, 1], 1_500, &mut st);
        let present = s.clock.frame_at(HostTime(s.now)).unwrap();
        super::leave(&mut s, 2);
        let from = s.keys.key(2);
        for k in 0..48 {
            let at = s.clock.frame_at(HostTime(s.now)).unwrap().max(present);
            let late = s.builders[2].next(Class::Input, at, Bytes::from_static(b"after"));
            let bytes = crate::codec::encode(&crate::codec::Wire::Entries(vec![late]));
            for i in 0..2 {
                s.nodes[i].receive(from, Lane::Action, &bytes, HostTime(s.now)).expect("a signed entry, held");
            }
            run_checking(&mut s, &[0, 1], 1_500 + 25 * (k + 1), &mut st);
        }
        run_checking(&mut s, &[0, 1], 6_000, &mut st);
        eprintln!("seed {seed}: {st:?}");
        for i in 0..2 {
            assert_eq!(s.nodes[i].epoch(), 1, "seed {seed}: member {i} didn't reach epoch 1");
        }
        total.add(&st);
    }
    assert!(total.checks > 500, "only {} checks", total.checks);
    assert!(total.resumed_over_change > 0, "no fold resumed above the Leave's block: {total:?}");
    // The checker empties the memo before each pass, so each fold here judges about one block; what the memo saves a
    // tick is a_block_above_the_final_one_is_judged_once_whichever_cut_is_asked's.
    assert!(total.judged < total.unmemoized, "no fold resumed: {total:?}");
    eprintln!("totals: {total:?}");
}

/// A silence tally that reaches quorum across blocks: member 3 of 4 goes down at 1 s, and members 0, 1 and 2 sign
/// `Remove{3, Silent}` by hand, `gap` ms apart from 1.5 s (before their own drivers would, at 4 s), so the votes land in
/// different blocks: the first ones kept when the one reaching quorum is judged (a fold resuming from the epoch's base
/// tally would miss them).
#[test]
fn the_fold_memo_equals_a_fresh_fold_across_a_silence_tally_over_two_blocks() {
    let mut total = FoldStats::default();
    for (seed, gap) in [(611u64, 150i64), (612, 250), (613, 350), (614, 200)] {
        let mut s = Sim::with(4, seed, |c| c.silence_s = 3.0);
        s.drive_protocol = true;
        s.delay = vec![(60, 140); 4];
        s.down_from[3] = 1_000;
        let mut st = FoldStats::default();
        run_checking(&mut s, &[0, 1, 2], 1_500, &mut st);
        for i in 0..3 {
            let p = s.clock.frame_at(HostTime(s.now)).unwrap();
            let payload = pe_seams::Remove { key: s.keys.key(3), reason: pe_seams::RemoveReason::Silent }.encode();
            let e = s.builders[i].next_unsigned(Class::Protocol, p, payload);
            let e = s.nodes[i].submit(e).expect("own Remove refused");
            s.submitted[i].push(e.id());
            s.submitted_at[i].push(p);
            run_checking(&mut s, &[0, 1, 2], 1_500 + gap * (i as i64 + 1), &mut st);
        }
        run_checking(&mut s, &[0, 1, 2], 8_000, &mut st);
        eprintln!("seed {seed}: {st:?}");
        for i in 0..3 {
            assert_eq!(s.nodes[i].epoch(), 1, "seed {seed}: member {i} didn't remove the silent member");
        }
        total.add(&st);
    }
    assert!(total.checks > 500, "only {} checks", total.checks);
    assert!(total.resumed_over_change > 0, "no fold resumed above the tally's block: {total:?}");
    assert!(total.resumed_into_change > 0, "no fold resumed below the tally's block: {total:?}");
    eprintln!("totals: {total:?}");
}

/// Missing entries: a member partitioned for half a second, and slow directions (3 to 0, 2 to 1, 0 to 2: 250-300 ms
/// more), so a leader's proposal reaches a member before an entry it names that comes the slow way.
/// The memo never keeps a partly judged block, its missing ids equal a fresh fold's, and once the entries arrive its
/// answers equal a fresh fold's again.
#[test]
fn the_fold_memo_never_keeps_a_block_with_a_missing_entry() {
    let mut total = FoldStats::default();
    for seed in 1..=4u64 {
        let mut s = Sim::new(4, 620 + seed);
        s.delay[1] = (2, 180);
        s.stamp_lag[3] = 4;
        let start = 900 + 37 * seed as i64;
        s.partition = Some(((seed % 4) as usize, start, start + 500));
        s.slow_link = Some((3, 0, 250, 50));
        s.slow_links = vec![(2, 1, 250, 50), (0, 2, 250, 50)];
        let mut st = FoldStats::default();
        run_checking(&mut s, &[0, 1, 2, 3], 3_000, &mut st);
        eprintln!("seed {seed}: {st:?}");
        total.add(&st);
    }
    assert!(total.checks > 500, "only {} checks", total.checks);
    assert!(total.missing > 0, "no fold missed an entry: {total:?}");
    assert!(total.resumed > 0, "no fold resumed: {total:?}");
    assert!(total.truncated_resumes > 0, "no fold truncated the memo above a fork point and resumed there: {total:?}");
    eprintln!("totals: {total:?}");
}

/// The grid's rate is part of what the fold reads (`silence_frames`): a rate change empties the memo, and the next
/// fold judges every block again; with the rate unchanged, it judges none.
#[test]
fn a_rate_change_empties_the_fold_memo() {
    let mut s = Sim::new(3, 631);
    s.delay = vec![(60, 140); 3];
    s.run(1_000);
    let cut = next_wanted(&mut s, 0);
    let f = s.nodes[0].fold_both(&cut).expect("an ancestry");
    assert!(f.len > 0 && f.memo.is_ok(), "{f:?}");
    let again = s.nodes[0].fold_both(&cut).unwrap();
    assert_eq!(again.judged, 0, "the same rate: judged again");
    s.nodes[0].set_rate_hz(120);
    let at_120 = s.nodes[0].fold_both(&cut).unwrap();
    assert_eq!(at_120.judged as usize, at_120.len, "a rate change: not judged afresh");
    assert_eq!(at_120.memo, at_120.fresh);
    s.nodes[0].set_rate_hz(60);
    assert_eq!(s.nodes[0].fold_both(&cut).unwrap().judged as usize, at_120.len, "back to 60: not judged afresh");
}

/// A block above the final one is judged once: with two or more blocks held in a line above the final one, once the
/// highest has been folded, 20 more folds and `entries_for_cut` reads of any of them judge nothing.
#[test]
fn a_block_above_the_final_one_is_judged_once_whichever_cut_is_asked() {
    let mut s = Sim::new(3, 641);
    s.delay = vec![(60, 140); 3];
    s.run(1_000);
    let line = loop {
        let fin = s.nodes[0].final_cut().map_or(0, |c| c.cut.at.height);
        let held: std::collections::BTreeMap<crate::core::BlockId, crate::core::Block> =
            s.nodes[0].core().held_blocks().into_iter().filter(|(_, b)| b.cut.at.height > fin).collect();
        let top = held
            .values()
            .filter(|b| s.nodes[0].fold_both(&b.cut).is_some_and(|f| f.memo.is_ok()))
            .max_by_key(|b| b.cut.at.height)
            .cloned();
        // The top block and its held ancestors above the final one.
        let mut line = Vec::new();
        let mut at = top;
        while let Some(b) = at {
            at = held.get(&b.parent).cloned();
            line.push(b);
        }
        if line.len() >= 2 {
            break line;
        }
        assert!(s.now < 6_000 * MS, "never two blocks in a line above the final one");
        let next = s.now / MS + 1;
        s.run(next);
    };
    let _ = s.nodes[0].fold_both(&line[0].cut);
    let before = s.nodes[0].fold_blocks_judged();
    for k in 0..20 {
        let b = &line[k % line.len()];
        let f = s.nodes[0].fold_both(&b.cut).unwrap();
        assert_eq!(f.memo, f.fresh);
        let _ = s.nodes[0].entries_for_cut(&b.cut, Frame(b.cut.at.frame.0.saturating_sub(1)));
    }
    assert_eq!(s.nodes[0].fold_blocks_judged(), before, "a block above the final one was judged again");
}
