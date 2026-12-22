//! The physics-based player (A4 P0b, @item:primordial-engine/reaction-forces-on-the-player-pushing-or-pulling): a
//! dynamic body on force-capped legs, against the walked player where the two should agree, and doing what only it can.

use pe_physics::{
    BodyDesc, BodyKind, Geometry, JointDesc, JointKey, LEGS, MoverInput, ObjectId, PLAYER, PhysicsConfig, PhysicsWorld,
    ShapeDesc, walk_axes,
};

const DT: f32 = 1.0 / 60.0;
const ME: u32 = 1;
const MY_LEGS: JointKey = JointKey(9);
const WEIGHT: f32 = PLAYER.mass * PLAYER.gravity;

fn id(n: u32) -> ObjectId {
    ObjectId::from_u128((7u128 << 32) | u128::from(n))
}

fn static_box(pw: &mut PhysicsWorld, n: u32, at: [f64; 3], half: [f32; 3]) {
    let desc = BodyDesc::new(BodyKind::Static, at).with_shape(ShapeDesc::new(Geometry::Box { half_extents: half }));
    pw.add_body(id(n), &desc).unwrap();
}

fn dynamic_box(pw: &mut PhysicsWorld, n: u32, at: [f64; 3], half: [f32; 3], mass: f32) {
    let volume = 8.0 * half[0] * half[1] * half[2];
    let desc = BodyDesc::new(BodyKind::Dynamic, at)
        .with_shape(ShapeDesc::new(Geometry::Box { half_extents: half }).with_density(mass / volume));
    pw.add_body(id(n), &desc).unwrap();
}

/// A ramp rising toward +x from x = 1, `rise` metres over 4 (tests/players.rs).
fn ramp(pw: &mut PhysicsWorld, n: u32, rise: f32) {
    let points =
        vec![[1.0, 0.0, -3.0], [1.0, 0.0, 3.0], [5.0, 0.0, -3.0], [5.0, 0.0, 3.0], [5.0, rise, -3.0], [5.0, rise, 3.0]];
    let desc = BodyDesc::new(BodyKind::Static, [0.0; 3]).with_shape(ShapeDesc::new(Geometry::Hull { points }));
    pw.add_body(id(n), &desc).unwrap();
}
const RISE_30: f32 = 2.309_401;
const RISE_52: f32 = 5.119_766;
const RISE_60: f32 = 6.928_203;

fn floor(pw: &mut PhysicsWorld) {
    static_box(pw, 100, [0.0, -0.5, 0.0], [60.0, 0.5, 60.0]);
}

/// A world with a floor whose top is at y = 0 and a physics-based player at `feet`.
fn world_at(feet: [f64; 3]) -> PhysicsWorld {
    let mut pw = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
    floor(&mut pw);
    pw.add_legged_player(id(ME), feet, &PLAYER).unwrap();
    pw
}

fn feet(pw: &PhysicsWorld) -> [f64; 3] {
    pw.pose(id(ME)).unwrap().position
}

fn speed(pw: &PhysicsWorld) -> [f32; 3] {
    pw.velocity(id(ME)).unwrap().0
}

fn drive(pw: &mut PhysicsWorld, input: &MoverInput) {
    pw.drive_player(id(ME), MY_LEGS, input, &[], &PLAYER, &LEGS, DT).unwrap();
}

fn frame(pw: &mut PhysicsWorld, input: MoverInput) {
    drive(pw, &input);
    pw.step(DT).unwrap();
}

fn walking(x: f32, z: f32) -> MoverInput {
    MoverInput { walk: [x, z], ..MoverInput::default() }
}

fn jumping() -> MoverInput {
    MoverInput { jump: true, ..MoverInput::default() }
}

/// On flat ground: the same walk as the walked player's. The walked player moves a frame at each frame's new speed and
/// this one speeds up within the frame, so while walking at v it trails by about v / 120, and the two end together. The
/// feet stay within 1 mm of the floor, so the view does too.
#[test]
fn a_flat_walk_matches_the_walked_player_and_stays_level() {
    let mut legs = world_at([0.0; 3]);
    let mut walked = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
    floor(&mut walked);
    walked.add_player(id(ME), [0.0; 3], &PLAYER).unwrap();
    let (mut apart, mut off, mut worst_speed) = (0.0f64, 0.0f64, 0.0f32);
    for f in 0..300 {
        let walk = match f / 60 {
            0 => [0.0, 0.0],
            1 => [5.0, 0.0],
            2 => [3.0, 4.0],
            3 => [-2.0, -4.0],
            _ => [0.0, 0.0],
        };
        frame(&mut legs, walking(walk[0], walk[1]));
        walked.move_player(id(ME), &walking(walk[0], walk[1]), &[], &PLAYER, DT).unwrap();
        walked.step(DT).unwrap();
        let (a, b) = (feet(&legs), feet(&walked));
        apart = apart.max((a[0] - b[0]).hypot(a[2] - b[2]));
        off = off.max(a[1].abs());
        if f % 60 > 30 {
            let v = speed(&legs);
            worst_speed = worst_speed.max((v[0] - walk[0]).abs().max((v[2] - walk[1]).abs()));
        }
    }
    let (a, b) = (feet(&legs), feet(&walked));
    let end = (a[0] - b[0]).hypot(a[2] - b[2]);
    println!("LEGS flat: apart at most {apart} m, {end} m at the end, {off} m off the floor, speed off {worst_speed}");
    assert!(off < 1.0e-3, "{off} m off the floor");
    assert!(worst_speed < 0.03, "steady speed off by {worst_speed} m/s");
    assert!(apart < 0.06 && end < 0.01, "apart {apart} m, {end} m at the end");
}

/// A steady side pull of one full hand (1,500 N) doesn't creep a braced player.
#[test]
fn a_steady_pull_never_creeps_a_braced_player() {
    let mut pw = world_at([0.0; 3]);
    for _ in 0..300 {
        drive(&mut pw, &MoverInput::default());
        pw.push(id(ME), pe_physics::Push::Force([1500.0, 0.0, 0.0])).unwrap();
        pw.step(DT).unwrap();
    }
    let p = feet(&pw);
    println!("LEGS pull: feet at {p:?}, forces {:?}", pw.leg_forces(MY_LEGS));
    assert!(p[0].abs() < 1.0e-3 && p[1].abs() < 1.0e-3, "crept to {p:?}");
}

/// Up a 30 degree ramp and down it again without a hop: always on the ground, the feet within 2 cm of the slope.
#[test]
fn a_walk_up_and_down_a_slope_never_leaves_it() {
    let mut pw = world_at([0.0; 3]);
    ramp(&mut pw, 101, RISE_30);
    let (mut top, mut off) = (0.0f64, 0.0f64);
    for f in 0..200 {
        frame(&mut pw, walking(if f < 100 { 2.5 } else { -2.5 }, 0.0));
        let p = feet(&pw);
        top = top.max(p[1]);
        // Past the foot of the ramp, whose rounding the probe's radius gives.
        if p[0] > 1.3 {
            off = off.max((p[1] - (p[0] - 1.0) * f64::from(RISE_30) / 4.0).abs());
        }
        assert!(pw.player(id(ME)).unwrap().grounded, "frame {f}: off the ground at {p:?}");
    }
    println!("LEGS slope: up to {top} m, {off} m off it, ends at {:?}", feet(&pw));
    assert!(top > 1.0 && off < 0.02, "top {top}, off {off}");
    assert!(feet(&pw)[1].abs() < 0.01);
}

/// Four steps of 0.25 m, up and down: rises no faster than the ride, never hops over a step, and comes back down.
#[test]
fn stairs_are_climbed_and_come_down_again() {
    let mut pw = world_at([0.0; 3]);
    for k in 0..4u32 {
        let h = 0.25 * (k + 1) as f32;
        let x = 1.5 + 0.6 * f64::from(k);
        static_box(&mut pw, 110 + k, [x + 5.0, f64::from(h) / 2.0, 0.0], [5.0, h / 2.0, 3.0]);
    }
    let (mut top, mut fastest) = (0.0f64, 0.0f32);
    for f in 0..240 {
        frame(&mut pw, walking(if f < 120 { 2.0 } else { -2.0 }, 0.0));
        let p = feet(&pw);
        top = top.max(p[1]);
        fastest = fastest.max(speed(&pw)[1]);
        assert!(pw.player(id(ME)).unwrap().grounded, "frame {f}: off the ground at {p:?}");
        if f == 119 {
            assert!((p[1] - 1.0).abs() < 0.01, "at the top: {p:?}");
        }
    }
    println!("LEGS stairs: top {top} m, fastest rise {fastest} m/s, ends at {:?}", feet(&pw));
    assert!(top < 1.02, "hopped to {top} m");
    assert!(fastest <= PLAYER.rise_speed + 0.05, "{fastest} m/s up");
    assert!(feet(&pw)[1].abs() < 0.01);
}

/// Ramps too steep to stand on (52 and 60 degrees) aren't climbed. A run into one carries the player up it for a moment
/// (the walked player stops dead there), never higher than the run's own speed can, and gravity brings it back: from
/// then on it stays at the foot, though the drive presses it into the face, because the legs hold on to the floor. From
/// a standing start at the face it never rises at all.
#[test]
fn a_steep_face_is_not_climbed() {
    let run_up = f64::from(PLAYER.max_walk * PLAYER.max_walk / (2.0 * PLAYER.gravity));
    for (rise, start) in [(RISE_52, 0.0), (RISE_60, 0.0), (RISE_52, 0.7), (RISE_60, 0.7)] {
        let mut pw = world_at([start, 0.0, 0.0]);
        ramp(&mut pw, 101, rise);
        let (mut top, mut later, mut hops, mut was) = (0.0f64, 0.0f64, 0, true);
        for f in 0..300 {
            frame(&mut pw, walking(5.0, 0.0));
            let y = feet(&pw)[1];
            top = top.max(y);
            if f >= 120 {
                later = later.max(y);
            }
            let grounded = pw.player(id(ME)).unwrap().grounded;
            hops += u32::from(was && !grounded);
            was = grounded;
        }
        println!("LEGS steep, rise {rise} from {start}: top {top} m, {later} m later, {hops} hops, at {:?}", feet(&pw));
        assert!(top < run_up, "rose {top} m, more than its speed carries it: {run_up} m");
        assert!(later < 0.05, "still {later} m up the face after two seconds");
    }
}

/// Nor by sprinting, jumping and steering in turn (@fable-reviewer): forward and jump are held for 20 s against a face
/// too steep to stand on. Out of reach of the floor the player has no legs there, so no push and no jump; only its
/// run against the face can still turn into rise. So every climb is one run-up and one jump from the floor, spent on the way: no higher than the two
/// together can carry it, however long it goes on.
#[test]
fn a_steep_face_is_not_climbed_by_jumping_either() {
    let (g, v, j) = (PLAYER.gravity, PLAYER.max_walk, PLAYER.jump_speed);
    let bound = f64::from((v * v + j * j) / (2.0 * g));
    // The ride and the snap: how far under the feet the probe still finds the floor.
    let reach = f64::from(PLAYER.ride + PLAYER.snap) + 0.05;
    for rise in [RISE_52, RISE_60] {
        let mut pw = world_at([0.0; 3]);
        ramp(&mut pw, 101, rise);
        let (mut early, mut late, mut on_face, mut gained) = (0.0f64, 0.0f64, 0, f32::MIN);
        for f in 0..1200 {
            let (y, up) = (feet(&pw)[1], speed(&pw)[1]);
            frame(&mut pw, MoverInput { jump: true, ..walking(5.0, 0.0) });
            let now = feet(&pw)[1];
            let half = if f < 600 { &mut early } else { &mut late };
            *half = half.max(now);
            // Up the face and out of the floor's reach, before the frame and after it, and not just off the floor.
            if y > reach && now > reach && feet(&pw)[0] > 1.0 && pw.player(id(ME)).unwrap().coyote == 0.0 {
                on_face += 1;
                gained = gained.max(speed(&pw)[1] - up);
                assert_eq!(pw.leg_forces(MY_LEGS), None, "frame {f}: legs at {now} m up the face");
            }
        }
        println!(
            "LEGS steep jumps, rise {rise}: top {early} m, then {late} m, of {bound} m; {on_face} frames on the face,              fastest gain {gained} m/s a frame"
        );
        assert!(on_face > 30, "the face was hardly tried: {on_face} frames");
        assert!(early < bound && late < bound, "climbed to {early} m, then {late} m, past {bound} m");
    }
}

/// A jump rises as high as the walked player's, to 2 cm, and lands without sinking into the floor.
#[test]
fn a_jump_rises_as_high_as_the_walked_player_s() {
    let mut pw = world_at([0.0; 3]);
    let mut walked = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
    floor(&mut walked);
    walked.add_player(id(ME), [0.0; 3], &PLAYER).unwrap();
    let (mut top, mut want, mut landing) = (0.0f64, 0.0f64, 0.0f64);
    for f in 0..100 {
        let input = if f == 10 { jumping() } else { MoverInput::default() };
        frame(&mut pw, input);
        walked.move_player(id(ME), &input, &[], &PLAYER, DT).unwrap();
        walked.step(DT).unwrap();
        let y = feet(&pw)[1];
        (top, want, landing) = (top.max(y), want.max(feet(&walked)[1]), landing.min(y));
    }
    println!("LEGS jump: apex {top} m, the walked player's {want} m; lands {landing} m deep");
    assert!(want > 0.85 && (top - want).abs() < 0.02, "apex {top}, want {want}");
    assert!(landing > -0.002 && feet(&pw)[1].abs() < 0.002, "landed {landing} m deep, now {:?}", feet(&pw));
}

/// The legs push off with the same impulse at every rate a world may run at, so a jump rises as high: at the rate's own
/// 0.9 m, and what a frame of the lift adds.
#[test]
fn a_jump_rises_as_high_at_every_rate() {
    for hz in [30.0f32, 60.0, 72.0, 90.0, 120.0] {
        let mut pw = world_at([0.0; 3]);
        let mut top = 0.0f64;
        for f in 0..hz as u32 * 2 {
            let input = if f == 10 { jumping() } else { MoverInput::default() };
            pw.drive_player(id(ME), MY_LEGS, &input, &[], &PLAYER, &LEGS, 1.0 / hz).unwrap();
            pw.step(1.0 / hz).unwrap();
            top = top.max(feet(&pw)[1]);
        }
        let physical = f64::from(PLAYER.jump_speed * PLAYER.jump_speed / (2.0 * PLAYER.gravity));
        let frame = f64::from(PLAYER.jump_speed / hz);
        println!("LEGS jump at {hz} Hz: {top} m, of {physical} m and at most {frame} m in the lift's frame");
        assert!(top > physical - 0.02 && top < physical + frame + 0.02, "{top} m at {hz} Hz");
    }
}

/// A player asleep that walks around its real room wakes and stays awake, so it meets what it walks into: a sleeping
/// 10 kg box too light to stop the step is pushed on by the body, not walked through (@physics-2). The step gives the
/// body no speed, so only how deep it presses in pushes the box: at 1.2 m/s that settles about 0.14 m deep.
#[test]
fn a_room_step_wakes_the_player_and_moves_a_sleeping_box() {
    let mut pw = world_at([0.0; 3]);
    dynamic_box(&mut pw, 50, [1.0, 0.5, 0.0], [0.2, 0.5, 0.2], 10.0);
    for _ in 0..240 {
        frame(&mut pw, MoverInput::default());
    }
    assert_eq!(pw.awake_body_count(), 0, "both asleep");
    for k in 1..=50 {
        frame(&mut pw, MoverInput { room: [0.02, 0.0], ..MoverInput::default() });
        let (me, crate_) = (feet(&pw)[0], pw.pose(id(50)).unwrap().position[0]);
        // The capsule's radius and the box's half: how close the two can come, less how deep it presses in.
        assert!(crate_ - me > 0.45 - 0.16, "step {k}: the player at {me} is inside the box at {crate_}");
    }
    let moved = pw.pose(id(50)).unwrap().position[0] - 1.0;
    println!("LEGS room into a box: the player at {:?}, the box moved {moved} m", feet(&pw));
    assert!((feet(&pw)[0] - 1.0).abs() < 0.02, "the steps are the player's: {:?}", feet(&pw));
    assert!(moved > 0.3, "the box moved {moved} m only");
}

/// A late jump works off fixed ground, and off a crate it doesn't, since there is nothing left to push.
#[test]
fn a_late_jump_needs_fixed_ground() {
    let late = |crate_: bool| {
        let mut pw = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
        static_box(&mut pw, 102, [0.0, -2.5, 0.0], [30.0, 0.5, 30.0]);
        if crate_ {
            dynamic_box(&mut pw, 100, [-1.0, -1.0, 0.0], [2.0, 1.0, 2.0], 4000.0);
        } else {
            static_box(&mut pw, 100, [-1.0, -1.0, 0.0], [2.0, 1.0, 2.0]);
        }
        pw.add_legged_player(id(ME), [0.0; 3], &PLAYER).unwrap();
        let mut left = None;
        let mut up = false;
        for f in 0..120 {
            frame(&mut pw, MoverInput { jump: left.is_some_and(|l| f == l + 2), ..walking(2.0, 0.0) });
            if left.is_none() && !pw.player(id(ME)).unwrap().grounded {
                left = Some(f);
            }
            up |= left.is_some() && speed(&pw)[1] > 3.0;
        }
        assert!(left.is_some(), "walked off the edge");
        up
    };
    assert!(late(false), "a late jump off fixed ground");
    assert!(!late(true), "a late jump off a crate has nothing to push");
}

/// The room-scale step is exact, and a wall stops it.
#[test]
fn a_room_step_is_exact_and_a_wall_stops_it() {
    let mut pw = world_at([0.0; 3]);
    static_box(&mut pw, 101, [2.0, 1.0, 0.0], [0.5, 1.0, 3.0]);
    for k in 1..=10 {
        frame(&mut pw, MoverInput { room: [0.02, 0.01], ..MoverInput::default() });
        let p = feet(&pw);
        let want = [0.02 * f64::from(k), 0.0, 0.01 * f64::from(k)];
        assert!((0..3).all(|c| (p[c] - want[c]).abs() < 1.0e-3), "step {k}: {p:?}, want {want:?}");
    }
    for _ in 0..60 {
        frame(&mut pw, MoverInput { room: [0.05, 0.0], ..MoverInput::default() });
    }
    let p = feet(&pw);
    println!("LEGS room: against the wall at {p:?}");
    assert!((p[0] - 1.25).abs() < 0.02, "the wall's face less a radius: {p:?}");
}

/// The prop flight itself: standing on a crate and pulling it up with a full hand. The hand's pull on the crate comes
/// back through the legs, so a steady lift does nothing. Pumping the hand does hop the two a little, as a jump with the
/// crate in hand would: pushing down on the crate, which the floor holds, throws the player up. But only the floor ever
/// lifts them: in every frame the pair's upward momentum changes by the floor's push less their weight, and by nothing
/// else, so off the floor they fall.
#[test]
fn a_player_cannot_lift_what_it_stands_on() {
    const CRATE: f32 = 60.0;
    let mut pw = world_at([0.0, 0.8, 0.0]);
    dynamic_box(&mut pw, 50, [0.0, 0.4, 0.0], [0.5, 0.4, 0.5], CRATE);
    let hand = JointDesc::Grab {
        a: Some(id(ME)),
        b: id(50),
        anchor_a: [0.0, 0.8, 0.5],
        anchor_b: [0.0, 0.0, 0.5],
        max_force: 1500.0,
        max_torque: 0.0,
        spring: None,
    };
    for _ in 0..30 {
        frame(&mut pw, MoverInput::default());
    }
    pw.add_joint(JointKey(20), &hand).unwrap();
    let rising = |pw: &PhysicsWorld| PLAYER.mass * speed(pw)[1] + CRATE * pw.velocity(id(50)).unwrap().0[1];
    let weight = (CRATE * -PhysicsConfig::engine().gravity[1] + WEIGHT) * DT;
    let (mut steady, mut hop, mut stood) = (0.0f64, 0.0f64, 0);
    let (mut worst, mut least, mut most) = (0.0f32, f32::MAX, 0.0f32);
    for f in 0..1800 {
        let up = if f < 60 || f % 20 < 10 { 2.0 } else { -2.0 };
        pw.set_grab_velocity(JointKey(20), [0.0, up, 0.0], [0.0; 3]).unwrap();
        let before = rising(&pw);
        frame(&mut pw, MoverInput::default());
        if feet(&pw)[1] < 0.5 {
            // Pulled off it: from the floor a player may lift it.
            break;
        }
        stood = f + 1;
        let rose = pw.pose(id(50)).unwrap().position[1] - 0.4;
        if f < 60 {
            steady = steady.max(rose);
        }
        hop = hop.max(rose);
        let push = pw.normal_impulse_between(id(50), id(100)).unwrap();
        (least, most) = (least.min(push), most.max(push));
        worst = worst.max((rising(&pw) - before - (push - weight)).abs());
    }
    println!(
        "LEGS prop flight: {stood} frames on it, steady {steady} m, hops {hop} m; the floor pushed {least} to {most} N s          a frame against a weight of {weight}, and the pair's momentum was {worst} N s off at most"
    );
    assert!(steady < 0.005, "a steady lift raised the crate {steady} m");
    assert!(stood > 300, "the player stayed on it for {stood} frames only");
    assert!(worst < 0.5, "the pair's momentum changed by {worst} N s that neither the floor nor its weight gave");
    assert!(least < 0.5 * weight && most > 1.5 * weight, "the pumping never tested it: {least} to {most} N s");
    assert!(hop < 0.25, "hops of {hop} m");
}

/// Stepping off a heavy ball that rolls away underfoot (0.15 m, 99 kg): the feet never sink into the floor. The walked
/// player's dip up to 0.10 m for about 7 frames there (@logic-eng's trace on logic/knock-1221). The ball's turn also
/// turns the legs' plane within a step, which is what this could catch.
#[test]
fn stepping_off_a_rolling_ball_never_sinks_the_feet() {
    let mut deepest = 0.0f64;
    for (roll, walk) in [(1.5, 0.0), (0.0, 2.0), (1.5, -2.0), (3.0, 1.0)] {
        let mut pw = world_at([0.0, 0.3, 0.0]);
        let radius = 0.15f32;
        let volume = 4.0 / 3.0 * std::f32::consts::PI * radius * radius * radius;
        let ball = BodyDesc::new(BodyKind::Dynamic, [0.0, f64::from(radius), 0.0])
            .with_shape(ShapeDesc::new(Geometry::Sphere { center: [0.0; 3], radius }).with_density(99.0 / volume))
            .with_velocity([roll, 0.0, 0.0], [0.0, 0.0, -roll / radius]);
        pw.add_body(id(50), &ball).unwrap();
        let mut low = 0.0f64;
        for _ in 0..120 {
            frame(&mut pw, walking(walk, 0.0));
            low = low.min(feet(&pw)[1]);
        }
        println!("LEGS ball rolling {roll} m/s, walk {walk} m/s: lowest {low} m, ends at {:?}", feet(&pw));
        assert!(feet(&pw)[1].abs() < 0.32, "somewhere on the ball or the floor: {:?}", feet(&pw));
        deepest = deepest.min(low);
    }
    assert!(deepest > -0.03, "the feet sank {deepest} m");
}

/// Standing still on a pile, the player sleeps with it, and driving it again with nothing asked wakes nothing: on the
/// middle of a crate, by its edge, on the seam between two, either of which could be the ground (@physics-2), and
/// where four meet.
#[test]
fn a_player_standing_still_sleeps_with_its_pile() {
    for (x, z) in [(0.0, 0.0), (0.19, 0.0), (0.205, 0.0), (0.21, 0.0), (0.24, 0.0), (0.21, 0.21)] {
        sleeps_on_a_pile(x, z, 3, 60.0);
    }
    // Lighter crates and a taller pile, where the crate stood on sinks well over 1 cm.
    sleeps_on_a_pile(0.21, 0.21, 3, 41.0);
    sleeps_on_a_pile(0.19, 0.0, 6, 60.0);
    sleeps_on_a_pile(0.205, 0.19, 6, 60.0);
}

fn sleeps_on_a_pile(x: f64, z: f64, layers: u32, mass: f32) {
    let mut pw = world_at([x, 0.4 * f64::from(layers) + 0.01, z]);
    for k in 0..9 * layers {
        let at = |c: u32| 0.42 * (f64::from(c) - 1.0);
        dynamic_box(&mut pw, 200 + k, [at(k % 3), 0.2 + 0.4 * f64::from(k / 9), at(k / 3 % 3)], [0.2; 3], mass);
    }
    let mut asleep = 0;
    for f in 0..600 {
        frame(&mut pw, MoverInput::default());
        let awake = pw.awake_body_count();
        asleep = if awake == 0 { asleep + 1 } else { 0 };
        if f % 60 == 59 {
            println!(
                "LEGS pile of {layers}, {mass} kg, at {x}, {z}: frame {f}, {awake} awake, feet at {:?}",
                feet(&pw)
            );
        }
    }
    assert!(asleep > 400, "{layers} of {mass} kg, at {x}, {z}: slept for the last {asleep} frames only");
}

/// Walking around the real room is a walk: from one crate onto the next, the legs change to the crate underfoot, and
/// don't stay on the first past its edge (@physics-2).
#[test]
fn a_room_walk_onto_the_next_crate_stands_on_it() {
    let mut pw = world_at([-0.11, 0.41, 0.0]);
    dynamic_box(&mut pw, 50, [-0.5, 0.2, 0.0], [0.5, 0.2, 0.5], 300.0);
    dynamic_box(&mut pw, 51, [0.5, 0.2, 0.0], [0.5, 0.2, 0.5], 300.0);
    let on = |pw: &PhysicsWorld| pw.joint_objects(MY_LEGS).and_then(|(ground, _)| ground);
    for _ in 0..60 {
        frame(&mut pw, MoverInput::default());
    }
    assert_eq!(on(&pw), Some(id(50)));
    // 5 cm past the edge: much farther, and the first crate would be let go of anyway, its edge too low to stand on.
    for _ in 0..8 {
        frame(&mut pw, MoverInput { room: [0.02, 0.0], ..MoverInput::default() });
    }
    assert!((feet(&pw)[0] - 0.05).abs() < 5.0e-3, "past the first crate's edge: {:?}", feet(&pw));
    assert_eq!(on(&pw), Some(id(51)));
}

/// The same walk over a floor, a ramp, stairs, a crate and a platform, the state's hashes each frame.
fn course(workers: i32, restore: Option<(u32, u32)>) -> Vec<(u64, String)> {
    let mut pw = PhysicsWorld::new(PhysicsConfig::engine().with_workers(workers)).unwrap();
    floor(&mut pw);
    ramp(&mut pw, 101, RISE_30);
    static_box(&mut pw, 102, [-3.0, 0.1, 0.0], [1.0, 0.1, 3.0]);
    dynamic_box(&mut pw, 103, [0.0, 0.1, 2.5], [0.6, 0.1, 0.6], 80.0);
    pw.add_legged_player(id(ME), [0.0; 3], &PLAYER).unwrap();
    let mut out: Vec<(u64, String)> = Vec::new();
    let mut kept = None;
    let mut f = 0u32;
    let mut back = restore;
    while f < 420 {
        if restore.is_some_and(|(at, _)| at == f) && kept.is_none() {
            kept = Some(pw.save_image().unwrap());
        }
        let walk = walk_axes([0.4, 1.0], f.wrapping_mul(9_000_000)).map(|c| 3.0 * c);
        let room = if f.is_multiple_of(40) { [0.04, -0.03] } else { [0.0, 0.0] };
        frame(&mut pw, MoverInput { walk, room, jump: f % 80 == 47, hands: [None; 2] });
        let now = (pw.state_hash().unwrap(), format!("{:?}", pw.check_hash()));
        match out.get(f as usize) {
            Some(first) => assert_eq!(*first, now, "frame {f} after the restore"),
            None => out.push(now),
        }
        f += 1;
        if let Some((at, until)) = back
            && until == f
        {
            pw.restore_image(kept.as_ref().unwrap()).unwrap();
            f = at;
            back = None;
        }
    }
    out
}

/// Bit for bit: at every worker count, and rolled back in the middle of the walk.
#[test]
fn the_course_repeats_at_every_worker_count_and_after_a_rollback() {
    let one = course(1, None);
    for workers in [2, 4] {
        assert_eq!(course(workers, None), one, "{workers} workers");
    }
    for at in [20, 95, 210] {
        assert_eq!(course(1, Some((at, at + 60))), one, "rolled back to {at}");
    }
}

/// A player with its legs on a crate, saved as a group and put into a world holding only the floor, walks on as in the
/// world it came from; and one standing on the floor can be saved too.
#[test]
fn a_player_s_group_replays_alone() {
    for on_crate in [true, false] {
        let mut pw = world_at([0.0, if on_crate { 0.8 } else { 0.0 }, 0.0]);
        if on_crate {
            dynamic_box(&mut pw, 50, [0.0, 0.4, 0.0], [0.8, 0.4, 0.8], 60.0);
        }
        let input = |f: u32| walking(if (f / 15).is_multiple_of(2) { 1.5 } else { -1.5 }, 0.2);
        for f in 0..40 {
            frame(&mut pw, input(f));
        }
        let (members, _) = pw.group_of(&[id(ME)], false).unwrap();
        assert_eq!(members.len(), if on_crate { 2 } else { 1 });
        let group = pw.save_group(&members).unwrap();
        let mut alone = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
        floor(&mut alone);
        alone.insert_group_into_fresh(&group).unwrap();
        for f in 40..140 {
            frame(&mut pw, input(f));
            frame(&mut alone, input(f));
            for &m in &members {
                assert_eq!(pw.pose(m).unwrap(), alone.pose(m).unwrap(), "frame {f}, {m:?}");
                assert_eq!(pw.velocity(m).unwrap(), alone.velocity(m).unwrap(), "frame {f}, {m:?}");
            }
        }
        let forces = pw.leg_forces(MY_LEGS).unwrap();
        assert!((forces[0] - WEIGHT).abs() < 0.2 * WEIGHT, "it stands on its legs: {forces:?}");
    }
}
