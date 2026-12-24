//! (M2 F6) The pull of a signed image and its serving side (divergence.md 4.2's steps 2-3 and 4.5c), over the mock
//! replica of tests/common: a world taken, a join and a history fetch all pull this way. Each row pulls a donor's
//! image whole into a member whose own state differs, and checks the property the vote-era ladder's rung-2 rows
//! checked of the same machinery: pacing to the source's budget, `Busy` rotation, a lying or silent source left for
//! the next, replies split to the budget, blobs and records past it named and pulled, the physics image's re-serve
//! window, and the serving bounds. (What a whole image can't show, the walk fetching only what differs, comes back with
//! the tree-walk diff, a follow-up within M2.)

mod common;

use std::collections::BTreeSet;
use std::time::Duration;

use common::{Lie, Net, key, obj, spread};
use pe_diverge::msg::{self, Key, Msg};
use pe_diverge::{Config, ImageEvent, LostWhy};
use pe_seams::{Frame, Hash, LeafKey, LineId};

const VICTIM: usize = 2;

/// 20 frames of a net of `n`; the victim's objects `ids` damaged from the frame it pulls at (the donors' state is
/// honest); then the victim pulls donor 0's image, then donor 1's, at the present. Returns the frame pulled at.
fn damaged_then_pull(net: &mut Net, ids: &[u128]) -> u64 {
    net.run(20);
    let at = net.peers[VICTIM].r.now;
    for id in ids {
        net.peers[VICTIM].r.corrupt(*id, at, true);
    }
    assert!(!net.converged(), "the damage moved the victim's state");
    net.pull(VICTIM, &[0, 1], at);
    at
}

fn imported(net: &Net, i: usize) -> bool {
    net.peers[i].images.iter().any(|e| matches!(e, ImageEvent::Imported { .. }))
}

/// Why each pull of the victim's was lost, in order.
fn losses(net: &Net) -> Vec<LostWhy> {
    let lost = |e: &ImageEvent| if let ImageEvent::Lost { why, .. } = e { Some(*why) } else { None };
    net.peers[VICTIM].images.iter().filter_map(lost).collect()
}

#[test]
fn a_pulled_image_replaces_the_member_s_state_whole() {
    let mut net = Net::new(3, 40, &[]);
    damaged_then_pull(&mut net, &[5]);
    net.run(10);
    assert!(imported(&net, VICTIM), "{:?}", net.peers[VICTIM].images);
    assert!(net.imported_only_truth(VICTIM, 0));
    assert!(net.converged());
    let c = net.peers[VICTIM].d.counters();
    assert_eq!((c.images_imported, c.image_failures, c.source_faults), (1, 0, 0), "{c:?}");
}

/// It hands the import over once, and on the ticks after that only asks what came of it: a copy of every record on each
/// tick would cost a joiner's game thread the whole world each time (@world-chunks). Red with the import given again.
#[test]
fn a_pull_waits_for_an_import_that_takes_several_ticks() {
    for objects in [40, 160] {
        let mut net = Net::new(3, objects, &[]);
        net.peers[VICTIM].r.pending_frames = 5;
        damaged_then_pull(&mut net, &[5]);
        assert!(!imported(&net, VICTIM), "pending");
        net.run(10);
        assert!(imported(&net, VICTIM));
        assert!(net.converged());
        let r = &net.peers[VICTIM].r;
        assert_eq!(r.imports_given, 1, "{objects} objects");
        assert!(r.imports_asked_again >= 3, "{objects} objects: asked {} times", r.imports_asked_again);
    }
}

/// Object 20 is a bound body: its record alone cannot be imported (`NeedsPhysicsImage`), so the image comes too.
#[test]
fn a_bound_body_comes_with_the_physics_image() {
    let mut net = Net::new(3, 40, &[]);
    damaged_then_pull(&mut net, &[20]);
    net.run(10);
    assert!(imported(&net, VICTIM));
    assert!(net.peers[VICTIM].sent.iter().any(|m| matches!(m, Msg::PhysicsRequest { .. })));
    assert!(net.converged());
}

/// @shader-reviewer, re-review Medium A: past 16 x 64 objects a whole-state pull needs more than 16 requests of a
/// kind, which a request-counting bucket refused. The default byte budget serves it whole; and @design-reviewer's
/// re-review Medium: no cap sized from the member's own tree stops it (5,000 objects, over 5,000 nodes).
#[test]
fn a_whole_state_pull_past_sixteen_requests_and_any_node_cap_completes() {
    let mut net = Net::new(3, 1200, &[]);
    damaged_then_pull(&mut net, &[5]);
    net.run(60);
    assert!(imported(&net, VICTIM));
    assert_eq!(net.peers[VICTIM].d.counters().source_faults, 0);
    for i in 0..2 {
        assert_eq!(net.peers[i].d.counters().serve_refused, 0, "source {i} refused an honest request");
    }
    assert!(net.converged());
    let cfg =
        Config { node_request_paths: 1024, record_request_keys: 1024, serve_burst_bytes: 1 << 30, ..Config::default() };
    let mut net = Net::with_config(3, 5000, &[], cfg);
    damaged_then_pull(&mut net, &[5]);
    net.run(60);
    assert!(imported(&net, VICTIM));
    assert_eq!(net.peers[VICTIM].r.imports.last().unwrap().records.len(), 5000 + 2 + 1);
    assert!(net.converged());
}

/// Requests sent as fast as replies came drained the source's serving bucket, and its refusals read as faults. Here a
/// whole-state pull, one key or path per request, is many times the source's byte budget; the requester paces itself
/// to its copy of the bucket, so nobody refuses and nobody is faulted.
#[test]
fn a_pull_paces_its_requests_and_no_honest_source_refuses_it() {
    let cfg = Config {
        node_request_paths: 1,
        record_request_keys: 1,
        answer_max: 200,
        serve_burst_bytes: 2_000,
        serve_rate: 20_000,
        t_join: Duration::from_secs(60),
        ..Config::default()
    };
    let mut net = Net::with_config(3, 40, &[], cfg);
    damaged_then_pull(&mut net, &[5]);
    let start = net.peers[VICTIM].r.now;
    let mut done = None;
    for _ in 0..600 {
        net.step();
        if imported(&net, VICTIM) {
            done = Some(net.peers[VICTIM].r.now);
            break;
        }
    }
    let done = done.expect("the pull completed");
    assert!(done - start > 6, "paced: it took longer than the burst alone allows ({} frames)", done - start);
    assert_eq!(net.peers[VICTIM].d.counters().source_faults, 0);
    assert_eq!(net.peers[0].d.counters().serve_refused, 0, "the source refused a paced request");
    assert!(net.converged());
}

/// A source answering `Busy` forever is rotated after `n_busy_max` of them, not faulted; its pull is lost and the next
/// donor serves.
#[test]
fn a_source_answering_busy_forever_is_rotated_and_the_next_one_serves() {
    let mut net = Net::new(3, 40, &[]);
    net.peers[0].lie = Lie::Busy(50_000);
    damaged_then_pull(&mut net, &[5]);
    net.run(400);
    let c = net.peers[VICTIM].d.counters().clone();
    assert!(c.busy_rotations >= 1, "{c:?}");
    assert_eq!(c.source_faults, 0, "a busy source is not a faulty one: {c:?}");
    assert_eq!(net.pulled(VICTIM), (1, 1), "lost on the first donor, imported from the second");
    assert_eq!(losses(&net), [LostWhy::Busy]);
    assert!(net.converged());
}

#[test]
fn a_lying_source_is_left_and_the_next_one_serves() {
    let mut net = Net::new(3, 40, &[]);
    net.peers[0].lie = Lie::Records;
    damaged_then_pull(&mut net, &[5]);
    net.run(40);
    let c = net.peers[VICTIM].d.counters().clone();
    assert!(c.source_faults >= 1, "{c:?}");
    assert_eq!(net.pulled(VICTIM).0, 1);
    assert_eq!(losses(&net), [LostWhy::BadParts]);
    assert!(net.imported_only_truth(VICTIM, 1), "a record that failed its proof was imported");
    assert!(net.converged());
}

/// Every node must hash to what its parent named, from the signed root down: a source lying in its nodes is caught at
/// its first node.
#[test]
fn a_source_lying_in_its_nodes_is_caught_at_its_first_node() {
    let mut net = Net::new(3, 40, &[]);
    net.peers[0].lie = Lie::Nodes;
    damaged_then_pull(&mut net, &[5]);
    net.run(40);
    let c = net.peers[VICTIM].d.counters().clone();
    assert_eq!(c.source_faults, 1, "{c:?}");
    let from_liar = net.peers[0].sent.iter().filter(|m| matches!(m, Msg::NodeReply { .. })).count();
    assert_eq!(from_liar, 1, "left after its first reply");
    assert_eq!(net.pulled(VICTIM).0, 1);
    assert_eq!(losses(&net), [LostWhy::BadParts]);
    assert!(net.converged());
}

/// How many things each of the victim's requests for its donors' trees asked for.
fn asked(net: &Net) -> Vec<usize> {
    let n = |m: &Msg| match m {
        Msg::NodeRequest { paths, .. } => Some(paths.len()),
        Msg::RecordRequest { keys, .. } => Some(keys.len()),
        _ => None,
    };
    net.peers[VICTIM].sent.iter().filter_map(n).collect()
}

/// A pull waits for its bytes, not for a round trip per 64 objects: with 3 frames each way (100 ms there and back), 4,000
/// objects are in within 8 round trips. One request at a time, 64 things each, took about 130. Red so. Asking for
/// everything below a path at once is enough here by itself, with no second request under way.
#[test]
fn a_pull_over_a_slow_link_takes_few_round_trips() {
    let mut net = Net::new(2, 4000, &[]);
    net.run(20);
    for p in &mut net.peers {
        p.link_delay = 3;
    }
    let at = net.peers[1].r.now;
    net.peers[1].r.corrupt(5, at, true);
    net.pull(1, &[0], at);
    let start = net.peers[1].r.now;
    while !imported(&net, 1) {
        assert!(net.peers[1].r.now - start < 600, "the pull never ended: {:?}", net.peers[1].images);
        net.step();
    }
    let took = net.peers[1].r.now - start;
    assert!(took <= 8 * 6, "{took} frames, so {} round trips", took / 6);
    assert_eq!(net.peers[0].d.counters().serve_refused, 0, "asked for faster than it is served");
}

/// (Found by @design-reviewer) A tree with more nodes than one message may hold: they come in several, however few bytes they
/// are. Red with the answer split by its bytes alone: the first reply is never sent, the source counts as silent, and so does
/// the next one, so nobody joins a world this large.
#[test]
fn a_tree_of_more_nodes_than_a_message_holds_is_pulled() {
    let mut net = Net::new(2, 11_000, &[]);
    net.run(20);
    let at = net.peers[1].r.now;
    net.pull(1, &[0], at);
    for _ in 0..60 {
        if imported(&net, 1) {
            break;
        }
        net.step();
    }
    assert_eq!(net.pulled(1), (1, 0), "{:?}", net.peers[1].images);
    let nodes = |m: &Msg| if let Msg::NodeReply { nodes, .. } = m { nodes.len() } else { 0 };
    let all: usize = net.peers[0].sent.iter().map(nodes).sum();
    assert!(all > msg::MAX_ITEMS, "{all} nodes: the row tests nothing");
    assert_eq!(net.peers[0].d.counters().encode_refused, 0);
    assert_eq!(net.peers[1].d.counters().source_faults, 0);
}

/// (Found by @design-reviewer) A source holds back the first reply of each answer and sends what looks like later ones without
/// end. Nothing in them can be checked. It is left once they pass what the honest answers to all requests can be, 32 KB
/// here. Red with a limit of its own for each request, 256 MiB.
#[test]
fn a_source_that_holds_back_the_first_reply_fills_no_memory() {
    // Tiny ones count for what keeping each takes, 1 KB.
    let held_back = |size: usize| {
        let cfg = Config { node_request_paths: 4, answer_max: 2_000, reply_budget: 1_000, ..Config::default() };
        let mut net = Net::with_config(2, 600, &[], cfg);
        net.run(20);
        for p in &mut net.peers {
            p.link_delay = 5;
        }
        let at = net.peers[1].r.now;
        net.pull(1, &[0], at);
        let asked = |net: &Net| {
            let re = |m: &Msg| if let Msg::NodeRequest { root, re, .. } = m { Some((*root, *re)) } else { None };
            net.peers[1].sent.iter().filter_map(re).collect::<Vec<_>>()
        };
        for _ in 0..60 {
            if !asked(&net).is_empty() {
                break;
            }
            net.run(1);
        }
        let (root, re) = asked(&net)[0];
        let (now, from) = (net.now(), key(0));
        let (mut taken, mut replies) = (0, 0);
        for i in 1..1_000 {
            let junk = msg::Carried { key: obj(5), bytes: bytes::Bytes::from(vec![7; size]) };
            let part = msg::Part { i, of: msg::MAX_PARTS };
            let at = Key::new(LineId::origin(), Frame(at));
            let m = Msg::RecordReply {
                at,
                root,
                re,
                part,
                records: vec![junk],
                large: vec![],
                blobs: vec![],
                named: vec![],
            };
            let bytes = m.encode().expect("a reply");
            let v = &mut net.peers[1];
            let _ = v.d.receive(from, &bytes, &mut v.r, &mut v.src, now, &common::Clock);
            if v.d.counters().source_faults > 0 {
                break;
            }
            taken += bytes.len();
            replies += 1;
        }
        net.run(1);
        assert_eq!(net.peers[1].d.counters().source_faults, 1);
        (taken, replies)
    };
    let (taken, _) = held_back(1_000);
    assert!((20_000..=32_000).contains(&taken), "it kept {taken} bytes");
    let (_, replies) = held_back(1);
    assert!((20..=32).contains(&replies), "it kept {replies} replies");
}

/// A request that names one record over and over gets it once (@design-reviewer). Red with each name answered: a small request
/// then has a long table put together thousands of times.
#[test]
fn a_record_named_many_times_is_put_together_once() {
    let mut net = Net::new(2, 40, &[]);
    net.run(20);
    let at = net.peers[1].r.now;
    net.pull(1, &[0], at);
    net.run(10);
    let root = |m: &Msg| if let Msg::NodeRequest { root, .. } = m { Some(*root) } else { None };
    let root = net.peers[1].sent.iter().find_map(root).expect("it asked");
    let at = Key::new(LineId::origin(), Frame(at));
    let m = Msg::RecordRequest { at, root, re: 900, keys: vec![obj(5); 1_000] };
    let (now, before) = (net.now(), net.peers[0].d.counters().records_served);
    let donor = &mut net.peers[0];
    donor
        .d
        .receive(key(1), &m.encode().expect("a request"), &mut donor.r, &mut donor.src, now, &common::Clock)
        .expect("taken");
    net.run(2);
    assert_eq!(net.peers[0].d.counters().records_served - before, 1);
}

/// An answer of long records stops with the reply that takes it past `answer_max`, and what is left of it is asked for again
/// (@design-reviewer). Red with the look between two lots only: all of a lot came whatever its length.
#[test]
fn an_answer_of_long_records_stops_in_the_middle_of_a_lot() {
    let cfg = Config { answer_max: 60, reply_budget: 60, ..Config::default() };
    let mut net = Net::with_config(2, 200, &[], cfg);
    net.run(20);
    let at = net.peers[1].r.now;
    net.pull(1, &[0], at);
    net.run(400);
    assert_eq!(net.pulled(1), (1, 0), "{:?}", net.peers[1].images);
    let mut by_answer = std::collections::BTreeMap::<u32, usize>::new();
    for m in &net.peers[0].sent {
        if let Msg::RecordReply { re, records, .. } = m {
            *by_answer.entry(*re).or_default() += records.iter().map(msg::carried_size).sum::<usize>();
        }
    }
    let most = by_answer.values().max().copied().unwrap_or(0);
    assert!(by_answer.len() > 10 && most <= 120, "{} answers, the longest {most} bytes", by_answer.len());
}

/// What is asked for at once stays within the window: here three answers' worth, each request for all below its paths
/// counted as a whole answer.
#[test]
fn what_is_under_way_stays_within_the_window() {
    let cfg = Config { node_request_paths: 4, answer_max: 500, window_bytes: 1_500, ..Config::default() };
    let mut net = Net::with_config(2, 600, &[], cfg);
    net.run(20);
    for p in &mut net.peers {
        p.link_delay = 2;
    }
    let at = net.peers[1].r.now;
    net.pull(1, &[0], at);
    // The requests of one frame go together, and none of them is answered within it.
    let (mut most, mut seen) = (0, 0);
    for _ in 0..1_500 {
        net.run(1);
        let sent = &net.peers[1].sent[seen..];
        let n = sent.iter().filter(|m| matches!(m, Msg::NodeRequest { .. } | Msg::RecordRequest { .. })).count();
        (most, seen) = (most.max(n), net.peers[1].sent.len());
    }
    assert!(imported(&net, 1), "{:?}", net.peers[1].images);
    assert!((2..=3).contains(&most), "{most} requests in one frame");
}

/// The repair lane keeps no order: an answer's replies are taken in theirs, whichever comes first, and nothing is asked for
/// twice.
#[test]
fn an_answer_s_replies_may_arrive_in_any_order() {
    let requests = |reversed: bool| {
        let mut net = Net::with_config(3, 300, &[], Config { reply_budget: 2_000, ..Config::default() });
        for p in &mut net.peers {
            p.reversed = reversed;
        }
        damaged_then_pull(&mut net, &[5]);
        net.run(60);
        assert_eq!(net.pulled(VICTIM), (1, 0), "{:?}", net.peers[VICTIM].images);
        assert!(net.converged());
        assert_eq!(net.peers[VICTIM].d.counters().stale_replies, 0);
        let replies = net.peers[0].sent.iter().filter(|m| matches!(m, Msg::RecordReply { .. })).count();
        assert!(replies > 3, "one answer came in {replies} replies");
        asked(&net).len()
    };
    assert_eq!(requests(true), requests(false));
}

/// One false record in the middle of an honest answer ends the pull from that source, before anything reaches the import.
#[test]
fn a_false_record_among_honest_ones_is_caught_as_it_arrives() {
    let mut net = Net::new(3, 40, &[]);
    net.peers[0].lie = Lie::OneRecord;
    damaged_then_pull(&mut net, &[5]);
    net.run(40);
    assert_eq!(losses(&net), [LostWhy::BadParts]);
    assert_eq!(net.pulled(VICTIM).0, 1, "the next donor serves");
    let r = &net.peers[VICTIM].r;
    assert_eq!(r.imports.len(), 1, "the false record reached an import");
    assert!(net.imported_only_truth(VICTIM, 1));
    assert!(net.converged());
}

/// An object that no node named is left out, and the rest of the answer counts.
#[test]
fn an_object_nobody_asked_for_is_left_out() {
    let mut net = Net::new(3, 40, &[]);
    net.peers[0].lie = Lie::Unasked;
    damaged_then_pull(&mut net, &[5]);
    net.run(40);
    assert_eq!((losses(&net).len(), net.pulled(VICTIM).0), (0, 1), "{:?}", net.peers[VICTIM].images);
    let import = net.peers[VICTIM].r.imports.last().expect("an import");
    assert!(import.records.iter().all(|r| r.key != obj(0xBAD)), "the uncalled-for object is in the import");
    assert!(net.converged());
}

/// A source that says "that was all" and gives nothing is left after a few such answers, not asked for ever.
#[test]
fn a_source_that_answers_with_nothing_is_left() {
    let mut net = Net::new(3, 40, &[]);
    net.peers[0].lie = Lie::Nothing;
    damaged_then_pull(&mut net, &[5]);
    net.run(40);
    assert_eq!(losses(&net), [LostWhy::NotHeld]);
    assert_eq!(net.pulled(VICTIM).0, 1, "the next donor serves");
    assert!(net.converged());
}

/// An answer to a request that is no longer under way changes nothing, whatever is in it: here a false record under a
/// number this pull never used, from the very source it asks.
#[test]
fn an_answer_to_no_request_changes_nothing() {
    let mut net = Net::new(2, 200, &[]);
    net.run(20);
    for p in &mut net.peers {
        p.link_delay = 3;
    }
    let at = net.peers[1].r.now;
    net.pull(1, &[0], at);
    net.run(8);
    let root = net.peers[0].r.root_of(at);
    let false_one = msg::Carried { key: obj(5), bytes: bytes::Bytes::from_static(b"not this") };
    let (now, from) = (net.now(), key(0));
    let v = &mut net.peers[1];
    let before = v.d.counters().stale_replies;
    for m in [
        Msg::RecordReply {
            at: Key::new(LineId::origin(), Frame(at)),
            root,
            re: 999_999,
            part: msg::Part::ONLY,
            records: vec![false_one],
            large: vec![],
            blobs: vec![],
            named: vec![],
        },
        Msg::Busy { at: Key::new(LineId::origin(), Frame(at)), root, re: 999_999, retry_after_us: 900_000 },
    ] {
        let _ = v.d.receive(from, &m.encode().unwrap(), &mut v.r, &mut v.src, now, &common::Clock);
    }
    assert_eq!(v.d.counters().stale_replies, before + 2);
    net.run(120);
    assert_eq!(net.pulled(1), (1, 0), "{:?}", net.peers[1].images);
    assert_eq!(net.peers[1].d.counters().busy_rotations, 0);
}

/// A source that took too long is left, and its answers come while the next pull is under way, from another source or from
/// the same one, honest and quick by then. They change nothing, though they are full of false records. Another source's are
/// told by their sender, the same one's only by their numbers, which go on over all pulls: red there with every pull
/// numbering its own from the start.
#[test]
fn a_late_answer_from_a_source_already_left_changes_nothing() {
    for next in [1, 0] {
        let mut net = Net::new(3, 400, &[]);
        net.peers[0].lie = Lie::Records;
        net.peers[0].link_delay = 330;
        net.peers[1].link_delay = 25;
        net.peers[VICTIM].link_delay = 3;
        net.run(20);
        let at = net.peers[VICTIM].r.now;
        net.peers[VICTIM].r.corrupt(5, at, true);
        net.pull(VICTIM, &[0, next], at);
        let stale = |net: &Net| net.peers[VICTIM].d.counters().stale_replies;
        let mut while_pulling = 0;
        for _ in 0..1_500 {
            let before = stale(&net);
            net.run(1);
            if !losses(&net).is_empty() {
                net.peers[0].link_delay = 25;
            }
            // The net makes its answers false as they arrive: the late ones are the last.
            if while_pulling > 0 {
                net.peers[0].lie = Lie::None;
            }
            if !imported(&net, VICTIM) {
                while_pulling += stale(&net) - before;
            }
        }
        assert_eq!(losses(&net), [LostWhy::Silent], "from {next}: only the first pull, which took too long");
        assert!(
            while_pulling > 0,
            "from {next}: no late answer came while the second pull was under way: the row tests nothing"
        );
        let c = net.peers[VICTIM].d.counters();
        // The one fault is the first pull's silence.
        assert_eq!((net.pulled(VICTIM), c.source_faults), ((1, 1), 1), "{:?}, {c:?}", net.peers[VICTIM].images);
        assert!(net.imported_only_truth(VICTIM, 1));
    }
}

/// An answer that stops at `answer_max` leaves the rest open, which is asked for again: nothing is lost and no source is
/// blamed.
#[test]
fn an_answer_that_stops_early_is_asked_on() {
    let mut net = Net::with_config(3, 300, &[], Config { answer_max: 500, ..Config::default() });
    damaged_then_pull(&mut net, &[5]);
    net.run(60);
    assert_eq!(net.pulled(VICTIM), (1, 0), "{:?}", net.peers[VICTIM].images);
    assert!(asked(&net).len() > 6, "the answers never stopped early: {:?}", asked(&net));
    assert!(net.converged());
}

#[test]
fn many_leaves_are_fetched_in_chunks() {
    // 140 objects, at most 32 a request, with answers too short for all of it.
    let cfg = Config { node_request_paths: 32, record_request_keys: 32, answer_max: 1_000, ..Config::default() };
    let mut net = Net::with_config(3, 140, &[], cfg);
    damaged_then_pull(&mut net, &[5]);
    net.run(40);
    let requests = asked(&net);
    assert!(requests.iter().all(|n| *n <= 32) && requests.len() >= 5, "{requests:?}");
    assert!(net.converged());
}

#[test]
fn a_large_answer_is_split_into_several_replies() {
    let cfg = Config { reply_budget: 200, ..Config::default() };
    let mut net = Net::with_config(3, 40, &[], cfg);
    damaged_then_pull(&mut net, &[1]);
    net.run(40);
    let replies = net.peers[0]
        .sent
        .iter()
        .filter(|m| matches!(m, Msg::RecordReply { records, .. } if !records.is_empty()))
        .count();
    assert!(replies >= 2, "the records within 200 bytes per reply came in {replies} replies");
    assert!(net.converged());
}

/// A reply's carried blobs count toward its bytes: a blob that would take a reply past the budget is named in it
/// instead, and pulled, so every reply of more than one record fits (4.2, step 3).
#[test]
fn a_pull_s_replies_fit_the_budget_with_their_blobs() {
    let budget = 1_000;
    let mut net = Net::with_config(3, 40, &[], Config { reply_budget: budget, ..Config::default() });
    net.peers[VICTIM].r.blobs.clear();
    damaged_then_pull(&mut net, &[5]);
    net.run(30);
    let v = &net.peers[VICTIM];
    assert_eq!(v.r.blobs.len(), 10, "the member holds the names");
    for m in net.peers.iter().flat_map(|p| p.sent.iter()) {
        if let Msg::RecordReply { records, blobs, .. } = m {
            let bytes = records.iter().map(msg::carried_size).sum::<usize>()
                + blobs.iter().map(|b| msg::blob_size(b)).sum::<usize>();
            assert!(
                records.len() <= 1 || bytes <= budget,
                "{} records and {} blobs in {bytes} bytes",
                records.len(),
                blobs.len()
            );
        }
    }
    let pulled: usize = net
        .peers
        .iter()
        .flat_map(|p| p.sent.iter())
        .map(|m| if let Msg::BlobReply { blobs, .. } = m { blobs.len() } else { 0 })
        .sum();
    assert!(pulled >= 1, "some that did not fit were pulled: {pulled}");
    assert_eq!(v.d.counters().blobs_pulled, pulled as u64);
}

/// The serving side: a second physics image of one root to one peer is `Busy` for the rest of its re-serve window;
/// records from a peer past its byte budget are `Busy` with the wait, never `NotHeld`; a root not served, a key of
/// another line, or an asker outside the present set is `NotHeld`.
#[test]
fn a_flood_of_requests_is_refused_past_the_budget() {
    let cfg = Config { serve_burst_bytes: 1_000, serve_rate: 1_000, ..Config::default() };
    let mut net = Net::with_config(3, 40, &[], cfg);
    net.run(20);
    let at = net.peers[0].r.now;
    // Donor 0 serves its image to member 1 (an open serve), so its root is servable to it.
    net.pull(1, &[0], at);
    let root = net.peers[0].r.root_of(at);
    let k = Key::new(LineId::origin(), Frame(at));
    let now = net.now();
    let p = &mut net.peers[0];
    let ask = |m: Msg| m.encode().unwrap().to_vec();
    let asker = key(1);
    for _ in 0..3 {
        let _ =
            p.d.receive(asker, &ask(Msg::PhysicsRequest { at: k, root }), &mut p.r, &mut p.src, now, &common::Clock);
    }
    let out: Vec<Msg> =
        p.d.tick(now, &common::Clock, &mut p.r, &mut p.src).iter().map(|o| Msg::decode(&o.bytes).unwrap()).collect();
    assert!(out.iter().all(|m| !matches!(m, Msg::NotHeld { .. })), "{out:?}");
    assert!(out.iter().filter(|m| matches!(m, Msg::PhysicsReply { .. })).count() <= 1);
    let refused = p.d.counters().serve_refused;
    for _ in 0..40 {
        let m = Msg::RecordRequest { at: k, root, re: 1, keys: vec![obj(1)] };
        let _ = p.d.receive(asker, &ask(m), &mut p.r, &mut p.src, now, &common::Clock);
    }
    let out: Vec<Msg> =
        p.d.tick(now, &common::Clock, &mut p.r, &mut p.src).iter().map(|o| Msg::decode(&o.bytes).unwrap()).collect();
    let served = out.iter().filter(|m| matches!(m, Msg::RecordReply { .. })).count();
    let busy = out.iter().filter(|m| matches!(m, Msg::Busy { retry_after_us, .. } if *retry_after_us > 0)).count();
    assert!(served < 40, "{served}");
    assert_eq!(served + busy, 40);
    assert_eq!(p.d.counters().serve_refused - refused, busy as u64);
    // Never served: an unknown root, another line's key, an asker outside the present set.
    let other = Key::new(LineId(Hash([7; 32])), Frame(at));
    let world = (pe_seams::TreePath::World, msg::Reach::Node);
    for (from, m) in [
        (asker, Msg::NodeRequest { at: k, root: Hash([9; 32]), re: 1, paths: vec![world.clone()] }),
        (asker, Msg::NodeRequest { at: other, root, re: 2, paths: vec![world.clone()] }),
        (key(9), Msg::NodeRequest { at: k, root, re: 3, paths: vec![world] }),
    ] {
        let _ = p.d.receive(from, &ask(m), &mut p.r, &mut p.src, now, &common::Clock);
        let out = p.d.tick(now, &common::Clock, &mut p.r, &mut p.src);
        assert!(matches!(Msg::decode(&out[0].bytes), Ok(Msg::NotHeld { .. })), "{from:?}");
    }
}

/// F1 of the M1 redo: the donor's physics image reaches the puller later than `t_peer`. The puller waits for it as
/// long as the source's re-serve window (`t_join_peer`), so the pull from its only donor completes.
#[test]
fn a_physics_image_slower_than_t_peer_still_completes() {
    // 0.5 s and 2 s late at 60 Hz: past `t_peer` (1 s for the first), within `t_join_peer` (5 s).
    for delay in [30, 120] {
        let mut net = Net::new(3, 40, &[]);
        net.peers[0].physics_delay = delay;
        net.run(20);
        let at = net.peers[VICTIM].r.now;
        net.peers[VICTIM].r.corrupt(20, at, true);
        net.pull(VICTIM, &[0], at);
        net.run(60 + 2 * delay);
        assert!(imported(&net, VICTIM), "delay {delay}: {:?}", net.peers[VICTIM].images);
        let c = net.peers[VICTIM].d.counters();
        assert_eq!((c.source_faults, c.image_failures), (0, 0), "delay {delay}: {c:?}");
        assert_eq!(net.peers[0].d.counters().serve_refused, 0, "delay {delay}");
        assert!(net.converged(), "delay {delay}");
    }
}

/// A late `NotHeld` or `Busy` from the source, crossing the parts already in hand while the import is pending, is
/// stale, not a fault, and the import completes.
#[test]
fn a_late_not_held_during_the_import_is_stale_not_a_fault() {
    let mut net = Net::new(3, 40, &[]);
    net.peers[VICTIM].r.pending_frames = 6;
    let at = damaged_then_pull(&mut net, &[20]);
    assert!(!net.peers[VICTIM].r.imports.is_empty(), "the import began");
    let root = net.peers[0].r.root_of(at);
    let k = Key::new(LineId::origin(), Frame(at));
    let (source, now) = (net.peers[0].key, net.now());
    let late = |m: Msg| m.encode().unwrap().to_vec();
    let p = &mut net.peers[VICTIM];
    let stale = p.d.counters().stale_replies;
    for m in [Msg::NotHeld { at: k, root }, Msg::Busy { at: k, root, re: 1, retry_after_us: 1_000 }] {
        let _ = p.d.receive(source, &late(m), &mut p.r, &mut p.src, now, &common::Clock);
    }
    assert_eq!(p.d.counters().stale_replies, stale + 2);
    net.run(20);
    assert!(imported(&net, VICTIM));
    assert_eq!(net.peers[VICTIM].d.counters().source_faults, 0);
}

#[test]
fn arbitrary_bytes_on_the_repair_lane_never_panic() {
    let mut net = Net::new(2, 10, &[]);
    net.run(5);
    let now = net.now();
    let p = &mut net.peers[0];
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    for len in 0..300 {
        let bytes: Vec<u8> = (0..len)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                (seed & 0xff) as u8
            })
            .collect();
        let _ = p.d.receive(key(1), &bytes, &mut p.r, &mut p.src, now, &common::Clock);
        let mut tagged = vec![4u8];
        tagged.extend_from_slice(&bytes);
        let _ = p.d.receive(key(1), &tagged, &mut p.r, &mut p.src, now, &common::Clock);
    }
    let _ = p.d.tick(now, &common::Clock, &mut p.r, &mut p.src);
}

/// A source that withholds a record's blobs, or sends a blob no row references, leaves the pull to the next donor.
#[test]
fn a_source_that_lies_about_blobs_is_left_for_the_next() {
    for how in [Lie::NoBlobs, Lie::JunkBlob] {
        let mut net = Net::new(3, 40, &[]);
        net.peers[VICTIM].r.blobs.clear();
        net.peers[0].lie = how;
        damaged_then_pull(&mut net, &[5]);
        net.run(30);
        assert_eq!(net.pulled(VICTIM).0, 1, "{how:?}: {:?}", net.peers[VICTIM].images);
        assert!(net.converged(), "{how:?}");
    }
}

/// The pad that makes object 3's record five pieces long.
const FIVE_PIECES: usize = 4 * msg::PIECE + 100;

/// A blob past the reply budget is named and pulled with the record that references it. The two are looked up together: 1 and 9
/// are neighbours in the tree.
#[test]
fn a_blob_past_the_reply_budget_is_named_and_pulled() {
    let mut net = Net::new(3, 40, &[]);
    for p in &mut net.peers {
        p.r.set_blob_len(1, 700 << 10);
        p.r.set_blob_len(9, 700 << 10);
    }
    net.peers[VICTIM].r.blobs.clear();
    damaged_then_pull(&mut net, &[5]);
    net.run(30);
    let v = &net.peers[VICTIM];
    assert_eq!(v.r.blobs.len(), 10, "the member holds every blob");
    let big: Vec<(LeafKey, Hash)> =
        [1, 9].iter().map(|n| (obj(*n), Hash::plain(&common::blob_for(&v.r.sizes, spread(*n))))).collect();
    let wants: Vec<(LeafKey, Hash)> = v
        .sent
        .iter()
        .flat_map(|m| if let Msg::BlobRequest { wants, .. } = m { wants.clone() } else { Vec::new() })
        .collect();
    assert_eq!(wants.len(), 1, "one of the two was pulled");
    assert!(big.contains(&wants[0]), "asked with the record that references it");
    assert_eq!(v.d.counters().blobs_pulled, 1);
}

/// A record longer than the reply budget is named with its length and proof, pulled in numbered pieces sized by the
/// requester to its budget, and checked once whole (@coordinator-opus).
#[test]
fn a_record_past_the_reply_budget_is_pulled_in_pieces() {
    let cfg = Config { reply_budget: 128 << 10, ..Config::default() };
    let mut net = Net::with_config(3, 40, &[], cfg);
    for p in &mut net.peers {
        p.r.pad(3, FIVE_PIECES);
    }
    damaged_then_pull(&mut net, &[3]);
    net.run(40);
    let v = &net.peers[VICTIM];
    assert_eq!(v.d.counters().pieces_pulled, 5, "{:?}", v.d.counters());
    let asks: Vec<(LeafKey, u32, u32)> = (v.sent.iter())
        .filter_map(|m| {
            if let Msg::PieceRequest { key, first, count, .. } = m { Some((*key, *first, *count)) } else { None }
        })
        .collect();
    assert_eq!(asks, vec![(obj(3), 0, 2), (obj(3), 2, 2), (obj(3), 4, 1)], "two pieces per 128 KiB request");
    assert!(net.converged());
    assert!(net.imported_only_truth(VICTIM, 0));
}

/// A piece of the wrong length is its source's fault at once; one of the right length but wrong bytes is caught by
/// the import, by its proof, once the record is whole. Either way the next donor serves, and nothing false is
/// imported.
#[test]
fn a_bad_piece_is_its_source_s_fault() {
    for how in [Lie::ShortPiece, Lie::BadPiece] {
        let cfg = Config { reply_budget: 128 << 10, ..Config::default() };
        let mut net = Net::with_config(3, 40, &[], cfg);
        for p in &mut net.peers {
            p.r.pad(3, FIVE_PIECES);
        }
        net.peers[0].lie = how;
        damaged_then_pull(&mut net, &[3]);
        net.run(40);
        let c = net.peers[VICTIM].d.counters().clone();
        assert_eq!(c.source_faults, 1, "{how:?}: {c:?}");
        assert_eq!(net.pulled(VICTIM).0, 1, "{how:?}");
        assert!(net.imported_only_truth(VICTIM, 1), "{how:?}");
        assert!(net.converged(), "{how:?}");
    }
}

/// A source that no longer holds a blob it named answers its pull `NotHeld`: the source is left, and the next one
/// serves (@fable-reviewer, 6).
#[test]
fn a_source_that_no_longer_holds_a_named_blob_is_left_and_the_next_one_serves() {
    let cfg = Config { reply_budget: 64 << 10, ..Config::default() };
    let mut net = Net::with_config(3, 40, &[], cfg);
    for p in &mut net.peers {
        p.r.set_blob_len(1, 100_000);
    }
    let h = Hash::plain(&common::blob_for(&net.peers[0].r.sizes, spread(1)));
    net.peers[VICTIM].r.blobs.remove(&h);
    net.peers[0].lie = Lie::NoPulledBlobs;
    damaged_then_pull(&mut net, &[1]);
    net.run(40);
    let v = &net.peers[VICTIM];
    let c = v.d.counters().clone();
    assert_eq!(c.source_faults, 1, "{c:?}");
    assert_eq!(c.blobs_pulled, 1, "pulled from the second source: {c:?}");
    assert!(v.r.blobs.contains_key(&h));
    assert!(net.converged());
}

/// The blobs one pull holds or has been named claim at most `R_MAX` in all (@design-reviewer's L2 on 8e3d7086): a
/// source naming about 249 MiB of blobs is left before any pull, and the next one serves.
#[test]
fn a_source_naming_more_than_r_max_of_blobs_is_left_before_any_pull() {
    let cfg = Config { reply_budget: 200, ..Config::default() };
    let mut net = Net::with_config(3, 40, &[], cfg);
    net.peers[0].lie = Lie::HugeNames;
    damaged_then_pull(&mut net, &[1]);
    net.run(60);
    let v = &net.peers[VICTIM];
    assert_eq!(v.d.counters().source_faults, 1, "{:?}", v.d.counters());
    let real: BTreeSet<Hash> = v.r.named.iter().map(|id| Hash::plain(&common::blob_for(&v.r.sizes, *id))).collect();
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
    let at = net.peers[0].r.now;
    net.pull(1, &[0], at);
    let root = net.peers[0].r.root_of(at);
    let k = Key::new(LineId::origin(), Frame(at));
    let now = net.now();
    let p = &mut net.peers[0];
    let h = Hash::plain(&common::blob_for(&p.r.sizes, spread(1)));
    // Object 1 references it; object 2 names no blob; object 5 names another.
    for (o, served) in [(obj(1), true), (obj(2), false), (obj(5), false)] {
        let m = Msg::BlobRequest { at: k, root, wants: vec![(o, h)] }.encode().unwrap().to_vec();
        let _ = p.d.receive(key(1), &m, &mut p.r, &mut p.src, now, &common::Clock);
        let out: Vec<Msg> =
            p.d.tick(now, &common::Clock, &mut p.r, &mut p.src)
                .iter()
                .map(|o| Msg::decode(&o.bytes).unwrap())
                .collect();
        let got = matches!(&out[..], [Msg::BlobReply { blobs, .. }] if blobs.len() == 1 && Hash::plain(&blobs[0]) == h);
        let refused = matches!(&out[..], [Msg::NotHeld { .. }]);
        assert!(if served { got } else { refused }, "{o:?}: {} messages", out.len());
    }
}
