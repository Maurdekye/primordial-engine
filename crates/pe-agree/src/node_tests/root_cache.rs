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
