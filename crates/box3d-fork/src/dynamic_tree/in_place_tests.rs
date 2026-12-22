// Primordial Engine fork: a rebuild and a refit that go over what moved alone leave the tree that upstream's leave.
//
// SPDX-License-Identifier: MIT

use super::moved::refit_subtree;
use super::{DynamicTree, SpillStack, ROOT_NODE};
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
