//! Regions (v0.4.0): a machine that holds only what is near its player computes the same, bit for bit, as one that has
//! the whole world, while things are loaded and dropped as the player walks and late pushes make it go back.
//!
//! **What it must hold for a step to be exact:** everything whose broad-phase boxes meet, in a chain, starting from what
//! it answers for, and for a swept body (a bullet) everything it can meet on its way in the step (see [`clusters`]). A step
//! makes its contacts first, from the boxes that meet then, and solves them; a swept body is stopped by what lies in its
//! path, with no contact before or after. Nothing else can act in that step. A group (contacts and joints alone) is enough
//! only while nothing moves further in a step than its box's margin: about 6 m/s.

use std::collections::{BTreeMap, BTreeSet};

use pe_physics::{
    BodyDesc, BodyKind, Geometry, GroupedImage, Keyframe, ObjectId, PhysicsConfig, PhysicsWorld, Push, ShapeDesc,
};

const DT: f32 = 1.0 / 60.0;
/// How far the player's range reaches, and how many frames of states both machines keep.
const RANGE: f64 = 9.0;
const KEPT: usize = 40;
/// A push arrives at most this many frames late, and a loaded group's state is at most this old.
const LATE: u32 = 12;

/// The rule, or one of the ways to break it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum How {
    Right,
    /// A loaded body comes with its pose and speeds alone, without its contacts' forces.
    WithoutForces,
    /// Only what is in contact or joined is loaded, not what a box meets.
    WithoutNeighbours,
    /// What boxes meet is loaded, but not what a swept body can meet on its way.
    WithoutPaths,
    /// A rollback leaves out what was dropped since the frame it goes back to.
    WithoutDropped,
}

fn ball_mass(d: &BodyDesc) -> f32 {
    let Geometry::Sphere { radius, .. } = d.shapes[0].geometry else { return 0.0 };
    4.0 / 3.0 * std::f32::consts::PI * radius.powi(3) * d.shapes[0].density
}

struct Random(u64);
impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: u32) -> u32 {
        (self.next() % u64::from(n)) as u32
    }
    /// In [-1, 1).
    fn signed(&mut self) -> f32 {
        (self.next() >> 40) as f32 / (1u32 << 23) as f32 - 1.0
    }
}

/// A push stamped `at` that reaches the far machine at `heard`.
struct Late {
    at: usize,
    heard: usize,
    on: ObjectId,
    push: Push,
}

fn ground() -> PhysicsWorld {
    let mut pw = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
    let floor = ShapeDesc::new(Geometry::Box { half_extents: [60.0, 1.0, 60.0] });
    pw.add_body(ObjectId::from_u128(1), &BodyDesc::new(BodyKind::Static, [0.0, -1.0, 0.0]).with_shape(floor)).unwrap();
    for (n, at, half) in [
        (2, [21.0, 3.0, 0.0], [1.0, 3.0, 22.0]),
        (3, [-21.0, 3.0, 0.0], [1.0, 3.0, 22.0]),
        (4, [0.0, 3.0, 21.0], [22.0, 3.0, 1.0]),
        (5, [0.0, 3.0, -21.0], [22.0, 3.0, 1.0]),
    ] {
        let wall = ShapeDesc::new(Geometry::Box { half_extents: half });
        pw.add_body(ObjectId::from_u128(n), &BodyDesc::new(BodyKind::Static, at).with_shape(wall)).unwrap();
    }
    pw
}

/// Stacks and loose cubes and balls, close together, over 36 m square; what each body is made of.
fn field(r: &mut Random, fast: bool) -> BTreeMap<ObjectId, BodyDesc> {
    let mut out = BTreeMap::new();
    for spot in 0..144u32 {
        let at = [f64::from(spot % 12) * 3.0 - 16.5, f64::from(spot / 12) * 3.0 - 16.5];
        for n in 0..if fast { 1 } else { [1, 1, 2, 3, 6][r.below(5) as usize] } {
            // In a fast world: small balls of a kilogram, half of them swept, among the cubes.
            let small = fast && r.below(2) == 0;
            let ball = small || r.below(4) == 0;
            let shape = if ball {
                Geometry::Sphere { center: [0.0; 3], radius: if small { 0.1 } else { 0.4 } }
            } else {
                Geometry::Box { half_extents: [0.4; 3] }
            };
            let to = |r: &mut Random| f64::from(r.signed()) * if n == 0 { 1.0 } else { 0.1 };
            let up = if small { 0.11 } else { 0.41 + 0.81 * f64::from(n) };
            let at = [at[0] + to(r), up, at[1] + to(r)];
            let id = ObjectId::from_u128((u128::from(r.next()) << 64) | u128::from(r.next()));
            let shape = ShapeDesc::new(shape).with_density(200.0);
            let mut d = BodyDesc::new(BodyKind::Dynamic, at).with_shape(shape);
            // Half the balls are swept, so that they hit what lies in their way within a step.
            d.bullet = ball && r.below(2) == 0;
            out.insert(id, d);
        }
    }
    out
}

fn image(k: &Keyframe) -> &GroupedImage {
    let Keyframe::Grouped(g) = k else { panic!("a grouped keyframe") };
    g
}

/// The bodies of `k` in chains: with `boxes`, everything whose boxes meet, each widened by how far it can meet something
/// (`paths`, in metres, for the swept ones); else the groups.
fn clusters(k: &Keyframe, boxes: bool, paths: &BTreeMap<ObjectId, f32>) -> Vec<BTreeSet<ObjectId>> {
    let mut parts: Vec<BTreeSet<ObjectId>> =
        image(k).groups.values().map(|g| g.members.iter().copied().collect()).collect();
    if !boxes {
        return parts;
    }
    let of: BTreeMap<ObjectId, usize> =
        parts.iter().enumerate().flat_map(|(i, p)| p.iter().map(move |&m| (m, i))).collect();
    let mut up: Vec<usize> = (0..parts.len()).collect();
    fn top(up: &mut [usize], mut i: usize) -> usize {
        while up[i] != i {
            up[i] = up[up[i]];
            i = up[i];
        }
        i
    }
    let mut all = k.shape_tree_boxes().unwrap();
    for (m, _, b) in &mut all {
        let by = paths.get(m).copied().unwrap_or(0.0);
        (b.lower, b.upper) = (b.lower.map(|x| x - by), b.upper.map(|x| x + by));
    }
    all.sort_by(|a, b| a.2.lower[0].total_cmp(&b.2.lower[0]));
    for (i, (a, _, x)) in all.iter().enumerate() {
        for (b, _, y) in all[i + 1..].iter().take_while(|(_, _, y)| y.lower[0] <= x.upper[0]) {
            if x.overlaps(y) {
                let (a, b) = (top(&mut up, of[a]), top(&mut up, of[b]));
                up[a.max(b)] = a.min(b);
            }
        }
    }
    for i in (0..parts.len()).rev() {
        let t = top(&mut up, i);
        if t != i {
            let part = std::mem::take(&mut parts[i]);
            parts[t].extend(part);
        }
    }
    parts.retain(|p| !p.is_empty());
    parts
}

/// The machine that has everything, with every push at its frame.
struct Whole {
    pw: PhysicsWorld,
    states: Vec<Keyframe>,
    chains: Vec<Vec<BTreeSet<ObjectId>>>,
    /// The bodies in the player's range at each frame.
    near: Vec<BTreeSet<ObjectId>>,
}

#[derive(Default, Debug)]
struct Counts {
    /// Bodies the far machine had stepped itself and that were compared, and those that differed.
    compared: usize,
    wrong: usize,
    loads: usize,
    /// Loads of an older state, stepped alone up to the present.
    older: usize,
    drops: usize,
    rollbacks: usize,
    most_held: usize,
    /// Contacts that pushed in the very step that made them, of a body in range with one outside its group: what a machine
    /// that holds groups alone gets wrong.
    met: usize,
    /// A checksum of every compared state, equal on every system.
    bits: u64,
}

struct Part<'a> {
    pw: PhysicsWorld,
    /// Its state before the first frame, so that every later one is saved by groups.
    empty: Keyframe,
    states: BTreeMap<usize, Keyframe>,
    how: How,
    late: &'a [Late],
    made_of: &'a BTreeMap<ObjectId, BodyDesc>,
    counts: Counts,
}

fn push_all<'a>(pw: &mut PhysicsWorld, pushes: impl Iterator<Item = &'a Late>) {
    for p in pushes {
        if pw.has_body(p.on) {
            pw.push(p.on, p.push).unwrap();
        }
    }
}

impl Part<'_> {
    /// Makes this machine hold what it must at the start of frame `f`, by the whole one's states (`now` is the present:
    /// `f` lies before it in a rollback). What it holds already stays as it computed it.
    fn load(&mut self, whole: &Whole, r: &mut Random, f: usize, now: usize) {
        let near = |t: usize| &whole.near[t];
        let narrow;
        let chains = match self.how {
            How::WithoutNeighbours | How::WithoutPaths => {
                narrow = clusters(&whole.states[f], self.how == How::WithoutPaths, &BTreeMap::new());
                &narrow
            }
            _ => &whole.chains[f],
        };
        let need: Vec<&BTreeSet<ObjectId>> = chains.iter().filter(|c| !c.is_disjoint(near(f))).collect();
        let mut wanted: BTreeSet<ObjectId> = need.iter().flat_map(|c| c.iter().copied()).collect();
        if self.how == How::WithoutDropped && f < now {
            // What is held at the present is all that goes back.
            let held: BTreeSet<ObjectId> =
                whole.chains[now].iter().filter(|c| !c.is_disjoint(near(now))).flatten().copied().collect();
            wanted.retain(|m| held.contains(m));
        }
        let held: BTreeSet<ObjectId> = self.pw.objects().filter(|o| o.to_u128() > 5).collect();
        let gone: Vec<ObjectId> = held.difference(&wanted).copied().collect();
        self.counts.drops += gone.len();
        self.pw.remove_group(&gone).unwrap();
        for c in need.into_iter().filter(|c| c.iter().any(|m| wanted.contains(m) && !held.contains(m))) {
            // A chain that comes whole: those of its members that are here already come anew with it.
            let here: Vec<ObjectId> = c.iter().copied().filter(|&m| self.pw.has_body(m)).collect();
            self.pw.remove_group(&here).unwrap();
            self.counts.loads += c.len();
            self.bring(whole, r, c, f);
            let left_out: Vec<ObjectId> = c.difference(&wanted).copied().collect();
            self.pw.remove_group(&left_out).unwrap();
        }
        self.counts.most_held = self.counts.most_held.max(self.pw.body_count() - 5);
    }

    /// Puts the chain `c` in as it is at the start of frame `f`: taken from an older state and stepped here alone, where
    /// nothing met it since, else as the whole machine has it.
    fn bring(&mut self, whole: &Whole, r: &mut Random, c: &BTreeSet<ObjectId>, f: usize) {
        if self.how == How::WithoutForces {
            for &m in c {
                let from = image(&whole.states[f]);
                // Its pose and speeds, through a world of its own.
                let mut one = ground();
                let g = from.group_of(m).unwrap();
                one.insert_group_into_fresh(g.group()).unwrap();
                let (pose, (v, w)) = (one.pose(m).unwrap(), one.velocity(m).unwrap());
                let mut d = self.made_of[&m].clone().with_rotation(pose.rotation).with_velocity(v, w);
                d.position = pose.position;
                self.pw.add_body(m, &d).unwrap();
            }
            return;
        }
        let wish = f.saturating_sub(r.below(LATE) as usize);
        let alone = (wish..=f).rev().take_while(|&t| whole.chains[t].contains(c)).last().unwrap_or(f);
        let groups = |t: usize| {
            let from = image(&whole.states[t]);
            let mut of: BTreeMap<ObjectId, _> = BTreeMap::new();
            for &m in c {
                let g = from.group_of(m).unwrap();
                of.entry(g.members[0]).or_insert_with(|| g.group().clone());
            }
            of.into_values()
        };
        if alone == f {
            groups(f).for_each(|g| self.pw.insert_group(&g).unwrap());
            return;
        }
        self.counts.older += c.len();
        let mut own = ground();
        for (n, g) in groups(alone).enumerate() {
            let put = if n == 0 { own.insert_group_into_fresh(&g) } else { own.insert_group(&g) };
            put.unwrap();
        }
        for t in alone..f {
            push_all(&mut own, self.late.iter().filter(|p| p.at == t));
            own.step(DT).unwrap();
        }
        let mut left = c.clone();
        while let Some(&m) = left.first() {
            let members = own.group_of(&[m], false).unwrap().0;
            self.pw.insert_group(&own.save_group(&members).unwrap()).unwrap();
            members.iter().for_each(|m| assert!(left.remove(m), "its chain stayed whole"));
        }
    }

    /// Frame `f` as known at `now`.
    fn frame(&mut self, whole: &Whole, r: &mut Random, f: usize, now: usize) {
        self.load(whole, r, f, now);
        let before = f.checked_sub(1).and_then(|b| self.states.get(&b)).unwrap_or(&self.empty);
        let state = self.pw.save_keyframe(Some(before), 0.0).unwrap().0;
        self.states.insert(f, state);
        push_all(&mut self.pw, self.late.iter().filter(|p| p.at == f && p.heard <= now));
        self.pw.step(DT).unwrap();
    }
}

/// For finding why: what is around `m` in `pw`, and what its swept pass did in the last step.
fn tell(
    name: &str,
    pw: &PhysicsWorld,
    m: ObjectId,
    made_of: &BTreeMap<ObjectId, BodyDesc>,
    known: &dyn Fn(ObjectId) -> bool,
) {
    let at = |m| pw.pose(m).unwrap().position;
    let fast = |m| pw.velocity(m).unwrap().0.iter().map(|x| x * x).sum::<f32>().sqrt();
    let size = |m: ObjectId| match made_of[&m].shapes[0].geometry {
        Geometry::Sphere { radius, .. } => radius,
        _ => -0.4,
    };
    let mut near: Vec<(f64, ObjectId)> = (pw.objects().filter(|o| o.to_u128() > 5 && *o != m))
        .map(|o| ((0..3).map(|k| (at(o)[k] - at(m)[k]).powi(2)).sum::<f64>().sqrt(), o))
        .collect();
    near.sort_by(|a, b| a.0.total_cmp(&b.0));
    let fastest = pw.objects().filter(|o| o.to_u128() > 5).map(fast).fold(0.0, f32::max);
    println!(
        "    {name}: at {:?}, {:.2} m/s, size {}, swept {}, fastest anywhere {fastest:.1}; {:?}",
        at(m),
        fast(m),
        size(m),
        made_of[&m].bullet,
        pw.raw().swept_counters
    );
    for (d, o) in near.iter().take(4) {
        println!(
            "      {d:.2} m away: size {}, swept {}, {:.2} m/s, known {}",
            size(*o),
            made_of[o].bullet,
            fast(*o),
            known(*o)
        );
    }
}

/// [`Counts::met`] in the step just made, from frame `f`.
fn met(whole: &Whole, f: usize) -> usize {
    use box3d_rust::contact::contact_flags::TOUCHING;
    let from = image(&whole.states[f]);
    let name: BTreeMap<i32, ObjectId> =
        whole.pw.objects().map(|m| (whole.pw.body_id(m).unwrap().index1 - 1, m)).collect();
    let new = |a: ObjectId, b: ObjectId| {
        a.to_u128() > 5
            && b.to_u128() > 5
            && (whole.near[f].contains(&a) || whole.near[f].contains(&b))
            && !from.group_of(a).unwrap().members.contains(&b)
    };
    (whole.pw.raw().contacts.iter())
        .filter(|c| c.contact_id >= 0 && c.flags & TOUCHING != 0)
        .filter(|c| {
            c.manifolds.iter().any(|m| m.points[..m.point_count as usize].iter().any(|p| p.total_normal_impulse > 0.0))
        })
        .filter(|c| new(name[&c.edges[0].body_id], name[&c.edges[1].body_id]))
        .count()
}

fn run(seed: u64, how: How, frames: usize, fast: bool) -> Counts {
    let mut told = std::env::var("LOADING_WHY").is_err();
    let mut r = Random(seed);
    let made_of = field(&mut r, fast);
    let ids: Vec<ObjectId> = made_of.keys().copied().collect();
    // Pushes in the first 40 of every 60 frames; all are heard before the next ones begin.
    let mut late = Vec::new();
    for at in (0..frames).filter(|f| f % 60 < 40) {
        for _ in 0..r.below(4) {
            let on = ids[r.below(ids.len() as u32) as usize];
            // One in four sends its body off at up to 30 m/s: faster than a box's margin a step, so it can be in another
            // body's place before the two have a contact.
            let hard = if r.below(4) == 0 { 6.0 } else { 1.0 };
            let j = [r.signed() * 500.0 * hard, r.signed() * 300.0 + 200.0, r.signed() * 500.0 * hard];
            // In a fast world everything pushed goes at 10 to 50 m/s, whatever it weighs.
            let j = if fast {
                let mass = if matches!(made_of[&on].shapes[0].geometry, Geometry::Box { .. }) {
                    102.4
                } else {
                    ball_mass(&made_of[&on])
                };
                let (turn, speed) = (r.signed() * std::f32::consts::PI, 30.0 + 20.0 * r.signed());
                let (sin, cos) = pe_core::dmath::sin_cos(turn);
                [cos * speed * mass, 0.0, sin * speed * mass]
            } else {
                j
            };
            late.push(Late { at, heard: at + r.below(LATE + 1) as usize, on, push: Push::Impulse(j) });
        }
    }
    let build = || {
        let mut pw = ground();
        made_of.iter().for_each(|(&id, d)| pw.add_body(id, d).unwrap());
        pw
    };
    let mut whole = Whole { pw: build(), states: Vec::new(), chains: Vec::new(), near: Vec::new() };
    let mut pw = ground();
    let empty = pw.save_keyframe(None, 0.0).unwrap().0;
    let mut part =
        Part { pw, empty, states: BTreeMap::new(), how, late: &late, made_of: &made_of, counts: Counts::default() };
    let first = whole.pw.save_keyframe(None, 0.0).unwrap().0;
    for f in 0..frames {
        // The whole machine's state at the start of the frame, and what the player, on a circle, has in range.
        let k = whole.pw.save_keyframe(Some(whole.states.last().unwrap_or(&first)), 0.0).unwrap().0;
        let (sin, cos) = pe_core::dmath::sin_cos(f as f32 * 0.012);
        let player = [10.0 * cos as f64, 10.0 * sin as f64];
        let near = |id: &&ObjectId| {
            let p = whole.pw.pose(**id).unwrap().position;
            (p[0] - player[0]).powi(2) + (p[2] - player[1]).powi(2) < RANGE * RANGE
        };
        whole.near.push(ids.iter().filter(near).copied().collect());
        // How far a swept body can meet something in this step: its own way and the farthest anything else goes, with this
        // frame's pushes.
        let mut speed: BTreeMap<ObjectId, f32> = BTreeMap::new();
        for &m in &ids {
            let mut v = whole.pw.velocity(m).unwrap().0;
            for p in late.iter().filter(|p| p.at == f && p.on == m) {
                let Push::Impulse(j) = p.push else { continue };
                let mass = whole.pw.mass(m).unwrap();
                v = std::array::from_fn(|k| v[k] + j[k] / mass);
            }
            speed.insert(m, v.iter().map(|x| x * x).sum::<f32>().sqrt());
        }
        let fastest = speed.values().copied().fold(0.0, f32::max);
        let paths = (speed.iter().filter(|(m, _)| made_of[*m].bullet))
            .map(|(&m, &v)| (m, (v + fastest) * DT * 1.1 + 0.05))
            .collect();
        whole.chains.push(clusters(&k, true, &paths));
        whole.states.push(k);

        // Pushes heard now go back to the earliest of their frames.
        let back = late.iter().filter(|p| p.heard == f && p.at < f).map(|p| p.at).min();
        if let Some(g) = back {
            part.pw.restore_keyframe(&part.states[&g]).unwrap();
            part.counts.rollbacks += 1;
            for t in g..f {
                part.frame(&whole, &mut r, t, f);
            }
        }
        // Everything stamped so far is known: what it holds and stepped itself is the whole world's, bit for bit.
        if late.iter().all(|p| p.at >= f || p.heard <= f) {
            let must: BTreeSet<ObjectId> =
                whole.chains[f].iter().filter(|c| !c.is_disjoint(&whole.near[f])).flatten().copied().collect();
            let own: Vec<ObjectId> = must.into_iter().filter(|&m| part.pw.has_body(m)).collect();
            for &m in &own {
                let (p, q, v, w, _) = bits(&part.pw, m);
                let words =
                    p.into_iter().chain([q[0], q[1], q[2], q[3], v[0], v[1], v[2], w[0], w[1], w[2]].map(u64::from));
                part.counts.bits =
                    words.fold(part.counts.bits, |h, x| (h.rotate_left(5) ^ x).wrapping_mul(0x517c_c1b7_2722_0a95));
            }
            part.counts.compared += own.len();
            if let Some(&m) = own.iter().find(|&&m| bits(&part.pw, m) != bits(&whole.pw, m)).filter(|_| !told) {
                told = true;
                println!(
                    "  why, seed {seed}: frame {f}, first of {} wrong",
                    own.iter().filter(|&&m| bits(&part.pw, m) != bits(&whole.pw, m)).count()
                );
                let had = |o: ObjectId| part.pw.has_body(o);
                tell("whole", &whole.pw, m, &made_of, &had);
                tell("part", &part.pw, m, &made_of, &had);
                let ends = |pw: &PhysicsWorld| pw.pose(m).unwrap().position;
                println!(
                    "    apart by {:?}",
                    std::array::from_fn::<f64, 3, _>(|k| ends(&whole.pw)[k] - ends(&part.pw)[k])
                );
                println!(
                    "    its chain a frame before: {:?} bodies",
                    whole.chains[f - 1].iter().find(|c| c.contains(&m)).map(|c| c.len())
                );
            }
            part.counts.wrong += own.iter().filter(|&&m| bits(&part.pw, m) != bits(&whole.pw, m)).count();
        }
        part.frame(&whole, &mut r, f, f);
        push_all(&mut whole.pw, late.iter().filter(|p| p.at == f));
        whole.pw.step(DT).unwrap();
        part.counts.met += met(&whole, f);
        if f >= KEPT {
            part.states.remove(&(f - KEPT));
        }
    }
    part.counts
}

#[test]
fn a_machine_that_loads_only_what_is_near_computes_what_one_with_everything_does() {
    let worlds = [(0, false, 300), (1, false, 300), (2, false, 300), (3, true, 300), (4, true, 300)];
    // These two found the swept pass' fault: a body stopped on a floor had all others on it swept again.
    for (seed, fast, frames) in worlds.into_iter().chain([(202, true, 600), (210, true, 600)]) {
        let c = run(seed, How::Right, frames, fast);
        println!("seed {seed}, fast {fast}: {c:?}");
        assert_eq!(c.wrong, 0, "seed {seed}: {c:?}");
        // The test did what it says.
        assert!(c.compared > 1_500 && c.loads > 200 && c.older > 50 && c.drops > 100 && c.rollbacks > 50, "{c:?}");
        assert!(!fast || c.met > 5, "the dangerous case came up: {c:?}");
    }
}

/// Each way to break the rule is found, so the test above has teeth.
#[test]
fn what_is_left_out_is_found() {
    for how in [How::WithoutForces, How::WithoutNeighbours, How::WithoutPaths, How::WithoutDropped] {
        let mut wrong = 0;
        for (seed, fast) in [(0, false), (1, false), (3, true), (4, true)] {
            let c = run(seed, how, 300, fast);
            println!("{how:?}, seed {seed}, fast {fast}: {c:?}");
            wrong += c.wrong;
        }
        assert!(wrong > 0, "{how:?} went unnoticed");
    }
}

/// A body's state, bit for bit, whether it is awake, and how long it has rested.
type Bits = ([u64; 3], [u32; 4], [u32; 3], [u32; 3], (bool, u32));
fn bits(pw: &PhysicsWorld, m: ObjectId) -> Bits {
    let (p, v) = (pw.pose(m).unwrap(), pw.velocity(m).unwrap());
    let f = |x: [f32; 3]| x.map(f32::to_bits);
    let rested = pw.raw().bodies[(pw.body_id(m).unwrap().index1 - 1) as usize].sleep_time;
    (
        p.position.map(f64::to_bits),
        p.rotation.map(f32::to_bits),
        f(v.0),
        f(v.1),
        (pw.is_awake(m).unwrap(), rested.to_bits()),
    )
}

/// What joins two bodies, so that what happens to one may reach the other in a step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Join {
    /// Touching contacts and joints.
    Touching,
    /// Those, and being in one island: bodies that no longer touch stay in one until it is split, and fall asleep and wake
    /// together until then.
    Islands,
    /// Every contact, touching or not, joints and islands: a loaded group.
    Groups,
    /// That, and what a swept body met on its way in the step, which leaves no contact (the coupling log's reads).
    GroupsAndPaths,
    /// Touching, one island, and what a swept body met on its way: contacts that don't touch are left out.
    IslandsAndPaths,
}

/// `from` and everything joined to it in `pw` by `join`, directly.
fn joined(pw: &PhysicsWorld, from: &BTreeSet<ObjectId>, join: Join) -> BTreeSet<ObjectId> {
    let seeds: Vec<ObjectId> = from.iter().copied().collect();
    let mut out: BTreeSet<ObjectId> = pw
        .group_of(&seeds, matches!(join, Join::Touching | Join::Islands | Join::IslandsAndPaths))
        .unwrap()
        .0
        .into_iter()
        .collect();
    if matches!(join, Join::Islands | Join::IslandsAndPaths) {
        let world = pw.raw();
        let of = |m: ObjectId| world.bodies[(pw.body_id(m).unwrap().index1 - 1) as usize].island_id;
        let islands: BTreeSet<i32> = out.iter().map(|&m| of(m)).filter(|&i| i >= 0).collect();
        out.extend(pw.objects().filter(|&m| m.to_u128() > 5 && islands.contains(&of(m))).collect::<Vec<_>>());
    }
    out
}

/// When it is asked what a body is joined to: before each step, after it, or both.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum When {
    Before,
    After,
    Both,
}

/// What [`reach`] found.
#[derive(Clone, Copy, Debug, Default)]
struct Reached {
    /// Body-frames that came out differently, those the rule names, and those that differ without being named.
    differ: usize,
    named: usize,
    missed: usize,
    /// Of the bodies ever missed: those of which their rest (awake, and how long still) differed before their motion did,
    /// and those whose motion differed first or at once.
    rest_first: usize,
    motion_first: usize,
}

/// Two worlds that differ in one push at frame 60, both with the same other pushes, for `frames` more. What the push may have
/// reached: the pushed body, and everything joined to it in either world by `join`, asked at `when`, step by step.
fn reach(seed: u64, frames: usize, join: Join, when: When) -> Reached {
    let mut r = Random(seed);
    let fast = seed % 3 == 2;
    let made_of = field(&mut r, fast);
    let ids: Vec<ObjectId> = made_of.keys().copied().collect();
    let mut worlds: Vec<PhysicsWorld> = (0..2)
        .map(|_| {
            let mut pw = ground();
            made_of.iter().for_each(|(&id, d)| pw.add_body(id, d).unwrap());
            // For what swept bodies meet; it changes nothing.
            pw.set_couplings(true);
            pw
        })
        .collect();
    let mut reached = BTreeSet::new();
    let mut out = Reached::default();
    // Each body's first difference, and whether it was in its rest alone; and the bodies missed.
    let (mut first, mut missed): (BTreeMap<ObjectId, bool>, BTreeSet<ObjectId>) = Default::default();
    let grow = |worlds: &[PhysicsWorld], met: &[(ObjectId, ObjectId)], reached: &mut BTreeSet<ObjectId>| {
        // To a fixpoint over both worlds.
        while !reached.is_empty() {
            let before = reached.len();
            for w in worlds {
                let more = joined(w, reached, join);
                reached.extend(more);
            }
            for &(a, b) in met {
                if reached.contains(&a) || reached.contains(&b) {
                    reached.extend([a, b]);
                }
            }
            if reached.len() == before {
                break;
            }
        }
    };
    for f in 0..60 + frames {
        for _ in 0..r.below(3) {
            let on = ids[r.below(ids.len() as u32) as usize];
            let mass = worlds[0].mass(on).unwrap();
            // Up to 15 m/s sideways, 50 in a fast world.
            let v = if fast { 50.0 } else { 15.0 };
            let j = [r.signed() * v * mass, (r.signed() * 3.0 + 2.0) * mass, r.signed() * v * mass];
            worlds.iter_mut().for_each(|w| w.push(on, Push::Impulse(j)).unwrap());
        }
        if f == 60 {
            let on = ids[r.below(ids.len() as u32) as usize];
            let mass = worlds[0].mass(on).unwrap();
            worlds[0].push(on, Push::Impulse([9.0 * mass, 3.0 * mass, 7.0 * mass])).unwrap();
            reached.insert(on);
        }
        if when != When::After {
            grow(&worlds, &[], &mut reached);
        }
        worlds.iter_mut().for_each(|w| w.step(DT).unwrap());
        let mut met: Vec<_> = worlds.iter_mut().flat_map(|w| w.couplings_changed().read).collect();
        if !matches!(join, Join::GroupsAndPaths | Join::IslandsAndPaths) {
            met.clear();
        }
        if when != When::Before {
            grow(&worlds, &met, &mut reached);
        }
        for &m in &ids {
            let (a, b) = (bits(&worlds[0], m), bits(&worlds[1], m));
            out.named += usize::from(reached.contains(&m));
            if a != b {
                out.differ += 1;
                first.entry(m).or_insert((a.0, a.1, a.2, a.3) == (b.0, b.1, b.2, b.3));
                if !reached.contains(&m) {
                    if out.missed == 0 && std::env::var("LOADING_WHY").is_ok() {
                        println!("  why, seed {seed}, {join:?} {when:?}: frame {f}, first missed");
                        let known = |o: ObjectId| reached.contains(&o);
                        tell("pushed", &worlds[0], m, &made_of, &known);
                        tell("not pushed", &worlds[1], m, &made_of, &known);
                        println!("    met on their way: {}", met.len());
                    }
                    out.missed += 1;
                    missed.insert(m);
                }
            }
        }
    }
    out.rest_first = missed.iter().filter(|m| first[*m]).count();
    out.motion_first = missed.len() - out.rest_first;
    out
}

/// For settling by place (regions, D9): whatever a push changes is joined to it, step by step, in the world with it or the
/// one without, by touching, one island, or a swept body's hit on its way. So a list of whom a place waits for can follow
/// those.
#[test]
fn a_push_reaches_nothing_but_what_is_joined_to_it() {
    let all = reach_of_twelve(Join::IslandsAndPaths, When::Both);
    println!("{all:?}");
    assert_eq!(all.missed, 0, "changed without being joined to the push");
}

fn reach_of_twelve(join: Join, when: When) -> Reached {
    let mut all = Reached::default();
    for seed in 0..12 {
        let one = reach(seed, 120, join, when);
        all.differ += one.differ;
        all.named += one.named;
        all.missed += one.missed;
        all.rest_first += one.rest_first;
        all.motion_first += one.motion_first;
    }
    assert!(all.differ > 1_000, "the push changed something");
    all
}

/// What each rule misses. Checks nothing.
#[test]
#[ignore = "a table, release only"]
fn how_much_each_rule_misses() {
    println!("joined by | asked | differ | named | missed | bodies missed: rest differed first, motion first");
    for (join, when) in [
        (Join::Touching, When::After),
        (Join::Touching, When::Both),
        (Join::Islands, When::After),
        (Join::Islands, When::Both),
        (Join::IslandsAndPaths, When::After),
        (Join::IslandsAndPaths, When::Both),
        (Join::Groups, When::Before),
        (Join::Groups, When::After),
        (Join::Groups, When::Both),
        (Join::GroupsAndPaths, When::After),
        (Join::GroupsAndPaths, When::Both),
    ] {
        let all = reach_of_twelve(join, when);
        println!(
            "{join:?} | {when:?} | {} | {} | {} | {}, {}",
            all.differ, all.named, all.missed, all.rest_first, all.motion_first
        );
    }
}

/// What each rule joins: how many things wait together. Checks nothing.
#[test]
#[ignore = "a table, release only"]
fn how_much_each_rule_joins() {
    let cube = |at: [f64; 3]| {
        let shape = ShapeDesc::new(Geometry::Box { half_extents: [0.4; 3] }).with_density(200.0);
        BodyDesc::new(BodyKind::Dynamic, at).with_shape(shape)
    };
    let id = |n: u32| ObjectId::from_u128(1000 + u128::from(n));
    let mut r = Random(11);
    let heap: BTreeMap<ObjectId, BodyDesc> = (0..500u32)
        .map(|n| {
            let mut to = |k: u32| f64::from(k) * 0.9 + 0.15 * f64::from(r.signed());
            let (x, z) = (to(n % 5), to(n / 5 % 5));
            (id(n), cube([x, 0.5 + f64::from(n / 25), z]))
        })
        .collect();
    let gap = |g: f64| -> BTreeMap<ObjectId, BodyDesc> {
        let at = move |k: u32| f64::from(k) * (0.8 + g) - 10.0;
        (0..400u32).map(|n| (id(n), cube([at(n % 20), 0.4, at(n / 20)]))).collect()
    };
    let field = field(&mut Random(0), false);
    println!(
        "scene | joined by | at rest: groups, average, largest | one in ten pushed, 1 s: average, largest, mean over the bodies"
    );
    for (name, made_of) in [
        ("dropped heap of 500", heap),
        ("400 cubes, 4 cm apart", gap(0.04)),
        ("400 cubes, 12 cm apart", gap(0.12)),
        ("the field", field),
    ] {
        let mut pw = ground();
        made_of.iter().for_each(|(&m, d)| pw.add_body(m, d).unwrap());
        for _ in 0..1200 {
            pw.step(DT).unwrap();
        }
        let sizes = |pw: &PhysicsWorld, join: Join| -> Vec<usize> {
            let mut left: BTreeSet<ObjectId> = made_of.keys().copied().collect();
            let mut out = Vec::new();
            while let Some(&m) = left.first() {
                let mut g = BTreeSet::from([m]);
                loop {
                    let more = joined(pw, &g, join);
                    if more.len() == g.len() {
                        break;
                    }
                    g = more;
                }
                left.retain(|m| !g.contains(m));
                out.push(g.len());
            }
            out
        };
        let joins = [Join::Touching, Join::Islands, Join::Groups];
        let rest = joins.map(|j| sizes(&pw, j));
        let mut stirred: [Vec<usize>; 3] = Default::default();
        for f in 0..60u32 {
            for (_, &m) in made_of.keys().enumerate().filter(|(n, _)| *n as u32 % 100 == f % 10) {
                pw.push(m, Push::Impulse([60.0, 250.0, 30.0])).unwrap();
            }
            pw.step(DT).unwrap();
            for (s, j) in stirred.iter_mut().zip(joins) {
                s.extend(sizes(&pw, j));
            }
        }
        for ((join, rest), stirred) in joins.iter().zip(&rest).zip(&stirred) {
            let mean = |v: &[usize]| v.iter().sum::<usize>() as f64 / v.len() as f64;
            let of_a_body = stirred.iter().map(|&n| n * n).sum::<usize>() as f64 / stirred.iter().sum::<usize>() as f64;
            println!(
                "{name} | {join:?} | {}, {:.1}, {} | {:.1}, {}, {of_a_body:.1}",
                rest.len(),
                mean(rest),
                rest.iter().max().unwrap(),
                mean(stirred),
                stirred.iter().max().unwrap()
            );
        }
    }
}

/// The two worlds the search found, told in detail.
#[test]
#[ignore = "finding a cause"]
fn why() {
    // SAFETY: this test runs alone in its process.
    unsafe { std::env::set_var("LOADING_WHY", "1") };
    for frames in [300, 900] {
        println!("{:?}", run(117, How::Right, frames, true));
    }
    for join in [Join::GroupsAndPaths, Join::IslandsAndPaths] {
        println!("{join:?} {:?}", reach(128, 600, join, When::Both));
        // The twelve worlds of the test, then twelve more, all fast.
        for seed in (0..12).chain((60..96).step_by(3).map(|s| s + 2)) {
            println!("{join:?}, seed {seed}: {:?}", reach(seed, 120, join, When::Both));
        }
    }
    for seed in 200..240 {
        let c = run(seed, How::Right, 600, true);
        let d = reach(3 * seed + 2, 300, Join::GroupsAndPaths, When::Both);
        if c.wrong + d.missed > 0 {
            println!("seed {seed}: {c:?} {d:?}");
        }
    }
}

/// The tests above, then the search: `LOADING_SEEDS` worlds (default 40) of 900 frames.
#[test]
#[ignore = "a longer search, release only"]
fn a_long_search() {
    // Every part runs, whatever the ones before found.
    let parts: [fn(); 5] = [
        a_machine_that_loads_only_what_is_near_computes_what_one_with_everything_does,
        what_is_left_out_is_found,
        a_push_reaches_nothing_but_what_is_joined_to_it,
        how_much_each_rule_misses,
        how_much_each_rule_joins,
    ];
    let failed = parts.into_iter().filter(|part| std::panic::catch_unwind(part).is_err()).count();
    let seeds = std::env::var("LOADING_SEEDS").ok().and_then(|s| s.parse().ok()).unwrap_or(40u64);
    let (mut bad, mut compared, mut met) = (Vec::new(), 0, 0);
    // Forty worlds, then as many with fast things only. With the swept pass' fault put back, ten of the first and of the
    // second forty found it (103, 105, 113, 117, 123, 128, 129; 202, 210, 235).
    let mut missed = [0, 0];
    for (seed, frames, fast) in
        (100..100 + seeds).map(|s| (s, 900, s % 2 == 1)).chain((200..200 + seeds).map(|s| (s, 600, true)))
    {
        let c = run(seed, How::Right, frames, fast);
        let of = if fast { 3 * seed + 2 } else { seed };
        let m = [Join::GroupsAndPaths, Join::IslandsAndPaths].map(|j| reach(of, 300, j, When::Both).missed);
        missed = [missed[0] + m[0], missed[1] + m[1]];
        (compared, met) = (compared + c.compared, met + c.met);
        if c.wrong + m[0] + m[1] > 0 {
            println!("seed {seed}: missed by the group {}, by the island {}, {c:?}", m[0], m[1]);
            bad.push(seed);
        }
    }
    let one = [Join::GroupsAndPaths, Join::IslandsAndPaths].map(|j| reach(128, 600, j, When::Both).missed);
    println!("seed 128 of what a push reaches: {one:?} missed; all others: {missed:?}");
    assert_eq!(one, [0, 0]);
    println!("twice {seeds} worlds: {compared} body states compared, the dangerous case came up {met} times");
    assert!(bad.is_empty() && failed == 0, "seeds {bad:?}, {failed} of the parts");
}
