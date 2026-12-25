//! What the log on disk is kept for (M3 A8 1f; `Node::release_log`): in step it holds the last `merge_window_s` and 60
//! s, and it goes further back only for what a present member can still need. `merge_window_s` is 1 s here, so 61 s.

use super::*;
use crate::node::log_keep::{FREE_FLOOR, FREE_LAST, FREE_WARN, GROWN_FIRST};
use pe_seams::{ChainHead, EntrySource, LogNote, SigPoint};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// `s`'s nodes, each with a log on disk of 16 KiB segments (about half a second of two members' entries).
fn logs(s: &mut Sim) {
    s.clock = Clock(60);
    let nodes = std::mem::take(&mut s.nodes);
    s.nodes = nodes.into_iter().map(|n| n.with_spill(log())).collect();
}

fn log() -> Box<dyn crate::spill::SpillLog> {
    log_on(None)
}

/// A log on a drive of this many bytes, if any (it can say how much is free then).
fn log_on(drive: Option<Arc<AtomicU64>>) -> Box<dyn crate::spill::SpillLog> {
    let mut fs = crate::store::SimFs::new();
    fs.drive = drive;
    let dir = std::path::Path::new("spill");
    Box::new(crate::spill::Spill::create_with(fs, dir, crate::spill::DEFAULT_CAP_BYTES, 16 << 10).unwrap())
}

fn short(c: &mut NodeConfig) {
    (c.keep_s, c.merge_window_s) = (1.0, 1.0);
}

fn present(s: &Sim) -> Frame {
    s.clock.frame_at(HostTime(s.now)).unwrap()
}

/// Whether member `i`'s log on disk still answers for `f`.
fn reads(s: &Sim, i: usize, f: Frame) -> bool {
    assert!(f < s.nodes[i].kept_from(), "frame {f:?} is still in memory");
    s.nodes[i].entries_spilled(f).is_some()
}

fn bytes(s: &Sim, i: usize) -> u64 {
    s.nodes[i].spill_state().expect("a log").0
}

/// The oldest frame member `i`'s log answers for, to a second.
fn low(s: &Sim, i: usize) -> u64 {
    let kept = s.nodes[i].kept_from().0;
    (0..kept).step_by(60).find(|f| reads(s, i, Frame(*f))).unwrap_or(kept)
}

/// Everyone in step: the log holds its window and no more, however long the session. Red before: it grew without end.
#[test]
fn in_step_the_log_stays_within_its_window() {
    let mut s = Sim::with(2, 9301, short);
    logs(&mut s);
    s.run(75_000);
    let early = bytes(&s, 0);
    s.run(200_000);
    let late = bytes(&s, 0);
    let (low, now) = (low(&s, 0), present(&s).0);
    eprintln!("{early} bytes at 75 s, {late} at 200 s; answers from {low}, present {now}");
    assert!(late < early * 6 / 5, "{late} bytes at 200 s against {early} at 75 s");
    assert!(low <= now - 61 * 60, "frame {} is inside the window and gone (answers from {low})", now - 61 * 60);
}

/// A member silent for 2 min is still present: its whole absence stays on the others' logs, both sides hold all of it
/// after it returns, and then the logs go back to their window. Red with the present members' needs left out.
#[test]
fn a_silent_member_s_whole_absence_stays_until_it_is_back() {
    let mut s = Sim::with(2, 9302, short);
    logs(&mut s);
    s.partition = Some((1, 10_000, 130_000));
    s.run(130_000);
    let at = Frame(10 * 60);
    for i in 0..2 {
        assert!(reads(&s, i, at), "member {i} let go of the absence's first frames (answers from {})", low(&s, i));
    }
    let n = [s.submitted[0].len() as u64, s.submitted[1].len() as u64];
    s.run(220_000);
    for i in 0..2 {
        for (j, n) in n.into_iter().enumerate() {
            let key = pe_log::ChainKey { author: s.keys.key(j), chain: s.builders[j].chain() };
            let linked = s.nodes[i].linked_seq(&key);
            assert!(linked >= n, "member {i} links member {j}'s chain through {linked} of {n} made by then");
        }
        let (low, now) = (low(&s, i), present(&s).0);
        assert!(low > 130 * 60, "member {i} still keeps the absence: answers from {low} at {now}");
    }
}

/// A one-way fault: member 0 hears member 1, so its settled frame moves on, while member 1 hears nothing of it for 2
/// min. Member 0 keeps what member 1's receipts lack, and serves it when the link heals. Red with the receipts left
/// out: member 0's log no longer held the first of it.
#[test]
fn what_a_member_never_got_stays_though_it_is_heard_here() {
    let mut s = Sim::with(2, 9303, short);
    logs(&mut s);
    s.link_down = Some((0, 1, 10_000, 130_000));
    s.run(130_000);
    let h = s.final_frame(0);
    assert!(h.0 > 120 * 60, "member 0 hears member 1, so its settled frame moves on: {h:?}");
    let key = pe_log::ChainKey { author: s.keys.key(0), chain: s.builders[0].chain() };
    let got = s.nodes[1].linked_seq(&key);
    let first = s.submitted_at[0][got as usize];
    assert!(first.0 < 12 * 60, "the row needs member 1 to lack member 0's entries from about 10 s: {first:?}");
    assert!(reads(&s, 0, first), "member 0 let go of what member 1 lacks (answers from {})", low(&s, 0));
    let made = s.submitted[0].len() as u64;
    s.run(200_000);
    assert!(s.nodes[1].linked_seq(&key) >= made, "member 1 never got all of it: {}", s.nodes[1].linked_seq(&key));
}

/// Member 0 starts again from a world 1 s back, which has all that it holds itself there.
fn newer_world(s: &mut Sim) {
    let base = Frame(present(s).0 - 60);
    let heads: Vec<ChainHead> = (0..s.nodes.len())
        .map(|i| {
            let k = pe_log::ChainKey { author: s.keys.key(i), chain: s.builders[i].chain() };
            let held = s.nodes[0].linked_seq(&k) as usize;
            let seq = s.submitted_at[i].iter().take(held).rposition(|at| *at < base).expect("it plays") + 1;
            ChainHead { chain: k.chain, author: k.author, seq: seq as u64, entry: s.submitted[i][seq - 1] }
        })
        .collect();
    let table = Agreement::present_table(&s.nodes[0]);
    s.nodes[0].rebase(crate::JoinBase { frame: base, table, heads });
}

/// (@design-reviewer) A member that starts from a newer world every 20 s, as a slow machine does, everyone in step: its log
/// on disk still goes back to its window, as the log of a member that never did. Red if what is kept over a re-base were never
/// let go of.
#[test]
fn newer_worlds_in_step_leave_the_log_at_its_window() {
    let mut s = Sim::with(2, 9321, short);
    logs(&mut s);
    for t in 4..=10 {
        s.run(t * 20_000);
        newer_world(&mut s);
    }
    s.run(210_000);
    let (mine, theirs) = (bytes(&s, 0), bytes(&s, 1));
    eprintln!("{mine} bytes after seven newer worlds, {theirs} at a member that took none");
    assert!(mine < theirs * 6 / 5, "{mine} bytes on disk against {theirs}");
}

/// (Found by @diverge-eng) What is still read starts below what is left of the log: the rest stays until it is done. Red with
/// a read that no longer reaches holding nothing: the log goes on being let go of under the reads above it.
#[test]
fn a_read_from_below_what_is_left_keeps_the_rest() {
    let mut s = Sim::with(2, 9322, short);
    logs(&mut s);
    s.run(100_000);
    let left = low(&s, 0);
    assert!(left > 20 * 60, "the row needs the first frames gone: answers from {left}");
    while s.now < 150_000 * MS {
        EntrySource::rerun_reads_from(&mut s.nodes[0], Some(Frame(60)));
        let t = s.now / MS;
        s.run(t + 1_000);
    }
    assert!(low(&s, 0) <= left + 60, "frames still read went: answers from {}, before from {left}", low(&s, 0));
    EntrySource::rerun_reads_from(&mut s.nodes[0], None);
    s.run(155_000);
    assert!(low(&s, 0) > 60 * 60, "it is done, and the log stays: answers from {}", low(&s, 0));
}

/// Member 2 is heard but hears nothing for 2 min. Meanwhile member 0 starts again from a world 1 s back, as when it takes
/// another player's: its log keeps what member 2 lacks all the same, from well below that world, and serves it. Red with
/// every member taken to hold all there is below the base: member 0's log no longer held the first of it.
#[test]
fn what_a_member_never_got_stays_after_this_one_starts_from_a_newer_world() {
    let mut s = Sim::with(3, 9320, short);
    logs(&mut s);
    s.deaf = Some((2, 10_000, i64::MAX));
    s.run(100_000);
    let key = |s: &Sim, i: usize| pe_log::ChainKey { author: s.keys.key(i), chain: s.builders[i].chain() };
    newer_world(&mut s);
    s.run(130_000);
    let h = s.final_frame(0);
    assert!(h.0 > 120 * 60, "member 0 hears member 2, so its settled frame moves on: {h:?}");
    let got = s.nodes[2].linked_seq(&key(&s, 0));
    let first = s.submitted_at[0][got as usize];
    assert!(first.0 < 12 * 60, "the row needs member 2 to lack member 0's entries from about 10 s: {first:?}");
    // Member 2 asks for the first 20 of them.
    let (author, chain, from_seq) = (s.keys.key(0), s.builders[0].chain(), got + 1);
    let ask = crate::codec::encode(&crate::codec::Wire::FetchRange { author, chain, from_seq, count: 20 });
    let (asker, clock, mut now) = (s.keys.key(2), s.clock, s.now);
    s.nodes[0].receive(asker, Lane::Protocol, &ask, HostTime(now)).expect("taken");
    let mut sent = std::collections::BTreeSet::new();
    for _ in 0..200 {
        now += MS;
        for o in s.nodes[0].tick(HostTime(now), &clock) {
            if o.to == asker
                && let Ok(crate::codec::Wire::Entries(es)) = crate::codec::decode(&o.bytes)
            {
                sent.extend(es.iter().filter(|e| e.entry.author == author).map(|e| e.entry.seq));
            }
        }
    }
    let all = (from_seq..from_seq + 20).all(|q| sent.contains(&q));
    assert!(all, "member 0 let go of what member 2 lacks from {from_seq} on: it sent {sent:?}");
}

/// A player who can't keep up asks for a world from a frame its memory has left. What it holds past that world's heads lies on
/// disk, and one item stood for it at the lowest stamp any of it could have: so every such world was refused, though it
/// left nothing out. The log on disk says what is there: nothing past a world with everything below its frame, a chain
/// quiet for half a second before that among them; and the one entry past a head that lacks it. Red with the items taken as they
/// are: one for each chain.
#[test]
fn a_world_from_below_memory_that_lacks_nothing_leaves_nothing_out() {
    let mut s = Sim::with(3, 9331, short);
    logs(&mut s);
    s.per_frame = vec![Some((1, 0)); 3];
    s.run(10_000);
    (s.per_frame[2], s.every_ms[2]) = (None, 0);
    s.run(10_500);
    let g = present(&s);
    s.per_frame[2] = Some((1, 0));
    s.run(20_000);
    let node = &s.nodes[0];
    assert!(g.0 + 60 < node.kept_from().0, "the row needs frame {g:?} below memory ({:?})", node.kept_from());
    let mut heads = super::admission::heads_below(&s, &[0, 1, 2], g);
    let floors: Vec<bool> = heads
        .iter()
        .map(|h| h.seq < node.log_floor_for_test(&pe_log::ChainKey { author: h.author, chain: h.chain }))
        .collect();
    assert_eq!(floors, [true; 3], "entries of each chain past the heads have left memory");
    assert_eq!(node.entries_past(&heads, g), Some(vec![]));
    heads[1].seq -= 1;
    let past = node.entries_past(&heads, g).expect("read");
    assert_eq!(past.iter().map(|(c, q, _)| (*c, *q)).collect::<Vec<_>>(), [(heads[1].chain, heads[1].seq + 1)]);
    // Only so much is read between two ticks, however often it is asked: then the items stay, and the world is refused.
    heads[1].seq += 1;
    let refused = (0..200).filter(|_| node.entries_past(&heads, g) != Some(vec![])).count();
    assert!(refused > 100, "{refused} of 200 refused");
    let (at, clock) = (HostTime(s.now + 1), s.clock);
    let _ = s.nodes[0].tick(at, &clock);
    assert_eq!(s.nodes[0].entries_past(&heads, g), Some(vec![]), "read again after a tick");
}

/// (Case 44, found by @provenance-eng) A return went in with a start 85 s back that had everything from before it. What came after that start had left memory, and one item for each chain stood for it, stamped a few
/// seconds too low: so it read as an action from before the start that was missing, and the player gave up their part of the world for it. The read from where the last one stopped goes by the disk too:
/// nothing past a start that has all before its frame, at any frame, and the one entry past a read that lacks it. Red with the items taken as they are.
#[test]
fn a_start_from_below_memory_that_lacks_nothing_lacks_nothing_when_read_on() {
    let mut s = Sim::with(3, 9331, short);
    logs(&mut s);
    s.per_frame = vec![Some((1, 0)); 3];
    s.run(10_000);
    let g = present(&s);
    s.run(20_000);
    let node = &s.nodes[0];
    assert!(g.0 + 90 < node.kept_from().0, "the row needs frame {g:?} below memory ({:?})", node.kept_from());
    for f in (g.0..g.0 + 30).map(Frame) {
        let heads = super::admission::heads_below(&s, &[0, 1, 2], f);
        let mut reads: Vec<pe_seams::ChainRead> = (heads.iter())
            .map(|h| pe_seams::ChainRead { chain: h.chain, author: h.author, after: h.seq, holes: Vec::new() })
            .collect();
        for r in &reads {
            let floor = node.log_floor_for_test(&pe_log::ChainKey { author: r.author, chain: r.chain });
            assert!(r.after < floor, "entries of each chain past the reads have left memory");
        }
        assert_eq!(node.entries_past_from(&reads, f), Some(vec![]), "at {f:?}");
        reads[1].after -= 1;
        let past = node.entries_past_from(&reads, f).expect("read");
        let of: Vec<_> = past.iter().map(|(a, c, ..)| (*a, *c)).collect();
        assert_eq!(of, [(reads[1].author, reads[1].chain)], "at {f:?}: the one that is missing");
        assert!(past[0].3 < f, "{past:?}");
    }
}

/// (@chunks-reviewer) Member 2 heard nothing for some seconds and started again from the others' world, so its log has a hole before that world's frame. A read from there on lacks nothing, also if the log
/// counts as whole only from later on. One that ends before the hole does lack something, and the first action found after the hole doesn't say otherwise. Red with that one taken for the next, and with
/// the items taken as they are.
#[test]
fn a_hole_from_a_newer_world_isn_t_taken_for_nothing_lacking() {
    let mut s = Sim::with(3, 9332, short);
    logs(&mut s);
    s.per_frame = vec![Some((1, 0)); 3];
    s.deaf = Some((2, 10_000, 16_000));
    s.run(15_000);
    let key = |s: &Sim, i: usize| pe_log::ChainKey { author: s.keys.key(i), chain: s.builders[i].chain() };
    let zero = key(&s, 0);
    let got = s.nodes[2].linked_seq(&zero);
    let base = Frame(present(&s).0 - 60);
    let first = s.submitted_at[0][got as usize];
    assert!(first.0 + 120 < base.0, "the row needs a hole: from {first:?} to {base:?}");
    let table = Agreement::present_table(&s.nodes[2]);
    let heads = super::admission::heads_below(&s, &[0, 1, 2], base);
    s.nodes[2].rebase(crate::JoinBase { frame: base, table, heads });
    s.run(30_000);
    let to_read = |s: &Sim, f: Frame| -> Vec<pe_seams::ChainRead> {
        (super::admission::heads_below(s, &[0, 1, 2], f).iter())
            .map(|h| pe_seams::ChainRead { chain: h.chain, author: h.author, after: h.seq, holes: Vec::new() })
            .collect()
    };
    for later in [false, true] {
        if later {
            let kept = s.nodes[2].kept_from();
            for k in [0, 1, 2].map(|i| key(&s, i)) {
                s.nodes[2].whole_only_from(&k, kept);
            }
        }
        let node = &s.nodes[2];
        assert!(base.0 + 90 < node.kept_from().0, "the row needs {base:?} below memory ({:?})", node.kept_from());
        for f in (base.0..base.0 + 30).map(Frame) {
            assert_eq!(node.entries_past_from(&to_read(&s, f), f), Some(vec![]), "at {f:?}, later {later}");
        }
        let mut reads = to_read(&s, base);
        reads[0].after = got;
        let past = node.entries_past_from(&reads, base).expect("read");
        let of: Vec<_> = past.iter().map(|(a, c, ..)| (*a, *c)).collect();
        assert_eq!(of, [(zero.author, zero.chain)], "the hole, later {later}");
    }
}

/// A kick ends what the log is kept for on a silent member's account.
#[test]
fn a_kick_lets_the_silent_member_s_absence_go() {
    let mut s = Sim::with(3, 9304, short);
    logs(&mut s);
    s.run(10_000);
    s.cut_off = Some(2);
    s.run(100_000);
    assert!(low(&s, 0) <= 10 * 60, "member 2's absence is kept while it is present");
    let payload = pe_seams::Remove { key: s.keys.key(2), reason: pe_seams::RemoveReason::Admin }.encode();
    let at = present(&s);
    let e = s.builders[0].next_unsigned(Class::Protocol, at, payload);
    let e = s.nodes[0].submit(e).expect("own Remove refused");
    s.submitted[0].push(e.id());
    s.submitted_at[0].push(at);
    s.run(105_000);
    for i in 0..2 {
        assert!(low(&s, i) > 40 * 60 - 120, "member {i} still keeps a kicked member's absence: from {}", low(&s, i));
    }
}

/// The replica's tail holds the log: a re-run reads up from it, and may still be running when its absence is over. So
/// does a caller's pin.
#[test]
fn the_replica_s_tail_and_a_pin_hold_the_log() {
    let mut s = Sim::with(2, 9305, short);
    logs(&mut s);
    s.run(5_000);
    EntrySource::keep_from(&mut s.nodes[0], Frame(200));
    s.nodes[1].pin_log(Some(Frame(200)));
    s.run(100_000);
    for i in 0..2 {
        assert!(reads(&s, i, Frame(200)), "member {i} let go of frame 200: answers from {}", low(&s, i));
    }
    let to = Frame(present(&s).0 - 60);
    EntrySource::keep_from(&mut s.nodes[0], to);
    s.nodes[1].pin_log(None);
    s.run(102_000);
    for i in 0..2 {
        assert!(!reads(&s, i, Frame(200)), "member {i} keeps frame 200 with nothing holding it");
    }
}

/// Member `j` starts from an image at `base` holding what member 0 holds below it, with a log on disk.
fn join(s: &mut Sim, j: usize, base: Frame) {
    let table = Agreement::present_table(&s.nodes[0]);
    let mut cfg = s.base.clone();
    cfg.members = (0..j).map(|i| s.keys.key(i)).collect();
    cfg.members.sort();
    short(&mut cfg);
    let node = Node::awaiting_base(cfg, Box::new(s.keys.signer(j)), Box::new(s.keys.clone()), HostTime(s.now));
    s.nodes[j] = node.with_spill(log());
    s.builders[j] = EntryBuilder::new(&s.keys, j);
    s.absent[j] = false;
    let heads: Vec<ChainHead> = (0..j)
        .filter_map(|i| {
            let (author, chain) = (s.keys.key(i), s.builders[i].chain());
            let held = s.nodes[0].linked_seq(&pe_log::ChainKey { author, chain }) as usize;
            let seq = s.submitted_at[i].iter().take(held).rposition(|at| *at < base)? + 1;
            Some(ChainHead { chain, author, seq: seq as u64, entry: s.submitted[i][seq - 1] })
        })
        .collect();
    s.nodes[j].rebase(crate::JoinBase { frame: base, table, heads });
    s.every_ms[j] = s.every_ms[0];
}

/// An author that stopped before a member's base is never in that member's `Progress` (it names only heads past its
/// base), and doesn't hold the log on its account: one that stopped before the admission by its stamp, one that
/// stopped after it by the entry set the two last signed alike.
#[test]
fn an_author_silent_since_before_a_member_s_base_doesn_t_hold_the_log() {
    for (seed, after_admit) in [(9306u64, false), (9307, true)] {
        let mut s = Sim::with_joiners(3, 2, seed);
        for n in s.nodes.iter_mut() {
            n.set_log_for_test(1.0, 1.0);
        }
        logs(&mut s);
        s.run(1_500);
        if !after_admit {
            s.every_ms[1] = 0;
        }
        let t = s.now / MS;
        s.run(t + 300);
        let _ = admit(&mut s, 0, 2, 1);
        let t = s.now / MS;
        s.run(t + 1_000);
        s.every_ms[1] = 0;
        let t = s.now / MS;
        s.run(t + 1_000);
        // Member 2's image is above member 1's last entry.
        let base = Frame(present(&s).0 - 20);
        assert!(*s.submitted_at[1].last().unwrap() < base, "seed {seed}: member 1 stopped before the image");
        join(&mut s, 2, base);
        // Everyone signs the same entry set at a grid frame more than 60 s past the image (the simulator's replicas
        // sign nothing).
        s.run(85_000);
        let f = Frame(4_800);
        assert!(f.0 > base.0 + 3_600 && f < present(&s), "seed {seed}: frame {f:?} is past the image at {base:?}");
        for n in s.nodes.iter_mut() {
            Agreement::sign_frame(n, SigPoint { frame: f, digest: Hash::of("d", b"set"), root: Hash::of("r", b"r") });
        }
        s.run(110_000);
        let (low, now) = (low(&s, 0), present(&s).0);
        eprintln!("seed {seed}: member 0 answers from {low} at {now}");
        assert!(low > 1_500, "seed {seed}: member 1, idle since before member 2's base, holds the log from {low}");
    }
}

/// (@engine-architect's and @neon-reviewer's High) A chain that starts while a member is away, long after the log let
/// go of the frames at that member's admission, is one the member never named. Its absence stays all the same, and it
/// gets everything once it is back. Silent, and with only what is sent to it lost. Red when such a chain counts from
/// the admission and a need the log can't reach ends the member's others.
#[test]
fn a_chain_started_during_an_absence_doesn_t_end_it() {
    for (seed, one_way) in [(9313u64, false), (9314, true)] {
        let mut s = Sim::with_joiners(3, 2, seed);
        for n in s.nodes.iter_mut() {
            n.set_log_for_test(1.0, 1.0);
        }
        logs(&mut s);
        s.run(120_000);
        assert!(low(&s, 0) > 3_000, "one way {one_way}: the row needs the log past member 1's admission");
        if one_way {
            s.links_down = vec![(0, 1, 120_000, 240_000), (2, 1, 120_000, 240_000)];
        } else {
            s.partition = Some((1, 120_000, 240_000));
        }
        s.run(125_000);
        let _ = admit(&mut s, 0, 2, 1);
        s.run(126_500);
        let base = Frame(present(&s).0 - 20);
        join(&mut s, 2, base);
        s.run(239_000);
        let first = Frame(121 * 60);
        assert!(reads(&s, 0, first), "one way {one_way}: member 1's absence went: answers from {}", low(&s, 0));
        assert_eq!(notes(&mut s), [], "one way {one_way}");
        let made = [0, 1, 2].map(|j| s.submitted[j].len() as u64);
        assert!(made[2] > 1_000, "one way {one_way}: the row needs member 2 to play: {made:?}");
        s.run(330_000);
        for (j, made) in made.into_iter().enumerate() {
            let key = pe_log::ChainKey { author: s.keys.key(j), chain: s.builders[j].chain() };
            let linked = [0, 1].map(|i| s.nodes[i].linked_seq(&key));
            assert!(linked[0] >= made && linked[1] >= made, "one way {one_way}: {made} of member {j}'s: {linked:?}");
        }
        assert!(low(&s, 0) > 240 * 60, "one way {one_way}: the absence stays past its end: from {}", low(&s, 0));
    }
}

/// (@diverge-eng's High) A history fetch: member 2 re-bases on an image older than anything its log would keep, and a
/// job reads up from there, below its replica's tail. Every frame it reads is the others' whole frame, though the log
/// is looked at each second meanwhile; then the log goes back to its window. Also where the log had let go of those
/// frames before the re-base (`risen`). The others are pinned, as whoever serves such an image will be. Red without the
/// job's frame as a hold, and with `risen` when the log's cover stays above the base.
#[test]
fn a_history_fetch_keeps_its_log_until_its_job_has_read_it() {
    for (seed, risen) in [(9315u64, false), (9316, true)] {
        let mut s = Sim::with(3, seed, short);
        logs(&mut s);
        s.run(15_000);
        for i in 0..if risen { 2 } else { 3 } {
            s.nodes[i].pin_log(Some(Frame(900)));
        }
        s.run(150_000);
        let g = Frame(1_200);
        assert_eq!(low(&s, 2) > g.0, risen, "risen {risen}: member 2 answers from {}", low(&s, 2));
        let table = Agreement::present_table(&s.nodes[0]);
        let heads = super::admission::heads_below(&s, &[0, 1, 2], g);
        s.nodes[2].pin_log(None);
        s.nodes[2].rebase(crate::JoinBase { frame: g, table, heads });
        let ids = |s: &Sim, i: usize, f: Frame| -> Option<Vec<EntryRef>> {
            let mut v: Vec<EntryRef> = s.nodes[i].entries_spilled(f)?.iter().map(|e| e.id()).collect();
            v.sort();
            Some(v)
        };
        let (mut fed, end, mut carried) = (g, Frame(9_000), 0);
        while fed < end {
            assert!(s.now < 400_000 * MS, "risen {risen}: the job stands at {fed:?}");
            EntrySource::rerun_reads_from(&mut s.nodes[2], Some(fed));
            EntrySource::keep_from(&mut s.nodes[2], Frame(8_990));
            let t = s.now / MS;
            s.run(t + 1_000);
            let top = s.final_frame(2).min(s.nodes[2].kept_from()).min(Frame(fed.0 + 240)).min(end);
            while fed < top {
                let (mine, theirs) = (ids(&s, 2, fed), ids(&s, 0, fed));
                assert!(theirs.is_some() && mine == theirs, "risen {risen}: frame {fed:?}: {mine:?} of {theirs:?}");
                carried += theirs.map_or(0, |v| v.len());
                fed = Frame(fed.0 + 1);
            }
        }
        assert!(carried > 5_000, "risen {risen}: only {carried} entries read");
        EntrySource::rerun_reads_from(&mut s.nodes[2], None);
        let h = s.final_frame(2);
        EntrySource::keep_from(&mut s.nodes[2], h);
        let t = s.now / MS;
        s.run(t + 3_000);
        assert!(low(&s, 2) > 7_000, "risen {risen}: the log stays with the job done: from {}", low(&s, 2));
    }
}

/// `s` as [`logs`], member 0's log on a drive with 100 GiB, which the row fills later.
fn logs_with_a_drive(s: &mut Sim) -> Arc<AtomicU64> {
    logs(s);
    let drive = Arc::new(AtomicU64::new(100 << 30));
    let n = s.nodes.remove(0).with_spill(log_on(Some(drive.clone())));
    s.nodes.insert(0, n);
    drive
}

/// Leave `free` bytes free on member 0's drive beside its log as it is now.
fn leave(s: &Sim, drive: &AtomicU64, free: u64) {
    drive.store(bytes(s, 0) + free, Ordering::Relaxed);
}

/// Run to `until_ms` with member 0's replica in step: each second its tail is the settled frame, which stands about
/// where an absence starts for as long as it lasts.
fn run_in_step(s: &mut Sim, until_ms: i64) {
    while s.now < until_ms * MS {
        let h = s.final_frame(0);
        EntrySource::keep_from(&mut s.nodes[0], h);
        let t = s.now / MS;
        s.run((t + 1_000).min(until_ms));
    }
}

fn notes(s: &mut Sim) -> Vec<LogNote> {
    let all = Agreement::log_notes(&mut s.nodes[0]);
    all.into_iter().filter(|n| !matches!(n, LogNote::Growing { .. })).collect()
}

/// Two members away, the drive full to the floor: the older absence goes, whole and at once, and it alone; the
/// younger one's work still merges when it is back. Nothing goes with more than the floor free, however full. Red
/// with the floor out: both stay.
#[test]
fn at_the_floor_only_the_older_absence_goes() {
    let mut s = Sim::with(4, 9308, short);
    let drive = logs_with_a_drive(&mut s);
    s.partition = Some((2, 10_000, 400_000));
    let away = |k: usize| (0..4).filter(move |j| *j != k).flat_map(move |j| [(k, j), (j, k)]);
    s.links_down = away(3).map(|(a, b)| (a, b, 60_000, 130_000)).collect();
    run_in_step(&mut s, 100_000);
    leave(&s, &drive, FREE_FLOOR + (1 << 20));
    run_in_step(&mut s, 104_000);
    assert!(low(&s, 0) <= 10 * 60, "with the floor free, both absences stay (answers from {})", low(&s, 0));
    assert_eq!(notes(&mut s), [], "the player is told nothing yet: member 1 holds member 0's work");
    leave(&s, &drive, FREE_FLOOR - 1);
    run_in_step(&mut s, 108_000);
    let from = low(&s, 0);
    assert!(from > 40 * 60 && from <= 60 * 60, "member 2's absence alone goes, all of it: answers from {from}");
    assert_eq!(notes(&mut s), [LogNote::LetGo { member: s.keys.key(2) }]);
    // More than the floor is free again, so nothing else goes.
    run_in_step(&mut s, 130_000);
    assert!(low(&s, 0) <= 60 * 60, "member 3's absence went too: answers from {}", low(&s, 0));
    let made = [0, 1, 3].map(|j| s.submitted[j].len() as u64);
    run_in_step(&mut s, 200_000);
    for (j, made) in [0, 1, 3].into_iter().zip(made) {
        let key = pe_log::ChainKey { author: s.keys.key(j), chain: s.builders[j].chain() };
        let linked = [0, 3].map(|i| s.nodes[i].linked_seq(&key));
        assert!(linked[0] >= made && linked[1] >= made, "member {j}'s {made} entries at 0 and 3: {linked:?}");
    }
    assert_eq!(notes(&mut s), []);
}

/// This member's own work that nobody has goes last, and the player is told a minute before it does. Freeing space in
/// that minute keeps it.
#[test]
fn own_work_nobody_has_goes_only_after_a_warning() {
    for freed in [false, true] {
        let mut s = Sim::with(2, 9309, short);
        let drive = logs_with_a_drive(&mut s);
        s.partition = Some((1, 10_000, 400_000));
        run_in_step(&mut s, 100_000);
        leave(&s, &drive, FREE_WARN - (1 << 20));
        run_in_step(&mut s, 104_000);
        assert_eq!(notes(&mut s), [LogNote::OwnGoesNext], "freed {freed}");
        run_in_step(&mut s, 170_000);
        assert!(low(&s, 0) <= 10 * 60, "freed {freed}: above the floor nothing goes: answers from {}", low(&s, 0));
        assert_eq!(notes(&mut s), [], "freed {freed}: told once");
        // Full in one go: the warning still comes first, a minute ahead.
        leave(&s, &drive, 100 << 30);
        run_in_step(&mut s, 174_000);
        leave(&s, &drive, FREE_FLOOR - (1 << 20));
        run_in_step(&mut s, 200_000);
        assert_eq!(notes(&mut s), [LogNote::OwnGoesNext], "freed {freed}");
        assert!(low(&s, 0) <= 10 * 60, "freed {freed}: it went within the minute: answers from {}", low(&s, 0));
        if freed {
            leave(&s, &drive, 100 << 30);
        }
        run_in_step(&mut s, 250_000);
        let from = low(&s, 0);
        if freed {
            assert!(from <= 10 * 60, "space was freed and it went all the same: answers from {from}");
            assert_eq!(notes(&mut s), []);
        } else {
            assert!(from > 100 * 60, "below the floor it stays for good: answers from {from}");
            let gone = LogNote::LetGo { member: s.keys.key(1) };
            assert_eq!(notes(&mut s), [gone, LogNote::OwnLetGo]);
        }
    }
}

/// At the floor, a re-run still at work on an absence that is over keeps what it reads, though the tail stands all the
/// while (a long job's does): the next absence waits for it.
#[test]
fn at_the_floor_a_running_re_run_keeps_what_it_reads() {
    let mut s = Sim::with(3, 9310, short);
    let drive = logs_with_a_drive(&mut s);
    s.run(5_000);
    s.partition = Some((2, 60_000, 400_000));
    let reading = Frame(200);
    while s.now < 180_000 * MS {
        EntrySource::rerun_reads_from(&mut s.nodes[0], Some(reading));
        EntrySource::keep_from(&mut s.nodes[0], reading);
        let t = s.now / MS;
        s.run(t + 1_000);
        // Full again each second.
        if s.now / MS >= 130_000 {
            leave(&s, &drive, FREE_FLOOR - 1);
        }
        if reading < s.nodes[0].kept_from() {
            assert!(reads(&s, 0, reading), "the frames the re-run reads went at {} ms", s.now / MS);
        }
    }
    // It is done: the tail stands at the settled frame, and member 2's absence goes, once the drive is full again.
    leave(&s, &drive, 100 << 30);
    EntrySource::rerun_reads_from(&mut s.nodes[0], None);
    run_in_step(&mut s, 182_000);
    assert!(low(&s, 0) <= 60 * 60, "the row needs member 2's absence still there: answers from {}", low(&s, 0));
    leave(&s, &drive, FREE_FLOOR - 1);
    run_in_step(&mut s, 186_000);
    assert!(low(&s, 0) > 61 * 60, "member 2's absence stays at the floor: answers from {}", low(&s, 0));
}

/// What a re-run reads and what the caller pinned hold the log at the floor only down to half of it, with an absence
/// there or without one (@diverge-eng: a full drive would cost the whole log).
#[test]
fn at_half_the_floor_a_re_run_and_a_pin_hold_nothing() {
    for (pin, away) in [(false, true), (false, false), (true, false)] {
        let what = format!("pin {pin}, an absence {away}");
        let mut s = Sim::with(3, 9312, short);
        let drive = logs_with_a_drive(&mut s);
        s.run(5_000);
        if away {
            s.partition = Some((2, 10_000, 400_000));
        }
        let run = |s: &mut Sim, until_ms: i64| {
            while s.now < until_ms * MS {
                if pin {
                    s.nodes[0].pin_log(Some(Frame(240)));
                } else {
                    EntrySource::rerun_reads_from(&mut s.nodes[0], Some(Frame(240)));
                }
                let t = s.now / MS;
                run_in_step(s, t + 1_000);
            }
        };
        run(&mut s, 100_000);
        leave(&s, &drive, FREE_FLOOR - 1);
        run(&mut s, 104_000);
        assert!(low(&s, 0) <= 240, "{what}: it holds at the floor: answers from {}", low(&s, 0));
        leave(&s, &drive, FREE_LAST - 1);
        run(&mut s, 108_000);
        assert!(low(&s, 0) > 2_000, "{what}: and not at half of it: answers from {}", low(&s, 0));
    }
}

/// An absence that went at the floor stays gone while the member is away: a chain started since doesn't bring the rest of
/// it back, which would be of no use, and nobody is told twice.
#[test]
fn an_absence_that_went_stays_gone() {
    let mut s = Sim::with_joiners(3, 2, 9318);
    for n in s.nodes.iter_mut() {
        n.set_log_for_test(1.0, 1.0);
    }
    let drive = logs_with_a_drive(&mut s);
    s.partition = Some((1, 10_000, 600_000));
    run_in_step(&mut s, 100_000);
    leave(&s, &drive, FREE_FLOOR - (1 << 20));
    run_in_step(&mut s, 170_000);
    let gone = LogNote::LetGo { member: s.keys.key(1) };
    assert_eq!(notes(&mut s), [LogNote::OwnGoesNext, gone, LogNote::OwnLetGo]);
    leave(&s, &drive, 100 << 30);
    let _ = admit(&mut s, 0, 2, 1);
    run_in_step(&mut s, 171_500);
    let base = Frame(present(&s).0 - 20);
    join(&mut s, 2, base);
    run_in_step(&mut s, 330_000);
    assert!(s.submitted[2].len() > 1_000, "the row needs member 2 to play");
    assert!(low(&s, 0) > 14_000, "what followed the absence is kept again: from {}", low(&s, 0));
    assert_eq!(notes(&mut s), []);
}

/// With no reading of the free space the byte cap applies, and an absence it ends is told like one the floor ends,
/// once, with this member's own work (@engine-architect). The rest of that absence isn't kept either.
#[test]
fn an_absence_past_the_byte_cap_is_told_of() {
    let mut s = Sim::with(2, 9317, short);
    logs(&mut s);
    let (fs, dir) = (crate::store::SimFs::new(), std::path::Path::new("spill"));
    let capped = crate::spill::Spill::create_with(fs, dir, 700 << 10, 16 << 10).unwrap();
    let n = s.nodes.remove(0).with_spill(Box::new(capped));
    s.nodes.insert(0, n);
    s.partition = Some((1, 10_000, 600_000));
    s.run(100_000);
    assert_eq!(notes(&mut s), [], "under the cap");
    s.run(400_000);
    assert_eq!(notes(&mut s), [LogNote::LetGo { member: s.keys.key(1) }, LogNote::OwnLetGo]);
    let held = bytes(&s, 0);
    assert!(held < 500 << 10, "{held} bytes: the rest of an absence that went is kept");
}

/// The bytes kept for an absence are noted at the first size to tell of, then at each doubling, and never in step.
#[test]
fn a_growing_absence_is_noted_at_each_doubling() {
    let mut s = Sim::with(2, 9311, short);
    logs(&mut s);
    s.run(100_000);
    assert_eq!(Agreement::log_notes(&mut s.nodes[0]), [], "in step");
    s.partition = Some((1, 100_000, 900_000));
    s.run(400_000);
    let sizes: Vec<u64> = (Agreement::log_notes(&mut s.nodes[0]).into_iter())
        .map(|n| match n {
            LogNote::Growing { member, bytes } if member == s.keys.key(1) => bytes,
            n => panic!("{n:?}"),
        })
        .collect();
    eprintln!("noted at {sizes:?} of {}", bytes(&s, 0));
    assert!(sizes.len() >= 3 && sizes[0] >= GROWN_FIRST, "{sizes:?}");
    assert!(sizes.windows(2).all(|w| w[1] >= w[0] / 2 * 3), "each about twice the last: {sizes:?}");
}
