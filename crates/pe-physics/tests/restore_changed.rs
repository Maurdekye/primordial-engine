//! A rollback puts back only the groups that changed ([`PhysicsWorld::restore_keyframe`]'s fast path): a group that
//! rested untouched since the keyframe stays where it is. Each row runs two worlds through one history. One rolls back
//! that way, the other takes every moving body out and puts it back ([`PhysicsWorld::reassemble`]); their id-free
//! hashes and their next keyframes must be equal at the restore and in every frame after it.

use pe_physics::{
    BodyDesc, BodyKind, GROUPED_MIN_RESTING, Geometry, JointDesc, JointKey, Keyframe, ObjectId, PhysicsConfig,
    PhysicsWorld, Push, ShapeDesc,
};

const DT: f32 = 1.0 / 60.0;

fn oid(n: u32) -> ObjectId {
    ObjectId::from_u128(u128::from(1000 + n))
}

fn cube(at: [f64; 3]) -> BodyDesc {
    let shape = ShapeDesc::new(Geometry::Box { half_extents: [0.4; 3] }).with_density(1.0);
    BodyDesc::new(BodyKind::Dynamic, at).with_shape(shape)
}

fn ground() -> PhysicsWorld {
    let mut pw = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
    let shape = ShapeDesc::new(Geometry::Box { half_extents: [60.0, 1.0, 60.0] });
    pw.add_body(ObjectId::from_u128(1), &BodyDesc::new(BodyKind::Static, [0.0, -1.0, 0.0]).with_shape(shape)).unwrap();
    pw
}

/// Two worlds in step, and each one's keyframes since the last rollback's frame.
struct Twins {
    fast: PhysicsWorld,
    full: PhysicsWorld,
    ring: Vec<(Keyframe, Keyframe)>,
}

impl Twins {
    fn new(build: impl Fn() -> PhysicsWorld) -> Self {
        Self { fast: build(), full: build(), ring: Vec::new() }
    }

    fn both(&mut self, f: impl Fn(&mut PhysicsWorld)) {
        f(&mut self.fast);
        f(&mut self.full);
    }

    fn save(&mut self, min_resting: f64) {
        let (a, ca) = self.fast.save_keyframe(self.ring.last().map(|k| &k.0), min_resting).unwrap();
        let (b, cb) = self.full.save_keyframe(self.ring.last().map(|k| &k.1), min_resting).unwrap();
        assert_eq!(ca, cb, "step {}: the keyframes share the same groups", a.step());
        self.ring.push((a, b));
    }

    fn same(&mut self, when: &str) {
        let (a, b) = (self.fast.physics_hash().unwrap(), self.full.physics_hash().unwrap());
        assert_eq!(a, b, "{when}: the worlds differ at step {}", self.fast.raw().step_index);
    }

    /// Rolls both back to the ring's `k`-th keyframe, which becomes the newest. How many bodies the fast one left.
    fn roll_back(&mut self, k: usize) -> usize {
        self.ring.truncate(k + 1);
        let (a, b) = self.ring.last().unwrap();
        self.fast.restore_keyframe(a).unwrap();
        match b {
            Keyframe::Grouped(g) => self.full.reassemble(g).unwrap(),
            whole => self.full.restore_keyframe(whole).unwrap(),
        }
        let left = if matches!(a, Keyframe::Grouped(_)) { self.fast.last_restore().left } else { 0 };
        self.same("at the restore");
        left
    }
}

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u32) -> u32 {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        ((self.0 >> 33) % u64::from(n)) as u32
    }
}

const PILES: u32 = 6;
const PER: u32 = 12;

fn piles() -> PhysicsWorld {
    let mut pw = ground();
    for pile in 0..PILES {
        for n in 0..PER {
            let at = [
                f64::from(pile) * 6.0 - 15.0 + 0.9 * f64::from(n % 3),
                0.4 + 0.82 * f64::from(n / 6),
                0.9 * f64::from((n / 3) % 2),
            ];
            pw.add_body(oid(pile * 100 + n), &cube(at)).unwrap();
        }
    }
    pw
}

/// Six piles over 1,500 frames: pushes, velocities, poses set on resting bodies, bodies removed and added, joints made
/// and removed, a keyframe every fourth frame, and about every twelfth frame a rollback to a random recent one, after
/// which the history differs. With `couplings`, the fast world keeps the coupling log, which debug builds check against
/// the world after each restore.
fn random_history(seed: u64, couplings: bool) -> (usize, usize, usize) {
    let mut rng = Rng(seed);
    let mut t = Twins::new(piles);
    if couplings {
        t.fast.set_couplings(true);
    }
    let (mut rollbacks, mut leaving, mut left) = (0, 0, 0);
    let mut added = 10_000;
    let mut joints: Vec<JointKey> = Vec::new();
    for f in 0..1500u32 {
        if f % 4 == 0 {
            t.save(GROUPED_MIN_RESTING);
        }
        let (pile, n) = (rng.below(PILES) * 100, rng.below(PER));
        let (id, other) = (oid(pile + n), oid(pile + (n + 1) % PER));
        let has = |t: &Twins, id| t.fast.has_body(id);
        match rng.below(200) {
            0..=2 if has(&t, id) => t.both(|w| w.push(id, Push::Impulse([0.4, 2.0, -0.3])).unwrap()),
            3 if has(&t, id) => t.both(|w| w.set_velocity(id, [2.0, 1.0, 0.0], [0.0; 3]).unwrap()),
            4 if has(&t, id) => t.both(|w| {
                let mut pose = w.pose(id).unwrap();
                pose.position[0] += 0.3;
                w.set_pose(id, pose).unwrap();
            }),
            5 if has(&t, id) && f % 3 == 0 => t.both(|w| w.remove_body(id).unwrap()),
            6 => {
                added += 1;
                let at = [f64::from(rng.below(30)) - 15.0, 2.5, 0.3];
                t.both(|w| w.add_body(oid(added), &cube(at)).unwrap());
            }
            7..=9 if has(&t, id) && has(&t, other) => {
                let near = |w: &PhysicsWorld| {
                    let (a, b) = (w.pose(id).unwrap().position, w.pose(other).unwrap().position);
                    (0..3).map(|i| (a[i] - b[i]).powi(2)).sum::<f64>() < 2.0
                };
                if near(&t.fast) {
                    let ball = JointDesc::Spherical {
                        a: id,
                        b: Some(other),
                        anchor_a: [0.0, 0.5, 0.0],
                        anchor_b: [0.0, 0.5, 0.0],
                    };
                    let key = JointKey(u64::from(f));
                    t.both(|w| w.add_joint(key, &ball).unwrap());
                    joints.push(key);
                }
            }
            // A rollback may have taken the joint away already.
            10..=12 if !joints.is_empty() => {
                let key = joints.remove(0);
                let gone = [&mut t.fast, &mut t.full].map(|w| w.remove_joint(key).is_ok());
                assert_eq!(gone[0], gone[1], "both worlds hold the joint, or neither");
            }
            _ => {}
        }
        t.both(|w| w.step(DT).unwrap());
        t.same("after a step");
        if f > 60 && rng.below(12) == 0 {
            let back = rng.below(8) as usize;
            let k = t.ring.len().saturating_sub(1 + back);
            let n = t.roll_back(k);
            rollbacks += 1;
            leaving += usize::from(n > 0);
            left += n;
        }
    }
    (rollbacks, leaving, left)
}

#[test]
fn rollbacks_that_leave_resting_groups_alone_give_the_same_worlds() {
    let mut all = (0, 0, 0);
    for seed in 1..=4 {
        let got = random_history(seed, seed % 2 == 0);
        all = (all.0 + got.0, all.1 + got.1, all.2 + got.2);
    }
    println!("{} rollbacks, {} left bodies alone, {} bodies left in all", all.0, all.1, all.2);
    assert!(all.0 > 300 && all.1 > 100, "many rollbacks leave something alone: {all:?}");
}

/// The piles and a cube on its own, prepared, then rolled back to the newest keyframe: its groups are the marks' own
/// reference, so only one thing can tell that the cube changed. How many bodies the rollback left alone.
fn lone_cube(prepare: impl Fn(&mut Twins)) -> usize {
    let mut t = Twins::new(|| {
        let mut pw = piles();
        pw.add_body(oid(5000), &cube([25.0, 0.6, 0.0])).unwrap();
        pw
    });
    for _ in 0..30 {
        t.both(|w| w.step(DT).unwrap());
    }
    prepare(&mut t);
    let left = t.roll_back(t.ring.len() - 1);
    for _ in 0..120 {
        t.both(|w| w.step(DT).unwrap());
        t.same("after the rollback");
    }
    left
}

/// Saved awake, asleep now: only its sleeping set's stamp tells. Left alone, it would skip the last of its rest.
#[test]
fn a_cube_that_fell_asleep_since_the_keyframe_is_put_back_awake() {
    let left = lone_cube(|t| {
        settle(t);
        t.both(|w| w.push(oid(5000), Push::Impulse([0.0, 1.0, 0.0])).unwrap());
        for _ in 0..600 {
            if !t.fast.is_awake(oid(5000)).unwrap() {
                break;
            }
            t.save(0.0);
            t.both(|w| w.step(DT).unwrap());
        }
        let Keyframe::Grouped(newest) = &t.ring.last().unwrap().0 else { panic!("a grouped keyframe") };
        assert!(!newest.group_of(oid(5000)).unwrap().asleep, "awake in the newest keyframe");
        assert!(!t.fast.is_awake(oid(5000)).unwrap(), "asleep one step after it");
    });
    assert_eq!(left, (PILES * PER) as usize, "everything but the cube stays where it is");
}

/// Everything asleep, then the cube's pose is set, which leaves it asleep: only the write mark tells.
#[test]
fn a_resting_cube_whose_pose_was_set_goes_back_to_its_place() {
    let left = lone_cube(|t| {
        settle(t);
        nudge(t, 1.0);
        assert!(!t.fast.is_awake(oid(5000)).unwrap(), "the pose set left it asleep");
    });
    assert_eq!(left, (PILES * PER) as usize, "everything but the cube stays where it is");
}

/// A keyframe taken right after a pose was set on the sleeping cube holds a shape still marked as moved. The next step
/// clears the mark, waking and writing nothing, so only the mark saved in the group's image tells that the cube differs.
#[test]
fn a_cube_saved_with_a_moved_mark_is_put_back_after_the_next_step() {
    let left = lone_cube(|t| {
        settle(t);
        nudge(t, 1.0);
        t.save(0.0);
        t.both(|w| w.step(DT).unwrap());
        assert!(!t.fast.is_awake(oid(5000)).unwrap(), "the step left it asleep");
    });
    assert_eq!(left, (PILES * PER) as usize, "everything but the cube stays where it is");
}

/// The next keyframe, too, saves such a group afresh (debug builds would panic on sharing it).
#[test]
fn a_group_saved_with_a_moved_mark_is_not_shared_by_the_next_keyframe() {
    let mut t = Twins::new(|| {
        let mut pw = piles();
        pw.add_body(oid(5000), &cube([25.0, 0.6, 0.0])).unwrap();
        pw
    });
    settle(&mut t);
    nudge(&mut t, 1.0);
    t.save(0.0);
    t.both(|w| w.step(DT).unwrap());
    t.save(0.0);
    let [Keyframe::Grouped(a), Keyframe::Grouped(b)] = [&t.ring[t.ring.len() - 2].0, &t.ring[t.ring.len() - 1].0]
    else {
        panic!("grouped keyframes")
    };
    let (was, now) = (a.group_of(oid(5000)).unwrap(), b.group_of(oid(5000)).unwrap());
    assert!(was.asleep && now.asleep && !std::sync::Arc::ptr_eq(was, now), "asleep in both, and saved afresh");
}

/// Steps both until everything sleeps, then a few keyframes.
fn settle(t: &mut Twins) {
    t.save(0.0);
    for _ in 0..900 {
        t.both(|w| w.step(DT).unwrap());
    }
    let piled = (0..PILES * PER).map(|n| oid(n / PER * 100 + n % PER));
    assert!(piled.chain([oid(5000)]).all(|id| !t.fast.is_awake(id).unwrap()), "everything sleeps");
    for _ in 0..4 {
        t.save(0.0);
        t.both(|w| w.step(DT).unwrap());
    }
}

fn nudge(t: &mut Twins, by: f64) {
    t.both(|w| {
        let mut pose = w.pose(oid(5000)).unwrap();
        pose.position[0] += by;
        w.set_pose(oid(5000), pose).unwrap();
    });
}
