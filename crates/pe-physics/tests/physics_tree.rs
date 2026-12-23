//! The physics hash as a tree ([`pe_physics::PhysicsTree`]): a saved state's starts from the last one made and is the one
//! made anew, the live world's hash is its own, and it costs what differs (Isolation Invariance).

use std::collections::{BTreeMap, BTreeSet};

use pe_core::idmap::visits;
use pe_physics::{
    BodyDesc, BodyKind, Geometry, GroupedImage, JointDesc, JointKey, Keyframe, ObjectId, PhysicsConfig, PhysicsTree,
    PhysicsWorld, Push, ShapeDesc,
};
use pe_seams::trie::nodes_hashed;
use pe_seams::{DomainId, Hash, Nibbles, Node, TreePath, Trie};

const DT: f32 = 1.0 / 60.0;
const GROUND: ObjectId = ObjectId::from_u128(1);

/// Ids in no order, as the game's hashes are.
fn oid(n: u32) -> ObjectId {
    let mix = |mut z: u64| {
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    };
    let n = u64::from(n) + 1;
    ObjectId::from_u128((u128::from(mix(n.wrapping_mul(0x9e37_79b9_7f4a_7c15))) << 64) | u128::from(n))
}

/// Numbers below `n`, the same in each run.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u32) -> u32 {
        self.0 = self.0.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f);
        (self.0 >> 33) as u32 % n
    }
}

fn ground() -> PhysicsWorld {
    let mut pw = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
    wall(&mut pw, GROUND, [0.0, -1.0, 0.0], [400.0, 1.0, 400.0]);
    pw
}

fn wall(pw: &mut PhysicsWorld, id: ObjectId, at: [f64; 3], half_extents: [f32; 3]) {
    let shape = ShapeDesc::new(Geometry::Box { half_extents });
    pw.add_body(id, &BodyDesc::new(BodyKind::Static, at).with_shape(shape)).unwrap();
}

fn cube(pw: &mut PhysicsWorld, n: u32, at: [f64; 3]) {
    let shape = ShapeDesc::new(Geometry::Box { half_extents: [0.4; 3] }).with_density(1.0);
    pw.add_body(oid(n), &BodyDesc::new(BodyKind::Dynamic, at).with_shape(shape)).unwrap();
}

/// Cubes far apart, `n` of them, asleep.
fn field(n: u32) -> PhysicsWorld {
    let mut pw = ground();
    for i in 0..n {
        cube(&mut pw, i, [f64::from(i % 140) * 2.0 - 140.0, 0.4, f64::from(i / 140) * 2.0 - 140.0]);
    }
    for _ in 0..120 {
        pw.step(DT).unwrap();
    }
    assert!((0..n).all(|i| !pw.is_awake(oid(i)).unwrap()), "at rest");
    pw
}

fn save(pw: &mut PhysicsWorld, prev: Option<&GroupedImage>) -> GroupedImage {
    pw.save_grouped(prev).unwrap().0
}

/// The groups and statics in which two trees differ.
fn differ(a: &PhysicsTree, b: &PhysicsTree) -> [BTreeSet<ObjectId>; 2] {
    let mut out = [BTreeSet::new(), BTreeSet::new()];
    Trie::diff(a.groups(), b.groups(), &mut out[0]);
    Trie::diff(a.statics(), b.statics(), &mut out[1]);
    out
}

/// Thirty cubes in a crowd are pushed about: they touch, part, come near without touching, are taken out and put back, hang
/// on the world, and walls come and go, with a step back to an earlier state now and then. Each state's tree, made from
/// whichever was made last, is the one made anew and gives the live world's hash; so does an older state's, asked again.
#[test]
fn a_kept_tree_is_the_one_made_anew() {
    for seed in 0..4 {
        let mut rng = Rng(seed);
        let mut pw = ground();
        let place = |i: u32| [f64::from(i % 6) * 1.1, 0.4, f64::from(i / 6) * 1.1];
        (0..30).for_each(|i| cube(&mut pw, i, place(i)));
        let mut kept: Vec<(GroupedImage, [u8; 32])> = Vec::new();
        let (mut walls, mut joints, mut merged) = (0, 0, 0);
        for round in 0..150 {
            for _ in 0..rng.below(4) {
                let n = rng.below(30);
                let there = pw.pose(oid(n)).is_ok();
                match rng.below(12) {
                    0 if there => pw.remove_body(oid(n)).unwrap(),
                    _ if !there => cube(&mut pw, n, [f64::from(rng.below(7)), 3.0, f64::from(rng.below(6))]),
                    1 => {
                        joints += 1;
                        let at = pw.pose(oid(n)).unwrap().position.map(|x| x as f32);
                        let hang = JointDesc::Spherical { a: oid(n), b: None, anchor_a: [0.0, 0.5, 0.0], anchor_b: at };
                        pw.add_joint(JointKey(joints), &hang).unwrap();
                    }
                    2 => {
                        let id = ObjectId::from_u128(100 + u128::from(rng.below(3)));
                        walls += 1;
                        match pw.pose(id).is_ok() {
                            true => pw.remove_body(id).unwrap(),
                            false => wall(&mut pw, id, [f64::from(rng.below(7)), 0.5, -1.5], [0.3; 3]),
                        }
                    }
                    _ => {
                        let mut side = || rng.below(9) as f32 * 0.25 - 1.0;
                        let by = [side(), 0.6, side()];
                        pw.push(oid(n), Push::Impulse(by)).unwrap();
                    }
                }
            }
            for _ in 0..1 + rng.below(6) {
                pw.step(DT).unwrap();
            }
            let image = save(&mut pw, kept.last().map(|k| &k.0));
            let tree = image.physics_tree().expect("the engine's rules");
            let live = pw.physics_hash().unwrap();
            assert_eq!(tree.hash(), image.physics_tree_anew().unwrap().hash(), "seed {seed}, round {round}: anew");
            assert_eq!(tree.hash(), live, "seed {seed}, round {round}: the live world");
            merged += usize::from(image.groups.values().any(|g| g.digests().len() > 1));
            kept.push((image, live));
            if rng.below(5) == 0 {
                // An earlier state, its tree from the one just made; the world goes on from there.
                kept.truncate(1 + rng.below(kept.len() as u32) as usize);
                let (image, hash) = kept.last().unwrap();
                assert_eq!(image.physics_hash(), Some(*hash), "seed {seed}, round {round}: an earlier state");
                pw.restore_keyframe(&Keyframe::Grouped(image.clone())).unwrap();
                assert_eq!(pw.physics_hash().unwrap(), *hash);
            }
        }
        let check = pw.check_resting(None, 1).unwrap();
        assert!(check.leaves > 1_000 && check.wrong_leaves == 0, "seed {seed}: {check:?}");
        assert!(walls > 5 && joints > 5 && merged > 20, "{walls} walls, {joints} joints, {merged} groups of several");
    }
}

/// (Isolation Invariance) A cube hops beside others at rest. A state's tree costs its own path, and the comparison that
/// finds it, however many others there are. The check that goes round looks at the same number of entries.
#[test]
fn a_tree_costs_what_differs() {
    let most = if cfg!(debug_assertions) { 4_000 } else { 16_000 };
    let [few, many] = [1_000, most].map(|n| {
        let mut pw = field(n);
        let mut last = save(&mut pw, None);
        assert_eq!(last.physics_hash(), Some(pw.physics_hash().unwrap()));
        pw.push(oid(7), Push::Impulse([0.0, 1.0, 0.0])).unwrap();
        let mut worst = (0, 0);
        for _ in 0..20 {
            pw.step(DT).unwrap();
            let next = save(&mut pw, Some(&last));
            let from = (nodes_hashed(), visits());
            let tree = next.physics_tree().unwrap();
            worst = (worst.0.max(nodes_hashed() - from.0), worst.1.max(visits() - from.1));
            assert_eq!(differ(&tree, &last.physics_tree().unwrap()), [BTreeSet::from([oid(7)]), BTreeSet::new()]);
            last = next;
        }
        assert_eq!(last.physics_hash(), Some(pw.physics_hash().unwrap()));
        // 41 trees made from another: 32 entries of the groups' in each, and two of the ground's.
        let check = pw.check_resting(None, 1).unwrap();
        assert!(check.leaves == 41 * 34 && check.wrong_leaves == 0, "{check:?}");
        worst
    });
    assert!(few.0 >= 2 && many.0 <= few.0 + 3, "nodes hashed: {few:?} beside 1,000, {many:?} beside {most}");
    assert!(many.1 <= few.1 + 40, "nodes compared: {few:?} beside 1,000, {many:?} beside {most}");
}

/// What rests has the same digest at every step, in the world it rests in and in one made from an image of it; and the
/// digest that differs at every step, the world's own, is of one small record, whatever the world holds.
#[test]
fn what_rests_has_the_same_leaf_in_every_frame() {
    let mut pw = field(50);
    wall(&mut pw, ObjectId::from_u128(9), [100.0, 1.0, 0.0], [1.0; 3]);
    pw.step(DT).unwrap();
    let first = save(&mut pw, None);
    let trees = [0, 1, 40].map(|steps| {
        (0..steps).for_each(|_| pw.step(DT).unwrap());
        save(&mut pw, None).physics_tree_anew().unwrap()
    });
    for t in &trees[1..] {
        assert_eq!(differ(t, &trees[0]), [BTreeSet::new(), BTreeSet::new()]);
        assert_ne!(t.shared().world, trees[0].shared().world, "it counts the steps");
    }
    let mut other = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
    other.restore_keyframe(&Keyframe::Grouped(first)).unwrap();
    (0..90).for_each(|_| other.step(DT).unwrap());
    let there = save(&mut other, None).physics_tree().unwrap();
    assert_eq!(differ(&there, &trees[0]), [BTreeSet::new(), BTreeSet::new()]);

    let size = |pw: &PhysicsWorld| pw.shared_records().unwrap().last().unwrap().len();
    assert_eq!(size(&pw), size(&ground()));
    assert!(size(&pw) < 1_000, "{} bytes", size(&pw));
}

/// From the physics hash down, each node is asked for by its path and is the one its parent names; the leaves are the
/// world's groups and its static bodies.
#[test]
fn a_walk_from_the_hash_down_finds_every_group_and_static() {
    let mut pw = field(300);
    pw.push(oid(3), Push::Impulse([1.0, 1.0, 0.0])).unwrap();
    pw.step(DT).unwrap();
    let tree = save(&mut pw, None).physics_tree().unwrap();
    let domain = DomainId(0);
    let root = tree.node(&TreePath::Physics(domain)).unwrap();
    assert_eq!(root.hash(), Some(Hash(pw.physics_hash().unwrap())));
    let Node::Physics { statics, groups, .. } = root else { panic!("{root:?}") };

    let walk = |root: Hash, path: &dyn Fn(Nibbles) -> TreePath| {
        let (mut open, mut leaves) = (vec![(Nibbles::default(), root)], BTreeMap::new());
        while let Some((prefix, hash)) = open.pop() {
            let node = tree.node(&path(prefix)).unwrap();
            assert_eq!(node.hash(), Some(hash));
            match node {
                Node::Inner { prefix, children } => {
                    open.extend(children.into_iter().map(|(n, h)| (prefix.child(n).unwrap(), h)));
                }
                Node::Leaf { id, object_hash } => {
                    leaves.insert(id, object_hash.0);
                }
                other => panic!("{other:?}"),
            }
        }
        leaves
    };
    let found = walk(groups, &|prefix| TreePath::Groups { domain, prefix });
    assert_eq!(found, pw.group_digests().unwrap().into_iter().map(|g| (g.key, g.hash)).collect());
    let found = walk(statics, &|prefix| TreePath::Statics { domain, prefix });
    assert_eq!(found.into_keys().collect::<Vec<_>>(), [GROUND]);
    assert_eq!(tree.node(&TreePath::Domain(domain)), None);
}
