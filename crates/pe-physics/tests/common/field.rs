//! A random world for the tests of regions: cubes in stacks, some of them joined, small balls, a lift, a pushing hand, and two
//! players who walk about.
#![allow(dead_code)] // Each test uses its part.

use std::collections::BTreeMap;

use pe_physics::{
    BodyDesc, BodyKind, Carried, Geometry, GrabSpring, HoldReach, JointDesc, JointKey, MoverInput, ObjectId,
    PhysicsWorld, Pose, Rider, ShapeDesc,
};

pub const DT: f32 = 1.0 / 60.0;

pub struct Random(pub u64);
impl Random {
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    pub fn below(&mut self, n: u32) -> u32 {
        (self.next() % u64::from(n)) as u32
    }
    /// In [-1, 1).
    pub fn signed(&mut self) -> f32 {
        (self.next() >> 40) as f32 / (1u32 << 23) as f32 - 1.0
    }
}

pub fn id(n: u128) -> ObjectId {
    ObjectId::from_u128(n)
}

/// What no contact moves: a lift with a cube on it, and a hand that pushes. And a player who walks about.
pub const LIFT: ObjectId = ObjectId::from_u128(2001);
pub const HAND: ObjectId = ObjectId::from_u128(2002);
pub const WALKER: ObjectId = ObjectId::from_u128(2003);
pub const WALKER_FEET: [f64; 3] = [7.5, 0.0, 1.5];
/// Another one, whose body has legs.
pub const LEGGED: ObjectId = ObjectId::from_u128(2004);
pub const LEGGED_FEET: [f64; 3] = [-7.5, 0.0, 1.5];

/// The hand of [`LEGGED`], in the worlds that have it ([`add_hand`]): it swings about, takes hold of cubes and lets go.
pub const CARRY: ObjectId = ObjectId::from_u128(2005);
const LEGS: JointKey = JointKey(9_000);
const HOLD: JointKey = JointKey(9_001);
const APART: JointKey = JointKey(9_002);
/// As strong as it must be to carry a cube of 100 kg about.
const SPRING: GrabSpring = GrabSpring { hertz: 60.0, damping_ratio: 1.0, max_force: 1500.0, max_torque: 450.0 };
const REACH: HoldReach = HoldReach { reach: 0.1, support: 0.002 };

/// The static bodies have the lowest ids.
pub fn moves(m: ObjectId) -> bool {
    m > id(1000)
}

/// Every body: a floor, four walls, posts, and close together stacks, some of them joined, loose cubes and small balls, half
/// the balls swept; and [`LIFT`] and [`HAND`]. With the joints.
pub fn field(r: &mut Random, fast: bool) -> (BTreeMap<ObjectId, BodyDesc>, Vec<(JointKey, JointDesc)>) {
    let fixed = |at: [f64; 3], half: [f32; 3]| {
        BodyDesc::new(BodyKind::Static, at).with_shape(ShapeDesc::new(Geometry::Box { half_extents: half }))
    };
    let (mut out, mut joints) = (BTreeMap::new(), Vec::new());
    out.insert(id(1), fixed([0.0, -1.0, 0.0], [40.0, 1.0, 40.0]));
    for (n, at, half) in [
        (2, [17.0, 3.0, 0.0], [1.0, 3.0, 18.0]),
        (3, [-17.0, 3.0, 0.0], [1.0, 3.0, 18.0]),
        (4, [0.0, 3.0, 17.0], [18.0, 3.0, 1.0]),
        (5, [0.0, 3.0, -17.0], [18.0, 3.0, 1.0]),
    ] {
        out.insert(id(n), fixed(at, half));
    }
    for spot in 0..100u32 {
        let at = [f64::from(spot % 10) * 3.0 - 13.5, f64::from(spot / 10) * 3.0 - 13.5];
        if spot == 57 || spot == 52 {
            continue; // the walkers'
        }
        if spot == 58 || spot == 34 {
            let (m, y, half, v) = if spot == 58 {
                (LIFT, 0.2, [1.0, 0.1, 1.0], [1.0, 0.0, 0.0])
            } else {
                (HAND, 0.45, [0.2; 3], [0.0, 0.0, 2.0])
            };
            let shape = ShapeDesc::new(Geometry::Box { half_extents: half });
            let d = BodyDesc::new(BodyKind::Kinematic, [at[0], y, at[1]]).with_shape(shape);
            out.insert(m, d.with_velocity(v, [0.0; 3]));
            if m == LIFT {
                let shape = ShapeDesc::new(Geometry::Box { half_extents: [0.4; 3] }).with_density(200.0);
                let on = BodyDesc::new(BodyKind::Dynamic, [at[0], 0.71, at[1]]).with_shape(shape);
                out.insert(id(u128::from(r.next()) << 64), on);
            }
            continue;
        }
        if r.below(12) == 0 {
            out.insert(id(10 + u128::from(spot)), fixed([at[0], 0.5, at[1]], [0.3, 0.5, 0.3]));
            continue;
        }
        let mut below = None;
        for n in 0..if fast { 1 } else { [1, 1, 2, 3][r.below(4) as usize] } {
            let to = |r: &mut Random| f64::from(r.signed()) * if n == 0 { 0.9 } else { 0.1 };
            let (x, z) = (at[0] + to(r), at[1] + to(r));
            let small = r.below(if fast { 2 } else { 5 }) == 0;
            let (shape, up) = if small {
                (Geometry::Sphere { center: [0.0; 3], radius: 0.1 }, 0.11)
            } else {
                (Geometry::Box { half_extents: [0.4; 3] }, 0.41)
            };
            let shape = ShapeDesc::new(shape).with_density(200.0);
            let mut d = BodyDesc::new(BodyKind::Dynamic, [x, up + 0.81 * f64::from(n), z]).with_shape(shape);
            d.bullet = small && r.below(2) == 0;
            let m = id((u128::from(r.next()) << 64) | u128::from(r.next()));
            if let Some((under, false)) = below
                && !small
                && r.below(2) == 0
            {
                let desc =
                    JointDesc::Weld { a: under, b: Some(m), anchor_a: [0.0, 0.4, 0.0], anchor_b: [0.0, -0.4, 0.0] };
                joints.push((JointKey(joints.len() as u64 + 1), desc));
            }
            below = Some((m, small));
            out.insert(m, d);
        }
    }
    (out, joints)
}

/// Puts them into an empty world, with the players.
pub fn build(pw: &mut PhysicsWorld, made_of: &BTreeMap<ObjectId, BodyDesc>, joints: &[(JointKey, JointDesc)]) {
    made_of.iter().for_each(|(&m, d)| pw.add_body(m, d).unwrap());
    joints.iter().for_each(|(k, j)| pw.add_joint(*k, j).unwrap());
    pw.add_player(WALKER, WALKER_FEET, &pe_physics::PLAYER).unwrap();
    pw.add_legged_player(LEGGED, LEGGED_FEET, &pe_physics::PLAYER).unwrap();
}

/// Where the hand is on the player at frame `f`: half a metre off, round and up and down.
fn swing(f: usize) -> [f64; 3] {
    let (round, up) = (pe_core::dmath::sin_cos(f as f32 * 0.09), pe_core::dmath::sin_cos(f as f32 * 0.05));
    [0.55 * f64::from(round.1), 1.0 + 0.4 * f64::from(up.0), 0.55 * f64::from(round.0)]
}

/// With two cubes on [`LEGGED`]'s way to take hold of.
pub fn add_hand(pw: &mut PhysicsWorld) {
    for (n, off) in [(0, [0.9, 0.41, 0.5]), (1, [1.5, 0.41, 2.9])] {
        let shape = ShapeDesc::new(Geometry::Box { half_extents: [0.2; 3] }).with_density(200.0);
        let at = std::array::from_fn(|i| LEGGED_FEET[i] + off[i]);
        pw.add_body(id(4_000 + n), &BodyDesc::new(BodyKind::Dynamic, at).with_shape(shape)).unwrap();
    }
    let shape = ShapeDesc::new(Geometry::Sphere { center: [0.0; 3], radius: 0.05 });
    let at = std::array::from_fn(|i| LEGGED_FEET[i] + swing(0)[i]);
    pw.add_body(CARRY, &BodyDesc::new(BodyKind::Kinematic, at).with_shape(shape).part_of(LEGGED)).unwrap();
}

/// What the hand has hold of.
pub fn held(pw: &PhysicsWorld) -> Option<ObjectId> {
    pw.joint_objects(HOLD)?.1
}

/// What the hand takes hold of before the step from frame `f`, if it holds nothing: in half of all frames the cube or ball
/// nearest to it, within reach. A person sees and chooses it, and names it to everyone.
pub fn chosen(pw: &PhysicsWorld, f: usize) -> Option<ObjectId> {
    if !(10..40).contains(&(f % 60)) || !pw.has_body(CARRY) || held(pw).is_some() {
        return None;
    }
    let hand = pw.pose(CARRY).unwrap().position;
    let off =
        |m: ObjectId| -> f64 { pw.pose(m).unwrap().position.iter().zip(hand).map(|(a, b)| (a - b).powi(2)).sum() };
    let near = pw.objects().filter(|&m| m > id(3000)).map(|m| (off(m), m)).filter(|x| x.0 < 2.2 * 2.2);
    near.min_by(|a, b| a.partial_cmp(b).unwrap()).map(|x| x.1)
}

/// The hand takes hold of what was `chosen`, or lets go: of what it has here too, if this machine was wrong about it.
pub fn grab(pw: &mut PhysicsWorld, f: usize, chosen: Option<ObjectId>) {
    if (f % 60 == 50 || chosen.is_some()) && held(pw).is_some() {
        [HOLD, APART].into_iter().for_each(|k| pw.remove_joint(k).unwrap());
    }
    let Some(m) = chosen.filter(|&m| [m, CARRY, LEGGED].iter().all(|&m| pw.has_body(m))) else { return };
    // It comes to the hand, wherever it is.
    pw.add_hold(HOLD, LEGGED, CARRY, m, [0.0, 0.0, 0.3], [0.0; 3], SPRING).unwrap();
    pw.add_joint(APART, &JointDesc::Apart { a: CARRY, b: m }).unwrap();
}

/// The step from frame `f`. The hand goes where the player takes it, as in the game: the caller holds it if and only if it holds
/// the player.
pub fn step(pw: &mut PhysicsWorld, f: usize) {
    assert!(!pw.has_body(CARRY) || pw.has_body(LEGGED), "a hand without its player");
    if !pw.has_body(CARRY) {
        return pw.step(DT).unwrap();
    }
    let (feet, v, place) = (pw.pose(LEGGED).unwrap().position, pw.velocity(LEGGED).unwrap().0, swing(f + 1));
    let position = std::array::from_fn(|i| feet[i] + place[i] + f64::from(v[i] * DT));
    pw.set_target(CARRY, Pose { position, rotation: [0.0, 0.0, 0.0, 1.0] }, DT, true).unwrap();
    let holds = held(pw).is_some();
    let (reach, carried) = ([(HOLD, REACH)], [Carried { hold: HOLD, hand: CARRY }]);
    let (reach, carried) = if holds { (&reach[..], &carried[..]) } else { (&[][..], &[][..]) };
    pw.step_carrying(DT, reach, carried, &[Rider { hand: CARRY, player: LEGGED }]).unwrap();
}

/// What moves `pw`'s things of its own accord before the step from frame `f`: where the lift and the hand turn round, and the
/// walkers' moves.
pub fn drive(pw: &mut PhysicsWorld, f: usize) {
    drive_led(pw, f, 0.0);
}

/// [`drive`], with [`LEGGED`] walking `turn` radians off.
pub fn drive_led(pw: &mut PhysicsWorld, f: usize, turn: f32) {
    let there = if (f / 90).is_multiple_of(2) { 1.0 } else { -1.0 };
    for (m, v) in [(LIFT, [there, 0.0, 0.0]), (HAND, [0.0, 0.0, 2.0 * there])] {
        if f.is_multiple_of(90) && pw.has_body(m) && !pw.stands(m) {
            pw.set_velocity(m, v, [0.0; 3]).unwrap();
        }
    }
    for walker in [WALKER, LEGGED].into_iter().filter(|&w| pw.has_body(w) && !pw.stands(w)).collect::<Vec<_>>() {
        let turn = if walker == LEGGED { turn } else { 0.0 };
        let (sin, cos) = pe_core::dmath::sin_cos(f as f32 * 0.03 + turn);
        let input = MoverInput { walk: [3.0 * cos, 3.0 * sin], jump: f % 50 == 49, ..Default::default() };
        if walker == WALKER {
            pw.move_player(walker, &input, &[], &pe_physics::PLAYER, DT).unwrap();
        } else {
            let (hand, held) = ([CARRY], held(pw));
            let hand = if pw.has_body(CARRY) { &hand[..] } else { &[] };
            pw.drive_player(walker, LEGS, &input, hand, held.as_slice(), &pe_physics::PLAYER, &pe_physics::LEGS, DT)
                .unwrap();
        }
    }
}
