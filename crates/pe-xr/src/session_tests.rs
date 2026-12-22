//! The session and frame loop against the fake runtime (spec 10.1).

use std::sync::Arc;

use crate::backend::{Layers, SessionState, XrError, XrEvent};
use crate::fake::{Call, FakeRuntime, Op, PERIOD_72, PERIOD_90, PERIOD_120};
use crate::hands::{GraspConfig, Reading};
use crate::ring::{DEFAULT_WINDOW_NS, HandRing};
use crate::seam::{Hand, HandFeed, HandSource, HostTime, RigPose};
use crate::session::{EndReason, FrameRequest, FrameSink, Step, XrSession};

#[derive(Default)]
struct Sink {
    frames: Vec<(i64, i64)>, // (display time, period)
    draw: bool,
}

impl FrameSink for Sink {
    fn render(&mut self, f: &FrameRequest<'_>) -> bool {
        self.frames.push((f.timing.predicted_display_time.0, f.timing.predicted_display_period_ns));
        self.draw
    }
    fn release_swapchain(&mut self) {}
}

fn sink() -> Sink {
    Sink { frames: Vec::new(), draw: true }
}

fn session(rt: FakeRuntime) -> (XrSession<FakeRuntime>, Arc<HandRing>) {
    let ring = Arc::new(HandRing::new(DEFAULT_WINDOW_NS, PERIOD_120));
    (XrSession::new(rt, ring.clone(), GraspConfig::default()), ring)
}

fn run(s: &mut XrSession<FakeRuntime>, sink: &mut Sink, n: usize) -> Vec<Step> {
    (0..n).map(|_| s.step(sink)).collect()
}

/// The last frame's display time: the newest sample's time in the ring (spec 6.2).
fn shown_time(s: &XrSession<FakeRuntime>) -> HostTime {
    s.backend().now_for_test().plus_nanos(s.backend().lead_ns)
}

fn no_violations(s: &XrSession<FakeRuntime>) {
    assert!(s.backend().violations.is_empty(), "{:#?}", s.backend().violations);
}

#[test]
fn idle_before_ready_runs_no_frame() {
    let (mut s, _) = session(FakeRuntime::new());
    let mut k = sink();
    assert_eq!(run(&mut s, &mut k, 3), vec![Step::Idle; 3]);
    assert_eq!(s.backend().count(&Call::WaitFrame), 0);
    no_violations(&s);
}

#[test]
fn a_full_lifecycle_with_a_restart_on_the_same_session_and_an_exit() {
    let (mut s, _) = session(FakeRuntime::new().started());
    let mut k = sink();
    assert!(run(&mut s, &mut k, 10).iter().all(|x| *x == Step::Frame));
    assert_eq!(s.state(), SessionState::Focused);

    // The headset sleeps: STOPPING, then IDLE. The session is kept, not destroyed.
    for st in [SessionState::Visible, SessionState::Synchronized, SessionState::Stopping, SessionState::Idle] {
        s.backend_mut().push(XrEvent::StateChanged(st));
    }
    assert_eq!(s.step(&mut k), Step::Idle);
    assert_eq!(s.backend().count(&Call::EndSession), 1);
    assert_eq!(s.backend().count(&Call::DestroySession), 0, "STOPPING keeps the session");
    assert_eq!(s.step(&mut k), Step::Idle);

    // It wakes: READY again on the same session.
    for st in [SessionState::Ready, SessionState::Synchronized, SessionState::Visible, SessionState::Focused] {
        s.backend_mut().push(XrEvent::StateChanged(st));
    }
    assert_eq!(s.step(&mut k), Step::Frame);
    assert_eq!(s.backend().count(&Call::BeginSession), 2);

    // Leaving VR by choice: request exit, and the runtime walks down to EXITING.
    s.request_exit().unwrap();
    let mut steps = Vec::new();
    for _ in 0..5 {
        steps.push(s.step(&mut k));
    }
    assert_eq!(*steps.last().unwrap(), Step::Ended(EndReason::Exited));
    assert_eq!(s.backend().count(&Call::EndSession), 2);
    assert_eq!(s.backend().count(&Call::DestroySession), 1);
    no_violations(&s);
}

#[test]
fn loss_pending_tears_down_once_and_calls_nothing_after() {
    let (mut s, _) = session(FakeRuntime::new().started().at(5, XrEvent::StateChanged(SessionState::LossPending)));
    let mut k = sink();
    let steps = run(&mut s, &mut k, 8);
    assert_eq!(steps[..5], [Step::Frame; 5]);
    assert_eq!(steps[5..], [Step::Ended(EndReason::SessionLost); 3]);
    let calls = &s.backend().calls;
    let destroy = calls.iter().position(|c| *c == Call::DestroySession).unwrap();
    assert_eq!(calls.len(), destroy + 1, "nothing after the teardown: {:?}", &calls[destroy..]);
    assert_eq!(s.backend().count(&Call::DestroySession), 1);
    no_violations(&s);
}

#[test]
fn a_lost_session_mid_frame_ends_cleanly() {
    let rt = FakeRuntime::new().started().failing(Op::WaitFrame, 4, XrError::SessionLost);
    let (mut s, ring) = session(rt);
    let mut k = sink();
    let steps = run(&mut s, &mut k, 5);
    assert_eq!(steps[3], Step::Ended(EndReason::SessionLost));
    assert_eq!(s.backend().count(&Call::DestroySession), 1);
    assert_eq!(ring.hand_at(Hand::Right, s.backend().now_for_test()), None, "hands absent after the loss");
    no_violations(&s);
}

#[test]
fn every_frame_waits_begins_and_ends_in_order_with_one_layer() {
    let (mut s, _) = session(FakeRuntime::new().started());
    let mut k = sink();
    run(&mut s, &mut k, 6);
    let frame_calls: Vec<&Call> =
        s.backend().calls.iter().filter(|c| !matches!(c, Call::PollEvent | Call::BeginSession)).collect();
    // One frame: wait, begin, sync, each hand now and at the display time for the ring, acquire, locate, both hands
    // at the display time for drawing, release, end.
    let one = |c: &[&Call]| {
        matches!(
            c,
            [
                Call::WaitFrame,
                Call::BeginFrame,
                Call::SyncActions,
                Call::ReadHand(Hand::Left),
                Call::ReadHand(Hand::Left),
                Call::ReadHand(Hand::Right),
                Call::ReadHand(Hand::Right),
                Call::AcquireImage,
                Call::LocateViews(_),
                Call::ReadHand(Hand::Left),
                Call::ReadHand(Hand::Right),
                Call::ReleaseImage,
                Call::EndFrame(Layers::Projection { extent: None, depth: None }),
            ]
        )
    };
    assert_eq!(frame_calls.len(), 6 * 13);
    assert!(frame_calls.chunks(13).all(one), "{frame_calls:#?}");
    // Views are located at the display time the frame was given.
    for (c, (t, _)) in frame_calls.chunks(13).zip(&k.frames) {
        assert_eq!(*c[8], Call::LocateViews(crate::seam::HostTime(*t)));
    }
    no_violations(&s);
}

#[test]
fn should_render_false_submits_no_layer_but_still_samples_the_hands() {
    let mut rt = FakeRuntime::new().started();
    rt.not_rendered = vec![2, 3];
    let (mut s, _) = session(rt);
    let mut k = sink();
    run(&mut s, &mut k, 4);
    assert_eq!(s.backend().count(&Call::EndFrame(Layers::None)), 2);
    assert_eq!(s.backend().count(&Call::AcquireImage), 2);
    assert_eq!(s.backend().count(&Call::SyncActions), 4);
    // Four frames read the hands now and at the display time; the two drawn frames read them again for drawing.
    assert_eq!(s.backend().count(&Call::ReadHand(Hand::Left)), 10);
    assert_eq!(s.counters.frames_not_rendered, 2);
    no_violations(&s);
}

#[test]
fn a_sink_that_draws_nothing_ends_the_frame_with_no_layer() {
    let (mut s, _) = session(FakeRuntime::new().started());
    let mut k = Sink { frames: Vec::new(), draw: false };
    run(&mut s, &mut k, 2);
    assert_eq!(s.backend().count(&Call::EndFrame(Layers::None)), 2);
    assert_eq!(s.backend().count(&Call::ReleaseImage), 2, "the image is still released");
    no_violations(&s);
}

#[test]
fn hands_reach_the_ring_while_focused_and_go_absent_without_focus() {
    let (mut s, ring) = session(FakeRuntime::new().started());
    let mut k = sink();
    run(&mut s, &mut k, 3);
    let now = s.backend().now_for_test();
    let h = ring.hand_at(Hand::Right, now).unwrap();
    assert!(h.tracked);
    assert_eq!(h.pose.position, [0.2, 1.0, -0.3]);

    s.backend_mut().push(XrEvent::StateChanged(SessionState::Visible));
    run(&mut s, &mut k, 2);
    assert_eq!(ring.hand_at(Hand::Right, s.backend().now_for_test()), None, "absent while not focused");
    let syncs = s.backend().count(&Call::SyncActions);
    run(&mut s, &mut k, 2);
    assert_eq!(s.backend().count(&Call::SyncActions), syncs, "no sync while VISIBLE");

    s.backend_mut().push(XrEvent::StateChanged(SessionState::Focused));
    run(&mut s, &mut k, 1);
    assert!(ring.hand_at(Hand::Right, s.backend().now_for_test()).is_some(), "back with focus");
    no_violations(&s);
}

#[test]
fn a_recentre_that_cannot_be_measured_bumps_the_discontinuity_of_both_hands() {
    use crate::space::SpaceChange;
    // No pose from the runtime and no head located: the jump goes through, so the hands say so (spec 3.3).
    let (mut s, ring) = session(FakeRuntime::new().started());
    let mut k = sink();
    run(&mut s, &mut k, 2);
    let before = ring.hand_at(Hand::Left, shown_time(&s)).unwrap().discontinuity;
    s.backend_mut()
        .push(XrEvent::ReferenceSpaceChangePending(SpaceChange { change_time: HostTime(0), previous: None }));
    run(&mut s, &mut k, 1);
    let now = shown_time(&s);
    assert_eq!(ring.hand_at(Hand::Left, now).unwrap().discontinuity, before + 1);
    assert_eq!(ring.hand_at(Hand::Right, now).unwrap().discontinuity, before + 1);
    assert_eq!((s.counters.recentres, s.counters.recentre.unmeasured), (1, 1));
    no_violations(&s);
}

#[test]
fn a_recentre_keeps_the_hands_continuous_and_turns_the_heading_in_the_same_frame() {
    use std::cell::Cell;
    use std::rc::Rc;

    use crate::locomotion::{MoveReading, MoveRing};
    use crate::space::{SpaceChange, compose, rotate, yaw_quat};
    use pe_seams::view::MoveFeed;
    // The runtime's jump: 90 degrees left and 2 m aside. A pose in the new space is `jump . p` in the old one.
    let jump = RigPose { position: [2.0, 0.0, -1.0], orientation: yaw_quat(90f64.to_radians()) };
    let back = yaw_quat(-90f64.to_radians());
    let r = rotate(back, jump.position);
    let to_new = RigPose { position: [-r[0], -r[1], -r[2]], orientation: back };
    let hand = RigPose { position: [0.2, 1.0, -0.3], orientation: [0.0, 0.0, 0.0, 1.0] };
    let head = RigPose { position: [0.1, 1.6, 0.05], orientation: [0.0, 0.0, 0.0, 1.0] };
    // By the event's pose, then (poseValid false) by the head across the change time, then as SteamVR does it: no
    // pose, everything located in the new space at once, and a change time before the display time by the lead.
    for (previous, at_once) in [(Some(jump), false), (None, false), (None, true)] {
        let change = Rc::new(Cell::new(i64::MAX));
        let located =
            move |c: &Rc<Cell<i64>>, at: HostTime, p: RigPose| if at.0 >= c.get() { compose(to_new, p) } else { p };
        let (c1, c2, c3) = (change.clone(), change.clone(), change.clone());
        let rt = FakeRuntime::new()
            .started()
            .hands(move |_, at| Reading {
                source: HandSource::Controller,
                at,
                pose: Some(located(&c1, at, hand)),
                linear_velocity: None,
                angular_velocity: None,
                grip: Some(0.0),
                curl: None,
                palm: false,
            })
            .heads(move |at| Some(located(&c2, at, head)))
            .moves(move |at| MoveReading { head: Some(located(&c3, at, head)), ..Default::default() });
        let (s, ring) = session(rt);
        let moves = Arc::new(MoveRing::default());
        let mut s = s.with_moves(moves.clone());
        let mut k = sink();
        run(&mut s, &mut k, 3);
        let t0 = shown_time(&s);
        let (h0, m0) = (ring.hand_at(Hand::Right, t0).unwrap(), moves.move_at(t0).unwrap());
        // From the next frame on, the runtime locates everything in the new space.
        change.set(if at_once { i64::MIN } else { t0.0 + 1 });
        let change_time = if at_once { s.backend().now_for_test() } else { HostTime(t0.0 + 1) };
        s.backend_mut().push(XrEvent::ReferenceSpaceChangePending(SpaceChange { change_time, previous }));
        run(&mut s, &mut k, 1);
        let t1 = shown_time(&s);
        let (h1, m1) = (ring.hand_at(Hand::Right, t1).unwrap(), moves.move_at(t1).unwrap());
        assert_eq!(h1.discontinuity, h0.discontinuity, "{previous:?}: no jump to report");
        // The heading took the 90 degrees in the same frame's sample: a quarter turn.
        let turned = m1.heading.wrapping_sub(m0.heading);
        assert!(turned.abs_diff(1 << 30) < 1 << 12, "{previous:?}: {turned} (f32 yaw, within 0.0004 degrees)");
        // The head is where it was in the rig frame; the hand, turned back about it by the heading's quarter turn,
        // is too: the world pose is unchanged.
        let close = |a: [f32; 3], b: [f32; 3]| a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-4);
        assert!(close(m1.head.position, m0.head.position), "{previous:?}: {:?} vs {:?}", m1.head, m0.head);
        let q = m1.head.position;
        let d = rotate(
            yaw_quat(90f64.to_radians()),
            [h1.pose.position[0] - q[0], h1.pose.position[1] - q[1], h1.pose.position[2] - q[2]],
        );
        assert!(close([q[0] + d[0], q[1] + d[1], q[2] + d[2]], h0.pose.position), "{previous:?}: {:?}", h1.pose);
        let by = if previous.is_some() { (1, 0) } else { (0, 1) };
        assert_eq!((s.counters.recentre.by_pose, s.counters.recentre.by_head), by);
        no_violations(&s);
    }
}

/// Most of a frame passes in `wait_frame`: a recentre in it is corrected in that same frame, so nothing shows it, and
/// another event polled then waits for the next step.
#[test]
fn a_recentre_during_the_wait_is_corrected_in_the_same_frame() {
    use crate::space::{SpaceChange, compose, yaw_quat};
    use std::cell::Cell;
    use std::rc::Rc;
    let jump = RigPose { position: [1.0, 0.0, 0.5], orientation: yaw_quat(60f64.to_radians()) };
    let head = RigPose { position: [0.1, 1.6, 0.05], orientation: [0.0, 0.0, 0.0, 1.0] };
    let jumped = Rc::new(Cell::new(false));
    let j = jumped.clone();
    let rt = FakeRuntime::new().started().heads(move |_| Some(if j.get() { compose(jump, head) } else { head }));
    let (mut s, ring) = session(rt);
    let mut k = sink();
    run(&mut s, &mut k, 4);
    let before = ring.hand_at(Hand::Left, shown_time(&s)).unwrap().discontinuity;
    jumped.set(true);
    let change_time = s.backend().now_for_test();
    // Not there to the drain before the wait, only to the poll after it.
    s.backend_mut().push_in_next_wait(XrEvent::EventsLost(2));
    s.backend_mut()
        .push_in_next_wait(XrEvent::ReferenceSpaceChangePending(SpaceChange { change_time, previous: None }));
    run(&mut s, &mut k, 1);
    assert_eq!((s.counters.recentre.by_head, s.counters.events_lost), (1, 0));
    assert_eq!(ring.hand_at(Hand::Left, shown_time(&s)).unwrap().discontinuity, before, "never shown jumped");
    run(&mut s, &mut k, 1);
    assert_eq!(s.counters.events_lost, 2, "the other event, in the next step");
    no_violations(&s);
}

#[test]
fn pacing_follows_whatever_period_the_runtime_gives_including_a_change_mid_run() {
    // 120 Hz, then 90 from frame 5, then 72 from frame 9: no target rate, no request (spec 7.2).
    let rt = FakeRuntime::new().started().period_from(5, PERIOD_90).period_from(9, PERIOD_72);
    let (mut s, ring) = session(rt);
    let mut k = sink();
    assert!(run(&mut s, &mut k, 12).iter().all(|x| *x == Step::Frame));
    let periods: Vec<i64> = k.frames.iter().map(|f| f.1).collect();
    assert_eq!(&periods[..4], &[PERIOD_120; 4]);
    assert_eq!(&periods[4..8], &[PERIOD_90; 4]);
    assert_eq!(&periods[8..], &[PERIOD_72; 4]);
    // Display times step by exactly the period in force.
    for w in k.frames.windows(2) {
        assert_eq!(w[1].0 - w[0].0, w[1].1);
    }
    assert_eq!(s.counters.display_frames, 12);
    assert_eq!(s.counters.missed_frames, 0);
    assert_eq!(s.counters.last_display_period_ns, PERIOD_72);
    // The ring's extrapolation limit followed the period: one 72 Hz period now.
    let now = s.backend().now_for_test();
    let mut moving = ring.hand_at(Hand::Right, now).unwrap();
    moving.linear_velocity = Some([1.0, 0.0, 0.0]);
    moving.sampled_at = now.plus_nanos(s.backend().lead_ns + 1); // past the newest sample, at the display time
    ring.push(moving);
    let far = ring.hand_at(Hand::Right, now.plus_nanos(1_000_000_000)).unwrap();
    let moved = far.pose.position[0] - 0.2;
    assert!((moved - PERIOD_72 as f32 * 1e-9).abs() < 1e-5, "{moved}");
    no_violations(&s);
}

#[test]
fn a_late_display_time_counts_as_a_missed_frame() {
    let (mut s, _) = session(FakeRuntime::new().started());
    let mut k = sink();
    run(&mut s, &mut k, 3);
    s.backend_mut().skip_next_ns = PERIOD_120; // the next display time comes two periods later
    run(&mut s, &mut k, 2);
    assert_eq!(s.counters.missed_frames, 1);
    no_violations(&s);
}

#[test]
fn a_held_controller_releases_after_the_grace_period_when_tracking_is_lost() {
    // The right controller squeezes, then loses tracking for 400 ms.
    let rt = FakeRuntime::new().started().hands(move |hand, at| {
        let t_ms = (at.0 - 1_000_000_000) / 1_000_000;
        let lost = hand == Hand::Right && (100..500).contains(&t_ms);
        Reading {
            source: HandSource::Controller,
            at,
            pose: (!lost).then_some(RigPose { position: [0.2, 1.0, -0.3], orientation: [0.0, 0.0, 0.0, 1.0] }),
            linear_velocity: None,
            angular_velocity: None,
            grip: Some(if hand == Hand::Right { 0.9 } else { 0.0 }),
            curl: None,
            palm: false,
        }
    });
    let (mut s, ring) = session(rt);
    let mut k = sink();
    let mut closed_at = Vec::new();
    for _ in 0..80 {
        s.step(&mut k);
        let now = s.backend().now_for_test();
        let h = ring.hand_at(Hand::Right, shown_time(&s)).unwrap();
        closed_at.push(((now.0 - 1_000_000_000) / 1_000_000, h.closed, h.tracked));
    }
    // Held before the loss, still held within 250 ms of it, released after, and closed again on return.
    assert!(closed_at.iter().any(|&(t, c, tr)| t < 100 && c && tr));
    assert!(closed_at.iter().filter(|&&(t, _, _)| (100..340).contains(&t)).all(|&(_, c, _)| c));
    assert!(closed_at.iter().filter(|&&(t, _, _)| (360..500).contains(&t)).all(|&(_, c, tr)| !c && !tr));
    assert!(closed_at.iter().any(|&(t, c, tr)| t > 510 && c && tr));
    no_violations(&s);
}

/// The in-game join's design d3, section 3 (@engine-architect's world swap): a hand held closed through a world
/// swap arrives open, with a discontinuity, and grasps again only once its grip opens and closes.
#[test]
fn a_new_world_opens_a_held_hand_until_its_grip_opens_and_closes_again() {
    struct WorldSink {
        inner: Sink,
        world: u64,
    }
    impl FrameSink for WorldSink {
        fn render(&mut self, f: &FrameRequest<'_>) -> bool {
            self.inner.render(f)
        }
        fn world(&self) -> u64 {
            self.world
        }
        fn release_swapchain(&mut self) {}
    }
    // The right controller squeezes from the start, lets go at 300 ms and squeezes again at 400 ms.
    let rt = FakeRuntime::new().started().hands(move |hand, at| {
        let t_ms = (at.0 - 1_000_000_000) / 1_000_000;
        let held = hand == Hand::Right && !(300..400).contains(&t_ms);
        Reading {
            source: HandSource::Controller,
            at,
            pose: Some(RigPose { position: [0.2, 1.0, -0.3], orientation: [0.0, 0.0, 0.0, 1.0] }),
            linear_velocity: None,
            angular_velocity: None,
            grip: Some(if held { 0.9 } else { 0.0 }),
            curl: None,
            palm: false,
        }
    });
    let (mut s, ring) = session(rt);
    let mut k = WorldSink { inner: sink(), world: 0 };
    let mut seen = Vec::new();
    for n in 0..70 {
        if n == 10 {
            k.world = 1;
        }
        s.step(&mut k);
        let t = (s.backend().now_for_test().0 - 1_000_000_000) / 1_000_000;
        let h = ring.hand_at(Hand::Right, shown_time(&s)).unwrap();
        seen.push((n, t, h.closed, h.discontinuity));
    }
    let at = |n: usize| seen[n];
    assert!(at(9).2, "held closed in world 0");
    assert!(!at(10).2, "open at the new world's first frame");
    assert_eq!(at(10).3, at(9).3 + 1, "a discontinuity at the swap");
    assert!(seen.iter().filter(|x| x.0 >= 10 && x.1 < 300).all(|x| !x.2), "still squeezed, still open: {seen:?}");
    assert!(seen.iter().any(|x| x.1 > 410 && x.2), "closed again by a new squeeze: {seen:?}");
    assert_eq!(s.counters.worlds, 1);
    no_violations(&s);
}

#[test]
fn an_invalid_head_pose_skips_the_frame_and_the_session_survives() {
    let mut rt = FakeRuntime::new().started();
    rt.invalid_views = vec![3, 4];
    let (mut s, _) = session(rt);
    let mut k = sink();
    assert!(run(&mut s, &mut k, 8).iter().all(|x| *x == Step::Frame));
    assert_eq!(s.counters.invalid_view_frames, 2);
    assert_eq!(k.frames.len(), 6, "frames 3 and 4 were never drawn");
    assert_eq!(s.backend().count(&Call::EndFrame(Layers::None)), 2);
    assert_eq!(s.backend().count(&Call::ReleaseImage), 8, "the image is released either way");
    no_violations(&s);
}

#[test]
fn a_frame_error_short_of_a_loss_is_closed_cleanly_and_survived() {
    // One error in each call a frame makes, in different frames.
    let other = || XrError::Other("XR_ERROR_RUNTIME_FAILURE".into());
    let rt = FakeRuntime::new()
        .started()
        .failing(Op::WaitFrame, 2, other())
        .failing(Op::BeginFrame, 3, other())
        .failing(Op::SyncActions, 4, other())
        .failing(Op::AcquireImage, 5, other())
        .failing(Op::LocateViews, 6, other())
        .failing(Op::ReleaseImage, 7, other())
        .failing(Op::EndFrame, 8, other());
    let (mut s, ring) = session(rt);
    let mut k = sink();
    assert!(run(&mut s, &mut k, 12).iter().all(|x| *x == Step::Frame));
    assert_eq!(s.counters.frame_errors, 7);
    assert_eq!(s.backend().count(&Call::DestroySession), 0);
    assert!(ring.hand_at(Hand::Right, s.backend().now_for_test()).is_some(), "hands still flowing");
    no_violations(&s);
}

#[test]
fn frames_failing_for_a_second_end_the_session() {
    let mut rt = FakeRuntime::new().started();
    for f in 1..=200 {
        rt.fail.push((Op::AcquireImage, f, XrError::Other("XR_ERROR_RUNTIME_FAILURE".into())));
    }
    let (mut s, _) = session(rt);
    let mut k = sink();
    let steps = run(&mut s, &mut k, 200);
    let end = steps.iter().position(|x| *x == Step::Ended(EndReason::FrameErrors)).expect("ended");
    // At 120 Hz, a second of failing frames is about 120 of them.
    assert!((119..=122).contains(&end), "{end}");
    assert_eq!(s.backend().count(&Call::DestroySession), 1);
    no_violations(&s);
}

#[test]
fn losses_end_the_session_as_what_they_are() {
    let rt = FakeRuntime::new().started().failing(Op::AcquireImage, 3, XrError::SessionLost);
    let (mut s, _) = session(rt);
    let steps = run(&mut s, &mut sink(), 4);
    assert_eq!(steps[2], Step::Ended(EndReason::SessionLost), "destroyed inside a frame, which OpenXR allows");
    no_violations(&s);

    let rt = FakeRuntime::new().started().at(2, XrEvent::InstanceLossPending);
    let (mut s, _) = session(rt);
    let steps = run(&mut s, &mut sink(), 4);
    assert_eq!(steps[2], Step::Ended(EndReason::InstanceLost));
    no_violations(&s);

    let rt = FakeRuntime::new().started().failing(Op::PollEvent, 2, XrError::InstanceLost);
    let (mut s, _) = session(rt);
    let steps = run(&mut s, &mut sink(), 4);
    assert_eq!(steps[1], Step::Ended(EndReason::InstanceLost));
    no_violations(&s);
}

/// The poll after the wait fails once: the begun frame is closed with no layer, and the session goes on.
#[test]
fn a_failed_poll_inside_a_frame_costs_that_frame_only() {
    let rt = FakeRuntime::new().started().failing(Op::PollEvent, 3, XrError::Other("XR_ERROR_RUNTIME_FAILURE".into()));
    let (mut s, _) = session(rt);
    let steps = run(&mut s, &mut sink(), 6);
    assert!(steps.iter().all(|x| *x == Step::Frame), "{steps:?}");
    assert_eq!(s.counters.frame_errors, 1);
    assert_eq!(s.backend().count(&Call::EndFrame(Layers::None)), 1);
    no_violations(&s);
}

#[test]
fn lost_events_are_counted() {
    let rt = FakeRuntime::new().started().at(1, XrEvent::EventsLost(3));
    let (mut s, _) = session(rt);
    run(&mut s, &mut sink(), 3);
    assert_eq!(s.counters.events_lost, 3);
    no_violations(&s);
}

#[test]
fn the_renderer_gets_the_hands_at_the_display_time() {
    struct HandSink(Vec<[Option<RigPose>; 2]>);
    impl FrameSink for HandSink {
        fn render(&mut self, f: &FrameRequest<'_>) -> bool {
            self.0.push(f.hands);
            true
        }
        fn release_swapchain(&mut self) {}
    }
    // The right hand moves along X at 1 m/s of host time; the drawn pose must be the display time's.
    let rt = FakeRuntime::new().started().hands(|hand, at| Reading {
        source: HandSource::Controller,
        at,
        pose: (hand == Hand::Right)
            .then_some(RigPose { position: [at.0 as f32 * 1e-9, 1.0, -0.3], orientation: [0.0, 0.0, 0.0, 1.0] }),
        linear_velocity: None,
        angular_velocity: None,
        grip: Some(0.0),
        curl: None,
        palm: false,
    });
    let (mut s, _) = session(rt);
    let mut k = HandSink(Vec::new());
    for _ in 0..3 {
        s.step(&mut k);
    }
    let lead = s.backend().lead_ns as f32 * 1e-9;
    let now = s.backend().now_for_test().0 as f32 * 1e-9;
    let drawn = k.0.last().unwrap();
    assert!(drawn[0].is_none(), "the left hand is not tracked");
    let x = drawn[1].unwrap().position[0];
    assert!((x - (now + lead)).abs() < 1e-3, "drawn at the display time: {x} vs {}", now + lead);
    no_violations(&s);
}

#[test]
fn nothing_is_drawn_while_the_session_is_only_synchronized() {
    let rt = FakeRuntime::new()
        .at(0, XrEvent::StateChanged(SessionState::Ready))
        .at(0, XrEvent::StateChanged(SessionState::Synchronized));
    let (mut s, _) = session(rt);
    let mut k = sink();
    run(&mut s, &mut k, 3);
    assert!(k.frames.is_empty());
    assert_eq!(s.backend().count(&Call::AcquireImage), 0);
    assert_eq!(s.backend().count(&Call::EndFrame(Layers::None)), 3);
    no_violations(&s);
}

#[test]
fn good_and_bad_frames_alternating_never_end_the_session_but_are_degraded() {
    // Every other frame fails, for about 3.3 s at 120 Hz: the limit counts from the last good frame, so it is never
    // reached.
    let mut rt = FakeRuntime::new().started();
    for f in (1..=400).step_by(2) {
        rt.fail.push((Op::AcquireImage, f, XrError::Other("XR_ERROR_RUNTIME_FAILURE".into())));
    }
    let (mut s, ring) = session(rt);
    let mut k = sink();
    assert!(run(&mut s, &mut k, 400).iter().all(|x| *x == Step::Frame));
    assert_eq!(s.counters.frame_errors, 200);
    assert_eq!(s.counters.degraded_runs, 199, "each run of failures after the first, within a second of the last");
    assert!(s.degraded());
    assert!(ring.hand_at(Hand::Right, s.backend().now_for_test()).is_some(), "hands still flowing");
    // A clean second clears it.
    run(&mut s, &mut k, 130);
    assert!(!s.degraded());
    assert_eq!(s.backend().count(&Call::DestroySession), 0);
    no_violations(&s);
}

#[test]
fn the_error_limit_counts_from_the_last_good_frame() {
    // Good frames up to frame 49, then every frame fails: the session ends a second after frame 49's success, not a
    // second after the first failure, whatever the first failure's time.
    let mut rt = FakeRuntime::new().started();
    for f in 50..=300 {
        rt.fail.push((Op::EndFrame, f, XrError::Other("XR_ERROR_RUNTIME_FAILURE".into())));
    }
    let (mut s, _) = session(rt);
    let steps = run(&mut s, &mut sink(), 300);
    let end = steps.iter().position(|x| *x == Step::Ended(EndReason::FrameErrors)).expect("ended");
    assert!((48 + 119..=48 + 122).contains(&end), "{end}");
    assert_eq!(s.counters.degraded_runs, 0, "one run of failures is not degraded, it is failing");
    no_violations(&s);
}

/// A renderer holding wrappers of the swapchain images, as the graphics binding's sink does.
struct HoldingSink {
    held: Arc<std::sync::atomic::AtomicBool>,
    released: u32,
}

impl FrameSink for HoldingSink {
    fn render(&mut self, _: &FrameRequest<'_>) -> bool {
        true
    }
    fn release_swapchain(&mut self) {
        self.released += 1;
        self.held.store(false, std::sync::atomic::Ordering::Relaxed);
    }
}

#[test]
fn the_renderer_releases_the_images_before_the_swapchain_is_destroyed() {
    use std::sync::atomic::Ordering;
    // Every way a session ends: by choice, by loss, by instance loss, by failing frames.
    let endings: Vec<(FakeRuntime, EndReason)> = vec![
        (FakeRuntime::new().started().at(3, XrEvent::StateChanged(SessionState::Exiting)), EndReason::Exited),
        (FakeRuntime::new().started().failing(Op::AcquireImage, 3, XrError::SessionLost), EndReason::SessionLost),
        (FakeRuntime::new().started().at(3, XrEvent::InstanceLossPending), EndReason::InstanceLost),
        (
            {
                let mut rt = FakeRuntime::new().started();
                for f in 1..=200 {
                    rt.fail.push((Op::EndFrame, f, XrError::Other("XR_ERROR_RUNTIME_FAILURE".into())));
                }
                rt
            },
            EndReason::FrameErrors,
        ),
    ];
    for (rt, why) in endings {
        let held = rt.images_held.clone();
        held.store(true, Ordering::Relaxed);
        let (mut s, _) = session(rt);
        let mut k = HoldingSink { held, released: 0 };
        let steps: Vec<Step> = (0..200).map(|_| s.step(&mut k)).collect();
        assert!(steps.contains(&Step::Ended(why)), "{why:?}");
        assert_eq!(k.released, 1, "{why:?}: released once");
        assert_eq!(s.backend().count(&Call::DestroySession), 1, "{why:?}");
        no_violations(&s);
    }
}

#[test]
fn an_exit_before_the_session_ran_is_torn_down_by_the_application() {
    let rt = FakeRuntime::new();
    let held = rt.images_held.clone();
    held.store(true, std::sync::atomic::Ordering::Relaxed);
    let (mut s, _) = session(rt);
    let mut k = HoldingSink { held, released: 0 };
    s.request_exit().unwrap();
    assert_eq!(s.backend().count(&Call::DestroySession), 0, "not before the sink lets go");
    s.teardown(&mut k);
    s.teardown(&mut k);
    assert_eq!((k.released, s.backend().count(&Call::DestroySession)), (1, 1));
    no_violations(&s);
}

#[test]
fn depth_is_submitted_only_with_a_depth_image_and_the_drawn_rect_goes_with_the_layer() {
    struct DepthSink;
    impl FrameSink for DepthSink {
        fn render(&mut self, f: &FrameRequest<'_>) -> bool {
            assert_eq!(f.depth_image, None, "the fake runtime takes no depth");
            true
        }
        fn release_swapchain(&mut self) {}
        fn extent(&self) -> Option<[u32; 2]> {
            Some([1600, 1400])
        }
        fn depth(&self) -> Option<crate::backend::DepthInfo> {
            Some(crate::backend::DepthInfo { min_depth: 0.0, max_depth: 1.0, near_z: 100.0, far_z: 0.02 })
        }
    }
    let (mut s, _) = session(FakeRuntime::new().started());
    for _ in 0..3 {
        assert_eq!(s.step(&mut DepthSink), Step::Frame);
    }
    let layer = Call::EndFrame(Layers::Projection { extent: Some([1600, 1400]), depth: None });
    assert_eq!(s.backend().count(&layer), 3);
    no_violations(&s);
}

#[test]
fn a_failed_exit_request_ends_the_session_so_one_request_always_reaches_ended() {
    // A `running` flag one event behind the runtime is enough for XR_ERROR_SESSION_NOT_RUNNING (design-reviewer): before this, the session kept stepping `Frame` and pe-app's quit waited for good.
    let e = XrError::Other("XR_ERROR_SESSION_NOT_RUNNING".into());
    let (mut s, _) = session(FakeRuntime::new().started().failing(Op::RequestExit, 3, e.clone()));
    let mut k = sink();
    assert_eq!(run(&mut s, &mut k, 3), vec![Step::Frame; 3]);
    assert_eq!(s.request_exit(), Err(e.clone()));
    assert_eq!(run(&mut s, &mut k, 2), vec![Step::Ended(EndReason::Exited); 2]);
    assert_eq!(s.backend().count(&Call::DestroySession), 1);
    assert_eq!(s.last_error, Some(e));
    no_violations(&s);
}

#[test]
fn abandon_ends_a_running_session_at_the_next_step_and_tears_down_once() {
    let (mut s, _) = session(FakeRuntime::new().started());
    let mut k = sink();
    assert_eq!(run(&mut s, &mut k, 3), vec![Step::Frame; 3]);
    s.abandon();
    assert_eq!(run(&mut s, &mut k, 2), vec![Step::Ended(EndReason::Exited); 2]);
    assert_eq!(s.backend().count(&Call::DestroySession), 1);
    assert_eq!(s.backend().count(&Call::WaitFrame), 3, "no frame after the session was abandoned");
    no_violations(&s);
}

/// Spec 6 (item vr-draw-tracked-hands-from-their-joints): a hand-tracked reading's joints reach the renderer with its
/// pose; a controller's do not, so it draws as before. The counters say where each hand's pose came from.
#[test]
fn a_tracked_hands_joints_reach_the_renderer_and_a_controller_has_none() {
    use pe_render::{HandJoint, HandJoints};
    struct JointSink(Vec<[Option<HandJoints>; 2]>);
    impl FrameSink for JointSink {
        fn render(&mut self, f: &FrameRequest<'_>) -> bool {
            for (i, j) in f.hand_joints.iter().enumerate() {
                assert!(j.is_none() || f.hands[i].is_some(), "joints only with a pose");
            }
            self.0.push(f.hand_joints);
            true
        }
        fn release_swapchain(&mut self) {}
    }
    // The left hand is a bare tracked hand, the right one a controller.
    let joints_at = |at: pe_seams::HostTime| {
        let mut j = HandJoints([HandJoint::default(); HandJoints::COUNT]);
        j.0[1] = HandJoint { position: [at.0 as f32 * 1e-9, 1.0, -0.3], radius: 0.02, valid: true };
        j
    };
    let rt = FakeRuntime::new()
        .started()
        .hands(|hand, at| Reading {
            source: if hand == Hand::Left { HandSource::Tracked } else { HandSource::Controller },
            at,
            pose: Some(RigPose { position: [0.0, 1.0, -0.3], orientation: [0.0, 0.0, 0.0, 1.0] }),
            linear_velocity: None,
            angular_velocity: None,
            grip: Some(0.0),
            curl: None,
            palm: false,
        })
        .joints(move |hand, at| (hand == Hand::Left).then(|| joints_at(at)));
    let (mut s, _) = session(rt);
    let mut k = JointSink(Vec::new());
    for _ in 0..3 {
        s.step(&mut k);
    }
    let lead = s.backend().lead_ns as f32 * 1e-9;
    let now = s.backend().now_for_test().0 as f32 * 1e-9;
    let drawn = k.0.last().unwrap();
    let wrist = drawn[0].expect("the tracked hand's joints").0[1];
    assert!((wrist.position[0] - (now + lead)).abs() < 1e-3, "late-latched with the pose: {:?}", wrist.position);
    assert!(drawn[1].is_none(), "a controller draws no joints");
    let c = &s.counters.hand_frames;
    assert!(c[0].tracked > 0 && c[0].controller == 0 && c[0].none == 0, "{c:?}");
    assert!(c[1].controller > 0 && c[1].tracked == 0, "{c:?}");
    no_violations(&s);
}

#[test]
fn after_frame_follows_each_ended_frame_and_never_a_failed_one() {
    #[derive(Default)]
    struct AfterSink {
        rendered: u32,
        // (frames rendered so far, drawn) at each call.
        after: Vec<(u32, bool)>,
    }
    impl FrameSink for AfterSink {
        fn render(&mut self, _: &FrameRequest<'_>) -> bool {
            self.rendered += 1;
            true
        }
        fn after_frame(&mut self, drawn: bool) {
            self.after.push((self.rendered, drawn));
        }
        fn release_swapchain(&mut self) {}
    }
    let other = || XrError::Other("XR_ERROR_RUNTIME_FAILURE".into());
    let mut rt = FakeRuntime::new().started().failing(Op::ReleaseImage, 3, other()).failing(Op::EndFrame, 5, other());
    rt.not_rendered = vec![2];
    let (mut s, _) = session(rt);
    let mut k = AfterSink::default();
    for _ in 0..7 {
        assert_eq!(s.step(&mut k), Step::Frame);
    }
    // Frames 3 and 5 failed and get no call; frame 2 ended with no layer.
    assert_eq!(k.after, vec![(1, true), (1, false), (3, true), (5, true), (6, true)], "{:?}", k.after);
    assert_eq!(s.counters.frame_errors, 2);
    no_violations(&s);
}

/// The fake's frame n (from 1) has `now` at 1 s + n periods, and its display time 40 ms later.
fn frame_now(n: i64) -> HostTime {
    HostTime(1_000_000_000 + n * PERIOD_120)
}

#[test]
fn the_ring_holds_the_poses_at_the_display_time_interpolated_between_frames() {
    // A hand whose x is not linear in time (x = t^2, t in seconds past 1 s), so poses sampled now and at the display
    // time interpolate to different values.
    let x = |at: HostTime| {
        let t = (at.0 - 1_000_000_000) as f32 * 1e-9;
        t * t
    };
    let rt = FakeRuntime::new().started().hands(move |_, at| Reading {
        source: HandSource::Controller,
        at,
        pose: Some(RigPose { position: [x(at), 1.0, -0.3], orientation: [0.0, 0.0, 0.0, 1.0] }),
        linear_velocity: Some([0.0; 3]),
        angular_velocity: None,
        grip: Some(0.0),
        curl: None,
        palm: false,
    });
    let (mut s, ring) = session(rt);
    let mut k = sink();
    run(&mut s, &mut k, 6);
    let (d4, d5) = (HostTime(k.frames[3].0), HostTime(k.frames[4].0));
    assert_eq!(d4, frame_now(4).plus_nanos(40_000_000), "the fake's display time");
    for at in [d4, d5] {
        let h = ring.hand_at(Hand::Right, at).unwrap();
        assert_eq!((h.sampled_at, h.pose.position[0]), (at, x(at)), "the pose at the display time");
    }
    let mid = HostTime((d4.0 + d5.0) / 2);
    let h = ring.hand_at(Hand::Right, mid).unwrap();
    let want = (x(d4) + x(d5)) / 2.0;
    assert!((h.pose.position[0] - want).abs() < 1e-7, "interpolated between the shown poses: {h:?}, want {want}");
    assert_eq!(ring.counters.extrapolated.load(std::sync::atomic::Ordering::Relaxed), 0, "inside the ring");
    no_violations(&s);
}

#[test]
fn a_grip_edge_follows_the_reading_now_not_the_display_time() {
    // The squeeze rises at 1 s + 10.5 periods. Read at the display time (40 ms, 4.8 periods ahead), it would close
    // from frame 6; read now, it closes at frame 11.
    let rise = HostTime(1_000_000_000 + PERIOD_120 * 21 / 2);
    let rt = FakeRuntime::new().started().hands(move |hand, at| Reading {
        source: HandSource::Controller,
        at,
        pose: Some(RigPose { position: [0.2, 1.0, -0.3], orientation: [0.0, 0.0, 0.0, 1.0] }),
        linear_velocity: Some([0.0; 3]),
        angular_velocity: None,
        grip: Some(if hand == Hand::Right && at >= rise { 1.0 } else { 0.0 }),
        curl: None,
        palm: false,
    });
    let (mut s, ring) = session(rt);
    let mut k = sink();
    run(&mut s, &mut k, 14);
    for (i, (d, _)) in k.frames.iter().enumerate().skip(5) {
        let n = i as i64 + 1;
        let h = ring.hand_at(Hand::Right, HostTime(*d)).unwrap();
        assert_eq!(h.closed, n >= 11, "frame {n}: {h:?}");
        assert_eq!(h.grip, if n >= 11 { 1.0 } else { 0.0 }, "frame {n}: the grip now");
    }
    no_violations(&s);
}

#[test]
fn a_display_time_that_steps_back_keeps_the_samples_in_order_and_loses_no_edge() {
    // The lead drops from 40 ms to none after frame 3: the next display times fall before the newest sample's. The
    // squeeze closes in frame 4, and those samples are still published, just after the newest.
    let rise = frame_now(4);
    let rt = FakeRuntime::new().started().hands(move |_, at| Reading {
        source: HandSource::Controller,
        at,
        pose: Some(RigPose { position: [0.2, 1.0, -0.3], orientation: [0.0, 0.0, 0.0, 1.0] }),
        linear_velocity: Some([0.0; 3]),
        angular_velocity: None,
        grip: Some(if at >= rise { 1.0 } else { 0.0 }),
        curl: None,
        palm: false,
    });
    let (mut s, ring) = session(rt);
    let mut k = sink();
    run(&mut s, &mut k, 3);
    let d3 = HostTime(k.frames[2].0);
    s.backend_mut().lead_ns = 0;
    run(&mut s, &mut k, 2);
    assert!(HostTime(k.frames[4].0) < d3, "the display time stepped back");
    let at_d3 = ring.hand_at(Hand::Right, d3).unwrap();
    assert!(!at_d3.closed, "frame 3's own sample is still open");
    let newest = ring.hand_at(Hand::Right, d3.plus_nanos(2)).unwrap();
    assert!(newest.closed, "frames 4 and 5 were published after frame 3's sample, with the close: {newest:?}");
    no_violations(&s);
}

/// The pointers reach the drawn frame (spec 5.7): a press made in a frame that isn't drawn is handed to the next
/// drawn one, as is a menu toggle, and each is handed over once.
#[test]
fn pointer_clicks_and_menu_toggles_reach_the_next_drawn_frame_once() {
    use crate::pointer::{AimSource, PointerReading};
    use std::cell::Cell;
    use std::rc::Rc;

    /// Each hand's (clicks, pressed), and whether the menu was toggled, per drawn frame.
    type Drawn = ([Option<(u32, bool)>; 2], bool);
    #[derive(Default)]
    struct Seen(Vec<Drawn>);
    impl FrameSink for Seen {
        fn render(&mut self, f: &FrameRequest<'_>) -> bool {
            self.0.push((f.pointers.map(|p| p.map(|p| (p.clicks, p.pressed))), f.menu_toggled));
            assert!(f.pointers.iter().flatten().all(|p| p.source == AimSource::Action));
            true
        }
        fn release_swapchain(&mut self) {}
    }

    // Frame by frame (1-based): the right trigger pressed in frames 2-3, released in 4, pressed again in 5; the
    // left menu button pressed in frame 3 only. Frames 2 and 3 aren't drawn.
    let frame = Rc::new(Cell::new(0u64));
    let f2 = frame.clone();
    let mut rt = FakeRuntime::new().started().pointers(move |hand, _| {
        let n = f2.get();
        let aim = Some(RigPose { position: [0.0, 1.0, -0.3], orientation: [0.0, 0.0, 0.0, 1.0] });
        match hand {
            Hand::Right => {
                PointerReading { aim, select: Some(if matches!(n, 2 | 3 | 5) { 1.0 } else { 0.0 }), menu: None }
            }
            Hand::Left => PointerReading { aim, select: Some(0.0), menu: Some(n == 3) },
        }
    });
    rt.not_rendered = vec![2, 3];
    let (mut s, _) = session(rt);
    let mut k = Seen::default();
    for n in 1..=6 {
        frame.set(n);
        assert_eq!(s.step(&mut k), Step::Frame);
    }
    no_violations(&s);
    // Drawn frames: 1, 4, 5, 6.
    let right: Vec<_> = k.0.iter().map(|(p, _)| p[1].expect("the right hand points")).collect();
    assert_eq!(right, vec![(0, false), (1, false), (1, true), (0, false)], "frame 4 carries frame 2's press");
    let toggles: Vec<bool> = k.0.iter().map(|(_, t)| *t).collect();
    assert_eq!(toggles, vec![false, true, false, false], "frame 3's menu press, handed to frame 4");
}

#[test]
fn locomotion_walks_while_focused_stands_still_without_focus_and_ends_with_the_session() {
    use crate::locomotion::{MoveReading, MoveRing};
    use pe_seams::view::MoveFeed;
    let head = RigPose { position: [0.0, 1.6, 0.0], orientation: [0.0, 0.0, 0.0, 1.0] };
    // A is up at the first read, then held.
    let mut reads = 0;
    let rt = FakeRuntime::new().started().moves(move |_| {
        reads += 1;
        MoveReading { stick: Some([0.0, 1.0]), turn: Some(1.0), jump: Some(reads > 1), head: Some(head) }
    });
    let (s, _) = session(rt);
    let moves = Arc::new(MoveRing::default());
    let mut s = s.with_moves(moves.clone());
    let mut k = sink();
    run(&mut s, &mut k, 4);
    let at = shown_time(&s);
    let m = moves.move_at(at).expect("a sample at the display time");
    assert_eq!((m.stick, m.jumps, m.tracked), ([0.0, 1.0], 1, true), "full forward; A held is one jump");
    assert!(m.heading > u32::MAX / 2, "turning right: the heading wrapped below zero ({})", m.heading);
    let heading = m.heading;

    s.backend_mut().push(XrEvent::StateChanged(SessionState::Visible));
    run(&mut s, &mut k, 2);
    let still = moves.move_at(shown_time(&s)).unwrap();
    assert_eq!((still.stick, still.jumps), ([0.0, 0.0], 1), "no focus: a standstill, no new jump");
    assert_eq!(still.heading, heading, "and no turn");

    s.backend_mut().push(XrEvent::StateChanged(SessionState::Focused));
    run(&mut s, &mut k, 1);
    assert_eq!(moves.move_at(shown_time(&s)).unwrap().jumps, 1, "A still held as focus came back: adopted, no jump");

    s.backend_mut().push(XrEvent::StateChanged(SessionState::Stopping));
    run(&mut s, &mut k, 3);
    no_violations(&s);
    s.abandon();
    run(&mut s, &mut k, 1);
    assert_eq!(moves.move_at(HostTime(i64::MAX)), None, "no session, no headset locomotion");
}
