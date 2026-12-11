//! (M2 F6 H2; the coordinator's ruling on a flooding or hostile member, condition 2) While one member floods or is
//! hostile, the honest members get back into step with each other: honest pairs are `InStep` again within a bounded
//! time while it goes on. Measured over the real signing path: pe-replica members (the ball pit, re-running late
//! entries as pe-app's do) over pe-agree, 3 members on 50 ms links, member 3 the culprit (faulty, no input of its
//! own), the run
//! to 16 s. pe-agree sheds an author's entries past its allowance (3 a frame x 1.25 + 30 a second, about 255 a
//! second at 60 Hz).
//!
//! Four culprits, from 1 s to 5 s (one to 31 s):
//! - **twin flood:** a twin of member 3's key sends 10 signed entries a frame (600 a second) to members 1 and 2. Member
//!   3's own node never holds them, so it serves no refetch of them (the worst case). Both members shed some of them
//!   alike, so the chain stays unlinked there and h stays held while member 3 is present (as ruled for a liar).
//! - **twin flood 30 s:** the same, from 1 s to 31 s, the run to 41 s: in step during a sustained flood, not only
//!   after.
//! - **own flood:** member 3's own node submits 10 inputs a frame (pe-agree never refuses a player's own input on its
//!   budget), so it holds and serves every one of them.
//! - **hostile:** a twin of member 3's key sends 2 crafted entries a frame, within the allowance, every seq sent so the
//!   chain links: every 5th seq is withheld for 0.5 s (a hole that fills late), every 4th has an altered twin
//!   (same seq, another payload) sent to member 2 while the first goes to member 1 (an equivocation), and every 7th is
//!   back-dated 30 frames. The row asserts that member 3's entries were served and the equivocation was seen.
//!
//! Every row asserts, on each honest member, pair 1-2 out of step at most [`OUT_OF_STEP`] at a time from 1 s to the
//! end (so the first signature's wait, about 540 ms, is in it), never `Desynced`, in step at some signature frame
//! during the span and at the end, and h held at the end exactly when the culprit lied. The rows are `#[ignore]` (44 s
//! to about 10 min each in debug).
//!
//! Measured 2026-12-10 [V] before the harness re-ran late entries: the twin floods split honest pairs for good on 2
//! of 3 seeds; `diagnose_the_twin_flood_split` showed why (a late entry below a member's time floor was never
//! stepped), and with re-runs on every row passes its bounds. The own flood's seed 13 is the closest: out of step
//! about 0.7 s just after the span, while the re-runs' swaps re-sign a few frames.

use pe_harness::ballpit::{self, AgreeMember, BallPit, BallPitRun};
use pe_harness::clock::{MS, Nanos, SEC};
use pe_harness::seamnode::{ChainSnapshot, DiagSink};
use pe_harness::sim::NodeFault;
use pe_harness::trace::{Ev, PairTrace};
use pe_seams::test_util::EntryBuilder;
use pe_seams::{Class, Frame, ObjectId, SignedEntry};

const HZ: u64 = 60;
const FROM: u64 = SEC;
const TO: u64 = 5 * SEC;
const PER_FRAME: usize = 10;
const END: u64 = 16 * SEC;
const SEEDS: [u64; 3] = [7, 11, 13];
/// The longest pair 1-2 may be out of step during a culprit's span, counted from 1 s, so the first signature's wait
/// (about 540 ms) is in it.
const OUT_OF_STEP: Nanos = SEC;
/// (@engine-architect) The sustained case: a 30 s flood, from 1 s to 31 s, the run to 41 s.
const LONG_TO: u64 = 31 * SEC;
const LONG_END: u64 = 41 * SEC;

/// The culprit's frames: from 1 s to `to`.
fn frames(to: Nanos) -> std::ops::Range<u64> {
    FROM * HZ / SEC..to * HZ / SEC
}

/// The pit with member 3 as the culprit: no pushes of its own, judged as faulty; the run to `end`.
fn base(seed: u64, end: Nanos) -> BallPit {
    let mut cfg = BallPit::new(seed, 50 * MS, 3, 48, end, 400 * MS);
    cfg.pushes.retain(|p| p.member != 3);
    cfg.hand_pushes.retain(|p| p.member != 3);
    cfg.faulty.push(3);
    cfg
}

/// A twin of member 3's key (its chain), and a ball's push with no impulse to sign (cheap to apply).
fn twin(seed: u64, ball: usize) -> (EntryBuilder, Vec<u8>) {
    let keys = ballpit::keys(3);
    let sorted = keys.sorted_keys();
    let m = (0..3).find(|&j| keys.key(j) == sorted[2]).expect("member 3's key");
    let world = ballpit::genesis(seed, 48, &keys).expect("the pit");
    let name = format!("{}{ball}", pe_world::preset::names::BALL_PREFIX);
    let ball = pe_world::preset::find(&world, &name).expect("a ball");
    (EntryBuilder::new(&keys, m), ballpit::shove_payload(ball, [0.0, 0.0, 0.0]))
}

fn send(cfg: &mut BallPit, f: u64, to: u32, entries: Vec<SignedEntry>) {
    let bytes = pe_agree::codec::encode(&pe_agree::codec::Wire::Entries(entries));
    cfg.faults.push(NodeFault::Send { from: 3, to, at: f * SEC / HZ, bytes });
}

fn twin_flood(seed: u64, to: Nanos, end: Nanos) -> BallPit {
    let mut cfg = base(seed, end);
    let (mut chain, payload) = twin(seed, 0);
    for f in frames(to) {
        let entries: Vec<_> =
            (0..PER_FRAME).map(|_| chain.next(Class::Input, Frame(f), payload.clone().into())).collect();
        for to in [1, 2] {
            send(&mut cfg, f, to, entries.clone());
        }
    }
    cfg
}

/// The hostile twin, with the seqs it forks and member 3's chain: 2 entries a frame from 1 s to 5 s, every seq sent
/// so the chain links (@neon-reviewer: with seq 1 withheld, nothing of it ever linked). Seq k is withheld for 0.5 s
/// when k is a multiple of 5 (a hole that fills late), forked when k is a multiple of 4 (the altered twin to member 2,
/// the first to member 1), and back-dated 30 frames when k is a multiple of 7.
fn hostile_forks(seed: u64) -> (BallPit, Vec<u64>, pe_seams::ChainId) {
    let mut cfg = base(seed, END);
    let mut forks = Vec::new();
    let mut chain_id = None;
    let (mut chain, payload) = twin(seed, 0);
    let (_, altered) = twin(seed, 1);
    let mut k = 0u64;
    for f in frames(TO) {
        for _ in 0..2 {
            k += 1;
            let stamp = if k.is_multiple_of(7) { Frame(f.saturating_sub(30)) } else { Frame(f) };
            let mut fork = chain.clone();
            let e = chain.next(Class::Input, stamp, payload.clone().into());
            chain_id = Some(e.entry.chain);
            if k.is_multiple_of(5) {
                for to in [1, 2] {
                    send(&mut cfg, f + 30, to, vec![e.clone()]);
                }
            } else if k.is_multiple_of(4) {
                forks.push(k);
                let alt = fork.next(Class::Input, stamp, altered.clone().into());
                send(&mut cfg, f, 1, vec![e]);
                send(&mut cfg, f, 2, vec![alt]);
            } else {
                for to in [1, 2] {
                    send(&mut cfg, f, to, vec![e.clone()]);
                }
            }
        }
    }
    (cfg, forks, chain_id.expect("a chain"))
}

/// What member `node` saw of member 3: its entries in the node's served log, the voids of them, the faults naming it
/// by kind code, and its broken promises.
struct Culprit {
    served: usize,
    voided: usize,
    faults: std::collections::BTreeMap<u16, usize>,
    broken: usize,
    equivocations: usize,
}

fn culprit(r: &BallPitRun, node: u32) -> Culprit {
    let key = ballpit::keys(3).sorted_keys()[2];
    let t = &r.run.trace;
    let served = r.finals.get(&node).map_or(0, |l| l.entries.iter().filter(|e| e.entry.author == key).count());
    let voided = t.of(node).filter(|x| matches!(x.ev, Ev::Voided { entry, .. } if entry.author == 3)).count();
    let mut faults = std::collections::BTreeMap::new();
    for x in t.of(node) {
        if let Ev::Fault { author: 3, reason } = x.ev {
            *faults.entry(reason).or_default() += 1;
        }
    }
    let broken = t.of(node).filter(|x| matches!(x.ev, Ev::BrokenPromise { author: 3, .. })).count();
    let equivocations = t.of(node).filter(|x| matches!(x.ev, Ev::Equivocation { author: 3, .. })).count();
    Culprit { served, voided, faults, broken, equivocations }
}

/// Member 3's own node submits 10 inputs a frame from 1 s to 5 s.
fn own_flood(id: u32, world: &pe_world::World, balls: &[ObjectId], node: AgreeMember) -> AgreeMember {
    let _ = world;
    if id != 3 {
        return node;
    }
    let payload = ballpit::shove_payload(balls[0], [0.0, 0.0, 0.0]);
    let mut node = node;
    for f in frames(TO) {
        for i in 0..PER_FRAME as u64 {
            node = node.submit_at((f * SEC / HZ + i) as i64, Class::Input, payload.clone());
        }
    }
    node
}

/// Pair 1-2 as `node` saw it: each state change, with its time.
fn pair_12(t: &pe_harness::trace::Trace, node: u32) -> Vec<(Nanos, PairTrace)> {
    t.of(node)
        .filter_map(|r| match &r.ev {
            Ev::Pair { a: 1, b: 2, state } => Some((r.at, *state)),
            _ => None,
        })
        .collect()
}

/// The longest stretch from `from` to `to` that `states` was not `InStep`, and whether it ended `InStep`.
fn longest_out_of_step(states: &[(Nanos, PairTrace)], from: Nanos, to: Nanos) -> (Nanos, bool) {
    let in_step = |s: &PairTrace| matches!(s, PairTrace::InStep { .. });
    let mut state = states.iter().take_while(|(at, _)| *at <= from).last().map(|(_, s)| *s);
    let mut since = if state.as_ref().is_some_and(in_step) { None } else { Some(from) };
    let mut longest = 0;
    for (at, s) in states.iter().filter(|(at, _)| *at > from && *at <= to) {
        match (since, in_step(s)) {
            (Some(b), true) => {
                longest = longest.max(at - b);
                since = None;
            }
            (None, false) => since = Some(*at),
            _ => {}
        }
        state = Some(*s);
    }
    if let Some(b) = since {
        longest = longest.max(to - b);
    }
    (longest, state.as_ref().is_some_and(in_step))
}

/// The pair's states as runs: each change of kind (or of the frame it last was in step at), with its time.
fn runs(states: &[(Nanos, PairTrace)]) -> Vec<(Nanos, String)> {
    let kind = |s: &PairTrace| match s {
        PairTrace::InStep { .. } => "InStep".to_string(),
        other => format!("{other:?}"),
    };
    let mut out: Vec<(Nanos, String)> = Vec::new();
    for (at, s) in states {
        let k = kind(s);
        if out.last().is_none_or(|(_, last)| *last != k) {
            out.push((at / MS, k));
        }
    }
    out
}

/// One MEASURED line per honest member, for a culprit from 1 s to `to` and a run to `end`: pair 1-2's longest stretch
/// out of step during the culprit's span and after it, its signature frames in step during the span, whether it ends
/// in step, and the settled frame at the end, with whether h is still held (more than 2 s behind the end).
/// One honest member's figures for a run (`report`).
struct Kept {
    node: u32,
    /// The longest stretch out of step from 1 s to the end, so one straddling the span's end counts whole.
    overall: Nanos,
    in_step_during: usize,
    desynced: usize,
    ends: bool,
    held: bool,
}

fn report(label: &str, seed: u64, r: &BallPitRun, to: Nanos, end: Nanos) -> Vec<Kept> {
    let t = &r.run.trace;
    let mut out = Vec::new();
    for node in [1, 2] {
        let states = pair_12(t, node);
        let (during, _) = longest_out_of_step(&states, FROM, to);
        let (after, ends) = longest_out_of_step(&states, to, end);
        let in_step_during =
            states.iter().filter(|(at, s)| *at > FROM && *at <= to && matches!(s, PairTrace::InStep { .. })).count();
        let signed = t.of(node).filter(|x| matches!(x.ev, Ev::SigRoot { .. })).count();
        let settled =
            t.of(node).filter_map(|x| if let Ev::Settled { frame, .. } = x.ev { Some(frame) } else { None }).max();
        let held = settled.is_none_or(|f| f + 2 * HZ < end * HZ / SEC);
        let broken = t.of(node).filter(|x| matches!(x.ev, Ev::BrokenPromise { .. })).count();
        println!(
            "MEASURED {label} seed {seed} member {node}: pair 1-2 longest out of step during the span {} ms, after it \
             {} \
             ms; in step at {in_step_during} signature frames during it; ends in step {ends}; signed {signed}; \
             settled to {settled:?} of {}, h held {held}; broken promises {broken}; runs {:?}",
            during / MS,
            after / MS,
            end * HZ / SEC,
            runs(&states)
        );
        let (overall, _) = longest_out_of_step(&states, FROM, end);
        let desynced = states.iter().filter(|(_, s)| matches!(s, PairTrace::Desynced { .. })).count();
        out.push(Kept { node, overall, in_step_during, desynced, ends, held });
    }
    out
}

/// (M2 F6 H2; the coordinator's condition 2, bounds from vdw-physics' run) Every honest member's pair
/// 1-2 is out of step at most [`OUT_OF_STEP`] at a time during the culprit's span (the first signature's wait
/// included) and after it, and ends in step; h is held at the end exactly when `held` (a liar's unlinked hole holds it,
/// as ruled). After the span a stretch is allowed: the own-node flood's late entries go through re-runs, whose swaps
/// change a few signed frames for about 0.7 s before the members are in step again (seed 13, rr1).
fn holds(label: &str, seed: u64, r: &BallPitRun, to: Nanos, end: Nanos, held: bool) {
    for k in report(label, seed, r, to, end) {
        let who = format!("{label} seed {seed} member {}", k.node);
        assert!(k.overall <= OUT_OF_STEP, "{who}: out of step {} ms at a stretch", k.overall / MS);
        assert_eq!(k.desynced, 0, "{who}: pair 1-2 desynced");
        assert!(k.in_step_during > 0, "{who}: never in step during the span");
        assert!(k.ends, "{who}: not in step at the end");
        assert_eq!(k.held, held, "{who}: h held at the end");
    }
}

#[test]
#[ignore = "M2 F6 H2 condition 2, 1-8 min in debug; run with --ignored"]
fn honest_pairs_get_back_in_step_while_a_twin_of_one_member_floods() {
    for seed in SEEDS {
        holds(
            "twin flood",
            seed,
            &ballpit::run_agree(&twin_flood(seed, TO, END)).expect("the run builds"),
            TO,
            END,
            true,
        );
    }
}

#[test]
#[ignore = "M2 F6 H2 condition 2, 1-8 min in debug; run with --ignored"]
fn honest_pairs_get_back_in_step_while_a_twin_of_one_member_floods_for_30_s() {
    for seed in SEEDS {
        let r = ballpit::run_agree(&twin_flood(seed, LONG_TO, LONG_END)).expect("the run builds");
        holds("twin flood 30 s", seed, &r, LONG_TO, LONG_END, true);
    }
}

#[test]
#[ignore = "M2 F6 H2 condition 2, 1-8 min in debug; run with --ignored"]
fn honest_pairs_get_back_in_step_while_one_members_own_node_floods() {
    for seed in SEEDS {
        let r = ballpit::run_agree_with(&base(seed, END), &own_flood).expect("the run builds");
        holds("own flood", seed, &r, TO, END, false);
    }
}

#[test]
#[ignore = "M2 F6 H2 condition 2, 1-8 min in debug; run with --ignored"]
fn honest_pairs_get_back_in_step_while_one_member_is_hostile() {
    for seed in SEEDS {
        let (cfg, forks, chain) = hostile_forks(seed);
        let sink = DiagSink::default();
        let script = |id: u32, _: &pe_world::World, _: &[ObjectId], node: AgreeMember| {
            if id < 3 { node.with_agree_diag(sink.clone(), chain) } else { node }
        };
        let r = ballpit::run_agree_with(&cfg, &script).expect("the run builds");
        // Not vacuous (@neon-reviewer): member 3's crafted entries linked and were served, and its equivocations were
        // seen. Every fork an honest member links through is recorded there (@engine-architect): none missed, none
        // other than the culprit's forks.
        let snaps = sink.lock().map(|s| s.clone()).unwrap_or_default();
        for n in [1u32, 2] {
            let end = snaps.iter().find(|s| s.node == n && s.what == "end").expect("an end snapshot");
            let through = end.served.last().copied().unwrap_or(0);
            let seen: Vec<u64> = (r.run.trace.of(n))
                .filter_map(|x| match x.ev {
                    Ev::Equivocation { author: 3, seq, .. } => Some(seq),
                    _ => None,
                })
                .collect();
            let missed: Vec<u64> = forks.iter().copied().filter(|k| *k <= through && !seen.contains(k)).collect();
            let other: Vec<u64> = seen.iter().copied().filter(|k| !forks.contains(k)).collect();
            println!(
                "MEASURED hostile seed {seed} member {n}: serves member 3's chain to seq {through}, equivocations at \
                 {seen:?}"
            );
            assert!(
                missed.is_empty(),
                "hostile seed {seed} member {n}: forks linked through but not recorded {missed:?}"
            );
            assert!(other.is_empty(), "hostile seed {seed} member {n}: equivocations at seqs not forked {other:?}");
        }
        let seen: Vec<Culprit> = [1, 2].iter().map(|&n| culprit(&r, n)).collect();
        for (n, c) in [1, 2].iter().zip(&seen) {
            println!(
                "MEASURED hostile seed {seed} member {n}: member 3 served {}, voided {}, faults {:?}, equivocations \
                 {}, broken \
                 promises {}",
                c.served, c.voided, c.faults, c.equivocations, c.broken
            );
        }
        for (n, c) in [1, 2].iter().zip(&seen) {
            assert!(c.served > 0, "hostile seed {seed} member {n}: none of member 3's entries was served");
        }
        assert!(
            seen.iter().all(|c| c.equivocations > 0),
            "hostile seed {seed}: an honest member never saw member 3 equivocate"
        );
        holds("hostile", seed, &r, TO, END, true);
    }
}

/// `seqs` as ranges, `a-b` or `a`.
fn ranges(seqs: &[u64]) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut it = seqs.iter().copied().peekable();
    while let Some(a) = it.next() {
        let mut b = a;
        while it.peek() == Some(&(b + 1)) {
            b = it.next().unwrap_or(b);
        }
        out.push(if a == b { format!("{a}") } else { format!("{a}-{b}") });
    }
    if out.is_empty() { "none".to_string() } else { out.join(",") }
}

/// The longest run 1..=n of `seqs`: the linked prefix.
fn linked(seqs: &[u64]) -> u64 {
    let mut n = 0;
    for &s in seqs {
        if s == n + 1 {
            n = s;
        } else if s > n + 1 {
            break;
        }
    }
    n
}

fn minus(a: &[u64], b: &[u64]) -> Vec<u64> {
    a.iter().copied().filter(|x| b.binary_search(x).is_err()).collect()
}

fn describe(s: &ChainSnapshot) -> String {
    let sig = s.sig_frame.map_or(String::new(), |f| {
        let (n, top) = (s.below_sig.len(), s.below_sig.last());
        format!(" signed frame {f} with h {:?}: member 3's entries below it {n} (highest {top:?});", s.settled)
    });
    format!(
        "member {} at {} ms ({}):{sig} kept_from {}, settled {:?}, present {}; held {} (linked to {}; {}), served {} \
         (linked to {}; {}); [{}]; {}",
        s.node,
        s.at as u64 / MS,
        s.what,
        s.kept_from,
        s.settled,
        s.present,
        s.held.len(),
        linked(&s.held),
        ranges(&s.held),
        s.served.len(),
        linked(&s.served),
        ranges(&s.served),
        s.counters,
        s.replica
    )
}

/// (M2 F6 H2, the coordinator's) What keeps the honest members' sets apart under the twin flood: member 3's
/// chain as members 1 and 2 hold and serve it at each one's first `CatchingUp` and at the end, what one holds that
/// the other lacks, and both members' signatures at the last frame in step and the first one after it.
#[test]
#[ignore = "a diagnostic (M2 F6 H2); run with --ignored --nocapture"]
fn diagnose_the_twin_flood_split() {
    for seed in [11u64] {
        let cfg = twin_flood(seed, TO, END);
        // Member 3's chain, and its seq 629 (stamped 122), the entry member 2 links late, rebuilt as twin_flood signs
        // it.
        let (mut b, payload) = twin(seed, 0);
        let (mut chain, mut watched) = (None, None);
        for f in frames(TO) {
            for _ in 0..PER_FRAME {
                let e = b.next(Class::Input, Frame(f), payload.clone().into());
                chain = Some(e.entry.chain);
                if e.entry.seq == 629 {
                    watched = Some(e.id());
                }
            }
        }
        let (chain, watched) = (chain.expect("a chain"), watched.expect("seq 629"));
        let sink = DiagSink::default();
        let script = |id: u32, _: &pe_world::World, _: &[ObjectId], node: AgreeMember| {
            if id < 3 { node.with_agree_diag(sink.clone(), chain).with_diag_entry(watched) } else { node }
        };
        let r = ballpit::run_agree_with(&cfg, &script).expect("the run builds");
        let snaps = sink.lock().map(|s| s.clone()).unwrap_or_default();
        for s in &snaps {
            println!("DIAG seed {seed} {}", describe(s));
        }
        for what in ["first CatchingUp", "end"] {
            let one = snaps.iter().find(|s| s.node == 1 && s.what == what);
            let two = snaps.iter().find(|s| s.node == 2 && s.what == what);
            let (Some(one), Some(two)) = (one, two) else { continue };
            println!(
                "DIAG seed {seed} {what}: held by 1 not 2: {}; held by 2 not 1: {}; served by 1 not 2: {}; served by 2 \
                 not 1: {}",
                ranges(&minus(&one.held, &two.held)),
                ranges(&minus(&two.held, &one.held)),
                ranges(&minus(&one.served, &two.served)),
                ranges(&minus(&two.served, &one.served))
            );
        }
        // Both members' signatures around the split: the last frame in step, and the next signature frames.
        let t = &r.run.trace;
        for n in [1, 2] {
            let bp: Vec<String> = (t.of(n))
                .filter_map(|x| match x.ev {
                    Ev::BrokenPromise { author, stamp } => {
                        Some(format!("author {author} stamp {stamp} at {} ms", x.at / MS))
                    }
                    _ => None,
                })
                .collect();
            println!("DIAG seed {seed} member {n} broken promises: {bp:?}");
        }
        let last = pair_12(t, 1).iter().rev().find_map(|(_, s)| match s {
            PairTrace::CatchingUp { last_in_step } => *last_in_step,
            _ => None,
        });
        if let Some(last) = last {
            for f in [last, last + 24, last + 48] {
                let sigs: Vec<(u32, [u8; 32], [u8; 32])> = (t.records.iter())
                    .filter_map(|x| match x.ev {
                        Ev::SigRoot { frame, digest, root, .. } if frame == f && x.node < 3 => {
                            Some((x.node, digest, root))
                        }
                        _ => None,
                    })
                    .collect();
                let short = |h: &[u8; 32]| h[..4].iter().map(|b| format!("{b:02x}")).collect::<String>();
                let line: Vec<String> =
                    sigs.iter().map(|(n, d, r)| format!("member {n} digest {} root {}", short(d), short(r))).collect();
                let one: Vec<_> = sigs.iter().filter(|x| x.0 == 1).collect();
                let two: Vec<_> = sigs.iter().filter(|x| x.0 == 2).collect();
                let verdict = match (one.last(), two.last()) {
                    (Some(a), Some(b)) if a.1 == b.1 && a.2 != b.2 => "SETS MATCH, ROOTS DIFFER (another bug)",
                    (Some(a), Some(b)) if a.1 == b.1 => "sets and roots match",
                    (Some(_), Some(_)) => "sets differ",
                    _ => "not both signed",
                };
                println!("DIAG seed {seed} frame {f}: {verdict}; {}", line.join("; "));
            }
        }
    }
}
