//! A player whose ticks are slow, and what they take in: a newcomer came to stay at ten a second.

use super::*;
use crate::node::budget_after;

const SLOW: usize = 3;
/// What the game's newcomer needed: ms for a frame stepped again, and for an entry taken in.
const FRAME_MS: f64 = 1.6;
const ENTRY_NS: i64 = 160_000;
/// The budget pe-app gives a release build.
const BUDGET_NS: i64 = 4_000_000;

/// Three players do something three times a frame each, all of it the newcomer's business.
fn three_and_a_newcomer(seed: u64) -> Sim {
    let mut s = Sim::with(4, seed, gaps::parts);
    s.per_frame = vec![Some((3, 0)); 4];
    s.per_frame[SLOW] = Some((1, 0));
    s.nodes[SLOW].an_entry_costs_for_test(ENTRY_NS);
    s.nodes[SLOW].set_ingest_budget_for_test(BUDGET_NS);
    s
}

/// How many entries of the others the newcomer has linked, and the stamp of the first it hasn't.
fn has(s: &Sim) -> (u64, Vec<u64>) {
    let of =
        |i: usize| s.nodes[SLOW].linked_seq(&pe_log::ChainKey { author: s.keys.key(i), chain: s.builders[i].chain() });
    let each: Vec<u64> = (0..SLOW).map(of).collect();
    (each.iter().sum(), each)
}

/// One tick of the newcomer's, and what it took them, ms: it steps again from the oldest action that came in.
fn a_tick(s: &mut Sim, waited_ms: i64) -> i64 {
    let t = s.now / MS;
    let (before, each) = has(s);
    s.hitch = Some((SLOW, t + 1, t + waited_ms));
    s.run(t + waited_ms);
    let (after, now_each) = has(s);
    let present = s.clock.frame_at(HostTime(s.now)).unwrap().0;
    let oldest = (0..SLOW).filter(|i| now_each[*i] > each[*i]).map(|i| s.submitted_at[i][each[i] as usize].0).min();
    let again = oldest.map_or(0, |f| present.saturating_sub(f));
    let took = 2.0 + again as f64 * FRAME_MS + (after - before) as f64 * ENTRY_NS as f64 / 1e6;
    (took as i64).max(17)
}

/// Something else kept the newcomer's PC busy for some seconds, and thousands of actions wait. Their ticks take long, for they step again
/// what came late. They get out of it: what waits is taken in, the ticks are quick again, and it settles.
#[test]
fn a_newcomer_with_slow_ticks_gets_through_what_waits_and_is_quick_again() {
    let mut s = three_and_a_newcomer(1024);
    let mut took = 17;
    while s.now < 3_000 * MS {
        took = a_tick(&mut s, took);
    }
    assert!(
        s.nodes[SLOW].ingest_queued() < 30 && took < 40,
        "it goes well: {} wait, {took} ms",
        s.nodes[SLOW].ingest_queued()
    );
    s.nodes[SLOW].set_ingest_budget_for_test(1);
    while s.now < 7_000 * MS {
        a_tick(&mut s, 100);
    }
    s.nodes[SLOW].set_ingest_budget_for_test(BUDGET_NS);
    let waited = s.nodes[SLOW].ingest_queued();
    println!("{waited} wait");
    assert!(waited > 1_500, "only {waited} wait: the test doesn't bite");
    // Four seconds of 540, each only once: what came and waits isn't asked for.
    assert!(waited < 2_400, "{waited} wait: copies among them");
    let mut seen = Vec::new();
    took = 100;
    while s.now < 20_000 * MS {
        took = a_tick(&mut s, took);
        seen.push((s.now / MS, s.nodes[SLOW].ingest_queued(), took));
    }
    let every = seen.len().div_ceil(25);
    println!("at ms, waiting, a tick's ms: {:?}", seen.iter().step_by(every).collect::<Vec<_>>());
    let out = seen.iter().position(|(_, w, t)| *w < 30 && *t < 40).map(|i| seen[i].0);
    println!("out of it at {out:?} ms");
    // Only a few ticks fit in at all if it stays slow.
    let last = &seen[seen.len().saturating_sub(20)..];
    assert!(last.iter().all(|(_, w, t)| *w < 30 && *t < 40), "never out of it: {last:?}");
    let (h, now) = (s.final_frame(SLOW), s.clock.frame_at(HostTime(s.now)).unwrap());
    assert!(h.0 + 60 > now.0, "settled up to {h:?} at {now:?}");
    s.assert_same_final_log();
}

/// What a message costs doesn't grow with what waits already: only what it brings is looked for.
#[test]
fn a_message_costs_no_more_however_much_waits() {
    let mut s = three_and_a_newcomer(1025);
    s.run(1_000);
    s.nodes[SLOW].set_ingest_budget_for_test(1);
    let looks = |s: &mut Sim, ms: i64| {
        // One tick of the newcomer's, at the end, after all the messages.
        let before = s.nodes[SLOW].looked_for();
        let t = s.now / MS;
        s.hitch = Some((SLOW, t + 1, t + ms));
        s.run(t + ms);
        s.nodes[SLOW].looked_for() - before
    };
    let few = looks(&mut s, 400);
    for _ in 0..8 {
        looks(&mut s, 400);
    }
    let many = looks(&mut s, 400);
    let waiting = s.nodes[SLOW].ingest_queued();
    println!("{few} looked for at first, {many} with {waiting} waiting");
    assert!(waiting > 1_000, "only {waiting} wait: the test doesn't bite");
    // The tick itself looks once at all that waits.
    assert!(many < few + 2 * waiting + 200, "{many} looked for with {waiting} waiting, {few} at first");
}

/// A tick has the same share of the time however long the one before took, from 4 ms on up to 100.
#[test]
fn a_late_tick_has_as_much_more() {
    let ms = |ms: i64| budget_after(BUDGET_NS, ms * MS) / 10_000;
    assert_eq!([0, 5, 16, 100, 250, 2_000].map(ms), [400, 400, 400, 2_400, 6_000, 10_000]);
    assert_eq!(budget_after(i64::MAX, 100 * MS), i64::MAX);
    assert_eq!(budget_after(BUDGET_NS, -5), BUDGET_NS);
}

/// How a newcomer got what three others did in the `before` seconds before they were let in, a hundred actions a second each.
struct Caught {
    /// After how many ms all of it was there.
    all: i64,
    /// By how many actions what they had of the first one's newest was behind at most, once a second had gone by.
    behind: u64,
}

/// A tick of the newcomer's takes `tick` ms, and their line carries `line` bytes a second.
fn a_newcomer_catches_up(seed: u64, before: u64, tick: i64, line: Option<i64>) -> Caught {
    let mut s = Sim::build(4, 3, seed, |_, c| gaps::parts(c));
    s.every_ms = vec![10, 10, 10, 0];
    s.payload_bytes = 65;
    // As in the region cases.
    s.delay = vec![(16, 24); 4];
    s.run(2_000 + before as i64 * 1_000);
    let table = Agreement::present_table(&s.nodes[1]);
    let _ = admit(&mut s, 1, SLOW, 1);
    let admitted = s.clock.frame_at(HostTime(s.now)).unwrap();
    s.run(s.now / MS + 400);
    let base = Frame(admitted.0 - before * 60);
    let heads = admission::heads_below(&s, &[0, 1, 2], base);
    let mut cfg = s.base.clone();
    gaps::parts(&mut cfg);
    s.nodes[SLOW] = Node::awaiting_base(cfg, Box::new(s.keys.signer(SLOW)), Box::new(s.keys.clone()), HostTime(s.now));
    s.nodes[SLOW].let_in(admitted);
    s.absent[SLOW] = false;
    s.nodes[SLOW].rebase(crate::JoinBase { frame: base, table, heads });
    s.downlink = line.map(|bytes| (SLOW, bytes));
    let due: Vec<u64> =
        (0..SLOW).map(|i| s.submitted_at[i].iter().take_while(|f| **f < admitted).count() as u64).collect();
    let (from, them) = (s.now / MS, s.keys.key(SLOW));
    let first = pe_log::ChainKey { author: s.keys.key(0), chain: s.builders[0].chain() };
    let (mut behind, mut had) = (0, Vec::new());
    let all = loop {
        let t = s.now / MS;
        s.hitch = Some((SLOW, t + 1, t + tick));
        s.run(t + tick);
        // As the game's network says after each tick.
        for i in 0..SLOW {
            let owed = |((_, _), (f, to, lane, b)): (&(i64, u64), &(usize, usize, Lane, Bytes))| {
                (*f == i && *to == SLOW && *lane == Lane::Action).then_some(b.len() as u64)
            };
            let owed = s.net.iter().filter_map(owed).sum();
            Agreement::answers_owed(&mut s.nodes[i], [(them, owed)].into());
        }
        let (each, waited) = (has(&s).1, s.now / MS - from);
        if waited > had.len() as i64 * 1_000 {
            had.push(each[0]);
        }
        if waited > 1_000 {
            behind = behind.max(s.submitted[0].len() as u64 - s.nodes[SLOW].newest_seen_for_test(&first));
        }
        if each.iter().zip(&due).all(|(has, due)| has >= due) {
            break waited;
        }
        if waited > 90_000 {
            break i64::MAX;
        }
    };
    println!(
        "{before} s before, ticks of {tick} ms, a line of {line:?}: {due:?} here after {all} ms, at most {behind} behind; the first one's each second {had:?}"
    );
    Caught { all, behind }
}

/// (`l46-1116a`, `l45-1107d`) What was done before a newcomer was let in comes to them as fast as to somebody who was away, and from each player only what they did themselves. Red with it served at the ordinary rate, half
/// an answer to each question, and red with every player asked for everybody's.
#[test]
fn a_newcomer_catches_up_as_fast_as_whoever_was_away() {
    let took = [(17, 2_500), (60, 2_500), (150, 5_500)]
        .map(|(tick, most)| (a_newcomer_catches_up(1030, 60, tick, None).all, most));
    assert!(took.iter().all(|(all, most)| all < most), "(ms, at most): {took:?}");
}

/// On a slow line too, and it doesn't make what is done meanwhile come later. Red with every player asked for everybody's: each piece comes three times.
#[test]
fn a_newcomer_on_a_slow_line_catches_up_too() {
    for (line, most) in [(250_000, 29_000), (400_000, 9_000)] {
        let caught = a_newcomer_catches_up(1031, 20, 17, Some(line));
        assert!(caught.all < most && caught.behind < 200, "{} ms, {} behind, at {line}", caught.all, caught.behind);
    }
}
