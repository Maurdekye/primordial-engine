//! Fixed walls placed and removed at random beside, on, under and inside resting boxes and standing players, some of them
//! learned of late: a world that goes back and steps again is at every frame the one that knew everything in time,
//! whichever way its saved states are kept (@harness-eng's desync, 2026-12-22).

use pe_physics::{
    BodyDesc, BodyKind, GROUPED_MIN_RESTING, Geometry, Keyframe, MoverInput, ObjectId, PLAYER, PhysicsConfig,
    PhysicsWorld, Push, ShapeDesc, id_free_differences,
};

const DT: f32 = 1.0 / 60.0;
const TOWERS: u32 = 5;
const HIGH: u32 = 4;
const PLAYERS: u32 = 3;
const WALLS: u32 = 10;

fn mix(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// Ids in no order, as the game's hashes are.
fn oid(n: u32) -> ObjectId {
    let n = u64::from(n) + 1;
    ObjectId::from_u128((u128::from(mix(n.wrapping_mul(0x9e37_79b9_7f4a_7c15))) << 64) | u128::from(n))
}

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u32) -> u32 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        (mix(self.0) >> 32) as u32 % n
    }

    fn pick(&mut self, from: &[f64]) -> f64 {
        from[self.below(from.len() as u32) as usize]
    }
}

#[derive(Clone, Copy, Debug)]
enum Act {
    /// The wall of this number, placed here, or taken here from where it stands.
    Place(u32, [f64; 3], [f32; 3]),
    Remove(u32),
    Push(u32),
}

/// What happens before a frame's step: each act, and whether it is learned of late.
type Script = Vec<Vec<(Act, bool)>>;

fn tower(t: u32) -> [f64; 2] {
    [f64::from(t) * 5.0 - 10.0, 0.0]
}

fn script(seed: u64, frames: u32) -> Script {
    let mut r = Rng(seed.wrapping_mul(0xd134_2543_de82_ef95) ^ 0x5eed);
    let mut out = Vec::new();
    for _ in 0..frames {
        let mut now = Vec::new();
        for _ in 0..2 {
            let act = match r.below(100) {
                0..=6 => {
                    // Beside, touching, just off, overlapping or through a body, or over it to fall on nothing.
                    let half = [r.pick(&[0.1, 0.5]) as f32, r.pick(&[0.05, 0.5, 1.2]) as f32, 0.5];
                    let [x, z, top] = match r.below(3) {
                        0 => [f64::from(r.below(PLAYERS)) * 3.0 - 3.0, 6.0, 0.0],
                        _ => {
                            let [x, z] = tower(r.below(TOWERS + 1));
                            [x, z, 0.8 * f64::from(r.below(HIGH + 1))]
                        }
                    };
                    let aside = 0.4 + f64::from(half[0]);
                    let dx = r.pick(&[0.0, 0.2, aside - 0.01, aside, aside + 0.03, aside + 0.09, -aside - 0.02, 1.5]);
                    Act::Place(r.below(WALLS), [x + dx, top + f64::from(half[1]), z + r.pick(&[0.0, 0.35, 0.93])], half)
                }
                7..=12 => Act::Remove(r.below(WALLS)),
                13 => Act::Push(r.below(TOWERS * HIGH + 2)),
                _ => continue,
            };
            now.push((act, r.below(2) == 0));
        }
        out.push(now);
    }
    out
}

fn build() -> PhysicsWorld {
    let mut pw = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
    let floor = ShapeDesc::new(Geometry::Box { half_extents: [60.0, 1.0, 60.0] });
    pw.add_body(oid(900), &BodyDesc::new(BodyKind::Static, [0.0, -1.0, 0.0]).with_shape(floor)).unwrap();
    let mut cube = |n: u32, at: [f64; 3]| {
        let shape = ShapeDesc::new(Geometry::Box { half_extents: [0.4; 3] }).with_density(1.0);
        pw.add_body(oid(n), &BodyDesc::new(BodyKind::Dynamic, at).with_shape(shape)).unwrap();
    };
    for t in 0..TOWERS {
        for h in 0..HIGH {
            cube(t * HIGH + h, [tower(t)[0], 0.4 + 0.8 * f64::from(h), tower(t)[1]]);
        }
    }
    // Two loose ones, the place of the last "tower".
    for n in 0..2 {
        cube(TOWERS * HIGH + n, [tower(TOWERS)[0] + 1.1 * f64::from(n), 0.4, 0.0]);
    }
    for p in 0..PLAYERS {
        pw.add_player(oid(800 + p), [f64::from(p) * 3.0 - 3.0, 0.0, 6.0], &PLAYER).unwrap();
    }
    for _ in 0..90 {
        frame(&mut pw, &[], true);
    }
    pw
}

/// One frame: its acts, those told late too if `late`, then the players' moves and the step.
fn frame(pw: &mut PhysicsWorld, acts: &[(Act, bool)], late: bool) {
    for &(act, _) in acts.iter().filter(|(_, l)| late || !l) {
        match act {
            Act::Place(n, at, half) => {
                if pw.has_body(oid(1000 + n)) {
                    pw.remove_body(oid(1000 + n)).unwrap();
                }
                let shape = ShapeDesc::new(Geometry::Box { half_extents: half });
                pw.add_body(oid(1000 + n), &BodyDesc::new(BodyKind::Static, at).with_shape(shape)).unwrap();
            }
            Act::Remove(n) => {
                if pw.has_body(oid(1000 + n)) {
                    pw.remove_body(oid(1000 + n)).unwrap();
                }
            }
            Act::Push(n) => pw.push(oid(n), Push::Impulse([0.3, 0.8, -0.2])).unwrap(),
        }
    }
    for p in 0..PLAYERS {
        pw.move_player(oid(800 + p), &MoverInput::default(), &[], &PLAYER, DT).unwrap();
    }
    pw.step(DT).unwrap();
}

/// How often it went back, for one script and one way to keep states; or the first frame that differs, with the records
/// that do.
fn run(seed: u64, frames: u32, min_resting: f64) -> Result<u32, String> {
    let acts = script(seed, frames);
    let mut straight = build();
    let mut hashes = vec![straight.physics_hash().unwrap()];
    for a in &acts {
        frame(&mut straight, a, true);
        hashes.push(straight.physics_hash().unwrap());
    }
    let same = |pw: &PhysicsWorld, f: u32, how: &str| -> Result<(), String> {
        if pw.physics_hash().unwrap() == hashes[f as usize] {
            return Ok(());
        }
        let mut right = build();
        (0..f).for_each(|g| frame(&mut right, &acts[g as usize], true));
        let first = acts[..f as usize].iter().enumerate().rev().filter(|(_, a)| !a.is_empty()).take(4);
        let told = id_free_differences(&right.id_free_parts(), &pw.id_free_parts(), 6).join("\n");
        Err(format!(
            "seed {seed}, states {min_resting}: frame {f} differs {how}\nlast acts {:?}\n{told}",
            first.collect::<Vec<_>>()
        ))
    };

    let mut r = Rng(seed ^ 0xbac4);
    let mut pw = build();
    let mut ring: Vec<(u32, Keyframe)> = vec![(0, pw.save_keyframe(None, min_resting).unwrap().0)];
    let (mut at, mut backs) = (0u32, 0u32);
    let every = 1 + r.below(4);
    while at < frames {
        // On without what is told late, for up to 14 frames; then back to a state at or before the first of them.
        let to = (at + 1 + r.below(14)).min(frames);
        let from = at;
        let late = (from..to).any(|f| acts[f as usize].iter().any(|(_, l)| *l));
        for pass in [false, true] {
            if pass {
                if !late && r.below(3) > 0 {
                    break;
                }
                // Sometimes further back than it has to.
                let further = r.below(3) * r.below(6);
                let upto = from.saturating_sub(further);
                while ring.last().unwrap().0 > upto {
                    ring.pop();
                }
                pw.restore_keyframe(&ring.last().unwrap().1).unwrap();
                at = ring.last().unwrap().0;
                backs += 1;
                same(&pw, at, "right after going back")?;
            }
            while at < to {
                frame(&mut pw, &acts[at as usize], pass);
                at += 1;
                if pass || !late {
                    same(&pw, at, if pass { "in the frames stepped again" } else { "without going back" })?;
                }
                if at.is_multiple_of(every) {
                    let key = pw.save_keyframe(ring.last().map(|k| &k.1), min_resting).unwrap().0;
                    ring.push((at, key));
                }
            }
        }
        ring.drain(..ring.len().saturating_sub(12));
    }
    Ok(backs)
}

/// Seeds that failed while a removed wall's contacts went one by one, so that the others took solver colours by the order
/// of the wall's contact list: 32 in v0.2.1, the others with groups in shared blocks.
const ONCE_FAILED: [u64; 4] = [32, 203, 269, 284];

/// The first seeds, and always those that failed once. `PE_WALL_SEEDS` runs more of them, for a soak.
fn seeds() -> Vec<u64> {
    let least = if cfg!(debug_assertions) { 4 } else { 40 };
    let n = std::env::var("PE_WALL_SEEDS").ok().and_then(|s| s.parse().ok()).unwrap_or(least);
    (0..n).chain(ONCE_FAILED.into_iter().filter(|&s| s >= n)).collect()
}

/// Every seed, also past one that fails, so a failure tells how rare it is.
fn all(min_resting: f64) {
    let (mut backs, mut failed) = (0, Vec::new());
    let seeds = seeds();
    for &seed in &seeds {
        match run(seed, 300, min_resting) {
            Ok(n) => backs += n,
            Err(told) => failed.push(told),
        }
    }
    let count = format!("{} of {} seeds failed", failed.len(), seeds.len());
    println!("states {min_resting}: {count}; the others went back {backs} times");
    assert!(failed.is_empty(), "{count}:\n{}", failed.join("\n\n"));
    assert!(backs > 20);
}

#[test]
fn walls_at_random_with_whole_states() {
    all(2.0);
}

#[test]
fn walls_at_random_with_states_by_group() {
    all(0.0);
}

#[test]
fn walls_at_random_with_the_games_states() {
    all(GROUPED_MIN_RESTING);
}
