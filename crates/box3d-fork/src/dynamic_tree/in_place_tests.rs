// Primordial Engine fork: a rebuild and a refit that go over what moved alone leave the tree that upstream's leave.
//
// SPDX-License-Identifier: MIT

use super::moved::refit_subtree;
use super::{DynamicTree, SpillStack, ROOT_NODE};
use crate::geometry::RayCastInput;
use crate::math_functions::{Aabb, Vec3};

/// Numbers from 0 to 1, the same in each run.
struct Rng(u64);

impl Rng {
    fn unit(&mut self) -> f32 {
        self.0 = self.0.wrapping_mul(0x5851_F42D_4C95_7F2D).wrapping_add(0x1405_7B7E_F767_814F);
        (self.0 >> 40) as f32 / (1u64 << 24) as f32
    }

    fn below(&mut self, n: usize) -> usize {
        ((self.unit() * n as f32) as usize).min(n - 1)
    }
}

/// A box of 0.3 m at `at`, `grown` m larger on every side.
fn boxed(at: [f32; 3], grown: f32) -> Aabb {
    let [x, y, z] = at;
    let r = 0.15 + grown;
    Aabb { lower_bound: Vec3 { x: x - r, y: y - r, z: z - r }, upper_bound: Vec3 { x: x + r, y: y + r, z: z + r } }
}

/// The tree as a walk from the root finds it, wherever its nodes lie: each node's box, height or shape, and mark, and a
/// leaf's proxy.
fn shape_of(tree: &DynamicTree) -> Vec<(Aabb, i32, bool, Option<i32>)> {
    let mut out = Vec::new();
    let mut stack = SpillStack::new(0i32, super::tree_height(&tree.nodes));
    stack.push(ROOT_NODE);
    while let Some(i) = stack.pop() {
        let n = &tree.nodes[i as usize];
        out.push((n.aabb, n.height, n.is_moved(), n.is_leaf().then(|| n.proxy_id())));
        if !n.is_leaf() {
            stack.push(n.left_child() + 1);
            stack.push(n.left_child());
        }
    }
    out
}

/// `n` boxes on a grid 1 m apart, 40 to a row, rebuilt.
fn grid(n: usize) -> DynamicTree {
    let mut tree = DynamicTree::new(16);
    for i in 0..n {
        tree.create_proxy(boxed([(i % 40) as f32, 0.0, (i / 40) as f32], 0.05), 1, i as u64);
    }
    tree.rebuild(true);
    tree.clear_moved();
    tree
}

/// Three trees through the same changes, each refitted and rebuilt after every round as a step does it: always in place,
/// never, and by the rule. Their shapes stay the same.
#[test]
fn a_rebuild_in_place_leaves_the_shape_a_whole_one_does() {
    let mut in_place = 0;
    for seed in 0..12 {
        let mut rng = Rng(seed);
        let n = [3, 40, 300, 2000][seed as usize % 4];
        let mut trees = [Some(0), None, Some(super::MANY)].map(|many| (grid(n), many));
        let mut live: Vec<i32> = (0..n as i32).collect();
        for round in 0..60 {
            // Few in most rounds, everything in some.
            let changes = if round % 13 == 12 { live.len() } else { 1 + rng.below(8) };
            for _ in 0..changes {
                let id = live[rng.below(live.len())];
                let at = [rng.unit() * 40.0, rng.unit() * 3.0, rng.unit() * 40.0];
                match rng.below(8) {
                    0 if live.len() > 2 => {
                        live.retain(|&l| l != id);
                        trees.iter_mut().for_each(|(t, _)| t.destroy_proxy(id));
                    }
                    1 => {
                        let made = trees.each_mut().map(|(t, _)| t.create_proxy_internal(boxed(at, 0.05), 1, 7, true));
                        assert!(made[0] == made[1] && made[0] == made[2]);
                        live.push(made[0]);
                    }
                    2 => trees.iter_mut().for_each(|(t, _)| t.move_proxy_internal(id, boxed(at, 0.05), true)),
                    _ => {
                        let was = trees[0].0.aabb(id);
                        let by = |v: Vec3, d: f32| Vec3 { x: v.x + d, y: v.y + d, z: v.z + d };
                        let grown = Aabb { lower_bound: by(was.lower_bound, -0.1), upper_bound: by(was.upper_bound, 0.1) };
                        trees.iter_mut().for_each(|(t, _)| t.mark_proxy_moved(id, grown));
                    }
                }
            }
            // The refit over what's marked, against the slow one.
            let mut slow = trees[0].0.clone();
            refit_subtree(&mut slow.nodes, ROOT_NODE);
            for (t, _) in &mut trees {
                t.refit();
                t.validate();
            }
            for (t, _) in &trees {
                assert_eq!(shape_of(t), shape_of(&slow), "seed {seed}, round {round}: the refit");
            }
            // The pairs with a moved node: those the sweep over all of them finds.
            for (t, _) in &trees {
                let mut pairs = Vec::new();
                assert!(t.moved_pairs(&mut pairs, usize::MAX));
                pairs.sort_unstable();
                let moved = |p: &i32| t.nodes[*p as usize].is_moved() || t.nodes[*p as usize + 1].is_moved();
                let swept: Vec<i32> = (2..t.node_end).step_by(2).filter(moved).collect();
                assert_eq!(pairs, swept, "seed {seed}, round {round}: the pairs");
            }
            let leaves = trees.each_mut().map(|(t, many)| t.rebuild_with(false, *many));
            // With nothing marked, a removal alone, only upstream's puts the tree in order.
            assert!(leaves[0] == leaves[2] && (leaves[0] == leaves[1] || leaves[0] == 0));
            in_place += usize::from(!trees[2].0.dfs_ordered());
            for (t, _) in &trees {
                t.validate();
                t.validate_no_moved();
                assert_eq!(shape_of(t), shape_of(&trees[1].0), "seed {seed}, round {round}: the rebuild");
            }
        }
    }
    assert!(in_place > 100, "the rule took the way in place {in_place} times");
}

/// Twenty boxes in a corner keep growing: refitting, finding the pairs and rebuilding go over about as many nodes beside
/// 64,000 others as beside 1,000.
#[test]
fn a_step_goes_over_what_moved_and_not_the_tree() {
    let over = [1_000, 4_000, 64_000].map(|n| {
        let mut tree = grid(n);
        let mut pairs = Vec::new();
        let mut total = 0;
        for step in 0..30 {
            // The first one finds the tree in order, as a load leaves it.
            for i in 0..20 {
                let at = [(i % 5) as f32, 0.0, (i / 5) as f32];
                tree.mark_proxy_moved(i, boxed(at, 0.1 + 0.05 * step as f32));
            }
            let before = tree.gone_over();
            tree.refit();
            assert!(tree.moved_pairs(&mut pairs, usize::MAX));
            tree.rebuild_moved();
            total += tree.gone_over() - before + pairs.len() as u64;
        }
        total
    });
    // The path from the root down to the corner grows by a level each time the tree doubles.
    let levels = 30 * 4 * 2;
    assert!(over[1] <= over[0] + 2 * levels && over[2] <= over[0] + 6 * levels, "{over:?}");
}

/// Twenty boxes in a corner grow, in a tree of `n`.
fn grow_a_corner(tree: &mut DynamicTree, by: f32) {
    for i in 0..20 {
        tree.mark_proxy_moved(i, boxed([(i % 5) as f32, 0.0, (i / 5) as f32], by));
    }
    tree.refit();
    tree.rebuild_moved();
}

/// The first step after a tree was read from an image makes no room for what doesn't move.
#[test]
fn a_step_after_a_load_makes_room_for_what_moved_alone() {
    let mut tree = DynamicTree::load_from_bytes(&grid(4_000).save_to_bytes().unwrap(), 1.0);
    grow_a_corner(&mut tree, 0.1);
    assert!(!tree.dfs_ordered(), "it was rebuilt in place");
    let room = [tree.leaf_indices.capacity(), tree.leaf_nodes.capacity(), tree.leaf_centers.capacity()];
    assert!(room.iter().all(|&r| r < 500), "room for {room:?} build leaves");
    assert!(tree.swap_nodes.is_empty());
}

/// What was deleted leaves the array, and with it the images, at the next step with a movement.
#[test]
fn the_room_of_deleted_boxes_is_given_back() {
    let mut tree = grid(4_040);
    (40..4_040).for_each(|id| tree.destroy_proxy(id));
    assert!(tree.node_end() > 8_000);
    tree.mark_proxy_moved(0, boxed([0.0; 3], 0.2));
    tree.refit();
    tree.rebuild_moved();
    assert_eq!((tree.node_end(), tree.dfs_ordered()), (80, true));
    // With few holes the tree stays where it is.
    let mut tree = grid(4_040);
    (3_000..4_040).for_each(|id| tree.destroy_proxy(id));
    grow_a_corner(&mut tree, 0.2);
    assert_eq!((tree.node_end(), tree.dfs_ordered()), (8_080, false));
}

/// Prints what 20,000 rays cost through a tree that was rebuilt in place 10,000 times, with everything in it moved now
/// and then a few at a time, and through the same tree put in order. In release, on a quiet machine. On a busy one, over
/// 4,000 boxes: 0.6 us a ray each way; over 64,000: 1.8 to 2.6 us in place, 1.1 to 1.6 in order.
#[test]
#[ignore = "a measurement"]
fn rays_after_many_rebuilds_in_place() {
    for n in [4_000, 64_000] {
        let mut tree = grid(n);
        let mut rng = Rng(7);
        for _ in 0..10_000 {
            for _ in 0..(n / 200) {
                let id = rng.below(n) as i32;
                let at = [rng.unit() * 40.0, rng.unit() * 0.5, rng.unit() * (n / 40) as f32];
                tree.move_proxy_internal(id, boxed(at, 0.05), true);
            }
            tree.refit();
            tree.rebuild_moved();
        }
        assert!(!tree.dfs_ordered());
        let mut ordered = tree.clone();
        // One marked leaf and no way in place: the same shape in order.
        ordered.mark_proxy_moved(0, tree.aabb(0));
        ordered.refit();
        ordered.rebuild(false);
        let cast = |t: &DynamicTree| {
            let mut rng = Rng(3);
            let from = std::time::Instant::now();
            let mut hits = 0u64;
            for _ in 0..20_000 {
                let origin = Vec3 { x: rng.unit() * 40.0, y: 2.0, z: rng.unit() * (n / 40) as f32 };
                let translation = Vec3 { x: rng.unit() * 20.0 - 10.0, y: -4.0, z: rng.unit() * 20.0 - 10.0 };
                let input = RayCastInput { origin, translation, max_fraction: 1.0 };
                t.ray_cast(&input, u64::MAX, false, |i, _, _| {
                    hits += 1;
                    i.max_fraction
                });
            }
            (from.elapsed().as_secs_f64() * 1e6 / 20_000.0, hits)
        };
        for _ in 0..3 {
            let (scattered, dense) = (cast(&tree), cast(&ordered));
            println!("{n} shapes: {:.2} us a ray in place, {:.2} in order ({} hits)", scattered.0, dense.0, dense.1);
        }
    }
}
