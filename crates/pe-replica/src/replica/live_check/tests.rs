//! The check's own rows. No rollback is masked here: each test says that one was ([`LiveCheck::masked`]), so a whole
//! rollback must always pass, and a body put back to where it was before its rollback is what a masked one that left it
//! out would leave.

use super::*;
use crate::PeWorld;
use crate::mock::MockClock;
use bytes::Bytes;
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{Class, HostTime};
use pe_world::{BlobStore, Input, perm};

const CUT: u64 = 6;
/// The time floor's distance and the source's horizon's, in frames, and how late each push comes.
const FLOOR: u64 = 24;
const HORIZON: u64 = 60;
const LATE: u64 = 9;
/// How near the present a re-run swaps in.
const WITHIN: u64 = 15;
/// The ball a rollback leaves out.
const BALL: usize = 21;

#[derive(Default)]
struct Source {
    entries: BTreeMap<Frame, Vec<SignedEntry>>,
    changed: Option<Frame>,
    horizon: Option<Frame>,
    /// How far the horizon trails, where not `HORIZON`.
    trails: Option<u64>,
}

impl EntrySource for Source {
    fn entries_at(&self, frame: Frame) -> Option<&[SignedEntry]> {
        Some(self.entries.get(&frame).map_or(&[][..], Vec::as_slice))
    }
    fn kept_from(&self) -> Frame {
        Frame(0)
    }
    fn take_changed_from(&mut self) -> Option<Frame> {
        self.changed.take()
    }
    fn horizon(&self) -> Option<Frame> {
        self.horizon
    }
}

/// A 24-ball pit, a push of a ball every 10 frames, each `LATE` frames late, and a replica with re-runs and the check.
struct Scene {
    live: ReplicaImpl<PeWorld>,
    source: Source,
    pusher: EntryBuilder,
    balls: Vec<ObjectId>,
    /// The present: a swap leaves the live line up to `WITHIN` frames behind it, until the next advance.
    now: u64,
}

fn replica(world: pe_world::World) -> ReplicaImpl<PeWorld> {
    let rate = SimRate::DEFAULT;
    let clock = Arc::new(MockClock { rate, start: HostTime(1_234_567_891) });
    let mut config = ReplicaConfig::new(rate, Duration::from_millis(133), clock);
    config.on_loop_cap = FLOOR;
    config.cut_every = CUT;
    config.skip_unsigned_roots = true;
    ReplicaImpl::new(PeWorld::new(world, DomainId(0)), config).expect("a replica").with_reruns().with_swaps(WITHIN)
}

fn scene() -> Scene {
    let keys = TestKeys::new(5, 2);
    let mut world = pe_world::preset::ball_pit_with(7, BlobStore::default(), Pos::ORIGIN, 24);
    world.set_member(keys.key(0), perm::EDITOR);
    world.set_member(keys.key(1), perm::EDITOR);
    let balls = (0..24).map(|i| pe_world::preset::find(&world, &format!("Ball {i}")).expect("a ball")).collect();
    let mut live = replica(world).with_live_check_inline();
    live.play.every = 40;
    Scene { live, source: Source::default(), pusher: EntryBuilder::new(&keys, 0), balls, now: 0 }
}

impl Scene {
    /// A push of ball `n` stamped `at`, reported to the replica now.
    fn push(&mut self, at: u64, n: usize) {
        let input = Input::Push { object: self.balls[n], impulse: [0.02, 0.05, 0.01], at: None };
        let e = self.pusher.next(Class::Input, Frame(at), Bytes::from(input.encode()));
        self.source.entries.entry(Frame(at)).or_default().push(e);
        self.source.changed = Some(self.source.changed.map_or(Frame(at), |c| c.min(Frame(at))));
    }

    fn advance(&mut self, f: u64) -> Advance {
        self.source.horizon = Some(Frame(f.saturating_sub(self.source.trails.unwrap_or(HORIZON))));
        let out = self.live.advance(Frame(f), &mut self.source);
        self.now = f;
        // Only a swap that came in just now leaves it short.
        let behind = if out.corrected_from.is_some() { WITHIN } else { 0 };
        assert!(self.live.frame <= Frame(f) && self.live.frame.0 + behind >= f, "{f}: {out:?}");
        out
    }

    /// Frames `from..=to`, a late push every 10. A rollback counts as masked.
    fn run(&mut self, from: u64, to: u64) {
        for f in from..=to {
            if f % 10 == 0 && f > LATE {
                self.push(f - LATE, (f / 10) as usize % 24);
            }
            if self.advance(f).rolled_back_to.is_some() && self.live.play.on() {
                self.live.play.masked(self.live.frame);
            }
        }
    }

    /// The physics hash and world root of a replica that stepped every entry in time, at the live line's frame, and the
    /// live line's own there.
    fn whole(&mut self) -> [(Hash, Hash); 2] {
        let keys = TestKeys::new(5, 2);
        let mut world = pe_world::preset::ball_pit_with(7, BlobStore::default(), Pos::ORIGIN, 24);
        world.set_member(keys.key(0), perm::EDITOR);
        world.set_member(keys.key(1), perm::EDITOR);
        let mut whole = replica(world);
        let mut source = Source { entries: self.source.entries.clone(), ..Source::default() };
        for f in 1..=self.live.frame.0 {
            whole.advance(Frame(f), &mut source);
        }
        [hashes(&mut whole).expect("whole"), hashes(&mut self.live).expect("live")]
    }

    /// Ball `n` takes back the pose and velocity it had in `before`, in the live state and in the keyframe saved of it:
    /// what a masked rollback that left it out leaves.
    fn leave_out(&mut self, n: usize, before: (pe_physics::Pose, ([f32; 3], [f32; 3]))) {
        let id = self.balls[n];
        self.live.physics.set_pose(id, before.0).expect("a pose");
        self.live.physics.set_velocity(id, before.1.0, before.1.1).expect("a velocity");
        self.live.keyframe(self.live.frame);
    }

    /// To 210, where the late push of ball `BALL` misses it, and on to `checked`, the frame of the next check: every state
    /// kept from 210 up is wrong. The base is from before.
    fn wrong_until(&mut self, checked: u64) {
        self.run(1, 209);
        let before = self.body(BALL);
        self.push(210 - LATE, BALL);
        self.advance(210);
        self.live.play.masked(self.live.frame);
        self.leave_out(BALL, before);
        self.live.play.due = Frame(checked);
        self.run(211, checked);
        assert!(self.live.play.holds().is_some_and(|b| b < Frame(210)), "{:?}", self.live.play.holds());
        assert!(self.live.play.running.is_some() && self.live.play.on(), "started, and not read yet");
    }

    /// Frames with no push, until `swaps` swaps came in.
    fn until_swaps(&mut self, swaps: u64) {
        let from = self.now;
        while self.live.reruns().swaps < swaps {
            assert!(self.now < from + 200, "no swap: {:?}", self.live.reruns());
            self.advance(self.now + 1);
        }
    }

    /// Another player's push comes in, stamped `at`, below the live line's last swap: the re-run or the lowering it makes
    /// starts from the newest state kept at or below it. The live line must be a whole replay's after it.
    fn late_from_a_kept_state(&mut self, at: u64) {
        assert!(self.live.rerun_floor.is_some_and(|(t, _)| Frame(at) < t), "{:?}", self.live.rerun_floor);
        let swaps = self.live.reruns().swaps;
        // Each player's own entries come in the order of their stamps.
        self.pusher = EntryBuilder::new(&TestKeys::new(5, 2), 1);
        self.push(at, 3);
        self.until_swaps(swaps + 1);
        self.advance(self.now + 1);
        let [whole, live] = self.whole();
        assert_eq!(live, whole, "from a state of the wrong line");
    }

    fn recheck(&self) -> Option<pe_seams::Recheck> {
        self.live.recheck.as_ref().map(|r| r.status)
    }

    fn body(&self, n: usize) -> (pe_physics::Pose, ([f32; 3], [f32; 3])) {
        let (p, id) = (&self.live.physics, self.balls[n]);
        (p.pose(id).expect("a pose"), p.velocity(id).expect("a velocity"))
    }
}

/// Rollbacks that were right pass every check, stepped on this thread or on a thread of its own.
#[test]
fn right_rollbacks_never_fail_a_check() {
    let mut s = scene();
    s.run(1, 600);
    let c = s.live.live_checks();
    assert!(c.passed >= 10, "{c:?}");
    // The last one may not have been read yet.
    assert!(c.started - c.passed <= 1, "{c:?}");
    assert_eq!(
        c,
        MaskCheck {
            started: c.started,
            passed: c.passed,
            waited: c.waited,
            waited_max: c.waited_max,
            ..MaskCheck::default()
        }
    );
    let [whole, live] = s.whole();
    assert_eq!(live, whole);

    let mut s = scene();
    s.live = s.live.with_live_check(None);
    let mut f = 0;
    // Until a few passed: how many frames that takes depends on the machine.
    while s.live.live_checks().passed < 3 {
        f += 1;
        assert!(f < 5_000, "{:?}", s.live.live_checks());
        s.run(f, f);
        std::thread::sleep(Duration::from_millis(1));
    }
    let c = s.live.live_checks();
    assert_eq!((c.failed, c.dropped, c.rebased), (0, 0, 0), "{c:?}");
}

/// A rollback that leaves out one object it should have moved is caught, though right ones came after it. Masked
/// rollbacks go off, the report names the object, and the live line ends as if it had stepped everything.
#[test]
fn an_object_left_out_is_caught_and_put_right() {
    let mut s = scene();
    s.run(1, 209);
    assert!(s.live.play.on() && s.live.live_checks().passed > 0, "{:?}", s.live.live_checks());
    // The late push of a ball at 210 moves it; put back, it lies where it was, as if the push had missed it.
    let n = 21;
    let before = s.body(n);
    s.push(210 - LATE, n);
    s.advance(210);
    s.live.play.masked(s.live.frame);
    s.leave_out(n, before);
    let (started, mut f) = (s.live.live_checks().started, 210);
    while s.live.live_checks().failed == 0 {
        f += 1;
        assert!(f < 330, "never caught: {:?}", s.live.live_checks());
        s.run(f, f);
    }
    assert!(!s.live.play.on(), "no more masked rollbacks");
    let c = s.live.live_checks();
    assert_eq!((c.failed, c.off, c.started), (1, true, started + 1), "the first check after it finds it: {c:?}");
    let report = s.live.resim_report().mask_check_failed;
    assert_eq!(report.len(), 1);
    assert!(report[0].from < Frame(210) && report[0].to > Frame(210), "{report:?}");
    assert!(report[0].masked != report[0].whole && report[0].differ >= 1, "{report:?}");
    assert_eq!(s.live.full_hold_from(), Some(report[0].from), "nothing of the wrong line is signed or served");
    assert!(s.live.resim_report().mask_check_failed.is_empty(), "told once");

    s.run(f + 1, f + 60);
    assert!(s.live.reruns().swaps >= 1, "the re-run from the base came in");
    assert_eq!(s.live.full_hold_from(), None, "and what it left is");
    let [whole, live] = s.whole();
    assert_eq!(live, whole, "the live line is a whole replay's again");
    assert_eq!(s.live.live_checks().started, started + 1, "nothing left to check");
}

/// Without re-runs a difference can't be put right here: the change is kept as lost, never dropped silently.
#[test]
fn a_difference_with_no_re_runs_is_kept_as_lost() {
    let mut s = scene();
    s.live.rerun_start = None;
    s.run(1, 109);
    let before = s.body(11);
    s.push(110 - LATE, 11);
    s.advance(110);
    s.live.play.masked(s.live.frame);
    s.leave_out(11, before);
    s.run(111, 200);
    assert!(!s.live.play.on());
    assert!(s.live.rerun_lost.is_some());
}

/// To `now` with no check and nothing masked, as shipped, a state kept every cut, and ball `BALL` where it shouldn't be
/// from 210 on. The horizon trails by `trails`.
fn wrong_unchecked(now: u64, trails: u64) -> Scene {
    let mut s = scene();
    s.live.play.run = None;
    s.live.config.kept.every = CUT;
    s.source.trails = Some(trails);
    s.run(1, 209);
    let before = s.body(BALL);
    s.push(210 - LATE, BALL);
    s.advance(210);
    s.leave_out(BALL, before);
    s.run(211, now);
    s
}

/// A recheck finds my state wrong, with no entry missing: no state of the wrong line stays, or a late input would start
/// from one and bring the wrong world back.
#[test]
fn a_corrected_recheck_leaves_no_state_of_the_wrong_line() {
    let mut s = wrong_unchecked(300, 250);
    s.live.recheck(Frame(198), &s.source).expect("a base below");
    let mut wrong: Vec<Frame> = Vec::new();
    while s.live.reruns().swaps == 0 {
        wrong = s.live.derived_states();
        assert!(s.now < 440, "no swap");
        s.advance(s.now + 1);
    }
    assert!(s.live.recheck.as_ref().is_some_and(|r| r.status.done && r.status.changed));
    let own = |f: Frame| s.live.rerun_states.contains_key(&f);
    let at = wrong.into_iter().rfind(|&f| f > Frame(210) && !own(f) && !own(Frame(f.0 + 1)));
    let at = at.expect("a derived state of the wrong line");
    let left: Vec<Frame> = s.live.derived_states().into_iter().filter(|f| *f > Frame(198)).collect();
    s.late_from_a_kept_state(at.0 + 1);
    assert_eq!(left, [], "derived states of the wrong line");
}

/// With a late input on board, no signature frame lies below it, so the recheck compares nothing and can't say that the
/// state was wrong: the states of the replaced line go all the same.
#[test]
fn a_recheck_with_a_late_input_on_board_leaves_none_either() {
    let mut s = wrong_unchecked(300, 250);
    s.live.recheck(Frame(198), &s.source).expect("a base below");
    s.pusher = EntryBuilder::new(&TestKeys::new(5, 2), 1);
    s.push(228, 3);
    s.until_swaps(1);
    let status = s.live.recheck.as_ref().expect("a recheck").status;
    assert!(status.done && !status.changed && !status.failed, "nothing compared: {status:?}");
    let left: Vec<Frame> = s.live.derived_states().into_iter().filter(|f| *f > Frame(198)).collect();
    assert_eq!(left, [], "derived states of the wrong line");
    s.advance(s.now + 1);
    let [whole, live] = s.whole();
    assert_eq!(live, whole);
}

/// A state of the wrong line held to serve a member goes with the others, and so does what a hold under way makes of one:
/// its asker is held for again.
#[test]
fn a_recheck_ends_the_serve_and_the_hold_of_a_wrong_state() {
    let mut s = wrong_unchecked(300, 250);
    let (f, root, _) = s.live.hold_at(Frame(290), &s.source).expect("a state to serve");
    assert!(f > Frame(210), "a wrong one: {f:?}");
    s.live.set_served(&[root]);
    s.live.recheck(Frame(198), &s.source).expect("a base below");
    while s.live.reruns().swaps == 0 {
        assert!(s.live.tree(&root).is_some(), "served until the swap");
        assert!(s.now < 440, "no swap");
        // As a job, or an answer nobody has taken: made of a state of this line.
        s.live.hold_answer = Some((HoldAt::Held(f, root, Vec::new()), s.live.epoch));
        s.advance(s.now + 1);
    }
    assert!(s.live.tree(&root).is_none(), "no longer served");
    assert_eq!(s.live.hold_done(), Some(HoldAt::Stale));
    assert_eq!(s.live.hold_done(), None, "answered once");
}

/// The horizon passes the first wrong state while the recheck runs: the tail doesn't rest on that state, which goes, and
/// a late input just above the horizon finds a base.
#[test]
fn the_tail_never_rests_on_a_state_a_recheck_may_drop() {
    let mut s = wrong_unchecked(320, 120);
    s.live.recheck(Frame(198), &s.source).expect("a base below");
    // From here on it trails by less, so it passes that state well before the recheck comes near the present.
    s.source.trails = Some(90);
    let mut passed = false;
    while s.live.reruns().swaps == 0 {
        let h = s.live.horizon.expect("a horizon");
        passed = s.live.derived_states().iter().any(|f| *f > Frame(210) && *f <= h);
        assert!(s.live.tail() <= Frame(198), "the tail at {:?}", s.live.tail());
        assert!(s.now < 440, "no swap");
        s.advance(s.now + 1);
    }
    assert!(passed, "the horizon passed a wrong state");
    let h = s.live.horizon.expect("a horizon");
    s.late_from_a_kept_state(h.0 + 3);
    assert!(s.live.rerun_lost.is_none());
}

/// The check's own base goes with the other states of the wrong line, also where the recheck couldn't say that anything was
/// wrong: the next check starts from the right line, finds nothing, and brings nothing back. Red: the base stays.
#[test]
fn a_recheck_leaves_the_check_no_base_of_the_wrong_line() {
    // Below the floor when it comes, so the recheck's job takes it along; and no signature frame lies between the wrong
    // rollback and it, so the recheck has nothing to compare.
    const LATE_AT: u64 = 228;
    let mut s = wrong_unchecked(246, 250);
    assert!((211..LATE_AT).all(|f| f % s.live.sig_interval() != 0));
    s.live = s.live.with_live_check_inline();
    s.live.play.masked(Frame(210));
    s.advance(247);
    let base = s.live.play.holds().expect("a base");
    assert!(base > Frame(210) && base < Frame(LATE_AT), "of the wrong line, below the late input: {base:?}");
    s.live.play.due = Frame(10_000);
    s.run(248, 300);
    assert_eq!(s.live.play.holds(), Some(base));
    s.live.recheck(Frame(198), &s.source).expect("a base below");
    s.pusher = EntryBuilder::new(&TestKeys::new(5, 2), 1);
    s.push(LATE_AT, 3);
    s.until_swaps(1);
    let status = s.live.recheck.as_ref().expect("a recheck").status;
    assert!(status.done && !status.changed && !status.failed, "nothing compared: {status:?}");
    assert!(s.live.play.holds().is_none_or(|b| b != base), "the base stayed");
    s.live.play.due = Frame(s.now);
    let next = s.now + 1;
    s.run(next, next + 120);
    let c = s.live.live_checks();
    assert!(c.passed >= 1 && (c.failed, c.corrected, c.off) == (0, 0, false), "{c:?}");
    let [whole, live] = s.whole();
    assert_eq!(live, whole);
}

/// A member's desync has this replica recheck itself before the next check is due: that it was wrong turns masked
/// rollbacks off as a failed check does, and no state of the wrong line is left to start from.
#[test]
fn a_recheck_that_changes_the_state_turns_masking_off() {
    let wrong = |s: &mut Scene| {
        s.run(1, 209);
        s.live.play.due = Frame(10_000);
        let before = s.body(BALL);
        s.push(210 - LATE, BALL);
        s.advance(210);
        s.live.play.masked(s.live.frame);
        before
    };
    let mut s = scene();
    let before = wrong(&mut s);
    s.leave_out(BALL, before);
    s.run(211, 240);
    let kept = |s: &Scene| -> Vec<_> {
        let keys = s.live.ring.newest_at_or_before(s.live.frame).filter(|(f, _)| *f > Frame(210));
        keys.map(|(f, k)| (f, k.image.clone())).collect()
    };
    let wrong_ones = kept(&s);
    assert!(wrong_ones.len() > 1, "states of the wrong line");
    let swaps = s.live.reruns().swaps;
    s.live.recheck(Frame(198), &s.source).expect("a base below");
    s.until_swaps(swaps + 1);
    let c = s.live.live_checks();
    assert!(s.recheck().is_some_and(|r| r.done && r.changed), "{:?}", s.recheck());
    assert_eq!((c.corrected, c.failed, c.off, s.live.play.on()), (1, 0, true, false), "{c:?}");
    assert_eq!(c.corrected_from, s.live.recheck.as_ref().map(|r| r.at));
    let stays = |(f, k): &(Frame, Arc<_>)| wrong_ones.iter().any(|(g, w)| f == g && Arc::ptr_eq(k, w));
    assert_eq!(kept(&s).iter().filter(|k| stays(k)).map(|k| k.0).collect::<Vec<_>>(), [], "states of the wrong line");
    s.advance(s.now + 1);
    let [whole, live] = s.whole();
    assert_eq!(live, whole);
    s.late_from_a_kept_state(215);

    // Where the rollbacks were right, a recheck changes nothing and they stay on.
    let mut s = scene();
    wrong(&mut s);
    s.run(211, 240);
    s.live.recheck(Frame(198), &s.source).expect("a base below");
    while s.recheck().is_some_and(|r| !r.done) {
        assert!(s.now < 440, "never done");
        s.advance(s.now + 1);
    }
    let c = s.live.live_checks();
    assert_eq!((c.corrected, c.corrected_from, s.live.play.on()), (0, None, true), "{c:?}, {:?}", s.recheck());
}

/// A change below the base ends it. The new one has unproven rollbacks behind it, and is counted.
#[test]
fn a_change_below_the_base_takes_a_new_one() {
    let mut s = scene();
    s.run(1, 205);
    let base = s.live.play.holds().expect("a base");
    // Another player's: each one's own entries come in the order of their stamps.
    s.pusher = EntryBuilder::new(&TestKeys::new(5, 2), 1);
    s.push(base.0 - 1, 3);
    s.live.play.masked(s.live.frame);
    s.advance(206);
    assert_ne!(s.live.play.holds(), Some(base));
    let passed = s.live.live_checks().passed;
    s.run(207, 420);
    let c = s.live.live_checks();
    assert_eq!((c.failed, c.dropped, c.rebased), (0, 0, 1), "{c:?}");
    assert!(c.passed > passed, "checks go on from the new base: {c:?}");
}

/// Where nothing was masked no copy is stepped, and the base still moves up, so the entry history isn't held for it.
#[test]
fn nothing_is_checked_where_nothing_was_masked() {
    let mut s = scene();
    for f in 1..=400 {
        if f % 10 == 0 {
            s.push(f - LATE, (f / 10) as usize % 24);
        }
        s.advance(f);
    }
    assert_eq!(s.live.live_checks(), MaskCheck::default());
    assert!(s.live.play.holds().expect("a base") >= Frame(400 - 2 * 40 - FLOOR));
}

/// After a repair no derived state of the wrong line is left: a late entry just above where one was re-runs from a right
/// one. No entry changed, so its vector would still fit.
#[test]
fn a_repair_leaves_no_derived_state_of_the_wrong_line() {
    let mut s = scene();
    s.live.config.kept.every = CUT;
    s.source.trails = Some(250);
    s.wrong_until(300);
    let wrong = s.live.derived_states();
    s.advance(301);
    assert!(!s.live.play.on(), "caught: {:?}", s.live.live_checks());
    s.until_swaps(1);
    // Not where the repair's copy saved a state of its own: that one goes first.
    let own = |f: Frame| s.live.rerun_states.contains_key(&f);
    let at = wrong.into_iter().rfind(|&f| f > Frame(210) && !own(f) && !own(Frame(f.0 + 1)));
    let at = at.expect("a derived state of the wrong line");
    s.late_from_a_kept_state(at.0 + 1);
}

/// Nor a keyframe of it: those from the floor up, which the repair's start leaves for rollbacks, go at its swap.
#[test]
fn a_repair_leaves_no_keyframe_of_the_wrong_line() {
    let mut s = scene();
    s.source.trails = Some(250);
    s.wrong_until(300);
    s.advance(301);
    assert!(!s.live.play.on(), "caught: {:?}", s.live.live_checks());
    s.until_swaps(1);
    // The floor's keyframe is the base of a change there, but where the repair's copy saved a state of its own.
    while s.live.rerun_states.contains_key(&s.live.floor_frame()) {
        s.advance(s.now + 1);
    }
    s.late_from_a_kept_state(s.live.floor_frame().0);
}

/// Nor a state of a job that was running when the check failed: it started from the wrong line, and its swap hands its
/// states over after the repair is queued.
#[test]
fn a_repair_drops_what_a_job_already_running_hands_over() {
    let mut s = scene();
    s.live.config.kept.every = CUT;
    s.source.trails = Some(250);
    s.wrong_until(300);
    // The check goes on while a late entry's re-run starts above its base.
    let check = s.live.play.running.take();
    let from = s.live.play.holds().expect("a base");
    s.pusher = EntryBuilder::new(&TestKeys::new(5, 2), 1);
    s.push(220, 5);
    let mut f = 300;
    while s.live.rerun.is_none() || s.live.rerun_fed <= from {
        f += 1;
        assert!(f < 330, "no re-run started");
        s.advance(f);
    }
    let base = s.live.rerun_base;
    assert!(
        base >= Frame(210) && !base.0.is_multiple_of(60),
        "a wrong state's, where only that job saves one: {base:?}"
    );
    s.live.play.running = check;
    s.advance(f + 1);
    assert!(!s.live.play.on(), "caught: {:?}", s.live.live_checks());
    s.until_swaps(1);
    assert!(s.live.rerun_states.contains_key(&base), "handed over");
    assert_eq!(s.live.full_hold_from(), Some(from), "still held: that job's line is wrong too");
    s.until_swaps(2);
    s.late_from_a_kept_state(222);
}

/// A check that outlasts the base's span gives the base up, so the entry history isn't held for it. The difference it
/// then finds can't be put right, and is kept as lost.
#[test]
fn a_check_that_outlasts_its_base_leaves_its_difference_lost() {
    let mut s = scene();
    s.wrong_until(230);
    let from = s.live.play.holds().expect("a base");
    let running = s.live.play.running.as_mut().expect("running");
    let verdict = running.started.out.lock().expect("the slot").take();
    assert!(matches!(verdict, Some(Verdict::Differs(_))));
    // Its thread still steps.
    let (end, ended) = std::sync::mpsc::channel::<()>();
    running.started.handle = Some(std::thread::spawn(move || {
        let _ = ended.recv();
    }));
    s.live.play.span = 100;
    let mut f = 230;
    while s.live.play.holds().is_some() {
        f += 1;
        assert!(f <= from.0 + 101, "the base outlives its span");
        s.advance(f);
    }
    assert!(s.live.play.on() && s.live.rerun_lost.is_none());
    let running = s.live.play.running.as_mut().expect("still running");
    *running.started.out.lock().expect("the slot") = verdict;
    s.advance(f + 1);
    assert!(!s.live.play.on());
    assert_eq!(s.live.rerun_lost, Some(from));
    drop(end);
}

/// A world that gets scripts gives the base up: nothing is masked there, so no check would ever move it.
#[test]
fn a_world_with_scripts_holds_no_base() {
    use pe_world::edit::{Actor, AssetTarget, Op, Transaction};
    let mut s = scene();
    s.run(1, 100);
    assert!(s.live.play.holds().is_some());
    let at = s.live.frame;
    let source = Bytes::from(pe_world::script::pack_source(&[("src/lib.rs", b"//\n".as_slice())]).expect("an archive"));
    let version = Hash(pe_world::BlobRef::of(&source).hash);
    let ops = vec![
        Op::Register { components: vec![pe_world::script::tag_desc(&version)], modes: vec![] },
        Op::commit_script(AssetTarget::New(0), None, source, Hash([1; 32]), Hash([2; 32]), Hash([3; 32]), at.0),
    ];
    let tx =
        Transaction { inline: vec![], actor: Actor::Person, label: None, preconditions: vec![], ops, blobs: vec![] };
    let commit = s.pusher.next(Class::Edit, at, Bytes::from(tx.encode()));
    let world = s.live.world.world_mut();
    // The author alone is a quorum of one.
    world.set_member(TestKeys::new(5, 2).key(1), 0);
    let (outcome, _) = world.apply_edit(at, &commit);
    assert!(matches!(outcome, Outcome::Applied { .. }), "{outcome:?}");
    world.end_frame(at);
    assert!(s.live.world.scripted());
    s.live.live_check_tick(&s.source);
    assert_eq!(s.live.play.holds(), None);
}
