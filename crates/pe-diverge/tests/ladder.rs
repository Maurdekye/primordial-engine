//! divergence.md 12, on seams S2 v1.2, against a mock replica (a real nibble trie) and an in-process network.

mod common;

use common::{Lie, Net, key, obj, oid, spread};
use pe_diverge::msg::{self, Msg};
use pe_diverge::{Action, Config, CvState, FaultBundle, Join};
use pe_seams::{
    CutRef, DivergeEvent, FinalCut, Frame, Hash, ImportError, LeafKey, LineId, MemberKey, ObjectId, Replica, Rung,
    SelfTest, SignedEntry, SimRate,
};
use std::collections::BTreeSet;
use std::time::Duration;

const VICTIM: usize = 2;

fn cv_frame(net: &Net, i: usize) -> u64 {
    net.peers[i].d.verified_cut().unwrap().0.frame.0
}

fn bundles(net: &Net, i: usize) -> Vec<pe_diverge::FaultBundle> {
    net.peers[i]
        .actions
        .iter()
        .filter_map(|a| match a {
            Action::WriteBundle(b) => Some((**b).clone()),
            _ => None,
        })
        .collect()
}

/// Run until `Cv` is set, then damage the saved state at `Cv` with stale caches, so rung 1's replay cannot cure it.
fn damage_cv(net: &mut Net, objects: &[u128]) -> u64 {
    net.run(20);
    let cv = cv_frame(net, VICTIM);
    for n in objects {
        net.peers[VICTIM].r.corrupt(*n, cv, false);
    }
    cv
}

#[test]
fn a_clean_run_never_diverges() {
    let mut net = Net::new(3, 40, &[]);
    net.run(300);
    for p in &net.peers {
        let c = p.d.counters();
        assert_eq!(c.diverged, 0);
        assert!(c.cuts_matched >= 35, "{c:?}");
    }
    assert!(net.converged());
}

#[test]
fn a_transient_fault_is_cured_by_rung_1() {
    let mut net = Net::new(3, 40, &[]);
    net.run(20);
    let at = net.peers[VICTIM].r.now;
    net.peers[VICTIM].r.corrupt(5, at, true);
    net.run(40);
    let c = net.peers[VICTIM].d.counters().clone();
    assert_eq!(c.diverged, 1);
    assert_eq!(c.cured_by_rung[0], 1, "{c:?}");
    assert_eq!(c.bundles_written, 0, "rung 1 writes no bundle");
    assert!(net.converged());
}

#[test]
fn rung_1_waits_for_a_replay_that_takes_several_ticks() {
    // S2 v1.1: the replica replays within a budget and answers Pending meanwhile; the ladder asks again each tick.
    let mut net = Net::new(3, 40, &[]);
    net.peers[VICTIM].r.pending_frames = 12;
    net.run(20);
    let at = net.peers[VICTIM].r.now;
    net.peers[VICTIM].r.corrupt(5, at, true);
    net.run(60);
    let c = net.peers[VICTIM].d.counters().clone();
    assert_eq!(c.cured_by_rung[0], 1, "{c:?}");
    assert_eq!(c.rung_failures, 0, "Pending is never a failure: {c:?}");
    assert!(net.converged());
}

#[test]
fn a_persistent_fault_is_cured_by_rung_2_fetching_only_what_differs() {
    let mut net = Net::new(3, 40, &[]);
    damage_cv(&mut net, &[5]);
    net.run(40);
    let c = net.peers[VICTIM].d.counters().clone();
    assert_eq!(c.diverged, 1, "{c:?}");
    assert_eq!(c.cured_by_rung[1], 1, "{c:?}");
    assert_eq!(c.bundles_written, 1);
    // The one object's record, and the name its row references (an inline blob, phase 3b).
    let name = common::name_of(spread(5)).len() as u64;
    assert!(c.repair_bytes <= 16 + name, "fetched {} bytes for one object", c.repair_bytes);
    let b = bundles(&net, VICTIM).pop().unwrap();
    assert_eq!(b.differing, vec![obj(5)]);
    assert_eq!(b.rung, 2);
    assert!(net.converged());
}

#[test]
fn a_rung_2_bundle_carries_cv_s_whole_state_for_offline_replay() {
    // divergence.md 6: the bundle imports into an empty replica. The state is captured before the import moves Cv
    // past it, so it is the old Cv's: its cut, its root, the world's rate, and a record for every leaf.
    let mut net = Net::new(3, 40, &[]);
    let cv = damage_cv(&mut net, &[5]);
    let (cv_cut, cv_root) = net.peers[VICTIM].d.verified_cut().unwrap();
    net.run(40);
    assert_eq!(net.peers[VICTIM].d.counters().cured_by_rung[1], 1);
    assert_eq!(net.peers[VICTIM].d.counters().evidence_skipped, 0);
    let b = bundles(&net, VICTIM).pop().unwrap();
    assert_eq!(FaultBundle::decode(&b.encode().unwrap()), Ok(b.clone()), "the bundle round-trips with its state");
    let s = CvState::decode(&b.state_at_cv).expect("the state decodes");
    assert_eq!((s.cv.at, s.root, s.rate_hz), (cv_cut, cv_root, 60));
    assert_eq!(s.cv.at.frame.0, cv);
    // One `Cv` in the bundle: the one the repair started from, not the cut its cure moved `Cv` to (Low 1).
    assert_eq!(b.cv, Some((s.cv.at, s.root)));
    let st = &net.peers[0].r.states[&cv];
    let want = 1 + st.tables.len() + st.objs.len(); // the config, the tables, the objects; physics is the image
    assert_eq!(s.records.len(), want);
    assert_eq!(s.records[0].key, LeafKey::Config);
    assert!(s.records.iter().any(|r| r.key == obj(5)));
    assert!(s.records.iter().all(|r| !r.proof.is_empty()), "each record carries its proof");
    assert_eq!(s.physics.as_ref().map(|p| p.frame), Some(Frame(cv)));
    assert!(b.entries.is_empty(), "no entries were given");
}

/// The bundle's entries, decoded, as (stamp, n).
fn bundle_entries(b: &FaultBundle) -> Vec<(u64, u8)> {
    b.entries
        .iter()
        .map(|e| {
            let e = SignedEntry::decode(e).expect("an entry decodes");
            (e.entry.stamp.0, e.entry.author.0[0])
        })
        .collect()
}

#[test]
fn a_bundle_carries_exactly_the_entries_stamped_from_cv_to_the_cut_in_order() {
    // @design-reviewer on 7d4ae387: entries stamped in [Cv, C), in the source's agreed order; none below Cv, none
    // from C up.
    let mut net = Net::new(3, 40, &[]);
    let cv = damage_cv(&mut net, &[5]);
    let src = &mut net.peers[VICTIM].src;
    for (f, n) in [(cv - 1, 1), (cv, 2), (cv, 3), (cv + 5, 4), (cv + 400, 5)] {
        src.entries.entry(f).or_default().push(common::entry(f, n));
    }
    net.run(40);
    let b = bundles(&net, VICTIM).pop().unwrap();
    assert!(b.cut.frame.0 > cv + 5 && b.cut.frame.0 < cv + 400, "{:?}", b.cut);
    assert_eq!(bundle_entries(&b), vec![(cv, 2), (cv, 3), (cv + 5, 4)]);
}

#[test]
fn entries_extend_to_a_newer_cut_without_duplicates() {
    // Every source silent past W_fg: rung-2 repairs are overtaken and restart at newer cuts. The entries extend to
    // each, every frame once.
    let mut net = Net::new(3, 40, &[]);
    let cv = damage_cv(&mut net, &[5]);
    net.peers[0].silent = true;
    net.peers[1].silent = true;
    for f in cv..cv + 500 {
        net.peers[VICTIM].src.entries.insert(f, vec![common::entry(f, (f % 200) as u8)]);
    }
    for i in 0..300 {
        if i == 180 {
            net.peers[0].silent = false;
            net.peers[1].silent = false;
        }
        net.step();
    }
    let p = &net.peers[VICTIM];
    let starts = p.events.iter().filter(|e| matches!(e, DivergeEvent::RungStarted { rung: Rung(2), .. })).count();
    assert!(starts >= 2, "the repair restarted at a newer cut: {starts} rung-2 starts");
    let b = bundles(&net, VICTIM).pop().unwrap();
    let got: Vec<u64> = bundle_entries(&b).iter().map(|e| e.0).collect();
    assert_eq!(got, (cv..b.cut.frame.0).collect::<Vec<_>>(), "every frame from Cv to the cut, once");
}

#[test]
fn an_entry_frame_no_longer_kept_leaves_the_evidence_out_counted_once() {
    // S3 trimmed past Cv: the entries from Cv cannot all be had, so the bundle goes without evidence, and the
    // omission is counted once for this Cv, however often rung 2 starts.
    let mut net = Net::with_config(3, 40, &[], stuck_config());
    let cv = damage_cv(&mut net, &[5]);
    net.peers[VICTIM].src.kept_from = cv + 2;
    net.peers[VICTIM].r.refuse = Some(ImportError::NotKept);
    assert!(run_until(&mut net, 600, |n| n.peers[VICTIM].d.counters().repairs_stuck == 1));
    net.run(300); // probes run
    let c = net.peers[VICTIM].d.counters().clone();
    assert!(rung2_failures(&net, VICTIM) > 3, "{c:?}");
    assert_eq!(c.evidence_skipped, 1, "{c:?}");
    assert!(bundles(&net, VICTIM).iter().all(|b| b.state_at_cv.is_empty() && b.entries.is_empty()));
}

#[test]
fn a_bundle_left_without_evidence_is_counted() {
    // Over `evidence_max_bytes`, the state is left out: the bundle is still written, and the omission counted.
    let cfg = Config { evidence_max_bytes: 16, ..Config::default() };
    let mut net = Net::with_config(3, 40, &[], cfg);
    damage_cv(&mut net, &[5]);
    net.run(40);
    let c = net.peers[VICTIM].d.counters().clone();
    assert_eq!((c.cured_by_rung[1], c.evidence_skipped), (1, 1), "{c:?}");
    assert!(bundles(&net, VICTIM).pop().unwrap().state_at_cv.is_empty());
}

#[test]
fn rung_2_waits_for_an_import_that_takes_several_ticks() {
    let mut net = Net::new(3, 40, &[]);
    net.peers[VICTIM].r.pending_frames = 10;
    damage_cv(&mut net, &[5]);
    net.run(80);
    let c = net.peers[VICTIM].d.counters().clone();
    assert_eq!(c.cured_by_rung[1], 1, "{c:?}");
    assert_eq!(c.source_faults, 0, "waiting on the replica is not a silent source: {c:?}");
    assert_eq!(net.peers[VICTIM].r.imports.len(), 1, "the same import is asked again, not rebuilt");
    assert!(net.converged());
}

#[test]
fn damage_hidden_behind_a_stale_cache_is_found_and_never_comes_back() {
    // Object 33 sleeps until frame 200; its damaged record keeps a stale cached hash until something rehashes it.
    let mut net = Net::new(3, 40, &[(33, 200)]);
    damage_cv(&mut net, &[5, 33]);
    net.run(300);
    let c = net.peers[VICTIM].d.counters().clone();
    assert_eq!(c.diverged, 1, "the sleeper's damage must be repaired with the first cure: {c:?}");
    let d = bundles(&net, VICTIM)[0].differing.clone();
    assert!(d.contains(&obj(5)) && d.contains(&obj(33)), "{d:?}");
    assert!(net.converged());
}

#[test]
fn a_bound_body_is_repaired_with_the_physics_image() {
    // Object 20 is a bound body: its record alone cannot be imported (NeedsPhysicsImage).
    let mut net = Net::new(3, 40, &[]);
    damage_cv(&mut net, &[20]);
    net.run(40);
    let c = net.peers[VICTIM].d.counters().clone();
    assert_eq!(c.cured_by_rung[1], 1, "{c:?}");
    assert!(net.converged());
}

#[test]
fn a_physics_divergence_is_repaired_by_restoring_the_image() {
    let mut net = Net::new(3, 40, &[]);
    net.run(20);
    let cv = cv_frame(&net, VICTIM);
    net.peers[VICTIM].r.corrupt_physics(cv);
    net.run(40);
    let c = net.peers[VICTIM].d.counters().clone();
    assert!(c.cured_by_rung[1] == 1 || c.cured_by_rung[0] == 1, "{c:?}");
    assert!(net.converged());
}

#[test]
fn a_table_divergence_is_cured_by_rung_2() {
    // A governance table differs (R-H2): its record is fetched and imported like an object's.
    let mut net = Net::new(3, 40, &[]);
    net.run(20);
    let cv = cv_frame(&net, VICTIM);
    net.peers[VICTIM].r.corrupt_table(1, cv);
    net.run(40);
    let c = net.peers[VICTIM].d.counters().clone();
    assert!(c.cured_by_rung[1] == 1 || c.cured_by_rung[0] == 1, "{c:?}");
    assert!(net.converged());
}

#[test]
fn an_object_only_i_have_is_removed_and_one_only_they_have_is_fetched() {
    // Two shapes of difference: an extra object far from the others, and a missing one. Rung 1 replays from Cv,
    // which has neither, so both are made in the saved state at Cv (stale: the root at Cv is unchanged).
    let far = 0xabcd_u128 << 112;
    let mut net = Net::new(3, 40, &[]);
    net.run(20);
    let cv = cv_frame(&net, VICTIM);
    // Damage at Cv so rung 1 fails, then the shape differences from Cv on.
    net.peers[VICTIM].r.corrupt(5, cv, false);
    net.peers[VICTIM].r.spawn_extra(far, cv + 1);
    net.peers[VICTIM].r.remove(spread(7), cv + 1);
    net.run(40);
    let c = net.peers[VICTIM].d.counters().clone();
    assert_eq!(c.cured_by_rung[1], 1, "{c:?}");
    let b = bundles(&net, VICTIM).pop().unwrap();
    assert!(b.differing.contains(&LeafKey::Object(ObjectId::from_u128(far))), "removed: {:?}", b.differing);
    assert!(b.differing.contains(&obj(7)), "fetched: {:?}", b.differing);
    let imp = net.peers[VICTIM].r.imports.last().unwrap();
    assert_eq!(imp.absent, vec![LeafKey::Object(ObjectId::from_u128(far))]);
    assert!(net.converged());
}

#[test]
fn a_structural_difference_under_one_prefix_is_repaired_both_ways() {
    // An object whose id shares 31 nibbles with object 9's: where one trie has a leaf, the other has an inner node with
    // a 31-nibble prefix. The victim has it (removed) in one run, and lacks it (fetched) in the other.
    let twin = spread(9) ^ 1;
    for victim_has_it in [true, false] {
        let mut net = Net::new(3, 40, &[]);
        net.run(20);
        let cv = cv_frame(&net, VICTIM);
        for i in 0..3 {
            if (i == VICTIM) == victim_has_it {
                let now = net.peers[i].r.now;
                net.peers[i].r.spawn_extra(twin, now);
            }
        }
        net.peers[VICTIM].r.corrupt(5, cv, false);
        net.run(40);
        let c = net.peers[VICTIM].d.counters().clone();
        assert_eq!(c.cured_by_rung[1], 1, "victim_has_it {victim_has_it}: {c:?}");
        assert!(net.converged(), "victim_has_it {victim_has_it}");
    }
}

#[test]
fn a_member_whose_history_was_trimmed_imports_the_whole_state() {
    // S3 v1.2: a trim at or above the floor makes finalize answer Damaged. With no root of mine at the cut, rung 2
    // fetches every leaf and the physics image, names nothing absent, and the replica imports from empty.
    let mut net = Net::new(3, 40, &[]);
    net.run(20);
    let now = net.peers[VICTIM].r.now;
    net.peers[VICTIM].r.trim_from(now);
    net.run(40);
    let c = net.peers[VICTIM].d.counters().clone();
    assert_eq!(c.damaged, 1, "{c:?}");
    assert_eq!(c.diverged, 0, "Damaged is not compared: {c:?}");
    assert_eq!(c.cured_by_rung[1], 1, "{c:?}");
    let imp = net.peers[VICTIM].r.imports.last().unwrap();
    assert!(imp.absent.is_empty(), "nothing is named absent without a root of mine");
    assert_eq!(imp.records.len(), 40 + 2 + 1, "every object of the agreed state, both tables and the config");
    assert!(imp.physics.is_some());
    assert!(net.converged());
}

#[test]
fn a_trimmed_member_imports_a_world_larger_than_any_node_cap() {
    // @design-reviewer, re-review Medium: a cap sized from my own tree (0 nodes after a trim) stopped an honest
    // whole-state fetch at 4,096 nodes. The hash check is the only bound: 5,000 objects (over 5,000 nodes) come whole.
    // Large requests keep the test quick; pacing has its own test.
    let cfg =
        Config { node_request_paths: 1024, record_request_keys: 1024, serve_burst_bytes: 1 << 30, ..Config::default() };
    let mut net = Net::with_config(3, 5000, &[], cfg);
    net.run(20);
    let now = net.peers[VICTIM].r.now;
    net.peers[VICTIM].r.trim_from(now);
    net.run(60);
    let c = net.peers[VICTIM].d.counters().clone();
    assert_eq!(c.damaged, 1, "{c:?}");
    assert_eq!(c.source_faults, 0, "an honest source is never faulted for the size of its tree: {c:?}");
    assert_eq!(c.cured_by_rung[1], 1, "{c:?}");
    assert_eq!(net.peers[VICTIM].r.imports.last().unwrap().records.len(), 5000 + 2 + 1);
    assert!(net.converged());
}

#[test]
fn a_repair_paces_its_requests_and_no_honest_source_refuses_it() {
    // Found by the test above (and @shader-reviewer's re-review, Medium A): requests sent as fast as replies came
    // drained the source's serving bucket, its refusals read as NotHeld, and every honest source was faulted. Here a
    // whole-state fetch, one key or path per request, is many times the source's byte budget; the requester paces
    // itself to its copy of the bucket, so nobody refuses and nobody is faulted. T_keep is long so that the root
    // stays servable for the whole (slow) fetch.
    let cfg = Config {
        node_request_paths: 1,
        record_request_keys: 1,
        serve_burst_bytes: 2_000,
        serve_rate: 20_000,
        t_keep: Duration::from_secs(60),
        w_fg: Duration::from_secs(60),
        ..Config::default()
    };
    let mut net = Net::with_config(3, 40, &[], cfg);
    net.run(20);
    let now = net.peers[VICTIM].r.now;
    net.peers[VICTIM].r.trim_from(now);
    net.run(400);
    let c = net.peers[VICTIM].d.counters().clone();
    assert_eq!(c.source_faults, 0, "{c:?}");
    assert_eq!(c.cured_by_rung[1], 1, "{c:?}");
    // The fetch was paced: it took longer than the burst alone would allow.
    assert!(c.repair_latency_nanos[0] > 100_000_000, "{c:?}");
    for i in (0..3).filter(|i| *i != VICTIM) {
        assert_eq!(net.peers[i].d.counters().serve_refused, 0, "source {i} refused a paced request");
    }
    assert!(net.converged());
}

#[test]
fn a_source_answering_busy_forever_is_rotated_and_the_next_one_cures() {
    // Short waits: `n_busy_max` Busy answers come well inside `W_fg`, and the source is left as busy, not faulty.
    let mut net = Net::new(3, 40, &[]);
    net.peers[0].lie = Lie::Busy(50_000);
    damage_cv(&mut net, &[5]);
    net.run(400);
    let c = net.peers[VICTIM].d.counters().clone();
    assert!(c.busy_rotations >= 1, "{c:?}");
    assert_eq!(c.source_faults, 0, "a busy source is not a faulty one: {c:?}");
    assert_eq!(c.cured_by_rung[1], 1, "{c:?}");
    assert!(net.converged());
}

#[test]
fn a_source_naming_long_busy_waits_is_left_when_the_repair_is_overtaken() {
    // Waits capped at `busy_wait_max` (1 s) but named at 30 s: `n_busy_max` of them outlast `W_fg`, so the repair
    // is overtaken first, and the next one starts at the next source (4.2). It still cures.
    let mut net = Net::new(3, 40, &[]);
    net.peers[0].lie = Lie::Busy(30_000_000);
    damage_cv(&mut net, &[5]);
    net.run(400);
    let c = net.peers[VICTIM].d.counters().clone();
    assert_eq!(c.cured_by_rung[1], 1, "{c:?}");
    assert!(net.converged());
}

#[test]
fn a_whole_state_fetch_past_sixteen_requests_cures_with_the_default_config() {
    // @shader-reviewer, re-review Medium A: past 16 x 64 objects a whole-state fetch needs more than 16 requests of a
    // kind, which the request-counting bucket refused. The default byte budget serves it whole.
    let mut net = Net::new(3, 1200, &[]);
    net.run(20);
    let now = net.peers[VICTIM].r.now;
    net.peers[VICTIM].r.trim_from(now);
    net.run(60);
    let c = net.peers[VICTIM].d.counters().clone();
    assert_eq!(c.source_faults, 0, "{c:?}");
    assert_eq!(c.cured_by_rung[1], 1, "{c:?}");
    // ... and inside T_keep, so its root is still served at the end (@shader-reviewer).
    assert!(c.repair_latency_nanos[0] < Config::default().t_keep.as_nanos() as u64, "{c:?}");
    for i in (0..3).filter(|i| *i != VICTIM) {
        assert_eq!(net.peers[i].d.counters().serve_refused, 0, "source {i} refused an honest request");
    }
    assert!(net.converged());
}

#[test]
fn a_lying_source_is_refused_and_the_next_one_cures() {
    let mut net = Net::new(3, 40, &[]);
    net.peers[0].lie = Lie::Records;
    damage_cv(&mut net, &[5]);
    net.run(40);
    let c = net.peers[VICTIM].d.counters().clone();
    assert!(c.source_faults >= 1, "{c:?}");
    assert_eq!(c.cured_by_rung[1], 1, "{c:?}");
    assert!(net.imported_only_truth(VICTIM, 1), "a record that failed its proof was imported");
    assert!(net.converged());
}

#[test]
fn a_source_lying_in_its_nodes_is_caught_at_its_first_node() {
    let mut net = Net::new(3, 40, &[]);
    net.peers[0].lie = Lie::Nodes;
    damage_cv(&mut net, &[5]);
    net.run(40);
    let c = net.peers[VICTIM].d.counters().clone();
    assert!(c.source_faults >= 1, "{c:?}");
    assert_eq!(c.cured_by_rung[1], 1, "{c:?}");
    assert_eq!(bundles(&net, VICTIM).pop().unwrap().differing, vec![obj(5)], "only what differs was fetched");
    assert!(net.converged());
}

#[test]
fn a_silent_source_times_out_and_the_next_one_cures() {
    let mut net = Net::new(3, 40, &[]);
    net.peers[0].silent = true;
    damage_cv(&mut net, &[5]);
    // `t_peer` is 1 s (60 frames): two of them.
    net.run(120);
    let c = net.peers[VICTIM].d.counters().clone();
    assert!(c.source_faults >= 1, "{c:?}");
    assert_eq!(c.cured_by_rung[1], 1, "{c:?}");
    assert!(net.converged());
}

#[test]
fn a_computational_fault_is_kept_in_step_and_reported() {
    let mut net = Net::new(3, 40, &[]);
    net.peers[VICTIM].r.faulty = Some(5);
    net.run(200);
    let p = &net.peers[VICTIM];
    let c = p.d.counters();
    assert!(c.cured_by_rung[1] >= 3, "{c:?}");
    assert!(c.repeated_divergence >= 1, "{c:?}");
    assert!(p.events.iter().any(|e| matches!(e, DivergeEvent::RepeatedDivergence { .. })));
    assert_eq!(net.peers[0].d.counters().diverged, 0, "the honest members never diverge");
    // Control for 4.3's stop: every cure holds for a cut, so nothing failed again and again.
    assert_eq!(c.repairs_stuck, 0, "{c:?}");
}

#[test]
fn many_differing_leaves_are_fetched_in_chunks() {
    // 100 objects differ: more than one request's worth of record keys (64 by default).
    let mut net = Net::new(3, 140, &[]);
    damage_cv(&mut net, &(1..=100).collect::<Vec<_>>());
    net.run(40);
    let c = net.peers[VICTIM].d.counters().clone();
    assert_eq!(c.cured_by_rung[1], 1, "{c:?}");
    // Bound bodies are among them, so the physics image comes too.
    let differing = bundles(&net, VICTIM).pop().unwrap().differing;
    assert_eq!(differing.iter().filter(|k| matches!(k, LeafKey::Object(_))).count(), 100);
    let requests: Vec<usize> = net.peers[VICTIM]
        .sent
        .iter()
        .filter_map(|m| match m {
            Msg::RecordRequest { keys, .. } => Some(keys.len()),
            _ => None,
        })
        .collect();
    assert_eq!(requests, vec![64, 36], "{requests:?}");
    assert!(net.converged());
}

#[test]
fn a_large_answer_is_split_into_several_replies() {
    let cfg = Config { reply_budget: 200, ..Config::default() };
    let mut net = Net::with_config(3, 40, &[], cfg);
    damage_cv(&mut net, &[1, 2, 3, 4, 5, 6]);
    net.run(40);
    let c = net.peers[VICTIM].d.counters().clone();
    assert_eq!(c.cured_by_rung[1], 1, "{c:?}");
    let replies = net
        .peers
        .iter()
        .flat_map(|p| p.sent.iter())
        .filter(|m| matches!(m, Msg::RecordReply { records, .. } if !records.is_empty()))
        .count();
    assert!(replies >= 2, "six records within 200 bytes per reply came in {replies} replies");
    assert!(net.converged());
}

/// A reply's carried blobs count toward its bytes: a blob that would take a reply past the budget is named in it
/// instead, and pulled, so every reply of more than one record fits (4.2, step 3).
#[test]
fn a_join_s_replies_fit_the_budget_with_their_blobs() {
    // Two records fill about 1,700 bytes; one name (200) takes them past.
    let budget = 1800;
    let (mut net, e) = joining_net_with(40, Config { reply_budget: budget, ..Config::default() });
    let now = net.now();
    let v = &mut net.peers[VICTIM];
    v.d.join(&e, key(0), &mut v.r, now);
    net.run(30);
    let v = &net.peers[VICTIM];
    assert_eq!(v.d.join_state(), Some(&Join::Joined { cut: e.cut.at }));
    assert_eq!(v.r.blobs.len(), 10, "the joiner holds the names");
    let mut with_blobs = 0;
    for m in net.peers.iter().flat_map(|p| p.sent.iter()) {
        if let Msg::RecordReply { records, blobs, .. } = m {
            let bytes = records.iter().map(msg::record_size).sum::<usize>()
                + blobs.iter().map(|b| msg::blob_size(b)).sum::<usize>();
            assert!(
                records.len() <= 1 || bytes <= budget,
                "{} records and {} blobs in {bytes} bytes",
                records.len(),
                blobs.len()
            );
            with_blobs += usize::from(!blobs.is_empty());
        }
    }
    let pulled: usize = net
        .peers
        .iter()
        .flat_map(|p| p.sent.iter())
        .map(|m| if let Msg::BlobReply { blobs, .. } = m { blobs.len() } else { 0 })
        .sum();
    assert!(with_blobs >= 1, "the names came in {with_blobs} replies");
    assert!(pulled >= 1, "and some that did not fit were pulled: {pulled}");
    assert_eq!(v.d.counters().blobs_pulled, pulled as u64);
}

#[test]
fn a_flood_of_requests_is_refused_past_the_budget() {
    let cfg = Config { serve_burst_bytes: 1_000, serve_rate: 1_000, ..Config::default() };
    let mut net = Net::with_config(3, 40, &[], cfg);
    net.run(20);
    let (cut, root) = {
        let p = &net.peers[0];
        let (cut, root) = p.d.verified_cut().unwrap();
        (cut, root)
    };
    let now = net.now();
    let flooder = key(1);
    let p = &mut net.peers[0];
    let ask = |m: Msg| m.encode().unwrap().to_vec();
    // A second physics image of one root is refused at once.
    for _ in 0..3 {
        let _ =
            p.d.receive(flooder, &ask(Msg::PhysicsRequest { cut, root }), &mut p.r, &mut p.src, now, &common::Clock);
    }
    let images =
        p.d.tick(now, &common::Clock, &mut p.r, &mut p.src)
            .iter()
            .filter(|o| matches!(Msg::decode(&o.bytes), Ok(Msg::PhysicsReply { .. })))
            .count();
    assert_eq!(images, 1);
    // Records, from another peer (each peer has its own bucket): served while its 1,000 bytes last, then `Busy` with
    // the wait, never `NotHeld`.
    let flooder = key(7);
    let keys = vec![obj(1)];
    let refused = p.d.counters().serve_refused;
    for _ in 0..40 {
        let m = Msg::RecordRequest { cut, root, keys: keys.clone() };
        let _ = p.d.receive(flooder, &ask(m), &mut p.r, &mut p.src, now, &common::Clock);
    }
    let out: Vec<Msg> =
        p.d.tick(now, &common::Clock, &mut p.r, &mut p.src).iter().map(|o| Msg::decode(&o.bytes).unwrap()).collect();
    let served = out.iter().filter(|m| matches!(m, Msg::RecordReply { .. })).count();
    let busy = out.iter().filter(|m| matches!(m, Msg::Busy { retry_after_us, .. } if *retry_after_us > 0)).count();
    assert!((1..40).contains(&served), "{served}");
    assert_eq!(served + busy, 40);
    assert_eq!(p.d.counters().serve_refused - refused, busy as u64);
    // An unknown root is never served.
    let other = CutRef { line: LineId::origin(), height: 99, frame: Frame(1) };
    let m = Msg::NodeRequest { cut: other, root: pe_seams::Hash([9; 32]), paths: vec![pe_seams::TreePath::World] };
    let _ = p.d.receive(key(2), &ask(m), &mut p.r, &mut p.src, now, &common::Clock);
    let out = p.d.tick(now, &common::Clock, &mut p.r, &mut p.src);
    assert!(matches!(Msg::decode(&out[0].bytes), Ok(Msg::NotHeld { .. })));
}

#[test]
fn a_late_failed_verdict_never_makes_the_correct_member_import_the_faulty_state() {
    // L4' (@design-reviewer's n = 2 race; @coordinator-opus): B has a lasting fault its self-test
    // catches, and its failed verdict reaches A three cuts late. A must wait for it rather than pick on B's missing
    // verdict, never import B's state, and B repairs toward A.
    let mut net = Net::new(2, 40, &[]);
    net.run(20);
    net.peers[1].r.faulty = Some(5);
    net.peers[1].self_test_fails = true;
    net.peers[1].verdict_delay = 24;
    for _ in 0..200 {
        net.step();
        if let Some(r) = net.peers[0].d.split_reference() {
            assert_eq!(r, key(0), "A chose the member whose self-test failed");
        }
    }
    assert!(net.peers[0].r.imports.is_empty(), "the correct member imported the faulty member's state");
    let c = net.peers[1].d.counters().clone();
    assert!(c.root_splits >= 1 && c.cured_by_rung[1] >= 1, "{c:?}");
    // A root split's bundles carry no replay evidence (divergence.md 6; @design-reviewer, Medium on 7d4ae387).
    assert!(bundles(&net, 1).iter().all(|b| b.state_at_cv.is_empty() && b.entries.is_empty()));
}

/// @item:primordial-engine/at-n-2-a-root-split-s-first-rung-2-repair-fails-t: the reference's replica forgets its
/// root at the split cut when its step-1 replay ends (as pe-replica's `replay_to` forgets its votes), and its own pick,
/// which would ask that root again, waits on a late verdict. It must still serve it: the first rung 2 toward it
/// cures, with no failure.
#[test]
fn the_reference_still_serves_its_root_at_the_split_cut_after_its_replay() {
    let mut net = Net::new(2, 40, &[]);
    net.reemit = true;
    net.run(20);
    for p in &mut net.peers {
        p.r.forget_after_replay = true;
    }
    net.peers[1].r.faulty = Some(5);
    net.peers[1].self_test_fails = true;
    // Member 1 sees member 0's verdict at once and picks it; member 0 sees member 1's late, so it has not picked (nor
    // asked its own root at the cut) when member 1's rung 2 asks it.
    net.peers[1].verdict_delay = 24;
    net.run(60);
    let failed: Vec<_> =
        net.peers.iter().flat_map(|p| &p.events).filter(|e| matches!(e, DivergeEvent::RungFailed { .. })).collect();
    assert!(failed.is_empty(), "{failed:?}");
    // The fault lasts, so it splits again after each cure; each split's first rung 2 cures it.
    let c = net.peers[1].d.counters().clone();
    assert!(c.cured_by_rung[1] >= 1 && c.cured_by_rung[1] + 1 >= c.root_splits, "{c:?}");
    assert_eq!((c.source_faults, c.rung_failures), (0, 0), "{c:?}");
    assert_eq!(net.peers[0].d.counters().serve_refused, 0);
}

/// @design-reviewer's L1 and L2 on a49dd778: the reference's own step-1 replay runs over several ticks, and after it
/// its `root_at_cut` answers `Pending` a few times. A rung 2 that asks it meanwhile is told `Busy`, never `NotHeld`,
/// so at n = 2 the rung on its only source does not fail, and it cures.
#[test]
fn the_reference_is_busy_not_absent_while_it_replays_and_holds_its_root_again() {
    for (replay_frames, pending) in [(4, 0), (0, 3), (4, 3)] {
        let mut net = Net::new(2, 40, &[]);
        net.reemit = true;
        net.run(20);
        for p in &mut net.peers {
            p.r.forget_after_replay = true;
        }
        net.peers[0].r.pending_frames = replay_frames;
        net.peers[0].r.root_pending = pending;
        net.peers[1].r.faulty = Some(5);
        net.peers[1].self_test_fails = true;
        net.peers[1].verdict_delay = 24;
        net.run(60);
        let case = (replay_frames, pending);
        let failed: Vec<_> =
            net.peers.iter().flat_map(|p| &p.events).filter(|e| matches!(e, DivergeEvent::RungFailed { .. })).collect();
        assert!(failed.is_empty(), "{case:?}: {failed:?}");
        let c = net.peers[1].d.counters().clone();
        assert!(c.cured_by_rung[1] >= 1 && (c.source_faults, c.rung_failures) == (0, 0), "{case:?}: {c:?}");
        let busy = net.peers[0].sent.iter().filter(|m| matches!(m, Msg::Busy { .. })).count();
        assert!(busy >= 1, "{case:?}: the reference answered Busy while it could not serve");
    }
}

/// F1 of the M1 redo (@item:primordial-engine/m1-redo-f1-a-s-replay-didn-t-reproduce-its-live-r): at n = 2 the
/// reference's physics image reaches the repairing member later than `t_peer`. The requester waits for it as long as
/// the source's re-serve window (`t_join_peer`), and a re-ask inside the window is told `Busy` for the rest of it, not
/// `NotHeld`, so the rung on its only source cures instead of failing at every attempt.
#[test]
fn a_physics_image_slower_than_t_peer_still_cures_at_n_2() {
    // 0.5 s and 2 s late at 60 Hz: past `t_peer` (250 ms), within `t_join_peer` (5 s).
    for delay in [30, 120] {
        let mut net = Net::new(2, 40, &[]);
        net.reemit = true;
        net.run(20);
        net.peers[0].physics_delay = delay;
        net.peers[1].r.faulty = Some(5);
        net.peers[1].r.faulty_physics = true;
        net.peers[1].self_test_fails = true;
        net.peers[1].verdict_delay = 24;
        net.run(60 + 2 * delay);
        for (sent, arrived, bytes) in &net.physics_log {
            eprintln!(
                "delay {delay}: image of {bytes} B served at frame {sent}, arrived at {arrived} ({} ms later)",
                (arrived - sent) * 1000 / 60
            );
        }
        let failed: Vec<_> =
            net.peers.iter().flat_map(|p| &p.events).filter(|e| matches!(e, DivergeEvent::RungFailed { .. })).collect();
        assert!(failed.is_empty(), "delay {delay}: {failed:?}");
        let c = net.peers[1].d.counters().clone();
        assert!(c.cured_by_rung[1] >= 1 && (c.source_faults, c.rung_failures) == (0, 0), "delay {delay}: {c:?}");
        let a = net.peers[0].d.counters();
        assert_eq!(a.serve_refused, 0, "delay {delay}: the reference refused nothing");
        // The fault lasts, so it splits again after each cure; each episode fetches one image, never a second.
        let images = net.physics_log.len() as u64;
        assert!(images >= 1 && images <= c.cured_by_rung[1] + 1, "delay {delay}: {images} images, {c:?}");
    }
}

/// The same, when a re-ask comes inside the re-serve window (the image was lost, so the requester's wait ran out
/// first): the source answers `Busy` for the rest of the window, and serves the image again past it.
#[test]
fn a_physics_re_ask_inside_the_re_serve_window_waits_instead_of_failing() {
    let mut net = Net::new(2, 40, &[]);
    net.reemit = true;
    net.run(20);
    // Past the requester's wait (`t_join_peer`, 5 s = 300 frames): the first image is as good as lost.
    net.peers[0].physics_delay = 330;
    net.peers[1].r.faulty = Some(5);
    net.peers[1].r.faulty_physics = true;
    net.peers[1].self_test_fails = true;
    net.peers[1].verdict_delay = 24;
    net.run(200);
    net.peers[0].physics_delay = 0;
    net.run(600);
    let c = net.peers[1].d.counters().clone();
    assert!(c.cured_by_rung[1] >= 1, "{c:?}");
    assert!(!net.physics_log.is_empty(), "the repair fetched the image");
    let not_held = net.peers[0].sent.iter().filter(|m| matches!(m, Msg::NotHeld { .. })).count();
    assert_eq!(not_held, 0, "a re-ask inside the window is Busy, never NotHeld");
}

/// @engine-architect's F1 race (d): an earlier attempt's `NotHeld` (or `Busy`) reaches the requester after the image
/// it is importing. Every part is in hand, so the late answer is stale, not a source fault, and the import cures.
#[test]
fn a_late_not_held_during_the_import_is_stale_not_a_fault() {
    let mut net = Net::new(2, 40, &[]);
    net.reemit = true;
    net.run(20);
    net.peers[1].r.faulty = Some(5);
    net.peers[1].r.faulty_physics = true;
    net.peers[1].self_test_fails = true;
    net.peers[1].verdict_delay = 24;
    // The import answers `Pending` for a while, so the late answer lands inside it.
    net.peers[1].r.pending_frames = 6;
    let mut injected = None;
    for _ in 0..200 {
        net.step();
        if !net.peers[1].r.imports.is_empty() {
            let asked = net.peers[1].sent.iter().rev().find_map(|m| match m {
                Msg::PhysicsRequest { cut, root } => Some((*cut, *root)),
                _ => None,
            });
            injected = asked;
            break;
        }
    }
    let (cut, root) = injected.expect("the repair fetched the image and began its import");
    let (source, now) = (net.peers[0].key, net.now());
    let late = |m: Msg| m.encode().unwrap().to_vec();
    let p = &mut net.peers[1];
    let stale = p.d.counters().stale_replies;
    for m in [Msg::NotHeld { cut, root }, Msg::Busy { cut, root, retry_after_us: 1_000 }] {
        let _ = p.d.receive(source, &late(m), &mut p.r, &mut p.src, now, &common::Clock);
    }
    assert_eq!(p.d.counters().stale_replies, stale + 2);
    net.run(60);
    let failed: Vec<_> =
        net.peers.iter().flat_map(|p| &p.events).filter(|e| matches!(e, DivergeEvent::RungFailed { .. })).collect();
    assert!(failed.is_empty(), "{failed:?}");
    let c = net.peers[1].d.counters().clone();
    assert!(c.cured_by_rung[1] >= 1 && (c.source_faults, c.rung_failures) == (0, 0), "{c:?}");
}

/// At n = 2 a split ends its view at once and the height is proposed again (agreement.md L4'), while the member
/// still repairing votes its old root there. The repair the re-proposal overtakes is no failure: a note says so, and
/// the work goes on at the new cut (@coordinator-opus). Once pe-agree pins a split's cut this is rarer, but a newer cut can still overtake.
#[test]
fn a_split_repair_overtaken_by_a_re_proposal_is_a_note_not_a_failure() {
    let mut net = Net::new(2, 40, &[]);
    net.repropose = true;
    net.reemit = true;
    net.run(20);
    net.peers[1].r.faulty = Some(5);
    net.peers[1].self_test_fails = true;
    // Replay and import take 6 frames each: longer together than a view (8), so the first repair is overtaken.
    net.peers[1].r.pending_frames = 6;
    let mut notes = Vec::new();
    let mut in_a_row = 0;
    for _ in 0..120 {
        net.step();
        notes.extend(net.peers[1].d.notes());
        in_a_row = in_a_row.max(net.peers[1].d.counters().split_overtaken_in_a_row);
        if net.peers[1].d.counters().split_overtook > 0 {
            net.peers[1].r.pending_frames = 0;
        }
    }
    let failed: Vec<_> =
        net.peers.iter().flat_map(|p| &p.events).filter(|e| matches!(e, DivergeEvent::RungFailed { .. })).collect();
    assert!(failed.is_empty(), "{failed:?}");
    // The mock's fault steps differently on every frame, so it splits again after each cure; what matters here is
    // that the overtaken repair failed nothing and the work went on to cure.
    let c = net.peers[1].d.counters().clone();
    assert!(c.split_overtook >= 1 && c.cured_by_rung[1] >= 1 && c.rung_failures == 0, "{c:?}");
    assert!(in_a_row >= 1, "the gauge counted the overtaken repair");
    assert!(
        notes.iter().any(|n| n.contains("overtaken by the root split") && n.contains("proposed again")),
        "{notes:?}"
    );
}

#[test]
fn members_that_see_the_split_in_different_views_name_one_reference() {
    // L4' (@coordinator-opus): a lasting fault neither self-test catches, and A sees the first RootSplit
    // one emission after B. Both must name the same reference, and neither may change it within the episode.
    let mut net = Net::new(2, 40, &[]);
    net.run(20);
    net.peers[1].r.faulty = Some(5);
    net.peers[0].skip_splits = 1;
    let mut chosen: std::collections::BTreeMap<(usize, Frame), MemberKey> = Default::default();
    let mut both = 0;
    for _ in 0..200 {
        net.step();
        let Some(cut) = net.split_cut().map(|c| c.at.frame) else { continue };
        let refs: Vec<Option<MemberKey>> = net.peers.iter().map(|p| p.d.split_reference()).collect();
        for (i, r) in refs.iter().enumerate() {
            if let Some(r) = r {
                assert_eq!(*chosen.entry((i, cut)).or_insert(*r), *r, "peer {i} changed its reference within a split");
            }
        }
        if let [Some(a), Some(b)] = refs[..] {
            assert_eq!(a, b, "the two members named different references");
            both += 1;
        }
    }
    assert!(both > 0, "no split reached a pick on both members");
}

#[test]
fn two_members_with_no_quorum_root_agree_on_a_sticky_reference() {
    let mut net = Net::new(2, 40, &[]);
    net.run(20);
    let cv = cv_frame(&net, 1);
    net.peers[1].r.corrupt(5, cv, false);
    let mut splits = 0;
    for _ in 0..80 {
        net.step();
        // While the split lasts its cut is not final: no replica's Cv may reach it (S2 v1: only finalize moves Cv).
        if let Some(cut) = net.split_cut() {
            splits += 1;
            for p in &net.peers {
                assert!(p.r.cv.is_none_or(|f| f < cut.at.frame.0), "Cv moved to an unfinal split cut");
            }
        }
    }
    assert!(splits > 0);
    for p in &net.peers {
        assert!(p.events.iter().any(|e| matches!(e, DivergeEvent::RootSplitStarted { .. })));
        assert!(p.events.iter().any(|e| matches!(e, DivergeEvent::RootSplitEnded { .. })));
        assert!(p.actions.iter().any(|a| matches!(a, Action::RunSelfTest { .. })));
    }
    assert_eq!(net.peers[0].d.split_reference(), None, "the episode ended");
    // The gauges: reports for the open episode start again at its end; none was overtaken.
    for p in &net.peers {
        let c = p.d.counters();
        assert!(c.split_reports == 0 && c.split_reports_max >= 1 && c.split_overtaken_in_a_row == 0, "{c:?}");
    }
    // Exactly one of the two repaired toward the other, once, and neither moved Cv to the split cut while it lasted.
    let cured: u64 = net.peers.iter().map(|p| p.d.counters().cured_by_rung[1]).sum();
    assert_eq!(cured, 1);
    assert!(net.converged());
}

#[test]
fn three_members_with_three_roots_choose_one_reference() {
    // n = 3, q = 2: three different roots split the cut. Every member picks the same reference, from what all hold
    // identically (the split cut and the standings), never its own Cv.
    let mut net = Net::new(3, 40, &[]);
    net.run(20);
    for (i, n) in [(1, 5), (2, 6)] {
        let cv = cv_frame(&net, i);
        net.peers[i].r.corrupt(n, cv, false);
    }
    let mut refs = Vec::new();
    for _ in 0..80 {
        net.step();
        let r: Vec<_> = net.peers.iter().map(|p| p.d.split_reference()).collect();
        if r.iter().all(|x| x.is_some()) {
            refs.push(r);
        }
    }
    assert!(!refs.is_empty(), "the split persisted past step 1");
    for r in &refs {
        assert!(r.iter().all(|x| *x == r[0]), "references differ: {r:?}");
    }
    assert!(net.converged());
}

#[test]
fn a_repair_overtaken_past_w_fg_restarts_at_the_newest_cut_and_cv_never_goes_back() {
    // Cut A diverges and its replay runs long (Pending); B arrives within W_fg and waits; C arrives past W_fg and
    // abandons A, dropping B with it (@shader-reviewer, M2). Cv never goes back, in pe-diverge or in the replica.
    let mut net = Net::new(3, 40, &[]);
    net.peers[VICTIM].r.pending_frames = 130;
    damage_cv(&mut net, &[5]);
    let (mut last, mut last_r) = (net.peers[VICTIM].d.verified_cut().map(|c| c.0), net.peers[VICTIM].r.cv);
    let mut in_a_row = 0;
    for i in 0..400 {
        if i == 300 {
            net.peers[VICTIM].r.pending_frames = 0;
        }
        net.step();
        let p = &net.peers[VICTIM];
        let v = p.d.verified_cut().map(|c| c.0);
        assert!(v >= last && p.r.cv >= last_r, "Cv moved backwards");
        (last, last_r) = (v, p.r.cv);
        in_a_row = in_a_row.max(p.d.counters().overtaken_in_a_row);
    }
    let p = &net.peers[VICTIM];
    let overtaken = p
        .events
        .iter()
        .filter(|e| matches!(e, DivergeEvent::RungFailed { why, .. } if why.contains("overtaken")))
        .count();
    assert!(overtaken >= 2, "{overtaken}");
    assert!(in_a_row >= 2, "overtakes counted in a row: {in_a_row}");
    assert_eq!(p.d.counters().overtaken_in_a_row, 0, "the cure cleared the gauge");
    assert_eq!(p.d.counters().cured_by_rung[1], 1, "{:?}", p.d.counters());
    assert!(net.converged());
}

#[test]
fn arbitrary_bytes_on_the_repair_lane_never_panic() {
    let mut net = Net::new(3, 40, &[]);
    damage_cv(&mut net, &[5]);
    let mut x: u64 = 0x2545_f491_4f6c_dd1d;
    for _ in 0..3000 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        let len = (x % 300) as usize;
        let mut b: Vec<u8> = (0..len).map(|i| (x.rotate_left(i as u32) & 0xff) as u8).collect();
        if let Some(v) = b.first_mut() {
            *v = 1; // the current version, so decoding goes deeper
        }
        let from = key((x % 3) as usize);
        let now = net.now();
        let p = &mut net.peers[VICTIM];
        let _ = p.d.receive(from, &b, &mut p.r, &mut p.src, now, &common::Clock);
        if x.is_multiple_of(50) {
            net.step();
        }
    }
    net.run(60);
    assert!(net.converged());
}

#[test]
fn no_final_frame_is_undone_and_play_never_pauses() {
    // Across a persistent fault, every source silent past W_fg (so repairs are overtaken and restart at newer cuts),
    // and the cure: every peer advances every frame, and Cv only moves forward, in pe-diverge and in the replica.
    let mut net = Net::new(3, 40, &[]);
    damage_cv(&mut net, &[5]);
    net.peers[0].silent = true;
    net.peers[1].silent = true;
    let mut last = [None; 3];
    let mut last_r = [None; 3];
    for i in 0..300 {
        if i == 180 {
            net.peers[0].silent = false;
            net.peers[1].silent = false;
        }
        let before: Vec<u64> = net.peers.iter().map(|p| p.r.now).collect();
        net.step();
        for (i, p) in net.peers.iter().enumerate() {
            assert_eq!(p.r.now, before[i] + 1, "a frame was held up");
            let v = p.d.verified_cut().map(|c| c.0);
            assert!(v >= last[i], "Cv moved backwards");
            assert!(p.r.cv >= last_r[i], "the replica's Cv moved backwards");
            last[i] = v;
            last_r[i] = p.r.cv;
        }
    }
    let c = net.peers[VICTIM].d.counters();
    assert!(c.rung_failures >= 2, "the repairs were overtaken: {c:?}");
    assert_eq!(c.repairs_stuck, 0, "an outage is not a repair refused again and again (4.3): {c:?}");
    assert!(net.converged());
    assert_eq!(net.peers[VICTIM].r.frame(), net.peers[0].r.frame());
    let _ = oid(1);
}

// ---- 4.3: a repair that keeps failing stops the ladder (coordinator) ---------------

fn stuck_config() -> Config {
    Config { t_stuck_probe: Duration::from_secs(2), ..Config::default() }
}

/// The stuck bundles the peer wrote, by their `stuck` lists.
fn stuck_bundles(net: &Net, i: usize) -> Vec<Vec<String>> {
    net.peers[i]
        .actions
        .iter()
        .filter_map(|a| match a {
            Action::WriteBundle(b) if !b.stuck.is_empty() => Some(b.stuck.clone()),
            _ => None,
        })
        .collect()
}

/// Rung-2 failures the peer reported.
fn rung2_failures(net: &Net, i: usize) -> usize {
    net.peers[i].events.iter().filter(|e| matches!(e, DivergeEvent::RungFailed { rung: Rung(2), .. })).count()
}

fn run_until(net: &mut Net, frames: u64, done: impl Fn(&Net) -> bool) -> bool {
    for _ in 0..frames {
        net.step();
        if done(net) {
            return true;
        }
    }
    false
}

#[test]
fn a_repair_refused_the_same_way_stops_the_ladder_and_names_the_mismatch() {
    let mut net = Net::with_config(3, 40, &[], stuck_config());
    damage_cv(&mut net, &[5]);
    net.peers[VICTIM].r.refuse = Some(ImportError::RootMismatch { got: Hash::ZERO });
    assert!(run_until(&mut net, 400, |n| n.peers[VICTIM].d.counters().repairs_stuck == 1));
    assert_eq!(rung2_failures(&net, VICTIM), 3, "stopped after n_stuck failures with one key");
    let b = stuck_bundles(&net, VICTIM);
    assert_eq!(b.len(), 1, "{b:?}");
    assert_eq!(b[0].len(), 1, "one key: {b:?}");
    assert!(b[0][0].starts_with("rung 2: the patch stayed incomplete; differing: "), "{b:?}");
    assert!(
        b[0][0].contains("differing: Config (the world's config differs), Object("),
        "a whole refetch names the config leaf first: {b:?}"
    );
    // Stopped: cuts are compared, nothing is fetched, until the probe (2 s = 120 frames).
    let imports = net.peers[VICTIM].r.imports.len();
    net.run(60);
    let c = net.peers[VICTIM].d.counters().clone();
    assert_eq!(net.peers[VICTIM].r.imports.len(), imports, "a stopped ladder fetched again before its probe");
    assert!(c.stuck_skipped >= 3, "{c:?}");
    // Probes run, fail the same way, and write nothing new.
    net.run(400);
    let c = net.peers[VICTIM].d.counters().clone();
    assert!(net.peers[VICTIM].r.imports.len() > imports, "no probe ran");
    assert_eq!(c.repairs_stuck, 1, "{c:?}");
    assert_eq!(stuck_bundles(&net, VICTIM).len(), 1);
    // One RepairStuck event (S3.8 v1.4), with the typed differing leaves.
    let stuck: Vec<&DivergeEvent> =
        net.peers[VICTIM].events.iter().filter(|e| matches!(e, DivergeEvent::RepairStuck { .. })).collect();
    assert_eq!(stuck.len(), 1, "{stuck:?}");
    let DivergeEvent::RepairStuck { rung, differing, why, .. } = stuck[0] else { unreachable!() };
    assert_eq!(*rung, Rung(2));
    assert!(differing.contains(&LeafKey::Config) && differing.contains(&LeafKey::Object(oid(5))), "{differing:?}");
    assert!(why.starts_with("rung 2: the patch stayed incomplete"), "{why}");
}

#[test]
fn a_joiner_at_another_rate_is_stopped_and_the_rates_are_named() {
    // S2 v1.4 RateMismatch (@coordinator-opus item 3): import refuses a world at another rate. No retry
    // or other source can cure it, so the ladder stops on the first refusal (@design-reviewer), names
    // both rates and the config leaf, and never adopts the world's rate.
    let mut net = Net::with_config(3, 40, &[], stuck_config());
    damage_cv(&mut net, &[5]);
    net.peers[VICTIM].r.refuse =
        Some(ImportError::RateMismatch { world: SimRate::new(30).unwrap(), mine: SimRate::new(60).unwrap() });
    assert!(run_until(&mut net, 400, |n| n.peers[VICTIM].d.counters().repairs_stuck == 1));
    let c = net.peers[VICTIM].d.counters().clone();
    assert_eq!(rung2_failures(&net, VICTIM), 1, "stopped on the first refusal: {c:?}");
    assert_eq!((c.source_faults, c.busy_rotations), (0, 0), "no source was spent on it: {c:?}");
    let b = stuck_bundles(&net, VICTIM);
    assert_eq!(b.len(), 1, "{b:?}");
    assert!(
        b[0][0]
            .starts_with("rung 2: the world runs at 30 Hz and this replica at 60 Hz; differing: Config (the world's"),
        "{b:?}"
    );
    let stuck = net.peers[VICTIM].events.iter().filter(|e| matches!(e, DivergeEvent::RepairStuck { .. })).count();
    assert_eq!(stuck, 1);
    // In a live world the differing leaves drift from probe to probe. The key is `Config` alone, and only a cure
    // ends this stop, so later probes stay quiet (@shader-reviewer, Low on 30a26079).
    let cv = cv_frame(&net, VICTIM);
    net.peers[VICTIM].r.corrupt(7, cv, false);
    let before = rung2_failures(&net, VICTIM);
    net.run(150); // 2.5 s of 60 Hz frames, past at least one 2 s probe
    net.peers[VICTIM].r.corrupt(9, cv, false);
    net.run(150);
    let c = net.peers[VICTIM].d.counters().clone();
    assert!(rung2_failures(&net, VICTIM) > before, "the probes ran: {c:?}");
    assert_eq!(c.repairs_stuck, 1, "{c:?}");
    assert_eq!(stuck_bundles(&net, VICTIM).len(), 1);
}

#[test]
fn a_changed_failure_restarts_the_ladder_and_a_cure_clears_the_stop() {
    let mut net = Net::with_config(3, 40, &[], stuck_config());
    damage_cv(&mut net, &[5]);
    net.peers[VICTIM].r.refuse = Some(ImportError::RootMismatch { got: Hash::ZERO });
    assert!(run_until(&mut net, 400, |n| n.peers[VICTIM].d.counters().repairs_stuck == 1));
    // The next probe fails another way: the key changed, so the ladder runs at every cut again and stops anew.
    net.peers[VICTIM].r.refuse = Some(ImportError::NotKept);
    let before = rung2_failures(&net, VICTIM);
    assert!(run_until(&mut net, 600, |n| n.peers[VICTIM].d.counters().repairs_stuck == 2));
    assert_eq!(rung2_failures(&net, VICTIM) - before, 3, "the new key counted from one");
    let b = stuck_bundles(&net, VICTIM);
    assert!(b[1][0].starts_with("rung 2: the cut's state is no longer kept; differing: Object("), "{b:?}");
    // The replica takes the state again: the next probe cures, and the stop is gone.
    net.peers[VICTIM].r.refuse = None;
    assert!(run_until(&mut net, 600, |n| n.peers[VICTIM].d.counters().cured_by_rung[1] >= 1));
    net.run(80);
    assert!(net.converged());
    let c = net.peers[VICTIM].d.counters().clone();
    assert_eq!(c.repairs_stuck, 2, "{c:?}");
}

#[test]
fn failures_whose_key_keeps_changing_stop_after_n_stuck_any() {
    // Two failures take turns (A, B, A, B...): no key reaches n_stuck, so n_stuck_any (10) stops the ladder, and the
    // bundle names both.
    let mut net = Net::with_config(3, 40, &[], stuck_config());
    damage_cv(&mut net, &[5]);
    let mut done = false;
    for _ in 0..2000 {
        let refuse = if rung2_failures(&net, VICTIM).is_multiple_of(2) {
            ImportError::RootMismatch { got: Hash::ZERO }
        } else {
            ImportError::NotKept
        };
        net.peers[VICTIM].r.refuse = Some(refuse);
        net.step();
        if net.peers[VICTIM].d.counters().repairs_stuck == 1 {
            done = true;
            break;
        }
    }
    assert!(done, "{:?}", net.peers[VICTIM].d.counters());
    assert_eq!(rung2_failures(&net, VICTIM), 10, "stopped after n_stuck_any failures with no cure");
    let b = stuck_bundles(&net, VICTIM);
    assert_eq!(b.len(), 1, "{b:?}");
    assert_eq!(b[0].len(), 2, "both keys named: {b:?}");
    // Stopped by keys that kept changing: a probe failing either way does not restart it; only a cure would.
    for _ in 0..600 {
        let refuse = if rung2_failures(&net, VICTIM).is_multiple_of(2) {
            ImportError::RootMismatch { got: Hash::ZERO }
        } else {
            ImportError::NotKept
        };
        net.peers[VICTIM].r.refuse = Some(refuse);
        net.step();
    }
    assert_eq!(net.peers[VICTIM].d.counters().repairs_stuck, 1);
}

/// A joiner at a final cut `E` (divergence.md 4.5): the victim stands for a machine that holds nothing right (its
/// history trimmed from frame 0), no cut is decided after `E`, and it calls only `tick` and `receive` (the Net's
/// delivery) until the join ends.
fn joining_net(objects: u128) -> (Net, FinalCut) {
    joining_net_with(objects, Config::default())
}

fn joining_net_with(objects: u128, cfg: Config) -> (Net, FinalCut) {
    let mut net = Net::with_config(3, objects, &[], cfg);
    net.run(20);
    let e = net.peers[0].src.final_cut.clone().expect("a final cut by frame 20");
    // No cut after E: at n = 2 nothing in the new epoch is final until the joiner votes (@engine-architect).
    net.cut_every = u64::MAX;
    net.peers[VICTIM].r.trim_from(0);
    // Nor does it hold the names its world's rows reference: they arrive with the records (inline blobs phase 3b).
    net.peers[VICTIM].r.blobs.clear();
    (net, e)
}

#[test]
fn a_joiner_imports_e_whole_and_nothing_counts_as_a_divergence() {
    let (mut net, e) = joining_net(40);
    let now = net.now();
    let v = &mut net.peers[VICTIM];
    v.d.join(&e, key(0), &mut v.r, now);
    assert_eq!(v.d.join_state(), Some(&Join::Joining { cut: e.cut.at }));
    net.run(30);
    let v = &mut net.peers[VICTIM];
    assert_eq!(v.d.join_state(), Some(&Join::Joined { cut: e.cut.at }));
    let c = v.d.counters().clone();
    assert_eq!((c.joins, c.join_failures), (1, 0), "{c:?}");
    assert_eq!(c.cured_by_rung, [0; 5], "a join is no cure: {c:?}");
    assert_eq!((c.damaged, c.rung_failures, c.bundles_written, c.root_splits), (0, 0, 0, 0), "{c:?}");
    assert!(v.events.is_empty(), "a join emits no trace event: {:?}", v.events);
    assert!(!v.actions.iter().any(|a| matches!(a, Action::WriteBundle(_))), "no bundle");
    let imp = v.r.imports.last().expect("an import");
    assert!(imp.absent.is_empty(), "nothing is named absent from empty");
    assert_eq!(imp.records.len(), 40 + 2 + 1, "every object of E's state, both tables and the config");
    assert!(imp.physics.is_some());
    assert_eq!(imp.blobs.len(), 10, "every named object's name, once each");
    assert!(imp.blobs.windows(2).all(|w| Hash::plain(&w[0]) < Hash::plain(&w[1])), "in order of hash");
    assert_eq!(v.r.blobs.len(), 10, "the joiner holds the names");
    assert_eq!(v.d.verified_cut(), Some((e.cut.at, e.root)), "Cv starts at E");
    assert!(net.converged());
    assert!(net.imported_only_truth(VICTIM, 0));
}

/// F3 (@item:primordial-engine/a-member-that-can-t-simulate-in-real-time-freeze, design v2 S4): a member that fell a
/// minute behind resyncs at a final cut the others certified, as a join: from the cut's other voters, verified against
/// its certified root, counted as a resync and as nothing else.
#[test]
fn a_resync_at_a_final_cut_imports_it_whole_and_counts_only_as_a_resync() {
    let (mut net, e) = joining_net(40);
    let now = net.now();
    let v = &mut net.peers[VICTIM];
    v.d.resync(&e, &mut v.r, now);
    assert_eq!(v.d.join_state(), Some(&Join::Joining { cut: e.cut.at }));
    net.run(30);
    let v = &net.peers[VICTIM];
    assert_eq!(v.d.join_state(), Some(&Join::Joined { cut: e.cut.at }));
    let c = v.d.counters().clone();
    assert_eq!((c.resyncs, c.resync_failures, c.joins, c.join_failures), (1, 0, 0, 0), "{c:?}");
    assert_eq!(c.cured_by_rung, [0; 5], "a resync is no cure: {c:?}");
    assert_eq!((c.damaged, c.rung_failures, c.bundles_written, c.root_splits), (0, 0, 0, 0), "{c:?}");
    assert!(v.events.is_empty(), "a resync emits no trace event: {:?}", v.events);
    assert_eq!(v.d.verified_cut(), Some((e.cut.at, e.root)), "Cv is the resync's cut");
    assert!(net.converged());
    assert!(net.imported_only_truth(VICTIM, 0));
}

/// A resync no source serves fails as a resync, never toward the stop, and a later join counts as a join.
#[test]
fn a_resync_whose_sources_are_all_silent_fails_as_a_resync() {
    let (mut net, e) = joining_net(10);
    for i in 0..3 {
        if i != VICTIM {
            net.peers[i].silent = true;
        }
    }
    let now = net.now();
    let v = &mut net.peers[VICTIM];
    v.d.resync(&e, &mut v.r, now);
    net.run(26 * 60);
    let v = &net.peers[VICTIM];
    assert!(matches!(v.d.join_state(), Some(Join::Failed { cut, .. }) if *cut == e.cut.at), "{:?}", v.d.join_state());
    let c = v.d.counters();
    assert_eq!((c.resyncs, c.resync_failures, c.join_failures, c.rung_failures), (0, 1, 0, 0), "{c:?}");
    assert!(v.events.iter().all(|e| !matches!(e, DivergeEvent::RungFailed { .. })), "{:?}", v.events);
}

#[test]
fn a_join_whose_sources_are_all_silent_fails_and_is_never_counted_toward_the_stop() {
    let (mut net, e) = joining_net(10);
    for i in 0..3 {
        if i != VICTIM {
            net.peers[i].silent = true;
        }
    }
    let now = net.now();
    let v = &mut net.peers[VICTIM];
    v.d.join(&e, key(1), &mut v.r, now);
    // Until its deadline (`t_join`, 25 s) the join asks its sources again in turn; one slow reply never ends it.
    net.run(24 * 60);
    assert!(matches!(net.peers[VICTIM].d.join_state(), Some(Join::Joining { .. })), "still joining at 24 s");
    net.run(2 * 60);
    let v = &net.peers[VICTIM];
    assert!(matches!(v.d.join_state(), Some(Join::Failed { cut, .. }) if *cut == e.cut.at), "{:?}", v.d.join_state());
    let c = v.d.counters();
    assert_eq!((c.joins, c.join_failures, c.rung_failures, c.repairs_stuck), (0, 1, 0, 0), "{c:?}");
    assert!(v.events.iter().all(|e| !matches!(e, DivergeEvent::RungFailed { .. })), "{:?}", v.events);
}

#[test]
fn a_join_the_replica_refuses_fails_without_stopping_the_ladder() {
    let (mut net, e) = joining_net(10);
    net.peers[VICTIM].r.refuse = Some(ImportError::NotKept);
    let now = net.now();
    let v = &mut net.peers[VICTIM];
    v.d.join(&e, key(0), &mut v.r, now);
    net.run(60);
    let v = &net.peers[VICTIM];
    assert!(
        matches!(v.d.join_state(), Some(Join::Failed { why, .. }) if why.contains("no longer kept")),
        "{:?}",
        v.d.join_state()
    );
    let c = v.d.counters();
    assert_eq!((c.join_failures, c.repairs_stuck, c.rung_failures), (1, 0, 0), "{c:?}");
    assert!(!v.d.is_repairing());
}

#[test]
fn a_join_whose_finalize_is_not_ready_is_joined_only_once_finalize_agrees_at_e() {
    let (mut net, e) = joining_net(10);
    // No cut follows E, so the join's own finalize at E is the only one: it answers `NotReady` three times.
    net.peers[VICTIM].r.not_ready = 3;
    let now = net.now();
    let v = &mut net.peers[VICTIM];
    v.d.join(&e, key(0), &mut v.r, now);
    let mut joining_after_import = false;
    for _ in 0..60 {
        net.run(1);
        let v = &net.peers[VICTIM];
        match v.d.join_state() {
            Some(Join::Joined { .. }) => break,
            Some(Join::Joining { .. }) => joining_after_import |= !v.r.imports.is_empty() && v.r.not_ready < 3,
            other => panic!("{other:?}"),
        }
    }
    let v = &net.peers[VICTIM];
    assert!(joining_after_import, "still Joining after the import, while finalize was not ready");
    assert_eq!(v.r.not_ready, 0, "finalize was asked again until it agreed");
    assert_eq!(v.d.join_state(), Some(&Join::Joined { cut: e.cut.at }));
    assert_eq!(v.d.verified_cut(), Some((e.cut.at, e.root)), "Joined only with Cv at E");
    let c = v.d.counters();
    assert_eq!((c.joins, c.join_failures, c.cured_by_rung), (1, 0, [0; 5]), "{c:?}");
}

/// Inline blobs phase 3b (@world-model): a source that withholds the names its records' rows reference
/// (`MissingBlob`), or sends one no row references (`BadBlob`), is left like one whose records fail their proofs, and
/// the next source serves the join.
fn a_join_from_a_source_that_lies_about_blobs_is_served_by_the_next(how: Lie) {
    let (mut net, e) = joining_net(40);
    net.peers[0].lie = how;
    let now = net.now();
    let v = &mut net.peers[VICTIM];
    v.d.join(&e, key(0), &mut v.r, now);
    net.run(60);
    let v = &net.peers[VICTIM];
    assert_eq!(v.d.join_state(), Some(&Join::Joined { cut: e.cut.at }), "{how:?}");
    assert!(v.d.counters().source_faults >= 1, "{how:?}: {:?}", v.d.counters());
    assert!(
        v.r.imports.iter().any(|i| i.blobs.len() != 10),
        "{how:?}: the first import had the lie in it: {:?}",
        v.r.imports.iter().map(|i| i.blobs.len()).collect::<Vec<_>>()
    );
    assert_eq!(v.r.imports.last().map(|i| i.blobs.len()), Some(10), "{how:?}");
    assert_eq!(v.r.blobs.len(), 10, "{how:?}");
}

#[test]
fn a_join_whose_first_source_withholds_the_blobs_is_served_by_the_next() {
    a_join_from_a_source_that_lies_about_blobs_is_served_by_the_next(Lie::NoBlobs);
}

#[test]
fn a_join_whose_first_source_sends_a_junk_blob_is_served_by_the_next() {
    a_join_from_a_source_that_lies_about_blobs_is_served_by_the_next(Lie::JunkBlob);
}

/// @engine-architect: at n = 2 the inviter is a join's only source, and one reply slower than `t_peer`
/// (a megabyte-sized physics image, or a late tick on the other process) ended the join. Now a join waits
/// `t_join_peer` for its source, and asks its sources again in turn until `t_join`.
#[test]
fn a_join_whose_sources_are_silent_for_two_seconds_still_joins() {
    let (mut net, e) = joining_net(40);
    for i in 0..3 {
        if i != VICTIM {
            net.peers[i].silent = true;
        }
    }
    let now = net.now();
    let v = &mut net.peers[VICTIM];
    v.d.join(&e, key(0), &mut v.r, now);
    net.run(2 * 60);
    assert!(matches!(net.peers[VICTIM].d.join_state(), Some(Join::Joining { .. })));
    for i in 0..3 {
        net.peers[i].silent = false;
    }
    net.run(12 * 60);
    let v = &net.peers[VICTIM];
    assert_eq!(v.d.join_state(), Some(&Join::Joined { cut: e.cut.at }), "{:?}", v.d.counters());
    assert_eq!(v.d.counters().join_failures, 0);
    assert!(net.converged());
}

/// F3's branch at n = 2 (divergence.md 4.7): the session moves to a fresh line while this machine repairs a root
/// split. The repair, the episode and Cv end with a note, never a failure, and the old line's later splits and final
/// cuts are stale.
#[test]
fn a_line_switch_mid_repair_ends_it_with_a_note_not_a_failure() {
    let mut net = Net::new(2, 40, &[]);
    net.reemit = true;
    net.run(20);
    net.peers[1].r.faulty = Some(5);
    net.peers[1].self_test_fails = true;
    // The step-1 replay runs a while, so the switch lands while it is under way.
    net.peers[1].r.pending_frames = 30;
    for _ in 0..100 {
        net.step();
        if net.peers[1].d.is_repairing() {
            break;
        }
    }
    assert!(net.peers[1].d.is_repairing(), "a repair is under way");
    let old = net.peers[1].d.line().expect("the line is known from the first final cut");
    let new = LineId(Hash([7; 32]));
    assert_ne!(old, new);
    let p = &mut net.peers[1];
    p.d.switch_line(new);
    assert!(!p.d.is_repairing() && p.d.verified_cut().is_none() && p.d.open_since().is_none());
    assert_eq!(p.d.line(), Some(new));
    let notes = p.d.notes();
    assert!(notes.iter().any(|n| n.starts_with("line switch") && n.contains("ended")), "{notes:?}");
    assert_eq!(p.d.counters().line_switches, 1);
    p.d.switch_line(new);
    assert_eq!(p.d.counters().line_switches, 1, "a switch to the same line changes nothing");
    let stale = p.d.counters().stale_replies;
    // The others stay on the old line: its splits and final cuts keep coming, and are stale here.
    net.run(40);
    let p = &net.peers[1];
    let failed: Vec<_> = p.events.iter().filter(|e| matches!(e, DivergeEvent::RungFailed { .. })).collect();
    assert!(failed.is_empty(), "{failed:?}");
    assert!(p.d.counters().stale_replies > stale, "{:?}", p.d.counters());
    assert!(!p.d.is_repairing() && p.d.verified_cut().is_none());
    // An old-line `CutFinal` the driver hands over directly moves nothing (@design-reviewer's L1 on fc24bc9c).
    let p = &mut net.peers[1];
    let before = p.d.final_seen();
    p.d.on_cut_final(CutRef { line: old, height: 1 << 40, frame: Frame(1 << 40) });
    assert_eq!(p.d.final_seen(), before);
}

/// A donor keeps the snapshot it serves (divergence.md 4.5a; @design-reviewer's M1 on fc24bc9c): a root under an open
/// serve is named to the replica (`set_served`) and stays servable past `T_keep` while the peer keeps asking, so a
/// fetch slower than `T_keep` isn't told `NotHeld` partway. It is let go once the peer stops asking for `t_join_peer`.
#[test]
fn a_donor_keeps_serving_a_root_past_t_keep_while_its_peer_asks() {
    let mut net = Net::new(3, 40, &[]);
    net.run(20);
    let (cut, root) = net.peers[0].d.verified_cut().expect("a verified cut");
    let asker = net.peers[2].key;
    let ask = |net: &mut Net| -> Vec<Msg> {
        let now = net.now();
        let p = &mut net.peers[0];
        let m = Msg::RecordRequest { cut, root, keys: vec![obj(3)] }.encode().unwrap().to_vec();
        let _ = p.d.receive(asker, &m, &mut p.r, &mut p.src, now, &common::Clock);
        p.d.tick(now, &common::Clock, &mut p.r, &mut p.src).iter().filter_map(|o| Msg::decode(&o.bytes).ok()).collect()
    };
    let served = |r: &Vec<Msg>| r.iter().any(|m| matches!(m, Msg::RecordReply { cut: c, .. } if *c == cut));
    assert!(served(&ask(&mut net)));
    assert_eq!(net.peers[0].r.served.last(), Some(&vec![root]), "named to the replica at once");
    // Four seconds of final cuts later (T_keep is 1.5 s), asked every second: still served, still named.
    for _ in 0..4 {
        net.run(60);
        let r = ask(&mut net);
        assert!(served(&r), "{r:?}");
    }
    assert_eq!(net.peers[0].r.served.last(), Some(&vec![root]));
    // Unasked for longer than t_join_peer (5 s): let go, and no longer servable.
    net.run(6 * 60);
    assert_eq!(net.peers[0].r.served.last(), Some(&vec![]), "{:?}", net.peers[0].r.served);
    let r = ask(&mut net);
    assert!(r.iter().any(|m| matches!(m, Msg::NotHeld { cut: c, .. } if *c == cut)), "{r:?}");
}

/// An inviter holds the root a joiner will ask for before it asks (`expect_join`, app.md 4): it stays servable and
/// named past `T_keep`, so a first request that comes late is still served. A joiner that never asks is let go after
/// `t_join_peer`; one that keeps asking is let go at `t_join`. A cut not servable here holds nothing.
#[test]
fn an_inviter_holds_the_join_root_for_a_joiner_that_asks_late() {
    let mut net = Net::new(3, 40, &[]);
    net.run(20);
    let (cut, root) = net.peers[0].d.verified_cut().expect("a verified cut");
    let joiner = key(9);
    let ask = |net: &mut Net| -> Vec<Msg> {
        let now = net.now();
        let p = &mut net.peers[0];
        let m = Msg::RecordRequest { cut, root, keys: vec![obj(3)] }.encode().unwrap().to_vec();
        let _ = p.d.receive(joiner, &m, &mut p.r, &mut p.src, now, &common::Clock);
        p.d.tick(now, &common::Clock, &mut p.r, &mut p.src).iter().filter_map(|o| Msg::decode(&o.bytes).ok()).collect()
    };
    let served = |r: &Vec<Msg>| r.iter().any(|m| matches!(m, Msg::RecordReply { cut: c, .. } if *c == cut));
    // Not servable here: another line's cut, or one this member never verified.
    let other = CutRef { line: LineId(Hash([7; 32])), ..cut };
    let unknown = CutRef { height: cut.height + 1_000, frame: Frame(cut.frame.0 + 1_000), ..cut };
    for c in [other, unknown] {
        let (now, p) = (net.now(), &mut net.peers[0]);
        assert!(!p.d.expect_join(&mut p.r, joiner, c, now), "{c:?}");
    }
    let (now, p) = (net.now(), &mut net.peers[0]);
    assert!(p.d.expect_join(&mut p.r, joiner, cut, now));
    assert_eq!(p.r.served.last(), Some(&vec![root]), "named to the replica at once");
    // Four seconds of final cuts later (T_keep is 1.5 s), the first request is still served.
    net.run(4 * 60);
    assert_eq!(net.peers[0].r.served.last(), Some(&vec![root]));
    assert!(served(&ask(&mut net)));
    // Asked every 4 s, under t_join_peer (5 s): served until t_join (25 s) from expect_join, then let go.
    for _ in 0..5 {
        net.run(4 * 60);
        assert!(served(&ask(&mut net)));
    }
    // At about 27 s: let go already, since `t_join` runs from the call (25 s), not from the first request (29 s), and
    // the last request at 24 s is within `t_join_peer`.
    net.run(3 * 60);
    assert_eq!(net.peers[0].r.served.last(), Some(&vec![]), "{:?}", net.peers[0].r.served);
    let r = ask(&mut net);
    assert!(r.iter().any(|m| matches!(m, Msg::NotHeld { cut: c, .. } if *c == cut)), "{r:?}");
    // A joiner that never asks: let go after t_join_peer.
    let (cut2, root2) = net.peers[0].d.verified_cut().expect("a verified cut");
    let (now, p) = (net.now(), &mut net.peers[0]);
    assert!(p.d.expect_join(&mut p.r, key(10), cut2, now));
    assert_eq!(p.r.served.last(), Some(&vec![root2]));
    net.run(6 * 60);
    assert_eq!(net.peers[0].r.served.last(), Some(&vec![]), "{:?}", net.peers[0].r.served);
}

/// A peer holds at most two open serves, its newest (@design-reviewer's L1 on fe61d5f1): asking for each new final
/// cut pins no more than two snapshots.
#[test]
fn a_peer_pins_at_most_two_served_roots_the_newest() {
    let mut net = Net::new(3, 40, &[]);
    net.run(20);
    let asker = net.peers[2].key;
    let mut asked = Vec::new();
    for _ in 0..4 {
        let (cut, root) = net.peers[0].d.verified_cut().expect("a verified cut");
        let now = net.now();
        let p = &mut net.peers[0];
        let m = Msg::RecordRequest { cut, root, keys: vec![obj(3)] }.encode().unwrap().to_vec();
        let _ = p.d.receive(asker, &m, &mut p.r, &mut p.src, now, &common::Clock);
        asked.push(root);
        net.run(16);
    }
    assert_eq!(asked.iter().collect::<std::collections::BTreeSet<_>>().len(), 4, "four different roots");
    let mut newest = asked[2..].to_vec();
    newest.sort();
    assert_eq!(net.peers[0].r.served.last(), Some(&newest), "{:?}", net.peers[0].r.served);
}

/// Serving is keyed by line (divergence.md 4.7): a request naming a root at a cut of another line is `NotHeld`,
/// even though the root is servable on its own line.
#[test]
fn a_request_naming_another_line_is_not_held() {
    let mut net = Net::new(2, 40, &[]);
    net.run(20);
    let (cut, root) = net.peers[0].d.verified_cut().expect("a verified cut");
    let other = CutRef { line: LineId(Hash([7; 32])), ..cut };
    let (asker, now) = (net.peers[1].key, net.now());
    let p = &mut net.peers[0];
    let ask = |m: Msg| m.encode().unwrap().to_vec();
    for c in [other, cut] {
        let _ =
            p.d.receive(asker, &ask(Msg::PhysicsRequest { cut: c, root }), &mut p.r, &mut p.src, now, &common::Clock);
    }
    let replies: Vec<Msg> =
        p.d.tick(now, &common::Clock, &mut p.r, &mut p.src).iter().filter_map(|o| Msg::decode(&o.bytes).ok()).collect();
    assert!(replies.iter().any(|m| matches!(m, Msg::NotHeld { cut: c, .. } if *c == other)), "{replies:?}");
    assert!(replies.iter().any(|m| matches!(m, Msg::PhysicsReply { cut: c, .. } if *c == cut)), "{replies:?}");
}

/// @engine-architect's F1 race (e): the replica came to hold the reference's root at the split cut without a cure
/// (an import that finished after its repair was dropped), while this member's vote there still names its old root.
/// No repair starts; the target is voted again, once per episode, so the split can end. (The mock net recomputes
/// standings from live roots, so the stale vote is given to `on_root_split` directly.)
#[test]
fn a_split_whose_target_is_already_held_is_revoted_not_repaired() {
    let mut net = Net::new(2, 40, &[]);
    net.run(20);
    net.peers[1].r.faulty = Some(5);
    net.peers[1].self_test_fails = true;
    // Neither member sees the other's verdict, so the net never lets them pick.
    net.peers[0].verdict_delay = 10_000;
    net.peers[1].verdict_delay = 10_000;
    for _ in 0..60 {
        net.step();
        if net.pending_split.is_some() {
            break;
        }
    }
    let cut = net.pending_split.clone().expect("the fault split the roots");
    let at = cut.at.frame.0;
    let (k0, k1) = (net.peers[0].key, net.peers[1].key);
    let old = net.pending_groups.iter().find(|(_, v)| v.contains(&k1)).map(|(h, _)| *h).expect("member 1 voted");
    // Member 1's replica comes to hold member 0's state at the cut, outside any repair.
    net.peers[1].r.faulty = None;
    let a = std::mem::replace(&mut net.peers[0].r, common::Mock::new(0, &[]));
    net.peers[1].r.adopt(&a, at);
    let target = a.root_of(at);
    net.peers[0].r = a;
    assert_ne!(old, target);
    let roots = vec![
        (target, vec![(k0, SelfTest::Passed { split: cut.at })]),
        (old, vec![(k1, SelfTest::Failed { split: cut.at })]),
    ];
    let now = net.now();
    let p = &mut net.peers[1];
    let _ = p.d.actions();
    for _ in 0..3 {
        p.d.on_root_split(&cut, &roots, &mut p.r, &mut p.src, now, &common::Clock);
    }
    let revotes =
        p.d.actions().into_iter().filter(|x| matches!(x, Action::Revote { root, .. } if *root == target)).count();
    assert_eq!(revotes, 1, "the held target is voted again, once");
    let c = p.d.counters().clone();
    assert_eq!((c.revotes_held, c.cured_by_rung[1], c.source_faults), (1, 0, 0), "{c:?}");
    assert_eq!(p.d.split_reference(), Some(k0));
}

/// @item:primordial-engine/pe-diverge-repair-fails-under-internet-like-late (@engine-architect's K4 R4'): at n = 2,
/// over a link with an internet-like delay each way, the faulty member's rung 2 toward the reference must cure the
/// split within a few round trips, not fail at every attempt until the lag ends.
#[test]
fn a_root_split_at_n_2_cures_by_rung_2_over_a_link_with_internet_like_delay() {
    // One way: 3 frames (50 ms) and 7 frames (117 ms) at 60 Hz, so a round trip of 100 ms and 233 ms.
    for delay in [3, 7] {
        let mut net = Net::new(2, 40, &[]);
        net.reemit = true;
        for p in &mut net.peers {
            p.link_delay = delay;
        }
        net.run(20);
        net.peers[1].r.faulty = Some(5);
        net.peers[1].self_test_fails = true;
        net.run(120);
        let failed: Vec<_> =
            net.peers.iter().flat_map(|p| &p.events).filter(|e| matches!(e, DivergeEvent::RungFailed { .. })).collect();
        let c = net.peers[1].d.counters().clone();
        assert!(failed.is_empty(), "delay {delay}: {} failures, first {:?}; {c:?}", failed.len(), failed.first());
        assert!(c.root_splits >= 1 && c.cured_by_rung[1] >= 1, "delay {delay}: {c:?}");
        assert_eq!((c.source_faults, c.rung_failures), (0, 0), "delay {delay}: {c:?}");
    }
}

/// The same at a 300 ms round trip (150 ms each way, 9 frames at 60 Hz): longer than `t_peer` was (250 ms), which
/// timed out every request before its reply came (K4 R4' with 40-120 ms of jitter: 80 stale replies).
#[test]
fn a_root_split_at_n_2_cures_by_rung_2_over_a_300_ms_round_trip() {
    let mut net = Net::new(2, 40, &[]);
    net.reemit = true;
    for p in &mut net.peers {
        p.link_delay = 9;
    }
    net.run(20);
    net.peers[1].r.faulty = Some(5);
    net.peers[1].self_test_fails = true;
    net.run(180);
    let failed: Vec<_> =
        net.peers.iter().flat_map(|p| &p.events).filter(|e| matches!(e, DivergeEvent::RungFailed { .. })).collect();
    let c = net.peers[1].d.counters().clone();
    assert!(failed.is_empty(), "{} failures, first {:?}; {c:?}", failed.len(), failed.first());
    assert!(c.root_splits >= 1 && c.cured_by_rung[1] >= 1, "{c:?}");
    assert_eq!((c.source_faults, c.rung_failures, c.stale_replies), (0, 0, 0), "{c:?}");
}

// ---- pulls: blobs and record pieces past the reply budget (divergence.md 4.2, step 3) ------------------------------

/// Blobs past the reply budget are named and pulled (@coordinator-opus): a joiner whose world holds two
/// 700 KiB blobs, under the default 1 MiB budget, gets one carried and pulls the other, asked with the record that
/// references it.
#[test]
fn a_blob_past_the_reply_budget_is_named_and_pulled() {
    let (mut net, e) = joining_net_with(40, Config::default());
    for p in &mut net.peers {
        p.r.set_blob_len(1, 700 << 10);
        p.r.set_blob_len(5, 700 << 10);
    }
    net.peers[VICTIM].r.blobs.clear();
    let now = net.now();
    let v = &mut net.peers[VICTIM];
    v.d.join(&e, key(0), &mut v.r, now);
    net.run(30);
    let v = &net.peers[VICTIM];
    assert_eq!(v.d.join_state(), Some(&Join::Joined { cut: e.cut.at }));
    assert_eq!(v.r.blobs.len(), 10, "the joiner holds every blob");
    let big: Vec<(LeafKey, pe_seams::Hash)> =
        [1, 5].iter().map(|n| (obj(*n), pe_seams::Hash::plain(&common::blob_for(&v.r.sizes, spread(*n))))).collect();
    assert!(big.iter().all(|(_, h)| v.r.blobs.contains_key(h)));
    let wants: Vec<(LeafKey, pe_seams::Hash)> = v
        .sent
        .iter()
        .flat_map(|m| if let Msg::BlobRequest { wants, .. } = m { wants.clone() } else { Vec::new() })
        .collect();
    assert_eq!(wants.len(), 1, "one of the two was pulled");
    assert!(big.contains(&wants[0]), "asked with the record that references it");
    assert_eq!(v.d.counters().blobs_pulled, 1);
}

/// The pad that makes object 3's record five pieces long.
const FIVE_PIECES: usize = 4 * msg::PIECE + 100;

/// A record longer than the reply budget is named with its length and proof, pulled in numbered pieces sized by the
/// requester to its budget, and checked once whole (@coordinator-opus).
#[test]
fn a_record_past_the_reply_budget_is_pulled_in_pieces() {
    let cfg = Config { reply_budget: 128 << 10, ..Config::default() };
    let mut net = Net::with_config(3, 40, &[], cfg);
    for p in &mut net.peers {
        p.r.pad(3, FIVE_PIECES);
    }
    damage_cv(&mut net, &[3]);
    net.run(40);
    let v = &net.peers[VICTIM];
    let c = v.d.counters().clone();
    assert_eq!(c.cured_by_rung[1], 1, "{c:?}");
    assert_eq!(c.pieces_pulled, 5, "{c:?}");
    let asks: Vec<(LeafKey, u32, u32)> = v
        .sent
        .iter()
        .filter_map(|m| {
            if let Msg::PieceRequest { key, first, count, .. } = m { Some((*key, *first, *count)) } else { None }
        })
        .collect();
    assert_eq!(asks, vec![(obj(3), 0, 2), (obj(3), 2, 2), (obj(3), 4, 1)], "two pieces per 128 KiB request");
    let named = net.peers.iter().flat_map(|p| p.sent.iter()).any(|m| {
        matches!(m, Msg::RecordReply { records, large, .. } if records.is_empty() && large.len() == 1 && large[0].key == obj(3))
    });
    assert!(named, "the record was named, not carried");
    assert!(net.converged());
    assert!(net.imported_only_truth(VICTIM, 0));
}

/// A piece of the wrong length is its source's fault at once. A piece of the right length but the wrong bytes can't
/// be caught alone: the import catches it once the record is whole, by its proof (`BadProof`). Either way the next
/// source cures, and nothing false is imported.
#[test]
fn a_bad_piece_is_its_source_s_fault() {
    for how in [Lie::ShortPiece, Lie::BadPiece] {
        let cfg = Config { reply_budget: 128 << 10, ..Config::default() };
        let mut net = Net::with_config(3, 40, &[], cfg);
        for p in &mut net.peers {
            p.r.pad(3, FIVE_PIECES);
        }
        net.peers[0].lie = how;
        damage_cv(&mut net, &[3]);
        net.run(40);
        let v = &net.peers[VICTIM];
        let c = v.d.counters().clone();
        assert_eq!(c.source_faults, 1, "{how:?}: {c:?}");
        assert_eq!(c.cured_by_rung[1], 1, "{how:?}: {c:?}");
        assert!(net.imported_only_truth(VICTIM, 1), "{how:?}");
        assert!(net.converged(), "{how:?}");
    }
}

/// A source that no longer holds a blob it named answers its pull `NotHeld`, handled as a record `NotHeld` is: the
/// source is left, and the next one cures (@fable-reviewer, 6).
#[test]
fn a_source_that_no_longer_holds_a_named_blob_is_left_and_the_next_one_cures() {
    let cfg = Config { reply_budget: 64 << 10, ..Config::default() };
    let mut net = Net::with_config(3, 40, &[], cfg);
    for p in &mut net.peers {
        p.r.set_blob_len(1, 100_000);
    }
    let h = pe_seams::Hash::plain(&common::blob_for(&net.peers[0].r.sizes, spread(1)));
    net.peers[VICTIM].r.blobs.remove(&h);
    net.peers[0].lie = Lie::NoPulledBlobs;
    damage_cv(&mut net, &[1]);
    net.run(40);
    let v = &net.peers[VICTIM];
    let c = v.d.counters().clone();
    assert_eq!(c.source_faults, 1, "{c:?}");
    assert_eq!(c.cured_by_rung[1], 1, "{c:?}");
    assert_eq!(c.blobs_pulled, 1, "pulled from the second source: {c:?}");
    assert!(v.r.blobs.contains_key(&h));
    assert!(net.converged());
}

/// The blobs one repair holds or has been named claim at most `R_MAX` in all (@design-reviewer's L2 on 8e3d7086): a
/// source naming about 249 MiB of blobs in each of several replies is left before any pull, and the next one cures.
#[test]
fn a_source_naming_more_than_r_max_of_blobs_is_left_before_any_pull() {
    let cfg = Config { reply_budget: 200, ..Config::default() };
    let mut net = Net::with_config(3, 40, &[], cfg);
    net.peers[0].lie = Lie::HugeNames;
    damage_cv(&mut net, &[1, 2, 3, 4, 5, 6]);
    net.run(60);
    let v = &net.peers[VICTIM];
    let c = v.d.counters().clone();
    assert_eq!(c.source_faults, 1, "{c:?}");
    assert_eq!(c.cured_by_rung[1], 1, "{c:?}");
    // Only real blobs were pulled (from the second source, under the 200-byte budget): none of the liar's names.
    let real: BTreeSet<pe_seams::Hash> =
        v.r.named.iter().map(|id| pe_seams::Hash::plain(&common::blob_for(&v.r.sizes, *id))).collect();
    for m in &v.sent {
        if let Msg::BlobRequest { wants, .. } = m {
            assert!(wants.iter().all(|w| real.contains(&w.1)), "a fake name was pulled");
        }
    }
    assert!(net.converged());
}

/// A source serves a pulled blob only to a request naming a record whose rows reference it at that root, and answers
/// any other `NotHeld` (@fable-reviewer, 5): it is no fetch-by-hash server.
#[test]
fn a_source_serves_a_blob_only_with_a_record_that_references_it() {
    let mut net = Net::new(3, 40, &[]);
    for p in &mut net.peers {
        p.r.set_blob_len(1, 300_000);
    }
    net.run(20);
    let (cut, root) = net.peers[0].d.verified_cut().unwrap();
    let now = net.now();
    let p = &mut net.peers[0];
    let h = pe_seams::Hash::plain(&common::blob_for(&p.r.sizes, spread(1)));
    // Object 1 references it; object 2 names no blob; object 5 names another.
    for (k, served) in [(obj(1), true), (obj(2), false), (obj(5), false)] {
        let m = Msg::BlobRequest { cut, root, wants: vec![(k, h)] }.encode().unwrap().to_vec();
        let _ = p.d.receive(key(1), &m, &mut p.r, &mut p.src, now, &common::Clock);
        let out: Vec<Msg> =
            p.d.tick(now, &common::Clock, &mut p.r, &mut p.src)
                .iter()
                .map(|o| Msg::decode(&o.bytes).unwrap())
                .collect();
        let got = matches!(&out[..], [Msg::BlobReply { blobs, .. }] if blobs.len() == 1 && pe_seams::Hash::plain(&blobs[0]) == h);
        let refused = matches!(&out[..], [Msg::NotHeld { .. }]);
        assert!(if served { got } else { refused }, "{k:?}: {} messages", out.len());
    }
}

/// A pull that outlasts `W_fg` is not overtaken while its source serves it (4.2, step 3): over a 400 ms round trip, a
/// record of ten pieces pulled one per request takes about 4 s past the descent, and is cured by the first repair.
#[test]
fn a_pull_longer_than_w_fg_is_not_overtaken_while_it_is_served() {
    let cfg = Config { reply_budget: 64 << 10, ..Config::default() };
    let mut net = Net::with_config(3, 40, &[], cfg);
    for p in &mut net.peers {
        p.r.pad(3, 9 * msg::PIECE + 100);
        p.link_delay = 12;
    }
    damage_cv(&mut net, &[3]);
    net.run(900);
    let c = net.peers[VICTIM].d.counters().clone();
    assert_eq!(c.pieces_pulled, 10, "{c:?}");
    assert_eq!((c.cured_by_rung[1], c.rung_failures), (1, 1), "rung 1, then one rung-2 repair: {c:?}");
    assert_eq!(c.overtaken_in_a_row, 0, "{c:?}");
    assert!(net.converged());
}

/// Five blobs past the budget, pulled one per request over a 400 ms round trip, outlast a 3 s `t_join`: the repair is
/// overtaken, and the next attempt takes the blobs the first one hashed from the cache, pulls only the rest, and
/// cures [C, 2].
#[test]
fn an_overtaken_repair_keeps_the_blobs_it_hashed() {
    let cfg = Config { reply_budget: 64 << 10, t_join: Duration::from_secs(3), ..Config::default() };
    let mut net = Net::with_config(3, 40, &[], cfg);
    let named = [1, 5, 9, 13, 17];
    for p in &mut net.peers {
        for n in named {
            p.r.set_blob_len(n, 60_000);
        }
        p.link_delay = 12;
    }
    for n in named {
        let h = pe_seams::Hash::plain(&common::blob_for(&net.peers[0].r.sizes, spread(n)));
        net.peers[VICTIM].r.blobs.remove(&h);
    }
    damage_cv(&mut net, &named);
    net.run(1200);
    let c = net.peers[VICTIM].d.counters().clone();
    assert_eq!(c.cured_by_rung[1], 1, "{c:?}");
    assert!(c.rung_failures >= 2, "rung 1, then at least one overtaken repair: {c:?}");
    assert!(c.blobs_reused >= 1, "{c:?}");
    assert!(c.blobs_pulled <= 5, "no blob is pulled twice, whatever the attempt: {c:?}");
    let v = &net.peers[VICTIM];
    for n in named {
        assert!(v.r.blobs.contains_key(&pe_seams::Hash::plain(&common::blob_for(&v.r.sizes, spread(n)))));
    }
    assert!(net.converged());
}

/// A record whose pieces can't all come within `t_join` is never repaired: pieces aren't kept across attempts. After
/// `SLOW_OVERTAKES` overtakes in a row with nothing new kept, the link is counted and noted as too slow to resync
/// [C, 5].
#[test]
fn a_link_too_slow_for_a_repair_is_named() {
    let cfg = Config { reply_budget: 64 << 10, t_join: Duration::from_secs(3), ..Config::default() };
    let mut net = Net::with_config(3, 40, &[], cfg);
    for p in &mut net.peers {
        p.r.pad(3, 20 * msg::PIECE);
        p.link_delay = 12;
    }
    damage_cv(&mut net, &[3]);
    net.run(1500);
    let c = net.peers[VICTIM].d.counters().clone();
    assert_eq!(c.cured_by_rung[1], 0, "{c:?}");
    assert!(c.overtaken_in_a_row >= 3, "{c:?}");
    assert_eq!(c.link_too_slow, 1, "noted once per run of overtakes: {c:?}");
}

// ---- script modules in rung 2 (divergence.md 4.2) ----

/// The module the victim's imported rows name and it lacks: the lamp's source length.
fn lamp() -> (Hash, u64) {
    (Hash([0x1a; 32]), 1_438)
}

/// The victim repairs by rung 2 while a module its world names is lacking, so its vote holds stand.
fn holding_net() -> Net {
    let mut net = Net::new(3, 40, &[]);
    let (m, len) = lamp();
    net.peers[VICTIM].r.module_srcs = vec![(m, len), (Hash([0x2b; 32]), 900)];
    net.peers[VICTIM].r.modules_held.insert(Hash([0x2b; 32]));
    net.peers[VICTIM].r.holds = vec![0];
    damage_cv(&mut net, &[5]);
    net
}

/// The import matched, but the vote holds of a module it lacks stand: the repair waits, no cure counted, and the
/// final cuts arriving meanwhile count no fresh divergence. Once the module comes and the holds clear, it is cured.
#[test]
fn a_rung_2_repair_waits_on_its_module_holds_and_is_cured_when_they_clear() {
    let mut net = holding_net();
    net.run(120);
    let c = net.peers[VICTIM].d.counters().clone();
    assert_eq!((c.diverged, c.cured_by_rung[1], c.module_missing), (1, 0, 0), "{c:?}");
    assert!(!net.peers[VICTIM].r.imports.is_empty(), "the import was made");
    let (m, _) = lamp();
    net.peers[VICTIM].r.modules_held.insert(m);
    net.peers[VICTIM].r.holds.clear();
    net.run(20);
    let c = net.peers[VICTIM].d.counters().clone();
    assert_eq!((c.diverged, c.cured_by_rung[1], c.module_missing), (1, 1, 0), "{c:?}");
}

/// A module that never comes: past `T_module` (W_fg + the lamp's 1,438 bytes at 1 KB/s + one 20 s build, 23.4 s) the
/// repair ends as `ModuleMissing`, naming the lacking module only. Its own streak, which only a cure resets, stops the
/// ladder at the third in a row.
#[test]
fn a_module_that_never_comes_ends_the_repair_as_module_missing_past_t_module() {
    let mut net = holding_net();
    let t_module = pe_seams::module_wait(&[lamp().1], pe_diverge::Config::default().w_fg);
    let frames = (t_module.as_secs_f64() * 60.0) as u64;
    net.run(frames - 60);
    assert_eq!(net.peers[VICTIM].d.counters().module_missing, 0, "not before T_module");
    net.run(120);
    let c = net.peers[VICTIM].d.counters().clone();
    assert_eq!(c.module_missing, 1, "{c:?}");
    let failed: Vec<String> = (net.peers[VICTIM].events.iter())
        .filter_map(|e| match e {
            pe_seams::DivergeEvent::RungFailed { why, .. } => Some(why.clone()),
            _ => None,
        })
        .collect();
    assert!(failed.iter().any(|w| w == "ModuleMissing: 1a1a1a1a1a1a1a1a"), "{failed:?}");
    // Two more faults, each repaired by an import whose module never comes. The imports' own agreed cuts don't reset
    // the streak (@engine-architect's M1): the third ModuleMissing in a row stops the ladder, with a bundle.
    for _ in 0..2 {
        damage_cv(&mut net, &[5]);
        net.run(frames + 120);
    }
    let c = net.peers[VICTIM].d.counters().clone();
    assert_eq!((c.module_missing, c.diverged, c.cured_by_rung[1], c.repairs_stuck), (3, 3, 0, 1), "{c:?}");
    assert!(bundles(&net, VICTIM).iter().any(|b| b.stuck.iter().any(|s| s.contains("ModuleMissing: 1a1a"))));
    // Stopped: a fourth fault starts no repair before the probe.
    let imports = net.peers[VICTIM].r.imports.len();
    damage_cv(&mut net, &[5]);
    net.run(120);
    let c = net.peers[VICTIM].d.counters().clone();
    assert!(c.stuck_skipped > 0 && net.peers[VICTIM].r.imports.len() == imports, "{c:?}");
}

/// A lacking module that fails to build here is build asymmetry, not a module still to come: the repair ends at
/// once, counted apart and never toward the stop rule.
#[test]
fn a_module_that_fails_to_build_ends_the_waiting_repair_at_once() {
    let mut net = holding_net();
    net.run(120);
    net.peers[VICTIM].d.module_build_failed(Hash([0x2b; 32]));
    assert_eq!(net.peers[VICTIM].d.counters().module_build_failures, 0, "a module it doesn't wait on: nothing");
    net.peers[VICTIM].d.module_build_failed(lamp().0);
    let c = net.peers[VICTIM].d.counters().clone();
    assert_eq!((c.module_build_failures, c.module_missing, c.repairs_stuck), (1, 0, 0), "{c:?}");
    assert!(net.peers[VICTIM].d.notes().iter().any(|n| n.contains("ModuleBuildFailed: 1a1a1a1a1a1a1a1a")));
}
