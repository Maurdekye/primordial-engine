//! Re-solve step 4, L1: the id-free physics hash's property (R-H1 for it). Equal content must hash alike whatever the
//! history, and an equal hash must give an equal future, under Box3D's canonical rules.
//!
//! The generators make equal-content, different-history pairs on purpose (design d2 L1 (b)): insertion order, a group
//! stepped alone against beside another, slot reuse through destroy and create churn, and worker counts. Each pair is
//! stepped 1,800 frames and compared at every frame. A red control per record class (d2 L1 (c)) leaves that class out
//! of the hash and shows a pair with equal hashes and unequal futures: the class is needed.
//!
//! Run: cargo test -p pe-physics --test l1_property

mod common;

use box3d_rust::solver_set::AWAKE_SET;

use common::{DT, splitmix64};
use pe_physics::{
    BodyDesc, BodyKind, Digest, Geometry, GroupDigest, IdFreeClass as Class, JointDesc, JointKey, MoverInput, ObjectId,
    PLAYER, PhysicsConfig, PhysicsError, PhysicsWorld, Push, ShapeDesc, compose_physics_hash,
};

const SIDE: usize = 4;
const LAYERS: usize = 3;
const PER_PILE: usize = SIDE * SIDE * LAYERS;
const FRAMES: u64 = 1800;

/// Pile p's n-th body: 1000 (p + 1) + n. The ground is 1.
fn oid(pile: usize, n: usize) -> ObjectId {
    ObjectId::from_u128(1000 * (pile as u128 + 1) + n as u128)
}

fn pile_of(id: ObjectId) -> usize {
    (id.to_u128() / 1000) as usize - 1
}

fn body(pile: usize, n: usize) -> BodyDesc {
    let (ix, rest) = (n % SIDE, n / SIDE);
    let (iz, layer) = (rest % SIDE, rest / SIDE);
    let centre = if pile == 0 { -60.0 } else { 60.0 };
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
    BodyDesc::new(BodyKind::Dynamic, position).with_shape(ShapeDesc::new(geometry).with_density(1.0))
}

/// Joined pairs in each pile's bottom layer: bodies 2k and 2k + 1 of a row, 1.1 m apart.
fn joined(n: usize) -> bool {
    n < SIDE * SIDE && n.is_multiple_of(2) && n % SIDE < SIDE - 1
}

#[derive(Clone, Copy, Debug)]
enum Order {
    PileByPile,
    Interleaved,
}

/// The ground, then `piles` in `order`, then their joints; under the canonical rules.
fn world(config: PhysicsConfig, order: Order, piles: &[usize]) -> PhysicsWorld {
    let mut pw = PhysicsWorld::new(config).unwrap();
    let ground = BodyDesc::new(BodyKind::Static, [0.0, -1.0, 0.0])
        .with_shape(ShapeDesc::new(Geometry::Box { half_extents: [100.0, 1.0, 40.0] }));
    pw.add_body(ObjectId::from_u128(1), &ground).unwrap();
    // Walls round each pile, 12 m high, 8 m out from its centre: no body of one pile can reach the other's (a kick
    // lifts a body about 5 m), so the piles' groups never meet.
    for &p in piles {
        let centre = if p == 0 { -60.0 } else { 60.0 };
        let walls = [(8.0, 0.0, 0.5, 8.5), (-8.0, 0.0, 0.5, 8.5), (0.0, 8.0, 8.5, 0.5), (0.0, -8.0, 8.5, 0.5)];
        for (k, (x, z, hx, hz)) in walls.into_iter().enumerate() {
            let desc = BodyDesc::new(BodyKind::Static, [centre + x, 6.0, z])
                .with_shape(ShapeDesc::new(Geometry::Box { half_extents: [hx, 6.0, hz] }));
            pw.add_body(ObjectId::from_u128(10 + 4 * p as u128 + k as u128), &desc).unwrap();
        }
    }
    let mut bodies: Vec<(usize, usize)> = Vec::new();
    match order {
        Order::PileByPile => piles.iter().for_each(|&p| bodies.extend((0..PER_PILE).map(|n| (p, n)))),
        Order::Interleaved => (0..PER_PILE).for_each(|n| bodies.extend(piles.iter().map(|&p| (p, n)))),
    }
    for &(p, n) in &bodies {
        pw.add_body(oid(p, n), &body(p, n)).unwrap();
    }
    for &(p, n) in bodies.iter().rev() {
        if joined(n) {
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
    pw.set_canonical_rules(true);
    pw
}

/// Kicks that keep a pile stirred (contacts begin and end, islands merge, split, sleep and wake).
fn kick(pile: usize, frame: u64) -> Option<(ObjectId, [f32; 3])> {
    let phase = if pile == 0 { 0 } else { 7 };
    if frame < 30 || !(frame + phase).is_multiple_of(25) || frame > 1200 {
        return None;
    }
    let r = splitmix64(frame * 31 + pile as u64);
    let n = (r % PER_PILE as u64) as usize;
    let side = ((r >> 20) % 7) as f32 - 3.0;
    Some((oid(pile, n), [side, 6.0 + ((r >> 30) % 5) as f32, -side * 0.5]))
}

/// Churn: at frame 300, pile 1 loses 10 bodies; at 310 pile 0 gains 10, dropped from above (in a shared world they
/// take the ids pile 1 freed).
fn churn(pw: &mut PhysicsWorld, f: u64, piles: &[usize]) {
    if f == 300 && piles.contains(&1) {
        for n in PER_PILE - 10..PER_PILE {
            pw.remove_body(oid(1, n)).unwrap();
        }
    }
    if f == 310 && piles.contains(&0) {
        for k in 0..10 {
            let mut d = body(0, k);
            d.position[1] += 6.0;
            pw.add_body(oid(0, 200 + k), &d).unwrap();
        }
        // No set_canonical_keys: under the canonical rules the add keys the new shapes itself.
    }
}

fn step(pw: &mut PhysicsWorld, f: u64, piles: &[usize], with_churn: bool) {
    if with_churn {
        churn(pw, f, piles);
    }
    for &p in piles {
        if let Some((id, j)) = kick(p, f).filter(|(id, _)| pw.has_body(*id)) {
            pw.push(id, Push::Impulse(j)).unwrap();
        }
    }
    pw.step(DT).unwrap();
}

/// The groups wholly in `pile`.
fn pile_groups(pw: &PhysicsWorld, pile: usize) -> Vec<GroupDigest> {
    let groups = pw.group_digests().unwrap();
    for g in &groups {
        assert!(g.members.iter().all(|&m| pile_of(m) == pile_of(g.key)), "a group spans both piles: {:?}", g.members);
    }
    groups.into_iter().filter(|g| pile_of(g.key) == pile).collect()
}

/// The first frame two runs' values differ at, if any.
fn first_difference<T: PartialEq>(a: &[T], b: &[T]) -> Option<usize> {
    a.iter().zip(b).position(|(x, y)| x != y)
}

#[test]
fn a_world_built_in_another_order_hashes_alike_at_every_frame() {
    let config = PhysicsConfig::default();
    let mut a = world(config, Order::PileByPile, &[0, 1]);
    let mut b = world(config, Order::Interleaved, &[0, 1]);
    assert_eq!(a.physics_hash().unwrap(), b.physics_hash().unwrap(), "equal content at frame 0");
    let (mut ha, mut hb): (Vec<Digest>, Vec<Digest>) = (Vec::new(), Vec::new());
    for f in 0..FRAMES {
        step(&mut a, f, &[0, 1], false);
        step(&mut b, f, &[0, 1], false);
        ha.push(a.physics_hash().unwrap());
        hb.push(b.physics_hash().unwrap());
    }
    assert_eq!(first_difference(&ha, &hb), None, "the two orders' hashes part");
    // And the futures were equal: the bodies' own digests agree at the end.
    assert_eq!(a.body_digests().unwrap(), b.body_digests().unwrap());
}

#[test]
fn a_pile_alone_and_beside_another_hashes_alike_and_composes_the_root() {
    let config = PhysicsConfig::default();
    let mut alone = world(config, Order::PileByPile, &[0]);
    let mut both = world(config, Order::Interleaved, &[0, 1]);
    let mut composed_checked = 0;
    for f in 0..FRAMES {
        step(&mut alone, f, &[0], false);
        step(&mut both, f, &[0, 1], false);
        let mine = pile_groups(&alone, 0);
        if mine != pile_groups(&both, 0) {
            // Where: the parts of pile 0's records that differ, and whether pile 0's bodies themselves part later.
            let (pa, pb) = (alone.id_free_parts(), both.id_free_parts());
            let in_alone: std::collections::BTreeSet<&Vec<u8>> = pa.iter().map(|(k, _)| k).collect();
            let pb: Vec<(Vec<u8>, String)> = pb.into_iter().filter(|(k, _)| in_alone.contains(k)).collect();
            for k in pe_physics::id_free_differences(&pa, &pb, 12) {
                let v = |parts: &[(Vec<u8>, String)]| {
                    parts.iter().find(|(key, _)| key.as_slice() == k.as_bytes()).map_or("-".into(), |(_, v)| v.clone())
                };
                let (x, y) = (v(&pa), v(&pb));
                let at = x.chars().zip(y.chars()).take_while(|(a, b)| a == b).count();
                println!(
                    "DIFF {k} at char {at}: alone {} | beside {}",
                    &x[at.saturating_sub(8).min(x.len())..(at + 80).min(x.len())],
                    &y[at.saturating_sub(8).min(y.len())..(at + 80).min(y.len())]
                );
            }
            let bodies = |pw: &PhysicsWorld| -> Vec<(ObjectId, [u8; 32])> {
                pw.body_digests()
                    .unwrap()
                    .into_iter()
                    .filter(|(id, _)| pile_of(*id) == 0)
                    .map(|(id, d)| (id, d.0))
                    .collect()
            };
            println!("DIFF frame {f}: pile 0's bodies equal now: {}", bodies(&alone) == bodies(&both));
            // Every body's contacts whose count differs: the other side's object, flags, points, child.
            let contacts_of = |pw: &mut PhysicsWorld, who: ObjectId| -> Vec<String> {
                let mut by_index = std::collections::BTreeMap::new();
                for id in std::iter::once(ObjectId::from_u128(1))
                    .chain((0..2).flat_map(|p| (0..PER_PILE).map(move |n| oid(p, n))))
                {
                    if let Some(b) = pw.body_id(id) {
                        by_index.insert(b.index1 - 1, id);
                    }
                }
                let me = pw.body_id(who).unwrap().index1 - 1;
                let w = pw.raw_mut();
                let mut out = Vec::new();
                for c in w.contacts.iter().filter(|c| c.contact_id != -1) {
                    let (a, b) = (c.edges[0].body_id, c.edges[1].body_id);
                    if a != me && b != me {
                        continue;
                    }
                    let other = if a == me { b } else { a };
                    out.push(format!(
                        "other {:?} flags {:#x} manifolds {} points {:?} child {} set {} colour {}",
                        by_index.get(&other).map(|o| o.to_u128()),
                        c.flags,
                        c.manifolds.len(),
                        c.manifolds.iter().map(|m| m.point_count).collect::<Vec<_>>(),
                        c.child_index,
                        c.set_index,
                        c.color_index
                    ));
                }
                out.sort();
                out
            };
            for n in 0..PER_PILE {
                let (x, y) = (contacts_of(&mut alone, oid(0, n)), contacts_of(&mut both, oid(0, n)));
                if x != y {
                    println!("DIFF contacts of {}: alone {x:?} | beside {y:?}", oid(0, n).to_u128());
                }
            }
            for g in f + 1..(f + 300).min(FRAMES) {
                step(&mut alone, g, &[0], false);
                step(&mut both, g, &[0, 1], false);
                if bodies(&alone) != bodies(&both) {
                    println!("DIFF pile 0's bodies part at frame {g}");
                    break;
                }
            }
            panic!("frame {f}: pile 0's groups alone and beside pile 1");
        }
        // L1's composition: pile 0's groups from the world it was stepped alone in, pile 1's and the shared digest
        // from the whole world, give the whole world's hash.
        let mut groups = mine;
        groups.extend(pile_groups(&both, 1));
        groups.sort_by_key(|g| g.key);
        let composed = compose_physics_hash(&both.shared_digest().unwrap(), &groups).unwrap();
        assert_eq!(composed, both.physics_hash().unwrap(), "frame {f}: the composed hash");
        composed_checked += 1;
    }
    assert_eq!(composed_checked, FRAMES);
}

#[test]
fn a_pile_hashes_alike_after_another_pile_s_slots_are_reused() {
    let config = PhysicsConfig::default();
    // Pile 0 gains bodies at 310 in both; in `shared` they take the slots pile 1 freed at 300.
    let mut alone = world(config, Order::PileByPile, &[0]);
    let mut shared = world(config, Order::PileByPile, &[0, 1]);
    for f in 0..FRAMES {
        step(&mut alone, f, &[0], true);
        step(&mut shared, f, &[0, 1], true);
        assert_eq!(pile_groups(&alone, 0), pile_groups(&shared, 0), "frame {f}: pile 0 after pile 1's churn");
    }
}

#[test]
fn worker_counts_hash_alike_at_every_frame() {
    let mut one = world(PhysicsConfig::default().with_workers(1), Order::PileByPile, &[0, 1]);
    let mut four = world(PhysicsConfig::default().with_workers(4), Order::PileByPile, &[0, 1]);
    for f in 0..FRAMES {
        step(&mut one, f, &[0, 1], false);
        step(&mut four, f, &[0, 1], false);
        assert_eq!(one.physics_hash().unwrap(), four.physics_hash().unwrap(), "frame {f}: 1 and 4 workers");
    }
}

/// A static body's contact count, read raw.
fn static_contacts(pw: &PhysicsWorld, id: ObjectId) -> i32 {
    pw.raw().bodies[pw.body_id(id).unwrap().index1 as usize - 1].contact_count
}

/// A masked replay's root takes the shared digest from a world whose other groups are at another history. The shared
/// part must compose all the same: the ground under both piles touches each pile's bodies, and its contact count is a
/// total over both piles, so the id-free body record masks a static's counts. Pile 1 is kicked on other frames in
/// `other`, so its ground contacts differ from `whole`'s while pile 0 stays alike. The red: with a static's counts kept
/// in its record, the composed hash differs from the first frame the ground's counts do.
#[test]
fn the_shared_part_composes_with_groups_from_another_history() {
    let config = PhysicsConfig::default();
    let mut whole = world(config, Order::PileByPile, &[0, 1]);
    let mut other = world(config, Order::Interleaved, &[0, 1]);
    let ground = ObjectId::from_u128(1);
    let mut counts_differed = 0;
    for f in 0..FRAMES {
        step(&mut whole, f, &[0, 1], false);
        for p in [0, 1] {
            // Pile 1's kicks come 12 frames later in `other`; pile 0's are the same.
            let kick_at = if p == 1 { f.checked_sub(12) } else { Some(f) };
            if let Some((id, j)) = kick_at.and_then(|at| kick(p, at)) {
                other.push(id, Push::Impulse(j)).unwrap();
            }
        }
        other.step(DT).unwrap();
        assert_eq!(pile_groups(&whole, 0), pile_groups(&other, 0), "frame {f}: pile 0 in both");
        counts_differed += usize::from(static_contacts(&whole, ground) != static_contacts(&other, ground));
        // The shared digest and pile 0's groups from `other`, pile 1's from `whole`: `whole`'s hash.
        let mut groups = pile_groups(&other, 0);
        groups.extend(pile_groups(&whole, 1));
        groups.sort_by_key(|g| g.key);
        let composed = compose_physics_hash(&other.shared_digest().unwrap(), &groups).unwrap();
        assert_eq!(composed, whole.physics_hash().unwrap(), "frame {f}: the shared part from another history");
    }
    println!("the ground's contact count differed at {counts_differed} of {FRAMES} frames");
    assert!(counts_differed > 0, "the ground's counts never differed (not a test of the mask)");
}

/// The mask hides a static's counts only. Changing a static's contact or joint count alone leaves the hash as it
/// was; changing a contact record on the static, or a dynamic body's count, changes it.
#[test]
fn a_static_s_counts_are_masked_and_its_contacts_are_not() {
    let make = || {
        let mut pw = world(PhysicsConfig::default(), Order::PileByPile, &[0, 1]);
        for f in 0..100 {
            step(&mut pw, f, &[0, 1], false);
        }
        pw
    };
    let base = make().physics_hash().unwrap();
    let ground = ObjectId::from_u128(1);
    let index = |pw: &PhysicsWorld, id: ObjectId| pw.body_id(id).unwrap().index1 - 1;

    let mut pw = make();
    assert!(static_contacts(&pw, ground) > 0, "the ground touches nothing at frame 100");
    let g = index(&pw, ground) as usize;
    pw.raw_mut().bodies[g].contact_count += 1;
    pw.raw_mut().bodies[g].joint_count += 1;
    assert_eq!(pw.physics_hash().unwrap(), base, "a static's counts reach the hash");

    let mut pw = make();
    let g = index(&pw, ground);
    let w = pw.raw_mut();
    let c = w
        .contacts
        .iter_mut()
        .find(|c| c.contact_id != -1 && !c.manifolds.is_empty() && (c.edges[0].body_id == g || c.edges[1].body_id == g))
        .expect("a touching contact on the ground");
    c.manifolds[0].points[0].normal_impulse += 5.0;
    assert_ne!(pw.physics_hash().unwrap(), base, "a contact record on the static misses the hash");

    let mut pw = make();
    let d = index(&pw, oid(0, 0)) as usize;
    pw.raw_mut().bodies[d].contact_count += 1;
    assert_ne!(pw.physics_hash().unwrap(), base, "a dynamic body's contact count misses the hash");
}

/// A red control: two copies of one run to `at`; `nudge` changes one field of `class` in the second. Left out of the
/// hash, the class can't see the change: the hashes without it are equal at `at`. The futures part: within `within`
/// frames a body's own digest, or the grouping, differs. With the class in, the hash sees the change at once.
fn red_control(class: Class, at: u64, within: u64, nudge: &dyn Fn(&mut box3d_rust::world::World) -> bool) {
    let make = || world(PhysicsConfig::default(), Order::PileByPile, &[0, 1]);
    red_control_in(class, &make, &|pw, f| step(pw, f, &[0, 1], false), at, within, nudge);
}

/// [`red_control`] in a scene of its own: `make` builds it, `drive` steps frame `f`.
fn red_control_in(
    class: Class,
    make: &dyn Fn() -> PhysicsWorld,
    drive: &dyn Fn(&mut PhysicsWorld, u64),
    at: u64,
    within: u64,
    nudge: &dyn Fn(&mut box3d_rust::world::World) -> bool,
) {
    let (mut a, mut b) = (make(), make());
    for f in 0..at {
        drive(&mut a, f);
        drive(&mut b, f);
    }
    assert!(nudge(b.raw_mut()), "{class:?}: nothing to nudge at frame {at}");
    assert_eq!(
        a.physics_hash_without(&[class]).unwrap(),
        b.physics_hash_without(&[class]).unwrap(),
        "{class:?}: the nudge reached another class"
    );
    assert_ne!(a.physics_hash().unwrap(), b.physics_hash().unwrap(), "{class:?}: the hash misses the nudge");
    for f in at..at + within {
        drive(&mut a, f);
        drive(&mut b, f);
        // A future differs if a body does, or the grouping does (which bodies sleep, wake and split together).
        let members =
            |pw: &PhysicsWorld| pw.group_digests().unwrap().into_iter().map(|g| g.members).collect::<Vec<_>>();
        if a.body_digests().unwrap() != b.body_digests().unwrap() || members(&a) != members(&b) {
            return;
        }
    }
    panic!("{class:?}: the nudge changed no body and no grouping within {within} frames (not a red control)");
}

#[test]
fn red_control_bodies() {
    red_control(Class::Body, 100, 60, &|w| {
        let set = &mut w.solver_sets[box3d_rust::solver_set::AWAKE_SET as usize];
        let Some(s) = set.body_states.first_mut() else { return false };
        s.angular_velocity.y += 0.01;
        true
    });
}

#[test]
fn red_control_shapes() {
    red_control(Class::Shape, 100, 600, &|w| {
        // Friction on every dynamic shape: mixed into contacts as they are made or refreshed.
        let mut n = 0;
        for s in w.shapes.iter_mut().filter(|s| s.id != -1 && s.body_id != 0) {
            s.material.friction *= 0.5;
            n += 1;
        }
        n > 0
    });
}

#[test]
fn red_control_contacts() {
    red_control(Class::Contact, 100, 60, &|w| {
        let Some(c) = w.contacts.iter_mut().find(|c| c.contact_id != -1 && !c.manifolds.is_empty()) else {
            return false;
        };
        c.manifolds[0].points[0].normal_impulse += 5.0;
        true
    });
}

#[test]
fn red_control_joints() {
    red_control(Class::Joint, 100, 60, &|w| {
        for color in &mut w.constraint_graph.colors {
            for j in &mut color.joint_sims {
                if let box3d_rust::joint::JointUnion::Distance(d) = &mut j.union_ {
                    d.impulse += 5.0;
                    return true;
                }
            }
        }
        false
    });
}

/// An island waiting on a split whose bodies really are apart: its own contact and joint links leave its bodies in more
/// than one connected part. (A pending removal on a still-connected island changes nothing: the split rebuilds it.)
/// Its bodies are all sleepy, so the next step splits it.
fn split_apart_island(w: &box3d_rust::world::World) -> Option<usize> {
    let sleepy = |b: i32| w.bodies[b as usize].sleep_time >= box3d_rust::constants::TIME_TO_SLEEP;
    w.islands.iter().position(|i| {
        if i.island_id == -1
            || i.constraint_remove_count == 0
            || i.bodies.len() < 2
            || !i.bodies.iter().any(|&b| sleepy(b))
        {
            return false;
        }
        let mut root: std::collections::BTreeMap<i32, i32> = i.bodies.iter().map(|&b| (b, b)).collect();
        fn find(root: &mut std::collections::BTreeMap<i32, i32>, mut b: i32) -> i32 {
            while root[&b] != b {
                b = root[&b];
            }
            b
        }
        let links = i
            .contacts
            .iter()
            .map(|c| (c.body_id_a, c.body_id_b))
            .chain(i.joints.iter().map(|j| (j.body_id_a, j.body_id_b)));
        for (a, b) in links {
            if root.contains_key(&a) && root.contains_key(&b) {
                let (ra, rb) = (find(&mut root, a), find(&mut root, b));
                root.insert(ra, rb);
            }
        }
        let parts: std::collections::BTreeSet<i32> = i.bodies.iter().map(|&b| find(&mut root, b)).collect();
        parts.len() > 1
    })
}

/// Two boxes, one on the other, in one island from the first frame; the top one starts sliding at 6 m/s, so it leaves
/// (their contact ends: the island's pending removal) and lands well clear, and both come to rest apart. Nothing
/// disturbs them again, so the count stays as set. (The piles can't serve: their balls roll on with no rolling
/// resistance, so a pile's islands never all turn sleepy. A push at frame 40 didn't move the top box off.)
fn two_boxes() -> PhysicsWorld {
    let mut pw = PhysicsWorld::new(PhysicsConfig::default()).unwrap();
    let ground = BodyDesc::new(BodyKind::Static, [0.0, -1.0, 0.0])
        .with_shape(ShapeDesc::new(Geometry::Box { half_extents: [20.0, 1.0, 20.0] }));
    pw.add_body(ObjectId::from_u128(1), &ground).unwrap();
    for (n, y, vx) in [(0u128, 0.5, 0.0), (1, 1.5, 6.0)] {
        let d = BodyDesc::new(BodyKind::Dynamic, [0.0, y, 0.0])
            .with_shape(ShapeDesc::new(Geometry::Box { half_extents: [0.5, 0.5, 0.5] }))
            .with_velocity([vx, 0.0, 0.0], [0.0; 3]);
        pw.add_body(ObjectId::from_u128(5000 + n), &d).unwrap();
    }
    pw.set_canonical_rules(true);
    pw
}

fn drive_two_boxes(pw: &mut PhysicsWorld, _f: u64) {
    pw.step(DT).unwrap();
}

#[test]
fn red_control_islands() {
    // An island with a pending removal whose bodies are apart splits when one of them turns sleepy, and its parts sleep and
    // wake on their own. Cleared, it stays whole: it sleeps, and later wakes, as one. The nudge comes on the frame
    // before the split.
    let mut probe = two_boxes();
    let mut at = None;
    for f in 0..600 {
        drive_two_boxes(&mut probe, f);
        if split_apart_island(probe.raw()).is_some() {
            at = Some(f + 1);
            break;
        }
    }
    let Some(at) = at else {
        let w = probe.raw();
        for i in w.islands.iter().filter(|i| i.island_id != -1) {
            let sleep: Vec<f32> = i.bodies.iter().map(|&b| w.bodies[b as usize].sleep_time).collect();
            println!(
                "island: bodies {:?} links {} pending {} set {} sleep {sleep:?}",
                i.bodies,
                i.contacts.len(),
                i.constraint_remove_count,
                i.set_index
            );
        }
        panic!("no sleepy island waiting on a split with its bodies apart");
    };
    println!("island red control at frame {at}");
    red_control_in(Class::Island, &two_boxes, &drive_two_boxes, at, 300, &|w| {
        let Some(i) = split_apart_island(w) else { return false };
        w.islands[i].constraint_remove_count = 0;
        true
    });
}

#[test]
fn red_control_world() {
    red_control(Class::World, 100, 60, &|w| {
        w.gravity.y *= 1.01;
        true
    });
}

/// Audit F3's probe: a fast body that is not a bullet sweeps against the static shapes its box meets, in the static
/// tree's order, and each time of impact is bracketed by the best hit so far. Two worlds whose statics were added in
/// opposite orders (so their static trees differ) fire 16 fast balls into a wall made of two overlapping boxes, so
/// each sweep hits both. Equal content: the balls must stay equal.
#[test]
fn fast_bodies_into_two_statics_hash_alike_whatever_the_statics_order() {
    let mut statics: Vec<(ObjectId, BodyDesc)> = Vec::new();
    let ground = BodyDesc::new(BodyKind::Static, [0.0, -1.0, 0.0])
        .with_shape(ShapeDesc::new(Geometry::Box { half_extents: [100.0, 1.0, 40.0] }));
    statics.push((ObjectId::from_u128(1), ground));
    // The wall: two boxes overlapping round z = 0, faces at x = 19.5 and 19.49. Visited far one first, the near one's
    // time of impact is bracketed by the far one's; near one first, by the whole step.
    for (k, x, z) in [(0u128, 20.0, -1.95), (1, 19.99, 1.95)] {
        let wall = BodyDesc::new(BodyKind::Static, [x, 3.0, z])
            .with_shape(ShapeDesc::new(Geometry::Box { half_extents: [0.5, 3.0, 2.0] }));
        statics.push((ObjectId::from_u128(2 + k), wall));
    }
    // Clutter away from the shots, so the trees are deep enough to differ.
    for k in 0..24u64 {
        let r = splitmix64(k + 77);
        let (x, z) = ((r % 60) as f64 - 30.0, 6.0 + ((r >> 16) % 30) as f64);
        let desc = BodyDesc::new(BodyKind::Static, [x, 0.5, z])
            .with_shape(ShapeDesc::new(Geometry::Box { half_extents: [0.5, 0.5, 0.5] }));
        statics.push((ObjectId::from_u128(100 + u128::from(k)), desc));
    }
    let build = |reverse: bool| {
        let mut pw = PhysicsWorld::new(PhysicsConfig::default()).unwrap();
        let order: Vec<&(ObjectId, BodyDesc)> =
            if reverse { statics.iter().rev().collect() } else { statics.iter().collect() };
        for (id, d) in order {
            pw.add_body(*id, d).unwrap();
        }
        for n in 0..16u128 {
            let z = (n as f32 * 0.618_034).fract() * 0.08 - 0.04;
            let ball = BodyDesc::new(BodyKind::Dynamic, [0.0, 1.0 + 0.15 * n as f64, f64::from(z)])
                .with_shape(ShapeDesc::new(Geometry::Sphere { center: [0.0; 3], radius: 0.05 }))
                .with_velocity([120.0 + n as f32, 0.0, 0.0], [0.0; 3]);
            pw.add_body(ObjectId::from_u128(1000 + n), &ball).unwrap();
        }
        pw.set_canonical_rules(true);
        pw
    };
    let (mut a, mut b) = (build(false), build(true));
    for f in 0..120 {
        a.step(DT).unwrap();
        b.step(DT).unwrap();
        assert_eq!(a.body_digests().unwrap(), b.body_digests().unwrap(), "frame {f}: the balls part");
        assert_eq!(a.physics_hash().unwrap(), b.physics_hash().unwrap(), "frame {f}: the hashes part");
    }
}

/// Every live shape's canonical key (0 is no key).
fn unkeyed_shapes(pw: &PhysicsWorld) -> usize {
    pw.raw().shapes.iter().filter(|s| s.id != -1 && s.canonical_key == box3d_rust::shape::UNKEYED).count()
}

/// Under the canonical rules every shape has its key whenever the step reads it: a body added mid-session is keyed
/// by the next step, and a restore keys what it restored (the image holds no keys, and the restore zeroed them). The
/// red for both: without the re-keying in `step_holding` and `restore_image` this fails.
#[test]
fn canonical_keys_survive_adds_and_restores() {
    let mut pw = world(PhysicsConfig::engine(), Order::PileByPile, &[0]);
    assert_eq!(unkeyed_shapes(&pw), 0, "set_canonical_rules keys every shape");
    let mut d = body(0, 0);
    d.position[1] += 6.0;
    pw.add_body(oid(0, 900), &d).unwrap();
    pw.step(DT).unwrap();
    assert_eq!(unkeyed_shapes(&pw), 0, "a body added mid-session is keyed by the next step");
    let image = pw.save_image().unwrap();
    for _ in 0..5 {
        pw.step(DT).unwrap();
    }
    pw.restore_image(&image).unwrap();
    assert_eq!(unkeyed_shapes(&pw), 0, "a restore keys the shapes it restored");
}

/// A group written back (saved, removed and inserted again, as L3's write-back and L4's graft do) hashes as the world
/// it came from and steps the same future: its player's state (velocity, grounded, coyote and buffer, in the body's
/// record) goes with it. The red: without `insert_group` putting the members' player states back, the player comes
/// back with none, the hashes part at once, and its next move starts from rest.
#[test]
fn a_group_written_back_with_its_player_hashes_and_steps_as_before() {
    let me = ObjectId::from_u128(7);
    let make = || {
        let mut pw = world(PhysicsConfig::engine(), Order::PileByPile, &[0]);
        pw.add_player(me, [30.0, 0.0, 0.0], &PLAYER).unwrap();
        pw
    };
    // Walking, with a jump at 190: at the write-back (200) the player is in the air, its state far from the default.
    let frame = |pw: &mut PhysicsWorld, f: u64| {
        let input = MoverInput { walk: [1.5, -0.5], jump: f == 190, ..MoverInput::default() };
        pw.move_player(me, &input, &[], &PLAYER, DT).unwrap();
        step(pw, f, &[0], false);
    };
    let (mut kept, mut written) = (make(), make());
    for f in 0..200 {
        frame(&mut kept, f);
        frame(&mut written, f);
    }
    let before = written.player(me).unwrap();
    assert!(!before.grounded && before.velocity[1] != 0.0, "mid-jump at the write-back: {before:?}");
    let (members, _) = written.group_of(&[me], false).unwrap();
    assert!(members.contains(&me));
    let group = written.save_group(&members).unwrap();
    written.remove_group(&members).unwrap();
    written.insert_group(&group).unwrap();
    assert_eq!(written.player(me).unwrap(), before, "the player state came back");
    assert_eq!(written.group_digests().unwrap(), kept.group_digests().unwrap(), "the groups after the write-back");
    assert_eq!(written.physics_hash().unwrap(), kept.physics_hash().unwrap(), "the hash after the write-back");
    for f in 200..320 {
        frame(&mut kept, f);
        frame(&mut written, f);
        assert_eq!(written.physics_hash().unwrap(), kept.physics_hash().unwrap(), "frame {f}: the futures diverge");
    }
    assert_eq!(written.pose(me).unwrap(), kept.pose(me).unwrap());
}

/// A group put back from its image (save, remove, insert: a put-back or any delete-then-restore by group), with its
/// bodies in other slots, hashes as the world that never removed it and steps the same future (@vdw-physics's case).
/// The other side: rebuilding one of its bodies from its pose and velocity alone (`add_body`) loses its contacts' warm
/// start, its sleep time and its fat box, so the content differs, and the hash must differ too.
#[test]
fn a_group_put_back_in_other_slots_hashes_and_steps_as_if_never_removed() {
    let config = PhysicsConfig::engine();
    let (mut kept, mut put) = (world(config, Order::PileByPile, &[0]), world(config, Order::PileByPile, &[0]));
    for f in 0..150 {
        step(&mut kept, f, &[0], false);
        step(&mut put, f, &[0], false);
    }
    let x = oid(0, 5);
    let (touching, _) = put.group_of(&[x], true).unwrap();
    assert!(touching.len() > 1, "the body touches others at the put-back");
    let mut rebuilt =
        PhysicsWorld::from_transfer(config, &put.save_transfer().unwrap(), &put.check_hash().unwrap()).unwrap();
    rebuilt.set_canonical_rules(true);
    assert_eq!(rebuilt.physics_hash().unwrap(), kept.physics_hash().unwrap(), "a transfer's copy hashes alike");

    // The put-back: the group out, as many fillers in to take its slots, the group back in other slots, the fillers
    // out (no step between, so they leave nothing behind).
    let (members, _) = put.group_of(&[x], false).unwrap();
    let group = put.save_group(&members).unwrap();
    put.remove_group(&members).unwrap();
    let fillers: Vec<ObjectId> = (0..members.len()).map(|k| ObjectId::from_u128(90_000 + k as u128)).collect();
    for (k, &id) in fillers.iter().enumerate() {
        put.add_body(id, &body(1, k % PER_PILE)).unwrap();
    }
    put.insert_group(&group).unwrap();
    for &id in &fillers {
        put.remove_body(id).unwrap();
    }
    assert_ne!(
        put.body_id(x).map(|b| b.index1),
        kept.body_id(x).map(|b| b.index1),
        "the body came back in another slot"
    );
    assert_eq!(put.group_digests().unwrap(), kept.group_digests().unwrap(), "the groups after the put-back");
    assert_eq!(put.physics_hash().unwrap(), kept.physics_hash().unwrap(), "the hash after the put-back");

    // The rebuild from pose and velocity: content lost, so the hash differs.
    let (pose, (v, w)) = (rebuilt.pose(x).unwrap(), rebuilt.velocity(x).unwrap());
    rebuilt.remove_body(x).unwrap();
    let mut d = body(0, 5);
    (d.position, d.rotation, d.linear_velocity, d.angular_velocity) = (pose.position, pose.rotation, v, w);
    rebuilt.add_body(x, &d).unwrap();
    rebuilt.set_canonical_keys();
    assert_ne!(rebuilt.physics_hash().unwrap(), kept.physics_hash().unwrap(), "a rebuild from pose and velocity");

    for f in 150..450 {
        step(&mut kept, f, &[0], false);
        step(&mut put, f, &[0], false);
        assert_eq!(put.physics_hash().unwrap(), kept.physics_hash().unwrap(), "frame {f}: the futures diverge");
    }
}

/// A body of several shapes put back with its group keeps its shapes in their list order, so each keeps its canonical
/// key (its place on the body) and the contact order under the rules: the world hashes and steps as the one that
/// never removed it (L3; @design-reviewer's L1 on track P step 1). The dumbbell (a box and two spheres) lands on
/// pile A and is in the group of the bodies it rests on.
#[test]
fn a_body_of_several_shapes_put_back_keeps_its_shape_order() {
    let config = PhysicsConfig::engine();
    let bell = ObjectId::from_u128(80_000);
    let make = || {
        let mut pw = world(config, Order::PileByPile, &[0]);
        let desc = BodyDesc::new(BodyKind::Dynamic, [-60.0, 5.0, 0.0])
            .with_shape(ShapeDesc::new(Geometry::Box { half_extents: [0.3, 0.2, 0.2] }).with_density(1.0))
            .with_shape(ShapeDesc::new(Geometry::Sphere { center: [-0.7, 0.0, 0.0], radius: 0.35 }).with_density(1.0))
            .with_shape(ShapeDesc::new(Geometry::Sphere { center: [0.7, 0.0, 0.0], radius: 0.35 }).with_density(1.0));
        pw.add_body(bell, &desc).unwrap();
        pw
    };
    let (mut kept, mut put) = (make(), make());
    for f in 0..150 {
        step(&mut kept, f, &[0], false);
        step(&mut put, f, &[0], false);
    }
    let (members, _) = put.group_of(&[bell], false).unwrap();
    assert!(members.len() > 1, "the dumbbell rests on the pile");
    let group = put.save_group(&members).unwrap();
    put.remove_group(&members).unwrap();
    let fillers: Vec<ObjectId> = (0..members.len()).map(|k| ObjectId::from_u128(90_000 + k as u128)).collect();
    for (k, &id) in fillers.iter().enumerate() {
        put.add_body(id, &body(1, k % PER_PILE)).unwrap();
    }
    put.insert_group(&group).unwrap();
    for &id in &fillers {
        put.remove_body(id).unwrap();
    }
    assert_ne!(put.body_id(bell).map(|b| b.index1), kept.body_id(bell).map(|b| b.index1), "back in another slot");
    assert_eq!(put.group_digests().unwrap(), kept.group_digests().unwrap(), "the groups after the put-back");
    assert_eq!(put.physics_hash().unwrap(), kept.physics_hash().unwrap(), "the hash after the put-back");
    for f in 150..400 {
        step(&mut kept, f, &[0], false);
        step(&mut put, f, &[0], false);
        assert_eq!(put.physics_hash().unwrap(), kept.physics_hash().unwrap(), "frame {f}: the futures diverge");
    }
    assert_eq!(put.pose(bell).unwrap(), kept.pose(bell).unwrap());
}

/// An awake joint with no graph colour (a fault) is refused by the encoding, not a panic (@vdw-physics's N2).
#[test]
fn a_joint_whose_sim_is_missing_is_refused() {
    let mut pw = world(PhysicsConfig::engine(), Order::PileByPile, &[0]);
    step(&mut pw, 0, &[0], false);
    assert!(pw.physics_hash().is_ok());
    let j = pw.raw().joints.iter().position(|j| j.joint_id != -1 && j.set_index == AWAKE_SET).expect("an awake joint");
    pw.raw_mut().joints[j].color_index = -1;
    let refused = pw.physics_hash();
    assert!(
        matches!(refused, Err(PhysicsError::BadImage(why)) if why.contains("a joint whose sim")),
        "refused by the joint-sim check: {refused:?}"
    );
}

/// L0's sorted events: two worlds of equal content built in different orders (so Box3D's contact ids, and its event
/// order, differ) report the same hits, in the same order, at every frame (`PhysicsWorld::hits` sorts by content).
#[test]
fn hits_come_in_content_order_whatever_order_the_world_was_built_in() {
    let config = PhysicsConfig::engine();
    let (mut a, mut b) = (world(config, Order::PileByPile, &[0, 1]), world(config, Order::Interleaved, &[0, 1]));
    let mut most = 0;
    for f in 0..400 {
        step(&mut a, f, &[0, 1], false);
        step(&mut b, f, &[0, 1], false);
        let (ha, hb) = (a.hits(), b.hits());
        most = most.max(ha.len());
        assert_eq!(ha, hb, "frame {f}: the hits");
    }
    assert!(most >= 2, "a frame with two hits or more: {most}");
}

/// L1's switch: a transfer imported against a root's `physics_global` (its id-free `physics_hash`) is rebuilt and
/// refused unless the rebuilt world's `physics_hash` is that value; the whole image's check hash no longer names it.
#[test]
fn a_transfer_is_imported_against_its_physics_hash() {
    let config = PhysicsConfig::engine();
    let mut pw = world(config, Order::PileByPile, &[0]);
    for f in 0..120 {
        step(&mut pw, f, &[0], false);
    }
    let (transfer, global) = (pw.save_transfer().unwrap(), pw.physics_hash().unwrap());
    let copy = PhysicsWorld::from_transfer_hashed(config, &transfer, &global).expect("imported");
    assert_eq!(copy.physics_hash().unwrap(), global);
    let check = transfer.check_hash().0;
    assert_ne!(check, global, "the two hashes differ");
    assert!(PhysicsWorld::from_transfer_hashed(config, &transfer, &check).is_err(), "the check hash is refused");
    let mut wrong = global;
    wrong[0] ^= 1;
    assert!(PhysicsWorld::from_transfer_hashed(config, &transfer, &wrong).is_err(), "another value is refused");
}
