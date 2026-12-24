//! A swept body's hits go by what is near it (Isolation Invariance, and what lets a machine hold only what is near its
//! player). Nothing far away has a say in them, nor adds to the sweeps: a pen and a ball far off take as many as the two
//! alone together, in all their counts. That a body stopped on a floor is nothing to the others on it is in
//! `loading_groups.rs`: no pen here showed that fault.

use pe_physics::{BodyDesc, BodyKind, Geometry, ObjectId, PhysicsConfig, PhysicsWorld, Push, ShapeDesc};

const DT: f32 = 1.0 / 60.0;
/// The far ball.
const FAR: ObjectId = ObjectId::from_u128(9);

struct Random(u64);
impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    /// In [-1, 1).
    fn signed(&mut self) -> f32 {
        (self.next() >> 40) as f32 / (1u32 << 23) as f32 - 1.0
    }
}

/// How a pen plays: how much its things bounce, and how fast a push sends them up (m/s).
#[derive(Clone, Copy, Debug)]
struct Play {
    bounce: f32,
    up: f32,
}
const PLAYS: [Play; 2] = [Play { bounce: 0.8, up: 2.0 }, Play { bounce: 0.0, up: 0.0 }];

/// What the pen holds: 60 small balls, light and heavy, half of them swept, and 30 cubes, 12 m square.
fn fill(pw: &mut PhysicsWorld, r: &mut Random, play: Play) -> Vec<ObjectId> {
    let mut ids = Vec::new();
    for n in 0..90u32 {
        let id = ObjectId::from_u128((u128::from(r.next()) << 64) | u128::from(r.next()));
        let spot = [f64::from(n % 10) * 1.2 - 5.4, f64::from(n / 10) * 1.3 - 5.2];
        let at = [spot[0] + 0.1 * f64::from(r.signed()), 0.3, spot[1] + 0.1 * f64::from(r.signed())];
        let cube = n % 3 == 0;
        let shape = if cube {
            Geometry::Box { half_extents: [0.25; 3] }
        } else {
            Geometry::Sphere { center: [0.0; 3], radius: 0.1 }
        };
        // A light ball hit by a heavy one leaves faster than anything went before.
        let density = if n % 3 == 1 { 50.0 } else { 2000.0 };
        let shape = ShapeDesc::new(shape).with_density(density).with_restitution(play.bounce);
        let mut d = BodyDesc::new(BodyKind::Dynamic, at).with_shape(shape);
        d.bullet = !cube && r.next().is_multiple_of(2);
        pw.add_body(id, &d).unwrap();
        ids.push(id);
    }
    ids
}

/// The floor with the pen if `here`, and if `far` one ball in the empty 1 km away; the pen's bodies.
fn world(seed: u64, play: Play, here: bool, far: bool) -> (PhysicsWorld, Vec<ObjectId>) {
    let mut pw = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
    let mut fixed = |n: u128, at: [f64; 3], half: [f32; 3]| {
        let d = BodyDesc::new(BodyKind::Static, at).with_shape(ShapeDesc::new(Geometry::Box { half_extents: half }));
        pw.add_body(ObjectId::from_u128(n), &d).unwrap();
    };
    fixed(1, [0.0, -1.0, 0.0], [500.0, 1.0, 500.0]);
    for (n, x, z) in [(2, 7.0, 0.0), (3, -7.0, 0.0), (4, 0.0, 7.0), (5, 0.0, -7.0)] {
        fixed(n, [x, 3.0, z], if x != 0.0 { [1.0, 3.0, 8.0] } else { [8.0, 3.0, 1.0] });
    }
    let ids = if here { fill(&mut pw, &mut Random(seed), play) } else { Vec::new() };
    if far {
        let ball = ShapeDesc::new(Geometry::Sphere { center: [0.0; 3], radius: 0.1 });
        let mut d = BodyDesc::new(BodyKind::Dynamic, [1000.0, 50.0, 0.0]).with_shape(ball);
        d.gravity_scale = 0.0;
        pw.add_body(FAR, &d).unwrap();
    }
    (pw, ids)
}

type State = ([u64; 3], [u32; 4], [u32; 3], [u32; 3]);
fn state(pw: &PhysicsWorld, m: ObjectId) -> State {
    let (p, v) = (pw.pose(m).unwrap(), pw.velocity(m).unwrap());
    let f = |x: [f32; 3]| x.map(f32::to_bits);
    (p.position.map(f64::to_bits), p.rotation.map(f32::to_bits), f(v.0), f(v.1))
}

const COUNTED: [&str; 13] = [
    "pairs",
    "slow",
    "culled",
    "behind",
    "queries",
    "hits",
    "touching",
    "embedded",
    "stops",
    "exhausted",
    "deferred",
    "searches again",
    "looked at again",
];
type Counts = [i64; 13];

/// What the sweeps of the latest step did.
fn counts(pw: &PhysicsWorld) -> Counts {
    let c = pw.raw().swept_counters;
    [
        c.pairs,
        c.slow,
        c.culled,
        c.behind,
        c.iterations,
        c.hits,
        c.touching,
        c.embedded,
        c.holds,
        c.exhausted,
        c.deferred,
        c.researches,
        c.reconsidered,
    ]
    .map(i64::from)
}

fn plus(a: Counts, b: Counts) -> Counts {
    std::array::from_fn(|k| a[k] + b[k])
}

/// 240 frames of the pen and the ball in one world, and of the two each in a world of its own: how many body states
/// differ, what the sweeps did in the one world, and what in the two.
fn play_both(seed: u64, play: Play) -> (usize, Counts, Counts) {
    let (mut both, ids) = world(seed, play, true, true);
    let mut here = world(seed, play, true, false).0;
    let mut there = world(seed, play, false, true).0;
    let mut r = Random(!seed);
    let (mut wrong, mut one, mut two) = (0, Counts::default(), Counts::default());
    for f in 0..240u32 {
        for _ in 0..3 {
            let on = ids[(r.next() % ids.len() as u64) as usize];
            let mass = both.mass(on).unwrap();
            let j = [r.signed() * 50.0 * mass, play.up * mass, r.signed() * 50.0 * mass];
            [&mut both, &mut here].into_iter().for_each(|w| w.push(on, Push::Impulse(j)).unwrap());
        }
        // Now slow, now faster than anything here, back and forth.
        let v = [0.0, 60.0, 200.0, 120.0][(f / 3 % 4) as usize] * if f % 2 == 0 { 1.0 } else { -1.0 };
        for w in [&mut both, &mut there] {
            w.set_velocity(FAR, [v, 0.0, 0.0], [0.0; 3]).unwrap();
        }
        [&mut both, &mut here, &mut there].into_iter().for_each(|w| w.step(DT).unwrap());
        one = plus(one, counts(&both));
        two = plus(two, plus(counts(&here), counts(&there)));
        wrong += ids.iter().filter(|&&m| state(&both, m) != state(&here, m)).count();
    }
    (wrong, one, two)
}

/// How wide a search looked went by the fastest body in the world, and one thrown harder than that had every swept body
/// searched again.
#[test]
fn a_fast_ball_far_away_has_no_say_in_a_hit_here() {
    let (mut wrong, mut one, mut two) = (0, Counts::default(), Counts::default());
    for play in PLAYS {
        for seed in 0..4 {
            let (w, a, b) = play_both(seed, play);
            println!("{play:?}, seed {seed}: {w} body states differ");
            (wrong, one, two) = (wrong + w, plus(one, a), plus(two, b));
        }
    }
    println!("in one world, and each in its own:");
    for (k, name) in COUNTED.iter().enumerate() {
        println!("  {name}: {}, {}", one[k], two[k]);
    }
    assert!(two[5] > 5_000 && two[8] > 50, "the pen had hits and stops");
    assert_eq!(wrong, 0, "the ball changed what happened here");
    assert_eq!(one, two, "the ball made the sweeps here do other work");
}
