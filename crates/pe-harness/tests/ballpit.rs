//! render.md 14 test 6's run (src/ballpit.rs): pe-replica members over the network with a ball-pit push. A run keeps
//! its properties (P2s against a straight S2 replay of the served log among them), every member publishes views, the same (seed, delay) gives the same views, and once the pushes are
//! final every member shows the same poses.

use pe_harness::ballpit::{self, BallPit};
use pe_harness::clock::{MS, SEC};
use pe_harness::trace::Ev;
use pe_seams::{FrameView, Offset, Pos, ViewFlags, ViewObject};

fn small(seed: u64, delay_ms: u64) -> BallPit {
    BallPit::new(seed, delay_ms * MS, 3, 48, 4 * SEC, 400 * MS)
}

#[test]
fn a_ball_pit_run_keeps_its_properties_and_every_member_shows_the_same_poses() {
    let cfg = small(7, 50);
    assert!(cfg.pushes.len() >= 5, "{:?}", cfg.pushes);
    assert!(cfg.hand_pushes.len() >= 5, "{:?}", cfg.hand_pushes);
    let r = ballpit::run(&cfg).expect("the run builds");
    let vs = r.violations();
    assert!(vs.is_empty(), "{vs:#?}");
    // P2s compared real roots: the replay has one at each frame signed, every 0.4 s once frames settle, and P2s held
    // the members' roots to it at those frames (@engine-architect's L3: a digest mismatch would compare none).
    let replay = r.replay();
    assert!(replay.len() >= 6, "the replay has {} roots", replay.len());
    let compared = pe_harness::props::p2s_compared(&r.run.trace, &replay, 0);
    assert!(compared >= 6 * cfg.members as usize, "P2s compared {compared} roots");
    for (n, views) in &r.views {
        assert!(views.len() > 100, "member {n} published {} views", views.len());
        assert!(views.windows(2).all(|w| w[0].0 <= w[1].0), "member {n}'s views in time order");
        assert!(views.iter().all(|(_, v)| v.objects.len() >= 48), "member {n}'s views draw every ball");
    }
    // Every push shows on every member. The pusher draws the lifted ball at its target (local-first). Another
    // member learns of the push a network delay and up to a cut later, so its first view of it may come after the
    // ball began to fall: it draws it in the air above the pile (0.4 to 0.9 m up, straight below the target).
    for p in &cfg.pushes {
        let ball = r.balls[p.ball];
        let to = Pos::ORIGIN.checked_add(Offset(p.to)).expect("in range");
        let mid = Pos::ORIGIN.checked_add(Offset([p.to[0], p.to[1] - 0.25, p.to[2]])).expect("in range");
        for (n, views) in &r.views {
            let (at, within) = if *n == p.member { (&to, 0.1) } else { (&mid, 0.25) };
            let seen = views.iter().any(|(_, v)| v.object(ball).is_some_and(|o| o.pos.dist2(at) < within * within));
            assert!(seen, "member {n} never shows ball {} lifted by member {} at {}", p.ball, p.member, p.at);
        }
    }
    // Each member marks exactly its own two hands as its own, and objects its rollbacks moved as corrected.
    let keys = ballpit::keys(cfg.members).sorted_keys();
    for (n, views) in &r.views {
        let me = keys[*n as usize - 1];
        for (_, v) in views {
            let own: Vec<_> = v.objects.iter().filter(|o| o.flags.contains(ViewFlags::OWN_HAND)).collect();
            assert_eq!(own.len(), 2, "member {n} marks {} hands as its own at {:?}", own.len(), v.frame);
            assert!(own.iter().all(|o| o.hand_of.is_some_and(|(m, _)| m == me)), "member {n}: another's hand marked");
        }
    }
    let corrected =
        |n| r.views[&n].iter().flat_map(|(_, v)| &v.objects).any(|o| o.flags.contains(ViewFlags::CORRECTED));
    assert!((1..=cfg.members).any(corrected), "no member's view marks a correction");
    // Every hand push shows on every member. The pusher's hand is at its target. The pusher (local-first) shows the
    // ball's upward speed gain over 1.5 m/s from the push's frame to the next (a change, so a ball already moving,
    // scattered by a landing lift, counts alike; design-reviewer's Low on 338073c1). The ball is in the air for about
    // 0.4 s, longer than a remote member takes to learn of the push, so every member shows it over 0.09 m above its
    // own height on the frame before the push (a resting ball's centre is 0.06 m up) within the 30 frames from it.
    let keys = ballpit::keys(cfg.members).sorted_keys();
    for p in &cfg.hand_pushes {
        let ball = r.balls[p.ball];
        let hand = ballpit::first_hand(&r.genesis, keys[p.member as usize - 1]).expect("the pusher has a hand");
        let target = ballpit::hand_target(&r.genesis, ball).expect("the ball has a place");
        let frame = p.at * u64::from(ballpit::HZ) / SEC;
        for (n, views) in &r.views {
            let at_target =
                views.iter().any(|(_, v)| v.object(hand).is_some_and(|o| o.pos.dist2(&target) < 0.05 * 0.05));
            assert!(
                at_target,
                "member {n} never shows member {}'s hand at its target for the push at {}",
                p.member, p.at
            );
            let newest = |f: u64| views.iter().rev().find(|(_, v)| v.frame.0 == f).and_then(|(_, v)| v.object(ball));
            if *n == p.member {
                let up = |f: u64| newest(f).map_or(f32::NAN, |o| o.linear_velocity[1]);
                let gain = up(frame + 1) - up(frame);
                assert!(gain > 1.5, "member {n}'s own push at {} gains ball {} {gain:.2} m/s upward", p.at, p.ball);
            }
            let height = |o: &ViewObject| (o.pos - Pos::ORIGIN).0[1];
            let before = newest(frame - 1).map(height).expect("a view of the frame before the push");
            let top = views
                .iter()
                .filter(|(_, v)| (frame..frame + 30).contains(&v.frame.0))
                .filter_map(|(_, v)| v.object(ball).map(height))
                .fold(f64::MIN, f64::max);
            assert!(
                top - before > 0.09,
                "member {n}: ball {} pushed by member {} at {} rises from {before:.3} m to {top:.3} m",
                p.ball,
                p.member,
                p.at
            );
        }
    }
    // Remote pushes arrive late, so members predicted without them and rolled back.
    let rollbacks = r.run.trace.records.iter().filter(|x| matches!(x.ev, Ev::RolledBack { .. })).count();
    assert!(rollbacks > 0, "no member rolled back");
    let (f, last) = r.last_common().expect("a frame every member published");
    assert!(f.0 >= 200, "the last common frame is near the end: {f:?}");
    // Flags are each member's own (its hands, its corrections); everything else must match exactly.
    let shown = |v: &FrameView| -> Vec<ViewObject> {
        v.objects.iter().map(|o| ViewObject { flags: ViewFlags::default(), ..o.clone() }).collect()
    };
    let (_, first) = &last[0];
    for (n, v) in &last[1..] {
        assert_eq!(shown(v), shown(first), "member {n} shows other objects than member {} at {f:?}", last[0].0);
    }
}

#[test]
fn the_same_seed_and_delay_give_the_same_views() {
    let a = ballpit::run(&small(3, 80)).expect("run a");
    let b = ballpit::run(&small(3, 80)).expect("run b");
    assert_eq!(a.run.trace.records, b.run.trace.records);
    for (n, va) in &a.views {
        let vb = &b.views[n];
        assert_eq!(va.len(), vb.len(), "member {n}");
        assert!(va.iter().zip(vb).all(|(x, y)| x.0 == y.0 && x.1.frame == y.1.frame && x.1.objects == y.1.objects));
    }
}

/// (M2 F6 H2, @engine-architect's note on H1) P15s over pe-replica's real rollback floor. pe-replica signs a frame once
/// it leaves its own rollback window (note 2.3's rule 1), which follows the present, not h. While a silent member holds
/// every member's h (member 3, from 1 s to 3 s, over pe-agree), the others go on signing above h. The run keeps P15s
/// against the floor each signature records (the replica's time floor, or a standing swap's frame), and the row isn't
/// vacuous: some signatures come at or above h. With h as the floor instead (H1's kv stand-in, wrong for a real
/// replica), P15s fires.
#[test]
fn p15s_holds_signatures_to_pe_replicas_own_floor_not_to_h() {
    let mut cfg = small(7, 50);
    cfg.faults.push(pe_harness::sim::NodeFault::Silent { node: 3, at: SEC, until: 3 * SEC });
    let r = ballpit::run_agree(&cfg).expect("the run builds");
    let t = &r.run.trace;
    assert!(pe_harness::props::p15s_source_contract(t).is_empty(), "{:#?}", pe_harness::props::p15s_source_contract(t));
    // Each signature's frame against the node's settled frame when it signed, and the same trace with h as the floor.
    let mut settled = std::collections::BTreeMap::new();
    let mut early = 0;
    let mut with_h = t.clone();
    for rec in &mut with_h.records {
        match &mut rec.ev {
            Ev::Settled { frame, .. } => {
                settled.insert(rec.node, *frame);
            }
            Ev::SigRoot { frame, floor, .. } => {
                let h = settled.get(&rec.node).copied().unwrap_or(0);
                assert!(*frame < *floor || *frame == 0, "node {} signed {frame} at floor {floor}", rec.node);
                if *frame >= h {
                    early += 1;
                }
                *floor = h;
            }
            _ => {}
        }
    }
    assert!(early > 0, "no signature came at or above h, so the floor was never tested");
    let vs = pe_harness::props::p15s_source_contract(&with_h);
    assert!(vs.iter().any(|v| v.detail.contains("inside its rollback window")), "h as the floor: {vs:#?}");
}
