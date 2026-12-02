//! Track R's observer (crate::reach_probe; re-solve step 4's L2 and G1): beside
//! each full replay, the reach that replay would need.
//!
//! - Without its check, the observer changes nothing the replica computes: the same roots and views as without it.
//! - With its check (the fork's canonical rules on), no re-stepped body outside the reach differs from the replaced
//!   history: the reach misses nothing. Each of the reach's rules has a red control that makes it miss.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use pe_replica::mock::MockClock;
use pe_replica::reach_probe::{self, Growth, ReachStats, Red};
use pe_replica::{PeWorld, ReplicaConfig, ReplicaImpl};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{Class, DomainId, EntrySource, FinalCut, Frame, HostTime, ObjectId, Pos, Replica, SignedEntry};
use pe_world::{BlobStore, Input, World, perm};

/// Agreement's stand-in: entries by frame, in a fixed order; nothing is trimmed.
#[derive(Default)]
struct Source {
    entries: BTreeMap<Frame, Vec<SignedEntry>>,
    changed: Option<Frame>,
}

impl Source {
    fn add(&mut self, e: SignedEntry) {
        let f = e.entry.stamp;
        let at = self.entries.entry(f).or_default();
        at.push(e);
        at.sort_by_key(|e| (e.entry.chain, e.entry.seq));
        self.changed = Some(self.changed.map_or(f, |c| c.min(f)));
    }
}

impl EntrySource for Source {
    fn final_cut(&self) -> Option<&FinalCut> {
        None
    }
    fn entries_at(&self, frame: Frame) -> Option<&[SignedEntry]> {
        Some(self.entries.get(&frame).map_or(&[][..], Vec::as_slice))
    }
    fn kept_from(&self) -> Frame {
        Frame(0)
    }
    fn keep_final_from(&mut self, _cv: Frame, _floor: Frame) {}
    fn take_changed_from(&mut self) -> Option<Frame> {
        self.changed.take()
    }
}

const CLOCK: MockClock = MockClock { rate: pe_seams::SimRate::DEFAULT, start: HostTime(1_234_567_891) };

#[test]
fn reach_grows_through_a_sweep_bridge_in_the_frame_it_is_discovered() {
    use pe_physics::{BodyDesc, BodyKind, Geometry, PhysicsConfig, PhysicsWorld, ShapeDesc};
    use pe_replica::reach::{CouplingLog, Reach};

    let mut config = PhysicsConfig::engine();
    config.gravity = [0.0; 3];
    config.sub_steps = 1;
    let mut full = PhysicsWorld::new(config).unwrap();
    let shape = ShapeDesc::new(Geometry::Sphere { center: [0.0; 3], radius: 0.01 })
        .with_density(1.0)
        .with_restitution(1.0)
        .with_friction(0.0);
    let a = ObjectId::from_u128(1);
    let b = ObjectId::from_u128(2);
    let deflector = ObjectId::from_u128(3);
    let far = ObjectId::from_u128(4);
    for (id, at, speed, spin, swept) in [
        (a, [0.0, 0.0, 0.0], [120.0, 0.0, 0.0], [0.0, 0.0, 40.0], true),
        (b, [f64::from(0.465_f32), f64::from(0.1_f32), 0.0], [0.0; 3], [0.0; 3], false),
        (
            deflector,
            [f64::from(0.465_f32), f64::from(0.1_f32 + 0.01 + 0.01 + 0.05), 0.0],
            [0.0, -40.0, 0.0],
            [0.0; 3],
            true,
        ),
        (far, [30.0, 30.0, 0.0], [0.0, -40.0, 0.0], [0.0; 3], true),
    ] {
        let mut desc = BodyDesc::new(BodyKind::Dynamic, at).with_shape(shape.clone()).with_velocity(speed, spin);
        desc.bullet = swept;
        full.add_body(id, &desc).unwrap();
    }
    full.set_canonical_rules(true);
    full.set_couplings(true);
    let frame = Frame(1);
    let mut log = CouplingLog::starting(frame, full.couplings_active());
    let start = full.save_transfer().unwrap();
    let hash = full.check_hash().unwrap();
    full.step(1.0 / 240.0).unwrap();
    let changes = full.couplings_changed();
    assert!(changes.read.contains(&(a, b)));
    assert!(log.record(frame, &changes.began, &changes.ended));
    log.record_reads(frame, &changes.read);
    let mut reach = Reach::default();
    reach.seed(frame, [a]);
    assert!(reach.grow(frame, &log.active_at(frame), []).is_empty());
    assert_eq!(reach.grow(frame, &log.during(frame), []), [b, deflector]);
    assert!(!reach.contains(&far));

    let mut replay = PhysicsWorld::from_transfer(config, &start, &hash).unwrap();
    replay.remove_body(far).unwrap();
    replay.set_canonical_rules(true);
    replay.step(1.0 / 240.0).unwrap();
    let expected: Vec<_> = full.body_digests().unwrap().into_iter().filter(|(id, _)| reach.contains(id)).collect();
    assert_eq!(replay.body_digests().unwrap(), expected);
}

fn keys() -> TestKeys {
    TestKeys::new(5, 2)
}

/// The M1 ball pit with `balls` balls, both test keys editors, and its balls by name.
fn pit(balls: usize) -> (World, Vec<ObjectId>) {
    let keys = keys();
    let mut world = pe_world::preset::ball_pit_with(7, BlobStore::default(), Pos::ORIGIN, balls);
    world.set_member(keys.key(0), perm::EDIT);
    world.set_member(keys.key(1), perm::EDIT);
    let ids = (0..balls).map(|i| pe_world::preset::find(&world, &format!("Ball {i}")).expect("a ball")).collect();
    (world, ids)
}

fn replica(world: World) -> ReplicaImpl<PeWorld> {
    let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
    config.cut_every = 6;
    ReplicaImpl::new(PeWorld::new(world, DomainId(0)), config).expect("a replica")
}

fn push(b: &mut EntryBuilder, at: u64, object: ObjectId, impulse: [f32; 3]) -> SignedEntry {
    b.next(Class::Input, Frame(at), Bytes::from(Input::Push { object, impulse, at: None }.encode()))
}

/// The run every test uses: a 24-ball pit. A pushes a ball every 20 frames from frame 10, alternating between four
/// balls; each push reaches the replica `late` frames after its stamp, so the live history rolls back for each. The
/// replica steps one frame at a time to frame `to`, as pe-app's ticks do. Returns the replica's live roots at its
/// grid frames and its view frames, for comparing runs.
fn run(
    r: &mut ReplicaImpl<PeWorld>,
    ids: &[ObjectId],
    late: u64,
    to: u64,
) -> (Vec<(u64, Option<pe_seams::Hash>)>, Vec<u64>) {
    run_pushing(r, ids, late, to, 1.0)
}

/// [`run`] with each push's impulse scaled by `scale`: softer pushes roll a ball, in the re-step only, into balls the
/// live history never had it meet (at 1.0 an 18 g ball leaves at about 43 m/s, mostly over the others).
fn run_pushing(
    r: &mut ReplicaImpl<PeWorld>,
    ids: &[ObjectId],
    late: u64,
    to: u64,
    scale: f32,
) -> (Vec<(u64, Option<pe_seams::Hash>)>, Vec<u64>) {
    let keys = keys();
    let mut a = EntryBuilder::new(&keys, 0);
    let mut source = Source::default();
    let mut pending: BTreeMap<u64, Vec<SignedEntry>> = BTreeMap::new();
    for (n, f) in (10..to).step_by(20).enumerate() {
        let object = ids[n % 4];
        let s = if n % 2 == 0 { 1.0 } else { -1.0 };
        let j = [0.4 * s * scale, 0.6 * scale, 0.3 * s * scale];
        pending.entry(f + late).or_default().push(push(&mut a, f, object, j));
    }
    let mut views = Vec::new();
    let mut roots = Vec::new();
    for f in 1..=to {
        for e in pending.remove(&f).unwrap_or_default() {
            source.add(e);
        }
        r.advance(Frame(f), &mut source);
        assert_eq!(r.frame(), Frame(f));
        views.push(r.view().frame.0);
        if f % 6 == 0 {
            roots.push((f, r.live_root(Frame(f))));
        }
    }
    (roots, views)
}

fn stats(p: &reach_probe::ReachProbe) -> ReachStats {
    p.lock().expect("the probe").clone()
}

#[test]
fn the_observer_changes_nothing_the_replica_computes() {
    let (world, ids) = pit(24);
    let mut plain = replica(world.clone());
    let probe = reach_probe::probe();
    let mut seen = replica(world).with_reach_probe(probe.clone(), false);
    let a = run(&mut plain, &ids, 12, 240);
    let b = run(&mut seen, &ids, 12, 240);
    assert_eq!(a, b, "the same live roots and views with the observer as without it");
    assert_eq!((plain.faults(), seen.faults()), (0, 0));
    let s = stats(&probe);
    println!("{s:#?}\nsaved fraction {:.3}", s.saved_fraction());
    assert!(s.replays >= 10, "one replay per late push: {}", s.replays);
    assert!(s.restepped_body_frames > 0 && s.reached_body_frames <= s.restepped_body_frames);
}

/// The check: the canonical rules on, and every re-stepped body outside the reach compared with the replaced history.
fn checked(red: Red) -> ReachStats {
    checked_with(red, Growth::Pairs)
}

fn checked_with(red: Red, growth: Growth) -> ReachStats {
    checked_pushing(red, growth, 1.0)
}

/// Softer push scales, so that a pushed ball rolls into balls it never met in the live history rather than flying
/// over them. All are within the default push budget (2 N·s a second per member).
const SOFT: [f32; 4] = [0.05, 0.1, 0.25, 0.5];

fn checked_pushing(red: Red, growth: Growth, scale: f32) -> ReachStats {
    let (world, ids) = pit(24);
    let probe = reach_probe::probe();
    let mut r = replica(world).with_reach_probe(probe.clone(), true);
    r.set_reach_red(red);
    r.set_reach_growth(growth);
    run_pushing(&mut r, &ids, 12, 240, scale);
    assert_eq!(r.faults(), 0);
    let s = stats(&probe);
    println!("{red:?} {growth:?} x{scale}: {s:#?}\nsaved fraction {:.3}", s.saved_fraction());
    assert!(s.replays >= 10, "one replay per late push: {}", s.replays);
    assert!(s.checked_body_frames > 0, "the check compared bodies outside the reach");
    s
}

#[test]
fn under_the_canonical_rules_the_reach_misses_no_body() {
    let s = checked(Red::None);
    assert_eq!(s.escapes, 0, "bodies outside the reach that differed: {:?}", s.first_escapes);
    assert!(s.seeded > 0);
}

#[test]
fn red_without_seeds_the_pushed_ball_escapes() {
    let s = checked(Red::NoSeeds);
    assert!(s.escapes > 0, "with no seeds the pushed balls differ outside the reach");
}

#[test]
fn red_without_growth_a_ball_the_push_reached_escapes() {
    let s = checked(Red::NoGrowth);
    assert!(s.escapes > 0, "with no growth the balls a pushed ball meets differ outside the reach");
}

/// Gap G-a of the L4 build notes: growth by boxes, which a group replay can run without the full replay's couplings,
/// misses no body either. It may reach more than the true pairs (an island's box is coarser), never less.
#[test]
fn growth_by_boxes_misses_no_body() {
    let s = checked_with(Red::None, Growth::Boxes);
    assert_eq!(s.escapes, 0, "bodies outside the reach that differed: {:?}", s.first_escapes);
    let exact = checked_with(Red::None, Growth::Pairs);
    println!(
        "box growth: reached {} of {} body-frames (saved {:.3}); true pairs: {} (saved {:.3}); box joins {}",
        s.reached_body_frames,
        s.restepped_body_frames,
        s.saved_fraction(),
        exact.reached_body_frames,
        exact.saved_fraction(),
        s.box_joins,
    );
    assert_eq!(s.restepped_body_frames, exact.restepped_body_frames, "the same replays");
    assert!(s.reached_body_frames >= exact.reached_body_frames, "the box test reaches at least what pairs do");
    assert!(!s.full.contains_key(&pe_replica::reach::FullBecause::NoBoxRecord), "every re-stepped frame had a record");
    // And where the re-step alone meets new balls (the red's scenes).
    let mut joins = s.box_joins;
    for scale in SOFT {
        let soft = checked_pushing(Red::None, Growth::Boxes, scale);
        assert_eq!(
            soft.escapes, 0,
            "pushes x{scale}: bodies outside the reach that differed: {:?}",
            soft.first_escapes
        );
        println!("pushes x{scale}: saved {:.3}, box joins {}", soft.saved_fraction(), soft.box_joins);
        assert!(soft.seeded > 0, "the pushes x{scale} applied");
        joins += soft.box_joins;
    }
    assert!(joins > 0, "the box test joined an island somewhere");
}

/// A scene with a re-step-only meeting by construction: two balls moved onto the pit's open floor 0.3 m apart (the
/// rows of balls end 1.4 m away), and one push of the first, level and straight at the second at about 3 m/s, that
/// reaches the replica 12 frames late (they meet about 4 frames after it). In the replaced history both stay at rest
/// apart; in the re-step they meet.
fn checked_aimed(red: Red) -> ReachStats {
    let (mut world, ids) = pit(24);
    let y = pe_world::preset::BALL_R + 0.01;
    let (a, b) = (ids[22], ids[23]);
    world.insert(a, pe_sim::Transform::local([0.5, y, 0.6])).expect("ball a");
    world.insert(b, pe_sim::Transform::local([0.8, y, 0.6])).expect("ball b");
    let probe = reach_probe::probe();
    let mut r = replica(world).with_reach_probe(probe.clone(), true);
    r.set_reach_red(red);
    r.set_reach_growth(Growth::Boxes);
    let keys = keys();
    let mut builder = EntryBuilder::new(&keys, 0);
    let mut source = Source::default();
    // 18 g at 3 m/s.
    let late = push(&mut builder, 60, a, [0.054, 0.0, 0.0]);
    for f in 1..=150 {
        if f == 72 {
            source.add(late.clone());
        }
        r.advance(Frame(f), &mut source);
    }
    assert_eq!(r.faults(), 0);
    let s = stats(&probe);
    println!(
        "aimed {red:?}: {s:#?}
saved fraction {:.3}",
        s.saved_fraction()
    );
    assert!(s.replays >= 1 && s.seeded > 0, "the late push replayed and seeded its ball");
    assert!(s.checked_body_frames > 0, "the check compared bodies outside the reach");
    s
}

#[test]
fn growth_by_boxes_misses_the_ball_a_push_meets_only_in_the_re_step() {
    let s = checked_aimed(Red::None);
    assert_eq!(s.escapes, 0, "bodies outside the reach that differed: {:?}", s.first_escapes);
    assert!(s.box_joins > 0, "the box test joined the met ball's island");
}

#[test]
fn red_growth_by_boxes_without_the_box_test_escapes() {
    let s = checked_aimed(Red::NoBoxes);
    assert!(s.escapes > 0, "with only the replaced history's couplings, the ball the re-step alone meets escapes");
}

/// L4 step 2: the shadow group replay, from the restored frame's state with only the reach's group in a scratch
/// world, matches the full replay body by body at every frame: in the pit under box growth, and in the aimed scene.
/// And the graft: the group written into the world the replaced history ended with gives the full replay's world
/// there, by the id-free digest (contacts, sleep and islands included).
#[test]
fn the_shadow_group_replay_matches_the_full_replay() {
    let pit = checked_with(Red::None, Growth::Boxes);
    let aimed = checked_aimed(Red::None);
    for (name, s) in [("pit", &pit), ("aimed", &aimed)] {
        println!(
            "shadow {name}: {} replays, {} group bodies, {} body-frames compared, {} mismatches, skipped {:?}",
            s.shadow_replays, s.shadow_group_bodies, s.shadow_body_frames, s.shadow_mismatches, s.shadow_skipped
        );
        assert!(s.shadow_replays > 0 && s.shadow_body_frames > 0, "{name}: the shadow ran: {:?}", s.shadow_skipped);
        assert_eq!(s.shadow_mismatches, 0, "{name}: group bodies that differed: {:?}", s.first_mismatches);
        println!("graft {name}: {} checks, {} mismatches", s.graft_checks, s.graft_mismatches);
        assert!(s.graft_checks > 0, "{name}: the graft check ran");
        assert_eq!(s.graft_mismatches, 0, "{name}: graft parts that differed: {:?}", s.first_graft_differences);
    }
    assert!(aimed.shadow_group_bodies >= 2, "the aimed scene's group holds the met ball");
}

/// The shadow's red: with no growth the aimed scene's group is the pushed ball alone, which then rolls through the
/// ball it meets in the full replay.
#[test]
fn red_without_growth_the_shadow_group_replay_differs() {
    let s = checked_aimed(Red::NoGrowth);
    assert!(s.shadow_replays > 0, "the shadow ran: {:?}", s.shadow_skipped);
    assert!(s.shadow_mismatches > 0, "with no growth the group misses the ball the push meets");
    assert!(s.graft_mismatches > 0, "and the world it grafts differs from the full replay's: {s:?}");
}

const LINE: pe_seams::LineId = pe_seams::LineId(pe_seams::Hash([7; 32]));

fn input(b: &mut EntryBuilder, at: u64, i: &Input) -> SignedEntry {
    b.next(Class::Input, Frame(at), Bytes::from(i.encode()))
}

/// Step 3a's scene (L4 build notes, "needs hands in the scratch world"): A's left hand comes over ball 0 of the pit,
/// engages at 36, grabs it at 40 (renewing the claim every 16 frames) and carries it 0.6 m along +x from 60 to 100,
/// then releases it at 120. Every entry from frame 60 on, and a push of the held ball at 70, reaches the replica 8
/// frames late, so each replay re-steps a hand that holds a ball.
fn checked_hand(red: Red) -> ReachStats {
    let keys = keys();
    let mut world = pe_world::preset::ball_pit_with(7, BlobStore::default(), Pos::ORIGIN, 24);
    let spawn = Pos::ORIGIN.checked_add(pe_seams::Offset([0.0, 0.5, 0.0])).expect("in range");
    let [left, _] = world.admit(LINE, keys.key(0), perm::ADMIN | perm::EDIT, Frame(0), spawn).expect("admitted");
    world.set_member(keys.key(1), perm::EDIT);
    let ball = pe_world::preset::find(&world, "Ball 0").expect("a ball");
    let at = world.store().world_transform(ball).expect("placed").pos;
    let over = |dx: f64| at.checked_add(pe_seams::Offset([dx, 0.08, 0.0])).expect("in range");
    let mut b = EntryBuilder::on_line(&keys, 0, LINE);
    let mut entries: Vec<(u64, SignedEntry)> = Vec::new();
    let late = |f: u64| if f >= 60 { f + 8 } else { f };
    for f in (4..140).step_by(4) {
        let dx = 0.6 * (f.clamp(60, 100) - 60) as f64 / 40.0;
        let pose =
            pe_world::HandPose { pos: over(dx), rot: [0.0, 0.0, 0.0, 1.0], grip: 0.8, engaged: f >= 36, fingers: None };
        entries.push((late(f), input(&mut b, f, &Input::Hand { hand: left, poses: vec![pose], hold: 3 })));
        if (40..=112).contains(&f) && (f - 40) % 16 == 0 {
            entries.push((late(f), input(&mut b, f, &Input::Grab { object: ball, hand: Some(left) })));
        }
        match f {
            68 => entries.push((
                late(70),
                input(&mut b, 70, &Input::Push { object: ball, impulse: [0.0, 0.02, 0.0], at: None }),
            )),
            120 => entries.push((late(f), input(&mut b, f, &Input::Release { object: ball }))),
            _ => {}
        }
    }
    let probe = reach_probe::probe();
    let mut r = replica(world).with_reach_probe(probe.clone(), true);
    r.set_reach_red(red);
    r.set_reach_growth(Growth::Boxes);
    let mut source = Source::default();
    let mut held = false;
    for f in 1..=160 {
        for (_, e) in entries.iter().filter(|(arrives, _)| *arrives == f) {
            source.add(e.clone());
        }
        r.advance(Frame(f), &mut source);
        held |= r.physics().joint_kind(pe_replica::hands::grab_key(ball)).is_some();
    }
    assert_eq!(r.faults(), 0);
    assert!(held, "the hand held the ball");
    let s = stats(&probe);
    println!("hand {red:?}: {s:#?}");
    assert!(s.replays >= 1 && s.seeded > 0, "the late entries replayed and seeded");
    s
}

/// Step 3a: with the hands, their grab joints and the players driven in the scratch world from the rows the step
/// read, the shadow runs on replays that re-step a held ball, and its group (the hand and what it holds) matches the
/// full replay body by body, and grafts back to the full replay's world.
#[test]
fn the_shadow_drives_a_hand_that_holds_a_ball_and_matches_the_full_replay() {
    let s = checked_hand(Red::None);
    assert!(s.shadow_skipped.is_empty(), "no replay skipped: {:?}", s.shadow_skipped);
    assert!(s.shadow_replays > 0 && s.shadow_hand_frames > 0, "the shadow drove the hand: {s:?}");
    assert_eq!(s.escapes, 0, "bodies outside the reach that differed: {:?}", s.first_escapes);
    assert_eq!(s.shadow_mismatches, 0, "group bodies that differed: {:?}", s.first_mismatches);
    assert!(s.graft_checks > 0, "the graft check ran");
    assert_eq!(s.graft_mismatches, 0, "graft parts that differed: {:?}", s.first_graft_differences);
}

/// Step 3b's scene (L4 build notes): A's left hand rests 0.4 m over the floor at x = 0.8 (a 400 mm reach), engaged,
/// and asks to grab ball 22 every 4 frames from 40. Only the grab's outcome links the hand and the ball. With `toward`,
/// the ball starts out of range and B's push at 40, 12 frames late, rolls it into range: the grabs change from out of
/// reach to taken. Without, the ball starts in range and B's push at 30, 20 frames late, rolls it out before the first
/// grab. B has no hands, so the push seeds only the ball. Returns the stats and whether the ball was held at the end
/// of the run's history.
fn checked_grab_range(red: Red, toward: bool) -> (ReachStats, bool) {
    // Toward: from 36 cm out, a push twice as hard brings it to about 30 cm (in range). Away: from 20 cm in, three
    // times as hard, it slides about 21 cm to about 41 cm (out of range) [V, the slides measured at a9cdaa27: twice
    // 6.5 cm, three times 21 cm].
    if toward { grab_scene(red, 0.44, (40, 52, 0.0216)) } else { grab_scene(red, 0.6, (30, 50, -0.0324)) }
}

/// The grab-range scene with the ball starting at x = `start` and B's push `(stamp, arrives, impulse)`.
fn grab_scene(red: Red, start: f64, push: (u64, u64, f32)) -> (ReachStats, bool) {
    let keys = keys();
    let mut world = pe_world::preset::ball_pit_with(7, BlobStore::default(), Pos::ORIGIN, 24);
    world.set_member(keys.key(1), perm::EDIT);
    // A long reach (400 + 50 mm slack), so the hand can be in grab range from 0.4 m over the ball. With the default
    // 100 mm the hand had to be within about 0.2 m, and there the physics' couplings already paired the resting hand
    // and ball in the replaced history (at 0.205 m too), so growth took the hand and the red couldn't fail [V,
    // 6fedca1b's first_growth_pairs].
    let settings = pe_world::InputSettings { reach_mm: 400, ..pe_world::InputSettings::default() };
    world.set_input_settings(settings).expect("valid input settings");
    let y = pe_world::preset::BALL_R + 0.01;
    let ball = pe_world::preset::find(&world, "Ball 22").expect("a ball");
    // The ball rests at y = 0.060. A push of 0.0108 N s slides it about 2.6 cm before it stops, twice that 6.5 cm and
    // three times 21 cm [V, the traces at 694692ad, a9122290 and a9cdaa27]. The hand's centre is 0.4 m over the
    // resting ball's, so a grab is in range (0.51 m between centres) within 31.6 cm of x = 0.8 horizontally.
    world.insert(ball, pe_sim::Transform::local([start, y, 0.6])).expect("the ball");
    let at = |x: f64, y: f64| Pos::ORIGIN.checked_add(pe_seams::Offset([x, y, 0.6])).expect("in range");
    let [left, _] = world.admit(LINE, keys.key(0), perm::ADMIN | perm::EDIT, Frame(0), at(1.5, 0.0)).expect("admitted");
    let mut a = EntryBuilder::on_line(&keys, 0, LINE);
    let mut b = EntryBuilder::new(&keys, 1);
    let mut entries: Vec<(u64, SignedEntry)> = Vec::new();
    for f in (4..160).step_by(4) {
        let pose = pe_world::HandPose {
            pos: at(0.8, 0.46),
            rot: [0.0, 0.0, 0.0, 1.0],
            grip: 0.8,
            engaged: f >= 20,
            fingers: None,
        };
        entries.push((f, input(&mut a, f, &Input::Hand { hand: left, poses: vec![pose], hold: 3 })));
        if f >= 40 {
            entries.push((f, input(&mut a, f, &Input::Grab { object: ball, hand: Some(left) })));
        }
    }
    let (stamp, arrives, j) = push;
    let impulse = [j, 0.0, 0.0];
    entries.push((
        arrives,
        b.next(Class::Input, Frame(stamp), Bytes::from(Input::Push { object: ball, impulse, at: None }.encode())),
    ));
    let probe = reach_probe::probe();
    let mut r = replica(world).with_reach_probe(probe.clone(), true);
    r.set_reach_red(red);
    r.set_reach_growth(Growth::Boxes);
    let mut source = Source::default();
    for f in 1..=160 {
        for (_, e) in entries.iter().filter(|(arrives, _)| *arrives == f) {
            source.add(e.clone());
        }
        r.advance(Frame(f), &mut source);
        if f % 20 == 0 {
            let p = r.physics();
            let joint = p.joint_kind(pe_replica::hands::grab_key(ball));
            println!("TRACE f{f} ball {:?} joint {joint:?}", p.pose(ball).map(|x| x.position));
        }
    }
    assert_eq!(r.faults(), 0);
    let held = r.physics().joint_kind(pe_replica::hands::grab_key(ball)).is_some();
    let s = stats(&probe);
    println!("grab range {red:?} start {start}: ball {ball:?} hand {left:?} held {held}, {s:#?}");
    assert!(s.replays >= 1, "the late push replayed");
    (s, held)
}

/// Step 3b, green: a late push that brings a ball into a resting hand's grab range, or takes it out, changes the
/// grabs' outcomes only (no box overlap); H2's outcome comparison seeds the hand, and the shadow, driving it, matches
/// the full replay and grafts back.
#[test]
fn a_grab_whose_outcome_alone_changes_seeds_its_hand_and_the_shadow_matches() {
    for toward in [true, false] {
        let (s, held) = checked_grab_range(Red::None, toward);
        assert_eq!(held, toward, "toward {toward}: the ball is held only when the push brought it under the hand");
        assert!(s.shadow_skipped.is_empty(), "toward {toward}: no replay skipped: {:?}", s.shadow_skipped);
        assert!(s.shadow_replays > 0 && s.shadow_hand_frames > 0, "toward {toward}: the shadow drove the hand: {s:?}");
        assert_eq!(s.escapes, 0, "toward {toward}: escapes {:?}", s.first_escapes);
        assert_eq!(s.shadow_mismatches, 0, "toward {toward}: group bodies that differed: {:?}", s.first_mismatches);
        assert!(s.graft_checks > 0, "toward {toward}: the graft check ran");
        assert_eq!(
            s.graft_mismatches, 0,
            "toward {toward}: graft parts that differed: {:?}",
            s.first_graft_differences
        );
    }
}

/// A hand that joins the reach by growth partway through the replay, then grabs: the ball starts at x = 0.7, where the
/// hand's fat box, stale from its rise past there to its rest, pairs them in the replaced history (@vdw-physics), so
/// the hand joins at frame 40, after the replay's start at 30. B's push then brings the ball to 31.3 cm, just in range,
/// and the hand grabs it. At a9cdaa27 this grafted back with the grab joint differing [V]: kept as its own case.
#[test]
fn a_hand_that_joins_by_growth_then_grabs_grafts_back_equal() {
    let (s, held) = grab_scene(Red::None, 0.7, (30, 50, -0.0324));
    assert!(held, "the push brings the ball into range");
    assert!(
        s.first_growth.iter().any(|g| g.2 == "replaced"),
        "the hand joined by growth from the replaced history: {:?}",
        s.first_growth
    );
    assert!(s.shadow_skipped.is_empty(), "no replay skipped: {:?}", s.shadow_skipped);
    assert_eq!(s.escapes, 0, "escapes {:?}", s.first_escapes);
    assert_eq!(s.shadow_mismatches, 0, "group bodies that differed: {:?}", s.first_mismatches);
    assert!(s.graft_checks > 0, "the graft check ran");
    assert_eq!(s.graft_mismatches, 0, "graft parts that differed: {:?}", s.first_graft_differences);
}

/// Step 3b's red: without the outcome comparison, the grab that the push made possible seeds nothing, so the group is
/// the ball alone; with no hand in the scratch world no grab joint forms, and the ball differs from the full replay.
#[test]
fn red_without_outcomes_the_grab_s_hand_is_missed() {
    let (s, held) = checked_grab_range(Red::NoOutcomes, true);
    assert!(held, "the full replay still holds the ball");
    assert!(s.shadow_replays > 0, "the shadow ran: {:?}", s.shadow_skipped);
    assert!(s.shadow_mismatches > 0, "with no outcome comparison the group misses the hand that grabs the ball");
}

/// The plane (each member's player body at a spawn slot) with three light boxes a metre in front of member 0's body
/// and three more far off to its side. Member 0 walks forward from frame 20 for a second, into the near boxes; its
/// Move reaches the replica 12 frames late. Every replay re-steps a walking player.
fn checked_player(red: Red) -> (ReachStats, f64) {
    use pe_world::components::{Body, Shape, body_kind, shape_kind};
    let keys = keys();
    let s = pe_world::preset::Session {
        seed: 5,
        origin: Pos::ORIGIN,
        preset: pe_world::preset::Preset::Plane,
        line: LINE,
        rate: pe_seams::SimRate::DEFAULT,
        gravity: pe_world::GRAVITY,
        agree: b"pe-agree's settings".to_vec(),
        members: vec![(keys.key(0), perm::ADMIN | perm::EDIT), (keys.key(1), perm::EDIT)],
    };
    let mut world = pe_world::preset::m1_session(&s, BlobStore::default()).expect("the plane");
    let body = world.body_of(keys.key(0)).expect("member 0's body");
    let feet = (world.store().world_transform(body).expect("placed").pos - Pos::ORIGIN).0;
    let at = |dx: f64, dz: f64| {
        Pos::ORIGIN.checked_add(pe_seams::Offset([feet[0] + dx, 0.15, feet[2] + dz])).expect("in range")
    };
    for (n, (dx, dz)) in
        [(-0.3, -1.0), (0.0, -1.1), (0.3, -1.0), (4.0, 0.0), (4.0, 0.5), (4.5, 0.0)].into_iter().enumerate()
    {
        let id = ObjectId::from_u128(9_000 + n as u128);
        world.create(id, None, pe_seams::MemberKey::LOGIC, pe_world::GENESIS).expect("a box");
        world.insert(id, pe_sim::Transform::at(at(dx, dz))).expect("its place");
        world
            .insert(
                id,
                Body {
                    kind: body_kind::DYNAMIC,
                    friction: 0.6,
                    gravity_scale: 1.0,
                    may_sleep: 1,
                    grabbable: 1,
                    ..Body::default()
                },
            )
            .expect("its body");
        world
            .insert(id, Shape { kind: shape_kind::BOX, density: 50.0, size: [0.15; 3], ..Shape::default() })
            .expect("its shape");
    }
    let mut a = EntryBuilder::on_line(&keys, 0, LINE);
    let sample = pe_world::MoveSample {
        stick: [0, 100],
        stick_yaw: 0,
        heading: 0,
        jumps: 0,
        head_pos: [0.0, 1.6, 0.0],
        head_rot: [0.0, 0.0, 0.0, 1.0],
        tracked: true,
    };
    let walk = input(&mut a, 20, &Input::Move { body, samples: vec![sample], hold: 60 });
    let probe = reach_probe::probe();
    let mut r = replica(world).with_reach_probe(probe.clone(), true);
    r.set_reach_red(red);
    r.set_reach_growth(Growth::Boxes);
    let mut source = Source::default();
    for f in 1..=140 {
        if f == 32 {
            source.add(walk.clone());
        }
        r.advance(Frame(f), &mut source);
    }
    assert_eq!(r.faults(), 0);
    let walked = {
        let p = r.physics().pose(body).expect("the player").position;
        ((p[0] - feet[0]).powi(2) + (p[2] - feet[2]).powi(2)).sqrt()
    };
    let s = stats(&probe);
    println!("player {red:?}: walked {walked:.2} m, {s:#?}");
    assert!(s.replays >= 1 && s.seeded > 0, "the late Move replayed and seeded");
    (s, walked)
}

/// The shadow's player path: a late Move re-steps a player walking into boxes; the shadow, moving the player by the
/// rows the step read, matches the full replay and grafts back, and the reach misses no body.
#[test]
fn the_shadow_moves_a_walking_player_and_matches_the_full_replay() {
    let (s, walked) = checked_player(Red::None);
    assert!(walked > 0.5, "the player walked: {walked} m");
    assert!(s.shadow_skipped.is_empty(), "no replay skipped: {:?}", s.shadow_skipped);
    assert!(s.shadow_replays > 0 && s.shadow_player_frames > 0, "the shadow moved the player: {s:?}");
    assert_eq!(s.escapes, 0, "escapes {:?}", s.first_escapes);
    assert_eq!(s.shadow_mismatches, 0, "group bodies that differed: {:?}", s.first_mismatches);
    assert!(s.graft_checks > 0, "the graft check ran");
    assert_eq!(s.graft_mismatches, 0, "graft parts that differed: {:?}", s.first_graft_differences);
}

// --- L2's script rules (logic.md 3.5a; step4-script-seam.md) ---

/// The follower's source archive: a commit carries it.
fn follower_archive() -> Bytes {
    pe_world::script::pack_source(&[("src/lib.rs", b"// the follower\n".as_slice())]).expect("an archive").into()
}

const FOLLOWER: pe_seams::Hash = pe_seams::Hash([3; 32]);

fn follower_version() -> pe_seams::Hash {
    pe_seams::Hash(pe_world::BlobRef::of(&follower_archive()).hash)
}

/// A script runner without wasm: before the physics, each script it holds (the follower) puts every object carrying
/// its tag but the lowest id at the lowest one's position plus `offset` along x, so the others follow it. It reports
/// every tagged object as touched (all are bound), and `reads_other` as asked. Stateless.
struct Follower {
    offset: f64,
    reads_other: bool,
}

impl pe_replica::ScriptRunner for Follower {
    fn identity(&self) -> Bytes {
        Bytes::from_static(b"the test follower, version 1")
    }
    fn holds(&self, module: &pe_seams::Hash) -> bool {
        *module == FOLLOWER
    }
    fn module(&self, module: &pe_seams::Hash) -> Option<Bytes> {
        self.holds(module).then(|| Bytes::from_static(b"follower"))
    }
    fn run_stage(
        &mut self,
        stage: pe_seams::Stage,
        scripts: &[pe_replica::logic::ScriptRow],
        store: &mut pe_sim::SimStore,
        w: &pe_replica::logic::StageWorld<'_>,
    ) -> pe_replica::logic::StageOutcome {
        let mut out = pe_replica::logic::StageOutcome::default();
        if stage != pe_seams::Stage::LogicPrePhysics {
            return out;
        }
        for s in scripts.iter().filter(|s| !w.faulted.contains(&s.asset)) {
            if s.module != FOLLOWER {
                out.missing.push(s.asset);
                continue;
            }
            let mut tagged: Vec<ObjectId> = store.column_raw(pe_world::script::tag_desc(&s.version).id()).0.to_vec();
            tagged.sort();
            out.report.scripts.push(pe_world::script::ScriptTouch {
                script: s.asset,
                reads_other: self.reads_other,
                touched: tagged.clone(),
                reads: Vec::new(),
            });
            let Some((&lead, rest)) = tagged.split_first() else { continue };
            let Some(at) = store.get::<pe_sim::Transform>(lead).copied() else { continue };
            for (i, &id) in rest.iter().enumerate() {
                let Some(mut t) = store.get::<pe_sim::Transform>(id).copied() else { continue };
                t.pos[0] = at.pos[0] + self.offset * (i + 1) as f64;
                if (w.check)(pe_sim::ComponentId::TRANSFORM, id, bytemuck::bytes_of(&t)).is_ok() {
                    store.insert(id, t).expect("a transform");
                    out.report.written.push((pe_sim::ComponentId::TRANSFORM, id));
                }
            }
        }
        out
    }
}

/// The script scene: a static floor, a lead ball A at x = 0 and a follower ball B at x = `offset`, both 0.1 m balls
/// resting on the floor and both tagged with the follower script (committed and activated at frame 0 by key 0, alone a
/// quorum), and a third ball C at x = -3, untagged. Key 1 joins as an editor after the activation. B's push on A at
/// frame 20 reaches the replica at 30: A rolls, and the script moves B with it, though nothing physical links them.
/// Returns the stats and the ids (A, B, C).
fn script_scene(red: Red, reads_other: bool) -> (ReachStats, [ObjectId; 3]) {
    use pe_world::components::{Body, Shape, body_kind, shape_kind};
    use pe_world::edit::{Actor, AssetTarget, Op, Row, Target, Transaction};
    let keys = keys();
    let offset = 3.0;
    let mut world = World::new(1, BlobStore::default());
    world.set_member(keys.key(0), perm::EDIT);
    let id = |n: u128| ObjectId::from_u128(n);
    let at = |x: f64, y: f64| {
        pe_sim::Transform::at(Pos::ORIGIN.checked_add(pe_seams::Offset([x, y, 0.0])).expect("in range"))
    };
    let who = pe_seams::MemberKey([1; 32]);
    world.create(id(1), None, who, pe_world::GENESIS).expect("floor");
    world.insert(id(1), at(0.0, -0.5)).expect("floor transform");
    world.insert(id(1), Body { friction: 0.6, ..Body::default() }).expect("floor body");
    let floor = Shape { kind: shape_kind::BOX, density: 500.0, size: [10.0, 0.5, 10.0], ..Shape::default() };
    world.insert(id(1), floor).expect("floor shape");
    let body = Body { kind: body_kind::DYNAMIC, friction: 0.6, gravity_scale: 1.0, may_sleep: 1, ..Body::default() };
    let ball = Shape { kind: shape_kind::SPHERE, density: 800.0, size: [0.1, 0.0, 0.0], ..Shape::default() };
    let (a, b, c) = (id(60), id(61), id(62));
    for (o, x) in [(a, 0.0), (b, offset), (c, -3.0)] {
        world.create(o, None, who, pe_world::GENESIS).expect("ball");
        world.insert(o, at(x, 0.1)).expect("ball transform");
        world.insert(o, body).expect("ball body");
        world.insert(o, ball).expect("ball shape");
    }
    let tx = |ops: Vec<Op>| Transaction {
        inline: vec![],
        actor: Actor::Person,
        label: None,
        preconditions: vec![],
        ops,
        blobs: vec![],
    };
    let mut k0 = EntryBuilder::new(&keys, 0);
    let commit = tx(vec![
        Op::Register { components: vec![pe_world::script::tag_desc(&follower_version())], modes: vec![] },
        Op::commit_script(
            AssetTarget::New(0),
            None,
            follower_archive(),
            pe_seams::Hash([1; 32]),
            pe_seams::Hash([2; 32]),
            FOLLOWER,
            0,
        ),
    ]);
    let applied = |o: &pe_seams::Outcome| assert!(matches!(o, pe_seams::Outcome::Applied { .. }), "refused: {o:?}");
    applied(&world.apply_edit(Frame(0), &k0.next(Class::Edit, Frame(0), Bytes::from(commit.encode()))).0);
    assert_eq!(world.end_frame(Frame(0)).activated.len(), 1, "the one member is its quorum");
    let tag = pe_world::script::tag_desc(&follower_version()).id();
    for o in [a, b] {
        let row = Row { component: tag, instance: 0, bytes: vec![] };
        let e =
            k0.next(Class::Edit, Frame(0), Bytes::from(tx(vec![Op::SetRow { id: Target::Existing(o), row }]).encode()));
        applied(&world.apply_edit(Frame(0), &e).0);
    }
    world.set_member(keys.key(1), perm::EDIT);
    let mut k1 = EntryBuilder::new(&keys, 1);
    // 1.5 N s: the world's push budget is 2 N s a second (InputSettings::push_budget, 2,000 mN s).
    let late = push(&mut k1, 20, a, [1.5, 0.0, 0.0]);
    let probe = reach_probe::probe();
    let mut r =
        replica(world).with_runner(Box::new(Follower { offset, reads_other })).with_reach_probe(probe.clone(), true);
    r.set_reach_red(red);
    let mut source = Source::default();
    for f in 1..=80 {
        if f == 30 {
            source.add(late.clone());
        }
        r.advance(Frame(f), &mut source);
    }
    assert_eq!(r.faults(), 0);
    let bx = r.physics().pose(b).expect("B's body").position[0];
    let ax = r.physics().pose(a).expect("A's body").position[0];
    assert!((bx - ax - offset).abs() < 0.05, "B follows A: A {ax}, B {bx}");
    assert!(ax > 0.05, "the push moved A: {ax}");
    let s = stats(&probe);
    println!("script scene {red:?} reads_other {reads_other}: A {a:?} B {b:?} C {c:?}, {s:#?}");
    assert!(s.replays >= 1, "the late push replayed");
    (s, [a, b, c])
}

/// L2, green: a late push moves A, and the follower script, bound to A and B, moves B with it. The script's touched
/// objects meet the reach (A), so B joins it, though no coupling links them; C, untouched, stays out; the check finds
/// no body outside the reach that changed. The shadow, replaying the script's body changes from the recorded rows,
/// matches the full replay and grafts back.
#[test]
fn a_script_bound_to_a_reached_object_brings_its_other_objects_into_the_reach() {
    let (s, _) = script_scene(Red::None, false);
    assert!(s.script_joins > 0, "the script rule joined B: {s:?}");
    assert!(
        !s.full.contains_key(&pe_replica::reach::FullBecause::ReadsOther),
        "no full replay for scripts: {:?}",
        s.full
    );
    assert_eq!(s.escapes, 0, "escapes {:?}", s.first_escapes);
    // The shadow replays the script's body changes from the rows the full replay's reconcile read.
    assert!(s.shadow_skipped.is_empty(), "no replay skipped: {:?}", s.shadow_skipped);
    assert!(s.shadow_replays > 0, "the shadow ran");
    assert_eq!(s.shadow_mismatches, 0, "group bodies that differed: {:?}", s.first_mismatches);
    assert_eq!(s.graft_mismatches, 0, "graft parts that differed: {:?}", s.first_graft_differences);
}

/// L2's red: with the script rules off, B never joins, and the check finds it changed outside the reach.
#[test]
fn red_without_script_rules_the_follower_escapes() {
    let (s, _) = script_scene(Red::NoScripts, false);
    assert_eq!(s.script_joins, 0);
    assert!(s.escapes > 0, "without the script rule B escapes the reach: {s:?}");
}

/// L2: a script that may read any object (`reads_other`) and touched something makes the replay full.
#[test]
fn a_script_that_reads_other_objects_makes_the_replay_full() {
    let (s, _) = script_scene(Red::None, true);
    assert!(
        s.full.contains_key(&pe_replica::reach::FullBecause::ReadsOther),
        "full for a reading script: {:?}",
        s.full
    );
    assert_eq!(s.escapes, 0, "escapes {:?}", s.first_escapes);
}

/// A rung-1 replay re-steps from `Cv`, which stays below the floor once a later cut goes `Diverged` (the floor moves,
/// `Cv` doesn't). The observer must still hold the replaced history from `Cv` on: here a push stamped at 15, between
/// `Cv` (12) and the floor (18), is left out of the repaired cut, so the replay drops it, and the ball it moved in the
/// replaced history must be seeded. With the record trimmed to the floor, it wasn't.
#[test]
fn a_rung_one_replay_from_cv_below_the_floor_misses_no_body() {
    let (world, ids) = pit(24);
    let keys = keys();
    let mut a = EntryBuilder::new(&keys, 0);
    let pushes = [push(&mut a, 10, ids[0], [0.02, 0.03, 0.01]), push(&mut a, 15, ids[1], [-0.02, 0.03, 0.01])];
    let probe = reach_probe::probe();
    let mut r = replica(world).with_reach_probe(probe.clone(), true);
    let mut source = Source::default();
    pushes.iter().cloned().for_each(|e| source.add(e));
    for f in 1..=24 {
        r.advance(Frame(f), &mut source);
    }
    let head = |e: &SignedEntry| pe_seams::ChainHead {
        chain: e.entry.chain,
        author: e.entry.author,
        seq: e.entry.seq,
        entry: e.id(),
    };
    let cut = |frame: u64, heads: &[&SignedEntry]| pe_seams::Cut {
        at: pe_seams::CutRef { line: pe_seams::LineId::origin(), height: frame / 6, frame: Frame(frame) },
        heads: heads.iter().map(|e| head(e)).collect(),
    };
    let c12 = cut(12, &[&pushes[0]]);
    let r12 = r.grid_root(Frame(12)).expect("live at 12");
    assert_eq!(r.finalize(&FinalCut { cut: c12, root: r12, voters: vec![] }, &mut source), pe_seams::Finalized::Agreed);
    // The cut at 18 agreed on another root: mine diverged there, so the floor moves to 18 and `Cv` stays at 12.
    let c18 = cut(18, &[&pushes[0], &pushes[1]]);
    let other = pe_seams::Hash([7; 32]);
    let diverged = r.finalize(&FinalCut { cut: c18, root: other, voters: vec![] }, &mut source);
    assert!(matches!(diverged, pe_seams::Finalized::Diverged { .. }), "{diverged:?}");
    for f in 25..=36 {
        r.advance(Frame(f), &mut source);
    }
    // The repaired cut at 30 leaves the push at 15 out (a late entry under stamps-alone): the replay from `Cv` drops it.
    let c30 = cut(30, &[&pushes[0]]);
    assert!(r.replay_to(&c30, &mut source).is_ok());
    for f in 37..=48 {
        r.advance(Frame(f), &mut source);
    }
    assert_eq!(r.faults(), 0);
    let s = stats(&probe);
    println!("{s:#?}");
    assert!(s.checked_body_frames > 0, "the check compared bodies outside the reach");
    assert!(!s.full.contains_key(&pe_replica::reach::FullBecause::NoRecord), "the record held from Cv: {:?}", s.full);
    assert_eq!(s.escapes, 0, "first escapes: {:?}", s.first_escapes);
}

/// The floor's keyframe is its final cut's snapshot (`move_floor`), and it needn't be the live history's state there:
/// here the cut at 18 leaves out a push stamped at 15 that the live history stepped (a late player's own entry,
/// under stamps-alone). A later rollback onto the floor restores that snapshot, so the ball the push moved differs
/// from the replaced history at the restored frame itself, with no entry differing in the replay. The observer seeds
/// every body whose restored state differs. G4's escapes on the late player were this case: all at the restored
/// frame, on the member whose own entries the cuts left out (@iter-bench's diag run, 2026-12-01).
#[test]
fn a_rollback_onto_a_floor_snapshot_that_lacks_a_live_entry_misses_no_body() {
    let (world, ids) = pit(24);
    let keys = keys();
    let mut a = EntryBuilder::new(&keys, 0);
    let mut b = EntryBuilder::new(&keys, 1);
    let a10 = push(&mut a, 10, ids[0], [0.02, 0.03, 0.01]);
    let a15 = push(&mut a, 15, ids[1], [-0.02, 0.03, 0.01]);
    let b19 = push(&mut b, 19, ids[2], [0.01, 0.03, -0.02]);
    let probe = reach_probe::probe();
    let mut r = replica(world).with_reach_probe(probe.clone(), true);
    let mut source = Source::default();
    source.add(a10.clone());
    source.add(a15);
    for f in 1..=24 {
        r.advance(Frame(f), &mut source);
    }
    let head = |e: &SignedEntry| pe_seams::ChainHead {
        chain: e.entry.chain,
        author: e.entry.author,
        seq: e.entry.seq,
        entry: e.id(),
    };
    let c18 = pe_seams::Cut {
        at: pe_seams::CutRef { line: pe_seams::LineId::origin(), height: 3, frame: Frame(18) },
        heads: vec![head(&a10)],
    };
    // My vote first, as a session's: the root of exactly the cut's set, from a re-step off the live history, which
    // the quorum agrees.
    let live18 = r.grid_root(Frame(18)).expect("live at 18");
    let r18 = r.root_at_cut(&c18, &mut source).expect("my root at the cut's own set");
    assert_ne!(r18, live18, "the cut's set isn't what the live history stepped");
    let agreed = r.finalize(&FinalCut { cut: c18, root: r18, voters: vec![] }, &mut source);
    assert_eq!(agreed, pe_seams::Finalized::Agreed, "the cut's own set gives the agreed root");
    for f in 25..=30 {
        r.advance(Frame(f), &mut source);
    }
    // A late push stamped at 19: the rollback lands on the floor's keyframe at 18, the cut's snapshot.
    source.add(b19);
    for f in 31..=48 {
        r.advance(Frame(f), &mut source);
    }
    assert_eq!(r.faults(), 0);
    let s = stats(&probe);
    println!("{s:#?}");
    assert!(s.replays >= 1 && s.checked_body_frames > 0, "a replay was checked: {s:?}");
    assert_eq!(s.escapes, 0, "first escapes: {:?}", s.first_escapes);
}
