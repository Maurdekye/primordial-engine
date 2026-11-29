//! Re-solve step 4 groundwork (spike, not for main as is): can one group of bodies be replayed alone, bit for bit?
//!
//! Two piles, A and B, far apart in one world: no body of one can ever touch the other. If the fork's step were a
//! function of each group's own state, a change to B could never change A. These runs measure whether it does, and
//! when (route (b)'s question), and what A alone in its own world gives (route (a)'s model).
//!
//! Run: cargo test -p pe-physics --test resolve_groups -- --ignored --nocapture

mod common;

use std::collections::BTreeMap;
use std::time::Instant;

use common::{DT, splitmix64};
use pe_physics::{
    BodyDesc, BodyKind, Geometry, JointDesc, JointKey, ObjectId, PhysicsConfig, PhysicsWorld, Push, ShapeDesc,
};

const SIDE: usize = 6;
const LAYERS: usize = 3;
const PER_PILE: usize = SIDE * SIDE * LAYERS;
const FRAMES: u64 = 1800;

thread_local! {
    /// The prototype of E11(b)'s first step: contacts enter the constraint graph by shape pair.
    static CANONICAL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The rich scene: distance-joint chains in each pile's bottom layer, and every ninth body a bullet (swept) kicked
    /// at about 30 m/s every third kick.
    static RICH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Churn (RESOLVE_CHURN): at frame 300 B loses 20 bodies; at 310 A gains 20, dropped from above, which in a shared
/// world take the ids B's freed. Keyed (RESOLVE_KEYED): shapes are keyed by object id for the canonical order.
fn churn_on() -> bool {
    std::env::var("RESOLVE_CHURN").is_ok()
}

fn keyed() -> bool {
    std::env::var("RESOLVE_KEYED").is_ok()
}

fn churn(pw: &mut PhysicsWorld, f: u64, piles: &[usize]) {
    if !churn_on() {
        return;
    }
    if f == 300 && piles.contains(&1) {
        for n in 80..100 {
            pw.remove_body(oid(1, n)).unwrap();
        }
    }
    if f == 310 && piles.contains(&0) {
        for k in 0..20 {
            let mut d = body(0, k);
            d.position[1] += 6.0;
            pw.add_body(oid(0, 200 + k), &d).unwrap();
        }
        if keyed() {
            pw.set_canonical_keys();
        }
    }
}

fn rich() -> bool {
    RICH.with(|r| r.get())
}

/// The rich scene's joints: in each bottom-layer row, bodies 2k and 2k + 1 joined at 1.1 m (key: pile * 10000 + n).
fn chain(n: usize) -> bool {
    n < SIDE * SIDE && n.is_multiple_of(2) && n % SIDE < SIDE - 1
}

/// Object ids: pile A's n-th body is 1000 + n, pile B's is 2000 + n, the ground is 1.
fn oid(pile: usize, n: usize) -> ObjectId {
    ObjectId::from_u128(1000 * (pile as u128 + 1) + n as u128)
}

/// How the bodies are created: A then B, or interleaved (A0, B0, A1, B1, ...), as a shared room fills.
#[derive(Clone, Copy, Debug)]
enum Order {
    AFirst,
    Interleaved,
}

fn body(pile: usize, n: usize) -> BodyDesc {
    let (ix, rest) = (n % SIDE, n / SIDE);
    let (iz, layer) = (rest % SIDE, rest / SIDE);
    let centre = if pile == 0 { -200.0 } else { 200.0 };
    let jitter = (n as f32 * 0.618_034).fract() * 0.2 - 0.1;
    let position = [
        f64::from((ix as f32 - SIDE as f32 * 0.5) * 1.1 + jitter) + centre,
        f64::from(0.5 + layer as f32 * 1.2),
        f64::from((iz as f32 - SIDE as f32 * 0.5) * 1.1 - jitter),
    ];
    let geometry = match n % 3 {
        0 => Geometry::Box { half_extents: [0.4, 0.4, 0.4] },
        1 => Geometry::Sphere { center: [0.0; 3], radius: 0.45 },
        _ => Geometry::Capsule { center1: [-0.3, 0.0, 0.0], center2: [0.3, 0.0, 0.0], radius: 0.25 },
    };
    let mut desc = BodyDesc::new(BodyKind::Dynamic, position).with_shape(ShapeDesc::new(geometry).with_density(1.0));
    desc.bullet = rich() && n.is_multiple_of(9);
    desc
}

fn add_chain(pw: &mut PhysicsWorld, p: usize, n: usize) {
    if rich() && chain(n) {
        let d = JointDesc::Distance {
            a: oid(p, n),
            b: Some(oid(p, n + 1)),
            anchor_a: [0.0; 3],
            anchor_b: [0.0; 3],
            length: 1.1,
        };
        pw.add_joint(JointKey((p * 10000 + n) as u64), &d).unwrap();
    }
}

/// The world: the ground, then the piles in `order`; `piles` says which exist.
fn world(config: PhysicsConfig, order: Order, piles: &[usize]) -> PhysicsWorld {
    let mut pw = PhysicsWorld::new(config).unwrap();
    let ground = BodyDesc::new(BodyKind::Static, [0.0, -1.0, 0.0])
        .with_shape(ShapeDesc::new(Geometry::Box { half_extents: [400.0, 1.0, 100.0] }));
    pw.add_body(ObjectId::from_u128(1), &ground).unwrap();
    match order {
        Order::AFirst => {
            for &p in piles {
                for n in 0..PER_PILE {
                    pw.add_body(oid(p, n), &body(p, n)).unwrap();
                }
                for n in 0..PER_PILE {
                    add_chain(&mut pw, p, n);
                }
            }
        }
        Order::Interleaved => {
            for n in 0..PER_PILE {
                for &p in piles {
                    pw.add_body(oid(p, n), &body(p, n)).unwrap();
                }
            }
            for n in 0..PER_PILE {
                for &p in piles {
                    add_chain(&mut pw, p, n);
                }
            }
        }
    }
    pw
}

/// Pushes that keep both piles stirred: every 20 frames a body of each pile gets an upward kick (different bodies
/// and frames for A and B), so contacts begin and end, islands split and merge, and bodies sleep and wake.
fn pushes(pile: usize, frame: u64) -> Option<(ObjectId, [f32; 3])> {
    let phase = if pile == 0 { 0 } else { 7 };
    if frame < 30 || !(frame + phase).is_multiple_of(20) {
        return None;
    }
    let r = splitmix64(frame * 31 + pile as u64);
    if rich() && (frame / 20).is_multiple_of(3) {
        // A bullet, fast along x across its own pile (towards the world's middle from either side would be the other
        // pile; this is away from it).
        let n = 9 * ((r % (PER_PILE as u64 / 9)) as usize);
        let x = if pile == 0 { -15.0 } else { 15.0 };
        return Some((oid(pile, n), [x, 2.0, 0.0]));
    }
    let n = (r % PER_PILE as u64) as usize;
    let side = ((r >> 20) % 7) as f32 - 3.0;
    Some((oid(pile, n), [side, 7.0 + ((r >> 30) % 5) as f32, -side * 0.5]))
}

/// One run: per frame, A's per-body digests (by object id), and the time spent in `step`.
struct Run {
    a: Vec<BTreeMap<ObjectId, [u8; 32]>>,
    step_ns: u128,
    hidden: Vec<Hidden>,
}

fn run(config: PhysicsConfig, order: Order, piles: &[usize], extra: Option<(u64, ObjectId, [f32; 3])>) -> Run {
    let mut pw = world(config, order, piles);
    pw.raw_mut().canonical_contact_order = CANONICAL.with(|c| c.get());
    if keyed() {
        pw.set_canonical_keys();
    }
    let mut a = Vec::with_capacity(FRAMES as usize);
    let mut step_ns = 0;
    let mut hidden = Vec::with_capacity(FRAMES as usize);
    for f in 0..FRAMES {
        churn(&mut pw, f, piles);
        for &p in piles {
            if let Some((id, j)) = pushes(p, f).filter(|(id, _)| pw.has_body(*id)) {
                pw.push(id, Push::Impulse(j)).unwrap();
            }
        }
        if let Some((at, id, j)) = extra
            && at == f
        {
            pw.push(id, Push::Impulse(j)).unwrap();
        }
        let t = Instant::now();
        pw.step(DT).unwrap();
        step_ns += t.elapsed().as_nanos();
        let d = pw.body_digests().unwrap();
        a.push(d.into_iter().filter(|(id, _)| id.to_u128() / 1000 == 1).map(|(id, g)| (id, g.0)).collect());
        hidden.push(hidden_of(&pw));
    }
    Run { a, step_ns, hidden }
}

/// A's solver history after a step, in A's own terms (object ids, never Box3D ids), one entry per kind.
#[derive(Clone, PartialEq, Debug, Default)]
struct Hidden {
    /// Each touching contact of A (by its two objects and child), its colour.
    colour: BTreeMap<(u128, u128, i32), i32>,
    /// Per colour, A's contacts in the order the colour holds them.
    colour_order: Vec<Vec<(u128, u128, i32)>>,
    /// A's islands, each as its sorted objects.
    islands: Vec<Vec<u128>>,
    /// A's awake bodies.
    awake: Vec<u128>,
    /// The island chosen to split at the next step, if it is A's (by its smallest object), or 1 if it is B's.
    split: Option<u128>,
    /// A's bodies in the awake set's order.
    sim_order: Vec<u128>,
    /// The world's swept pass in this step (world-wide): pairs, iterations, holds, exhausted sub-steps.
    swept: (i32, i32, i32, i32),
    /// A's swept bodies.
    swept_a: Vec<u128>,
    /// Whether any contact (touching or not) joins a body of A and one of B: the piles aren't apart.
    cross: bool,
    /// The id-free digest of A's whole solver state (`group_digest`).
    group: u64,
}

/// An id-free digest of group A's solver state: every piece keyed by object ids and a shape's place on its body,
/// never by Box3D's pool ids or array slots. Per body: its sim (pose, velocities, previous pose, flags), sleep time
/// and awake set. Per contact with an A body, touching or not: its key, which shape is first, colour, flags,
/// manifolds and caches. Per A shape: its fat box in the tree and the tree's moved mark. A's islands as sets, with
/// their pending removals. Floats by their exact bits (Debug prints them round-trip exactly).
fn group_digest(w: &box3d_rust::world::World, by_index: &[u128]) -> u64 {
    group_digest_of(w, by_index, &|o| o / 1000 == 1)
}

/// The id-free digest of every dynamic body in the world (object ids from 1000).
fn world_digest(pw: &PhysicsWorld) -> u64 {
    let w = pw.raw();
    let obj = |body: i32| -> u128 {
        pw.objects().find(|&id| pw.body_id(id).is_some_and(|b| b.index1 - 1 == body)).map_or(0, |id| id.to_u128())
    };
    let by_index: Vec<u128> = (0..w.bodies.len() as i32).map(obj).collect();
    group_digest_of(w, &by_index, &|o| o >= 1000)
}

fn group_digest_of(w: &box3d_rust::world::World, by_index: &[u128], in_a: &dyn Fn(u128) -> bool) -> u64 {
    let parts = digest_parts(w, by_index, in_a);
    common::fnv_bytes(&parts.iter().flat_map(|(k, v)| k.iter().chain(v.as_bytes()).copied()).collect::<Vec<u8>>())
}

/// The id-free digest's parts, by key, for showing where two worlds differ.
fn world_parts(pw: &PhysicsWorld) -> Vec<(Vec<u8>, String)> {
    let w = pw.raw();
    let obj = |body: i32| -> u128 {
        pw.objects().find(|&id| pw.body_id(id).is_some_and(|b| b.index1 - 1 == body)).map_or(0, |id| id.to_u128())
    };
    let by_index: Vec<u128> = (0..w.bodies.len() as i32).map(obj).collect();
    digest_parts(w, &by_index, &|o| o >= 1000)
}

fn digest_parts(
    w: &box3d_rust::world::World,
    by_index: &[u128],
    in_a: &dyn Fn(u128) -> bool,
) -> Vec<(Vec<u8>, String)> {
    use box3d_rust::solver_set::AWAKE_SET;
    let shape_key = |s: i32| {
        let sh = &w.shapes[s as usize];
        let mut n = 0;
        let mut x = w.bodies[sh.body_id as usize].head_shape_id;
        while x != s {
            x = w.shapes[x as usize].next_shape_id;
            n += 1;
        }
        (by_index[sh.body_id as usize], n)
    };
    let mut parts: Vec<(Vec<u8>, String)> = Vec::new();
    for (b, body) in w.bodies.iter().enumerate() {
        if body.id == -1 || !in_a(by_index[b]) {
            continue;
        }
        let o = by_index[b];
        let set = &w.solver_sets[body.set_index as usize];
        let sim = set.body_sims.get(body.local_index as usize).copied();
        let state = (body.set_index == AWAKE_SET).then(|| set.body_states[body.local_index as usize]);
        parts.push((
            format!("b{o:040}").into_bytes(),
            format!(
                "{:?}",
                (
                    body.set_index == AWAKE_SET,
                    body.sleep_time,
                    body.sleep_threshold,
                    sim.map(|s| (s.transform, s.center, s.center0, s.rotation0, s.flags)),
                    state.map(|s| (s.linear_velocity, s.angular_velocity, s.delta_position, s.delta_rotation))
                )
            ),
        ));
        let mut shape = body.head_shape_id;
        while shape != -1 {
            let sh = &w.shapes[shape as usize];
            let tree = &w.broad_phase.trees[box3d_rust::broad_phase::proxy_type(sh.proxy_key) as usize];
            let id = box3d_rust::broad_phase::proxy_id(sh.proxy_key);
            parts.push((
                format!("s{:?}", shape_key(shape)).into_bytes(),
                format!("{:?}", (sh.aabb, tree.aabb(id), tree.is_proxy_moved(id))),
            ));
            shape = sh.next_shape_id;
        }
    }
    for c in w.contacts.iter().filter(|c| c.contact_id != -1) {
        let (ka, kb) = (shape_key(c.shape_id_a), shape_key(c.shape_id_b));
        if !in_a(ka.0) && !in_a(kb.0) {
            continue;
        }
        let first = ka <= kb;
        let key = if first { (ka, kb) } else { (kb, ka) };
        parts.push((
            format!("c{key:?}{}", c.child_index).into_bytes(),
            format!(
                "{:?}",
                (
                    first,
                    c.color_index,
                    c.flags,
                    &c.manifolds,
                    c.cached_rotation_a,
                    c.cached_rotation_b,
                    c.cached_relative_pose
                )
            ),
        ));
    }
    for j in w.joints.iter().filter(|j| j.joint_id != -1) {
        let (oa, ob) = (by_index[j.edges[0].body_id as usize], by_index[j.edges[1].body_id as usize]);
        if !in_a(oa) && !in_a(ob) {
            continue;
        }
        let sim = if j.set_index == AWAKE_SET {
            w.constraint_graph.colors[j.color_index as usize].joint_sims.get(j.local_index as usize)
        } else {
            w.solver_sets[j.set_index as usize].joint_sims.get(j.local_index as usize)
        };
        // A joint's solver indices into the awake set (index_a, index_b) are slots, rebuilt at each prepare: not state.
        let sim = sim.map(|s| {
            let mut u = s.union_;
            if let box3d_rust::joint::JointUnion::Distance(d) = &mut u {
                (d.index_a, d.index_b) = (0, 0);
            }
            format!("{:?}", (s.local_frame_a, s.local_frame_b, u))
        });
        parts.push((
            format!("j{oa:040}{ob:040}").into_bytes(),
            format!("{:?}", (j.color_index, j.set_index == AWAKE_SET, sim)),
        ));
    }
    for island in w.islands.iter().filter(|i| i.island_id != -1) {
        let mut members: Vec<u128> = island.bodies.iter().map(|&b| by_index[b as usize]).filter(|&o| in_a(o)).collect();
        if members.is_empty() {
            continue;
        }
        members.sort();
        parts.push((
            format!("i{:040}", members[0]).into_bytes(),
            format!("{:?}", (members, island.constraint_remove_count, island.set_index == AWAKE_SET)),
        ));
    }
    parts.sort();
    parts
}

fn hidden_of(pw: &PhysicsWorld) -> Hidden {
    use box3d_rust::solver_set::AWAKE_SET;
    let w = pw.raw();
    let obj = |body: i32| -> u128 {
        pw.objects().find(|&id| pw.body_id(id).is_some_and(|b| b.index1 - 1 == body)).map_or(0, |id| id.to_u128())
    };
    let by_index: Vec<u128> = (0..w.bodies.len() as i32).map(obj).collect();
    let in_a = |o: u128| o / 1000 == 1;
    let key = |c: &box3d_rust::contact::Contact| {
        let (x, y) = (by_index[c.edges[0].body_id as usize], by_index[c.edges[1].body_id as usize]);
        (x.min(y), x.max(y), c.child_index)
    };
    let mut h = Hidden::default();
    for c in w.contacts.iter().filter(|c| c.contact_id != -1 && c.color_index != -1) {
        let k = key(c);
        if in_a(k.0) || in_a(k.1) {
            h.colour.insert(k, c.color_index);
        }
    }
    h.cross = w.contacts.iter().filter(|c| c.contact_id != -1).any(|c| {
        let (x, y) = (by_index[c.edges[0].body_id as usize] / 1000, by_index[c.edges[1].body_id as usize] / 1000);
        (x == 1 && y == 2) || (x == 2 && y == 1)
    });
    for colour in &w.constraint_graph.colors {
        let ids = colour.convex_contacts.iter().copied().chain(colour.contacts.iter().map(|s| s.contact_id));
        h.colour_order.push(ids.map(|id| key(&w.contacts[id as usize])).filter(|k| in_a(k.0) || in_a(k.1)).collect());
    }
    for island in w.islands.iter().filter(|i| i.island_id != -1) {
        let mut members: Vec<u128> = island.bodies.iter().map(|&b| by_index[b as usize]).filter(|&o| in_a(o)).collect();
        if !members.is_empty() {
            members.sort();
            h.islands.push(members);
        }
    }
    h.islands.sort();
    h.awake = (0..w.bodies.len())
        .filter(|&b| w.bodies[b].set_index == AWAKE_SET && in_a(by_index[b]))
        .map(|b| by_index[b])
        .collect();
    h.awake.sort();
    if w.split_island_id != -1 {
        let i = &w.islands[w.split_island_id as usize];
        let m = i.bodies.iter().map(|&b| by_index[b as usize]).min().unwrap_or(0);
        h.split = Some(if in_a(m) { m } else { 1 });
    }
    h.group = group_digest(w, &by_index);
    let awake = &w.solver_sets[AWAKE_SET as usize];
    let sc = w.swept_counters;
    h.swept = (sc.pairs, sc.iterations, sc.holds, sc.exhausted);
    h.swept_a = w.swept_bodies.iter().map(|&b| by_index[b as usize]).filter(|&o| in_a(o)).collect();
    h.swept_a.sort();
    h.sim_order = awake.body_sims.iter().map(|s| by_index[s.body_id as usize]).filter(|&o| in_a(o)).collect();
    h
}

/// For each kind of hidden state, the first frame at which it differs between two runs.
fn first_hidden(x: &Run, y: &Run) -> Vec<(&'static str, Option<u64>)> {
    let first =
        |f: &dyn Fn(&Hidden, &Hidden) -> bool| (0..FRAMES).find(|&i| f(&x.hidden[i as usize], &y.hidden[i as usize]));
    vec![
        ("colour", first(&|p, q| p.colour != q.colour)),
        ("colour_order", first(&|p, q| p.colour_order != q.colour_order)),
        ("islands", first(&|p, q| p.islands != q.islands)),
        ("awake", first(&|p, q| p.awake != q.awake)),
        ("split", first(&|p, q| p.split != q.split)),
        ("sim_order", first(&|p, q| p.sim_order != q.sim_order)),
        ("swept_a", first(&|p, q| p.swept_a != q.swept_a)),
        ("group_digest", first(&|p, q| p.group != q.group)),
    ]
}

/// At the first frame A differs: which of A's bodies, which colours, and the swept pass on both sides.
fn at_first(x: &Run, y: &Run) -> String {
    let cross = |r: &Run| (0..FRAMES).find(|&f| r.hidden[f as usize].cross);
    let cross = format!("first A-B contact {:?} / {:?}; ", cross(x), cross(y));
    let Some(f) = (0..FRAMES).find(|&f| x.a[f as usize] != y.a[f as usize]) else { return cross + "A never differs" };
    let (p, q) = (&x.a[f as usize], &y.a[f as usize]);
    let bodies: Vec<u128> = p.iter().filter(|(id, g)| q.get(id) != Some(g)).map(|(id, _)| id.to_u128()).collect();
    let (hp, hq) = (&x.hidden[f as usize], &y.hidden[f as usize]);
    let colours: Vec<_> = hp
        .colour
        .iter()
        .filter(|(k, c)| hq.colour.get(k) != Some(c))
        .map(|(k, c)| (*k, *c, hq.colour.get(k).copied()))
        .chain(hq.colour.iter().filter(|(k, _)| !hp.colour.contains_key(k)).map(|(k, c)| (*k, -9, Some(*c))))
        .collect();
    let prev = |r: &Run| r.hidden[f as usize - 1].swept;
    cross
        + &format!(
            "frame {f}: bodies {bodies:?}; colours (key, here, there) {colours:?}; swept at f-1 {:?} vs {:?}, at f {:?} vs {:?}; swept A at f-1 {:?} vs {:?}",
            prev(x),
            prev(y),
            hp.swept,
            hq.swept,
            x.hidden[f as usize - 1].swept_a,
            y.hidden[f as usize - 1].swept_a
        )
}

/// The first frame at which A differs between two runs, and how many of A's bodies differ at the end.
fn compare(x: &Run, y: &Run) -> (Option<u64>, usize) {
    let first = (0..FRAMES).find(|&f| x.a[f as usize] != y.a[f as usize]);
    let last = (FRAMES - 1) as usize;
    let differing = x.a[last].iter().filter(|(id, g)| y.a[last].get(id) != Some(g)).count();
    (first, differing)
}

#[test]
fn a_distant_pile_cannot_spend_this_piles_sweep_budget() {
    RICH.with(|rich| rich.set(true));
    let mut config = PhysicsConfig::engine();
    config.swept_budget = 16;
    let mut full = with_rules(world(config, Order::Interleaved, &[0, 1]));
    let mut alone = with_rules(world(config, Order::Interleaved, &[0]));
    let pile_a = |pw: &PhysicsWorld| {
        pw.body_digests().unwrap().into_iter().filter(|(id, _)| id.to_u128() / 1000 == 1).collect::<Vec<_>>()
    };
    // The piles fall onto the same static ground. The old world budget holds A at frame 18 only when B is present.
    for frame in 0..30 {
        full.step(DT).unwrap();
        alone.step(DT).unwrap();
        assert!(pile_a(&full) == pile_a(&alone), "pile A diverged at frame {frame}");
    }
}

#[test]
fn overloaded_canonical_sweeps_match_across_workers_and_after_restore() {
    RICH.with(|rich| rich.set(true));
    let mut config = PhysicsConfig::engine();
    config.swept_budget = 1;
    let mut expected = Vec::new();
    for workers in [1, 4, 8] {
        let config = config.with_workers(workers);
        let mut full = with_rules(world(config, Order::Interleaved, &[0, 1]));
        let mut restored = None;
        let mut first_exhaustion = None;
        let mut exhausted_again = false;
        for frame in 0..40 {
            full.step(DT).unwrap();
            let exhausted = full.raw().swept_counters.exhausted;
            let state = (full.body_digests().unwrap(), exhausted);
            if workers == 1 {
                expected.push(state.clone());
            } else {
                assert_eq!(state, expected[frame], "{workers} workers at frame {frame}");
            }
            if let Some(replay) = &mut restored {
                let replay: &mut PhysicsWorld = replay;
                replay.step(DT).unwrap();
                assert_eq!(state, (replay.body_digests().unwrap(), replay.raw().swept_counters.exhausted));
                exhausted_again |= exhausted > 0;
            } else if exhausted > 0 {
                first_exhaustion = Some(frame);
                let image = full.save_transfer().unwrap();
                let hash = full.check_hash().unwrap();
                restored = Some(with_rules(PhysicsWorld::from_transfer(config, &image, &hash).unwrap()));
            }
        }
        assert!(first_exhaustion.is_some() && exhausted_again, "the scene must exhaust before and after restore");
        println!("RESULT canonical swept overload workers={workers} hash={:016x}", full.box3d_hash().unwrap());
    }
}

#[test]
#[ignore = "spike measurement; prints RESULT lines"]
fn a_far_group_s_change_and_what_it_does_to_this_group() {
    let mut config = PhysicsConfig::engine();
    // RESOLVE_BUDGET: a smaller swept budget, so it runs out.
    if let Ok(b) = std::env::var("RESOLVE_BUDGET") {
        config.swept_budget = b.parse().unwrap();
    }
    let rich = std::env::var("RESOLVE_RICH").is_ok();
    RICH.with(|c| c.set(rich));
    for (canonical, order) in
        [(false, Order::AFirst), (false, Order::Interleaved), (true, Order::AFirst), (true, Order::Interleaved)]
    {
        CANONICAL.with(|c| c.set(canonical));
        let order_name = format!(
            "{}{}{}{order:?}{}",
            if rich { "rich " } else { "" },
            if churn_on() { "churn " } else { "" },
            if keyed() { "keyed " } else { "" },
            if canonical { "+canonical" } else { "" }
        );
        let base = run(config, order, &[0, 1], None);
        // The control: the same run twice is equal.
        let again = run(config, order, &[0, 1], None);
        assert_eq!(compare(&base, &again), (None, 0), "{order:?}: a run is deterministic");
        // B, and only B, gets one more kick at frame 100.
        let kicked = run(config, order, &[0, 1], Some((100, oid(1, 50), [0.0, 9.0, 0.0])));
        let (first, n) = compare(&base, &kicked);
        println!(
            "RESULT {order_name}: one extra kick to pile B at frame 100: A first differs at {first:?}, {n}/{PER_PILE} of A differ at frame {}",
            FRAMES - 1
        );
        println!("RESULT {order_name}:   its hidden state first differs: {:?}", first_hidden(&base, &kicked));
        println!("RESULT {order_name}:   {}", at_first(&base, &kicked));
        // A alone in a world of its own (route (a)'s model) against A in the shared world.
        let alone = run(config, order, &[0], None);
        let (first, n) = compare(&base, &alone);
        println!(
            "RESULT {order_name}: A alone vs A beside B: first differs at {first:?}, {n}/{PER_PILE} differ at the end; step {:.3} ms alone, {:.3} ms both",
            alone.step_ns as f64 / 1e6 / FRAMES as f64,
            base.step_ns as f64 / 1e6 / FRAMES as f64
        );
        println!("RESULT {order_name}:   its hidden state first differs: {:?}", first_hidden(&base, &alone));
        println!("RESULT {order_name}:   {}", at_first(&base, &alone));
    }
}

/// Route (b)'s test: at frame `SPLIT` of the shared world, a copy made from its whole canonical transfer has B's bodies
/// removed and steps on with A alone, beside the shared world. Is A bit-equal to the full run? And what do A's step
/// and image cost alone, against the whole world's?
#[test]
#[ignore = "spike measurement; prints RESULT lines"]
fn a_group_split_off_mid_run_and_stepped_alone() {
    const SPLIT: u64 = 600;
    let rich = std::env::var("RESOLVE_RICH").is_ok();
    RICH.with(|c| c.set(rich));
    for canonical in [false, true] {
        for order in [Order::AFirst, Order::Interleaved] {
            let mut config = PhysicsConfig::engine();
            // RESOLVE_BUDGET: a smaller swept budget, so it runs out.
            if let Ok(b) = std::env::var("RESOLVE_BUDGET") {
                config.swept_budget = b.parse().unwrap();
            }
            let mut full = world(config, order, &[0, 1]);
            full.raw_mut().canonical_contact_order = canonical;
            if keyed() {
                full.set_canonical_keys();
            }
            let mut alone: Option<PhysicsWorld> = None;
            let (mut first, mut ns_full, mut ns_alone) = (None, 0u128, 0u128);
            let (mut image_full, mut image_alone) = (0usize, 0usize);
            for f in 0..FRAMES {
                churn(&mut full, f, &[0, 1]);
                if f == SPLIT {
                    let transfer = full.save_transfer().unwrap();
                    let mut a = PhysicsWorld::from_transfer(config, &transfer, &full.check_hash().unwrap()).unwrap();
                    a.raw_mut().canonical_contact_order = canonical;
                    if keyed() {
                        a.set_canonical_keys();
                    }
                    for n in 0..PER_PILE {
                        if a.has_body(oid(1, n)) {
                            a.remove_body(oid(1, n)).unwrap();
                        }
                    }
                    alone = Some(a);
                }
                for p in [0, 1] {
                    if let Some((id, j)) = pushes(p, f).filter(|(id, _)| full.has_body(*id)) {
                        full.push(id, Push::Impulse(j)).unwrap();
                        if let (0, Some(a)) = (p, alone.as_mut()) {
                            a.push(id, Push::Impulse(j)).unwrap();
                        }
                    }
                }
                let t = Instant::now();
                full.step(DT).unwrap();
                if f >= SPLIT {
                    ns_full += t.elapsed().as_nanos();
                }
                if let Some(a) = alone.as_mut() {
                    let t = Instant::now();
                    a.step(DT).unwrap();
                    ns_alone += t.elapsed().as_nanos();
                    let of_a = |w: &PhysicsWorld| -> Vec<(ObjectId, [u8; 32])> {
                        w.body_digests()
                            .unwrap()
                            .into_iter()
                            .filter(|(id, _)| id.to_u128() / 1000 == 1)
                            .map(|(id, g)| (id, g.0))
                            .collect()
                    };
                    if first.is_none() && of_a(&full) != of_a(a) {
                        first = Some(f);
                    }
                    if f == FRAMES - 1 {
                        image_full = full.save_image().unwrap().to_bytes().len();
                        image_alone = a.save_image().unwrap().to_bytes().len();
                    }
                }
            }
            let frames = (FRAMES - SPLIT) as f64;
            println!(
                "RESULT {}split at {SPLIT}, {order:?}{}: A alone first differs at {first:?}; step {:.3} ms alone vs {:.3} ms whole; image {image_alone} vs {image_full} bytes",
                if rich { "rich " } else { "" },
                if canonical { "+canonical" } else { "" },
                ns_alone as f64 / 1e6 / frames,
                ns_full as f64 / 1e6 / frames
            );
        }
    }
}

/// Clean timing (run alone, at normal priority, with the build slots closed): the rich scene with keys, both piles,
/// 1,800 frames, with the canonical rules off and on, interleaved over five rounds; and what a whole world's transfer
/// costs to save and rebuild against a world of A alone.
#[test]
#[ignore = "timing; run only in a clean window"]
fn timing_of_the_canonical_rules_and_of_images() {
    RICH.with(|c| c.set(true));
    let config = PhysicsConfig::engine();
    let mut per_step = [Vec::new(), Vec::new()];
    for round in 0..5 {
        for (k, canonical) in [false, true].into_iter().enumerate() {
            CANONICAL.with(|c| c.set(canonical));
            let mut pw = world(config, Order::AFirst, &[0, 1]);
            pw.raw_mut().canonical_contact_order = canonical;
            pw.set_canonical_keys();
            let mut ns = 0u128;
            for f in 0..FRAMES {
                for p in [0, 1] {
                    if let Some((id, j)) = pushes(p, f) {
                        pw.push(id, Push::Impulse(j)).unwrap();
                    }
                }
                let t = Instant::now();
                pw.step(DT).unwrap();
                ns += t.elapsed().as_nanos();
            }
            let ms = ns as f64 / 1e6 / FRAMES as f64;
            per_step[k].push(ms);
            println!("RESULT timing round {round}, canonical {canonical}: {ms:.4} ms per step");
        }
    }
    for (k, name) in ["plain", "canonical"].iter().enumerate() {
        let mut v = per_step[k].clone();
        v.sort_by(f64::total_cmp);
        println!("RESULT timing {name}: min {:.4}, median {:.4}, max {:.4} ms per step", v[0], v[2], v[4]);
    }
    // Images: the whole world's transfer against a world of A alone, at frame 600 of the same run.
    for piles in [&[0usize, 1][..], &[0][..]] {
        let mut pw = world(config, Order::AFirst, piles);
        pw.raw_mut().canonical_contact_order = true;
        pw.set_canonical_keys();
        for f in 0..600 {
            for &p in piles {
                if let Some((id, j)) = pushes(p, f) {
                    pw.push(id, Push::Impulse(j)).unwrap();
                }
            }
            pw.step(DT).unwrap();
        }
        let (mut save, mut build, mut image) = (u128::MAX, u128::MAX, 0);
        for _ in 0..20 {
            let t = Instant::now();
            let transfer = pw.save_transfer().unwrap();
            save = save.min(t.elapsed().as_nanos());
            let check = pw.check_hash().unwrap();
            let t = Instant::now();
            let w = PhysicsWorld::from_transfer(config, &transfer, &check).unwrap();
            build = build.min(t.elapsed().as_nanos());
            image = transfer.to_bytes().len();
            drop(w);
        }
        println!(
            "RESULT image, piles {piles:?}: transfer {image} bytes, save {:.3} ms, rebuild {:.3} ms (min of 20)",
            save as f64 / 1e6,
            build as f64 / 1e6
        );
    }
}

fn digests(pw: &PhysicsWorld) -> Vec<(ObjectId, [u8; 32])> {
    pw.body_digests().unwrap().into_iter().map(|(id, g)| (id, g.0)).collect()
}

fn with_rules(mut pw: PhysicsWorld) -> PhysicsWorld {
    pw.raw_mut().canonical_contact_order = true;
    pw.set_canonical_keys();
    pw
}

/// Route (b)'s write-back: a late kick to one of A's bodies at frame K + 1. The full replay restores the keyframe at K
/// and re-steps the world to the present P. The group replay restores it into a scratch world, removes every body
/// outside the kicked body's group, re-steps the group alone, then writes it back into the live world (remove the
/// group, insert the replayed one). Is the live world then the full replay's, and does it stay so?
#[test]
#[ignore = "spike measurement; prints RESULT lines"]
fn a_group_replayed_alone_and_written_back_equals_the_full_replay() {
    const K: u64 = 600;
    let config = PhysicsConfig::engine();
    RICH.with(|c| c.set(std::env::var("RESOLVE_RICH").is_ok()));
    let kicked = oid(0, 50);
    for depth in [8u64, 60] {
        let p_frame = K + depth;
        let late = (K + 1, kicked, [0.0f32, 9.0, 0.0]);
        let step_with = |pw: &mut PhysicsWorld, f: u64, only: Option<&[ObjectId]>, kick: bool| {
            for pile in [0, 1] {
                if let Some((id, j)) = pushes(pile, f).filter(|(id, _)| pw.has_body(*id))
                    && only.is_none_or(|m| m.contains(&id))
                {
                    pw.push(id, Push::Impulse(j)).unwrap();
                }
            }
            if kick && f == late.0 {
                pw.push(late.1, Push::Impulse(late.2)).unwrap();
            }
            pw.step(DT).unwrap();
        };
        // The live world, which stepped K..P without the late kick, and its keyframe at K.
        let mut live = with_rules(world(config, Order::AFirst, &[0, 1]));
        let mut keyframe = None;
        for f in 0..p_frame {
            if f == K {
                keyframe = Some((live.save_transfer().unwrap(), live.check_hash().unwrap()));
            }
            step_with(&mut live, f, None, false);
        }
        let (transfer, check) = keyframe.unwrap();
        // The full replay.
        let t = Instant::now();
        let mut full = with_rules(PhysicsWorld::from_transfer(config, &transfer, &check).unwrap());
        let restore_ns = t.elapsed().as_nanos();
        let t = Instant::now();
        for f in K..p_frame {
            step_with(&mut full, f, None, true);
        }
        let full_ns = t.elapsed().as_nanos();
        // The group replay.
        // The keyframe's group image (in a real replay, kept with the keyframe), and the scratch world built from it:
        // the static ground and the group, nothing else.
        let at_k = with_rules(PhysicsWorld::from_transfer(config, &transfer, &check).unwrap());
        let (members, statics) = oracle_group(&config, &transfer, &check, p_frame, &late, &at_k);
        let image_k = at_k.save_group(&members).unwrap();
        let t = Instant::now();
        let mut scratch = with_rules(world(config, Order::AFirst, &[]));
        scratch.insert_group(&image_k).unwrap();
        let build_ns = t.elapsed().as_nanos();
        let t = Instant::now();
        let grew: Option<u64> = None;
        for f in K..p_frame {
            step_with(&mut scratch, f, Some(&members), true);
        }
        let group_ns = t.elapsed().as_nanos();
        let t = Instant::now();
        let saved = scratch.save_group(&members).unwrap();
        live.remove_group(&members).unwrap();
        live.insert_group(&saved).unwrap();
        let graft_ns = t.elapsed().as_nanos();
        let (contacts, joints) = saved.sizes();
        let equal_bodies = digests(&live) == digests(&full);
        let equal_world = world_digest(&live) == world_digest(&full);
        if !equal_world {
            let (a, b) = (world_parts(&live), world_parts(&full));
            let bm: BTreeMap<_, _> = b.iter().cloned().collect();
            let am: BTreeMap<_, _> = a.iter().cloned().collect();
            let mut shown = 0;
            for (k, v) in &am {
                if bm.get(k) != Some(v) && shown < 4 {
                    shown += 1;
                    let other = bm.get(k).map_or("missing".to_string(), |o| o.chars().take(400).collect());
                    println!(
                        "RESULT   differs {}: live {} | full {}",
                        String::from_utf8_lossy(k),
                        v.chars().take(400).collect::<String>(),
                        other
                    );
                }
            }
            for k in bm.keys().filter(|k| !am.contains_key(*k)).take(4) {
                println!("RESULT   only in full: {}", String::from_utf8_lossy(k));
            }
        }
        // And after: 600 more frames of both.
        let mut after = None;
        for f in p_frame..p_frame + 600 {
            step_with(&mut live, f, None, false);
            step_with(&mut full, f, None, false);
            if after.is_none() && digests(&live) != digests(&full) {
                after = Some(f);
            }
        }
        println!(
            "RESULT write-back, depth {depth}: group {} bodies, {} statics, {contacts} contacts, {joints} joints; grew {grew:?}; bodies equal {equal_bodies}, id-free world digest equal {equal_world}; after, first differs {after:?}",
            members.len(),
            statics.len()
        );
        println!(
            "RESULT write-back, depth {depth}: full replay restore {:.3} + steps {:.3} ms; group: scratch {:.3} + steps {:.3} + save, remove, insert {:.3} ms",
            restore_ns as f64 / 1e6,
            full_ns as f64 / 1e6,
            build_ns as f64 / 1e6,
            group_ns as f64 / 1e6,
            graft_ns as f64 / 1e6
        );
    }
}

/// The oracle group: the kicked body's group at K, grown until it holds every body the full replay's group of it reaches
/// at any frame up to `p_frame` (a real replay grows it as it goes; this spike takes it from the full replay).
fn oracle_group(
    config: &PhysicsConfig,
    transfer: &pe_physics::Transfer,
    check: &pe_physics::CheckHash,
    p_frame: u64,
    late: &(u64, ObjectId, [f32; 3]),
    at_k: &PhysicsWorld,
) -> (Vec<ObjectId>, Vec<ObjectId>) {
    let mut group = at_k.group_of(&[late.1], false).unwrap().0;
    loop {
        let mut w = with_rules(PhysicsWorld::from_transfer(*config, transfer, check).unwrap());
        let mut reached: std::collections::BTreeSet<ObjectId> = group.iter().copied().collect();
        for f in 600..p_frame {
            for pile in [0, 1] {
                if let Some((id, j)) = pushes(pile, f).filter(|(id, _)| w.has_body(*id)) {
                    w.push(id, Push::Impulse(j)).unwrap();
                }
            }
            if f == late.0 {
                w.push(late.1, Push::Impulse(late.2)).unwrap();
            }
            w.step(DT).unwrap();
            let seeds: Vec<ObjectId> = reached.iter().copied().collect();
            reached.extend(w.group_of(&seeds, false).unwrap().0);
        }
        let seeds: Vec<ObjectId> = reached.into_iter().collect();
        let (next, statics) = at_k.group_of(&seeds, false).unwrap();
        if next == group {
            return (next, statics);
        }
        group = next;
    }
}

/// Whether, in the full replay at frame `at`, the group of `members` has grown past them (slow: a fresh replay).
#[allow(dead_code)]
fn full_group_at(
    config: &PhysicsConfig,
    transfer: &pe_physics::Transfer,
    check: &pe_physics::CheckHash,
    at: u64,
    late: &(u64, ObjectId, [f32; 3]),
    members: &[ObjectId],
) -> bool {
    let mut w = with_rules(PhysicsWorld::from_transfer(*config, transfer, check).unwrap());
    let k = 600;
    for f in k..at {
        for pile in [0, 1] {
            if let Some((id, j)) = pushes(pile, f).filter(|(id, _)| w.has_body(*id)) {
                w.push(id, Push::Impulse(j)).unwrap();
            }
        }
        if f == late.0 {
            w.push(late.1, Push::Impulse(late.2)).unwrap();
        }
        w.step(DT).unwrap();
    }
    w.group_of(&[late.1], false).unwrap().0 != members
}

/// The union-find root of `x` over `parent`.
fn root(parent: &mut BTreeMap<ObjectId, ObjectId>, x: ObjectId) -> ObjectId {
    let p = *parent.get(&x).unwrap_or(&x);
    if p == x {
        return x;
    }
    let r = root(parent, p);
    parent.insert(x, r);
    r
}

/// Track P's couplings API (PhysicsWorld::couplings_changed / couplings_active), on the rich scene stirred and
/// churned, with a player walking through pile A, a joint removed and bodies removed and added. Every frame:
/// - the pairs kept from `began` and `ended` are exactly `couplings_active()`, and no static body is in any;
/// - every contact between two non-static bodies (touching or not) and every joint is an active pair;
/// - the bodies of each Box3D island are connected through the active pairs (the island closure);
/// - the player's read pairs hold every light body it shoved.
///
/// And the log changes nothing: with it on, the world ends at the same state hash as with it off.
#[test]
fn couplings_cover_every_contact_joint_and_island_and_change_nothing() {
    use box3d_rust::core::NULL_INDEX;
    use pe_physics::{MoverInput, PLAYER};
    RICH.with(|c| c.set(true));
    let config = PhysicsConfig::engine();
    let player = ObjectId::from_u128(9);
    let run = |on: bool| -> (u64, usize, usize, usize) {
        let mut pw = with_rules(world(config, Order::AFirst, &[0, 1]));
        pw.add_player(player, [-206.0, 0.0, 0.0], &PLAYER).unwrap();
        pw.set_couplings(on);
        let mut kept: std::collections::BTreeSet<(ObjectId, ObjectId)> = pw.couplings_active().into_iter().collect();
        let (mut began, mut ended, mut reads) = (0, 0, 0);
        for f in 0..900u64 {
            for pile in [0, 1] {
                if let Some((id, j)) = pushes(pile, f).filter(|(id, _)| pw.has_body(*id)) {
                    pw.push(id, Push::Impulse(j)).unwrap();
                }
            }
            if f == 300 {
                pw.remove_joint(JointKey(10000)).unwrap();
            }
            if f % 50 == 25 {
                let n = (f / 50) as usize % PER_PILE;
                if pw.has_body(oid(0, n)) && n != 0 {
                    pw.remove_body(oid(0, n)).unwrap();
                }
            }
            if f % 50 == 40 {
                let n = 500 + (f / 50) as usize;
                pw.add_body(oid(0, n), &body(0, n % PER_PILE)).unwrap();
                pw.set_canonical_keys();
            }
            let walk = if f < 450 { [1.5, 0.0] } else { [-1.5, 0.0] };
            pw.move_player(player, &MoverInput { walk, ..MoverInput::default() }, &[], &PLAYER, DT).unwrap();
            pw.step(DT).unwrap();
            if !on {
                continue;
            }
            let c = pw.couplings_changed();
            for p in &c.began {
                assert!(kept.insert(*p) || c.ended.contains(p), "frame {f}: {p:?} began twice");
            }
            for p in &c.ended {
                // A pair that began and ended between two reads may be gone already.
                kept.remove(p);
            }
            // A pair that ended and began again in one frame: take it from the world's own answer.
            let active = pw.couplings_active();
            let now: std::collections::BTreeSet<_> = active.iter().copied().collect();
            for p in c.began.iter().filter(|p| c.ended.contains(p)) {
                if now.contains(p) {
                    kept.insert(*p);
                }
            }
            assert_eq!(kept, now, "frame {f}: the kept pairs differ from couplings_active");
            assert!(
                active.iter().all(|&(a, b)| a.to_u128() >= 9 && b.to_u128() >= 9 && a < b),
                "frame {f}: a static or unordered pair"
            );
            began += c.began.len();
            ended += c.ended.len();
            reads += c.read.len();
            // Contacts and joints.
            let w = pw.raw();
            let obj = |b: i32| pw.objects().find(|&id| pw.body_id(id).is_some_and(|x| x.index1 - 1 == b));
            let fixed = |b: i32| w.bodies[b as usize].type_ == box3d_rust::types::BodyType::Static;
            for (i, ct) in w.contacts.iter().enumerate() {
                if ct.contact_id != i as i32 || ct.set_index == NULL_INDEX {
                    continue;
                }
                let (a, b) = (ct.edges[0].body_id, ct.edges[1].body_id);
                if fixed(a) || fixed(b) {
                    continue;
                }
                let (x, y) = (obj(a).unwrap(), obj(b).unwrap());
                assert!(now.contains(&(x.min(y), x.max(y))), "frame {f}: contact {x:?}-{y:?} not active");
            }
            for (i, jt) in w.joints.iter().enumerate() {
                if jt.joint_id != i as i32 || jt.set_index == NULL_INDEX {
                    continue;
                }
                let (a, b) = (jt.edges[0].body_id, jt.edges[1].body_id);
                if fixed(a) || fixed(b) {
                    continue;
                }
                let (x, y) = (obj(a).unwrap(), obj(b).unwrap());
                assert!(now.contains(&(x.min(y), x.max(y))), "frame {f}: joint {x:?}-{y:?} not active");
            }
            // Islands: every member reaches the first through active pairs.
            let mut parent = BTreeMap::new();
            for &(a, b) in &active {
                let (ra, rb) = (root(&mut parent, a), root(&mut parent, b));
                if ra != rb {
                    parent.insert(ra, rb);
                }
            }
            for island in w.islands.iter().filter(|i| i.set_index != NULL_INDEX && i.bodies.len() > 1) {
                let first = obj(island.bodies[0]).unwrap();
                let r0 = root(&mut parent, first);
                for &m in &island.bodies[1..] {
                    let o = obj(m).unwrap();
                    assert_eq!(
                        root(&mut parent, o),
                        r0,
                        "frame {f}: {o:?} is in {first:?}'s island but not coupled to it"
                    );
                }
            }
            for &(a, b) in &c.read {
                assert!(a < b, "frame {f}: unordered read edge");
                if a == player || b == player {
                    continue;
                }
                let (a, b) = (pw.body_id(a).unwrap(), pw.body_id(b).unwrap());
                assert!(!fixed(a.index1 - 1) && !fixed(b.index1 - 1), "frame {f}: static sweep read");
                assert!(
                    box3d_rust::body::body_is_swept(w, a) || box3d_rust::body::body_is_swept(w, b),
                    "frame {f}: read without a player or swept body"
                );
            }
        }
        (pw.state_hash().unwrap(), began, ended, reads)
    };
    let (on, began, ended, reads) = run(true);
    let (off, ..) = run(false);
    println!(
        "RESULT couplings: {began} began, {ended} ended, {reads} reads over 900 frames; state hash on {on:#x}, off {off:#x}"
    );
    assert!(began > 0 && ended > 0 && reads > 0, "the scene must exercise every kind");
    assert_eq!(on, off, "the coupling log changed the physics");
}
#[test]
fn canonical_rich_sweep_without_exhaustion_matches_the_reference() {
    RICH.with(|rich| rich.set(true));
    let config = PhysicsConfig::engine();
    let piles = [0, 1];
    let mut pw = world(config, Order::AFirst, &piles);
    pw.raw_mut().canonical_contact_order = true;
    pw.set_canonical_keys();
    let mut trace = blake3::Hasher::new();
    let mut swept_queries = 0;
    for frame in 0..FRAMES {
        for pile in piles {
            if let Some((id, impulse)) = pushes(pile, frame) {
                pw.push(id, Push::Impulse(impulse)).unwrap();
            }
        }
        pw.step(DT).unwrap();
        let counters = pw.raw().swept_counters;
        assert_eq!(counters.exhausted, 0, "frame {frame}");
        swept_queries += counters.iterations;
        trace.update(&pw.box3d_hash().unwrap().to_le_bytes());
    }
    assert!(swept_queries > 0);
    // Captured with the canonical sweep and the world-wide budget.
    let expected = blake3::Hash::from_hex("665819e45ea13a62fa06b8e7819ed12878e8a1547e1c106b97e9acc8b416adfd").unwrap();
    assert_eq!(trace.finalize(), expected);
}
