// Primordial Engine fork (F2): every tree walk past the fixed TREE_STACK_SIZE stack, against brute force. Upstream
// skipped the branch when its stack was full (silently in release), so in a tree this deep these walks lost pairs,
// query hits and cast hits, and the rebuild indexed past its stack and panicked. See FORK.md.
//
// A plain chain never fills a walk's stack (it holds one or two entries); a walk's stack grows only where each level
// leaves a sibling subtree waiting. So the trees here are caterpillars: a spine 700 levels deep with a two-leaf subtree
// beside every spine node. Which side the spine is on decides which walks wait on the subtrees: on the right for the
// queries, casts (from the far end, where the spine is nearer), moved-flag walks, refit and the full rebuild's
// gather; on the left for the rebuild's subtree copy. The rebuild's build stack is the depth of the tree it builds, so
// its test spreads leaves exponentially, which makes the midpoint split peel one leaf a level.

use super::insert::make_internal_node;
use super::{make_empty_node, DynamicTree, TreeNode, DEFAULT_CATEGORY_BITS, DEFAULT_MASK_BITS};
use super::{BoxCastInput, MOVED_NODE, ROOT_NODE, TREE_STACK_SIZE};
use crate::core::NULL_INDEX;
use crate::geometry::RayCastInput;
use crate::math_functions::{Aabb, Vec3};

const LEVELS: usize = 700;

fn v(x: f32, y: f32, z: f32) -> Vec3 {
    Vec3 { x, y, z }
}

fn cube(c: Vec3, h: f32) -> Aabb {
    Aabb { lower_bound: v(c.x - h, c.y - h, c.z - h), upper_bound: v(c.x + h, c.y + h, c.z + h) }
}

fn overlaps(a: &Aabb, b: &Aabb) -> bool {
    a.lower_bound.x <= b.upper_bound.x
        && b.lower_bound.x <= a.upper_bound.x
        && a.lower_bound.y <= b.upper_bound.y
        && b.lower_bound.y <= a.upper_bound.y
        && a.lower_bound.z <= b.upper_bound.z
        && b.lower_bound.z <= a.upper_bound.z
}

/// A tree shape over existing proxies.
enum Layout {
    Leaf(i32),
    Node(Box<Layout>, Box<Layout>),
}

fn node(a: Layout, b: Layout) -> Layout {
    Layout::Node(Box::new(a), Box::new(b))
}

/// A spine of `subs`, the first at the top: `Node(sub_0, Node(sub_1, ...))` with the spine on the right, mirrored
/// on the left.
fn caterpillar(subs: Vec<Layout>, spine_right: bool) -> Layout {
    let mut it = subs.into_iter().rev();
    let mut spine = it.next().expect("subs");
    for sub in it {
        spine = if spine_right { node(sub, spine) } else { node(spine, sub) };
    }
    spine
}

/// Lays `tree`'s proxies out as `layout` (each proxy once), DFS ordered from the root; each leaf keeps its node as it
/// was (box, flags), and each internal node is made from its children (box, moved mark, height).
fn lay_out(tree: &mut DynamicTree, layout: &Layout) {
    let leaves: Vec<TreeNode> = (tree.proxies.iter())
        .map(|p| if p.node == NULL_INDEX { TreeNode::zeroed() } else { tree.nodes[p.node as usize] })
        .collect();
    let count = 2 * tree.proxy_count as usize + 2;
    tree.nodes = vec![make_empty_node(); count];
    tree.parents = vec![NULL_INDEX; count];
    tree.swap_nodes = Vec::new();
    fn place(tree: &mut DynamicTree, leaves: &[TreeNode], layout: &Layout, index: i32, next: &mut i32) {
        match layout {
            Layout::Leaf(p) => {
                tree.nodes[index as usize] = leaves[*p as usize];
                tree.proxies[*p as usize].node = index;
            }
            Layout::Node(a, b) => {
                let pair = *next;
                *next += 2;
                tree.parents[pair as usize] = index;
                tree.parents[pair as usize + 1] = index;
                place(tree, leaves, a, pair, next);
                place(tree, leaves, b, pair + 1, next);
                tree.nodes[index as usize] = make_internal_node(&tree.nodes, pair);
            }
        }
    }
    let mut next = 2;
    place(tree, &leaves, layout, ROOT_NODE, &mut next);
    tree.node_end = next;
    tree.pair_free_list = NULL_INDEX;
    tree.dfs_ordered = true;
}

/// Two boxes a level along the x axis (at k and k + 0.3, half size 0.1), as proxies 2k and 2k + 1.
fn line_tree() -> (DynamicTree, Vec<Aabb>) {
    let mut tree = DynamicTree::new(16);
    let mut boxes = Vec::new();
    for k in 0..=LEVELS {
        for dx in [0.0, 0.3] {
            let b = cube(v(k as f32 + dx, 0.0, 0.0), 0.1);
            // Marked moved, as a world's new shapes are, for the moved-flag walks and refit.
            let id = tree.create_proxy_internal(b, DEFAULT_CATEGORY_BITS, boxes.len() as u64, true);
            assert_eq!(id as usize, boxes.len());
            boxes.push(b);
        }
    }
    (tree, boxes)
}

fn line_subs() -> Vec<Layout> {
    (0..=LEVELS as i32).map(|k| node(Layout::Leaf(2 * k), Layout::Leaf(2 * k + 1))).collect()
}

fn query_ids(tree: &DynamicTree, q: Aabb) -> Vec<i32> {
    let mut ids = Vec::new();
    tree.query(q, DEFAULT_MASK_BITS, false, |id, _| {
        ids.push(id);
        true
    });
    ids.sort_unstable();
    ids
}

fn brute(boxes: &[Aabb], q: Aabb) -> Vec<i32> {
    (0..boxes.len() as i32).filter(|&i| overlaps(&boxes[i as usize], &q)).collect()
}

fn distance_sqr(b: &Aabb, p: Vec3) -> f32 {
    let d = |lo: f32, hi: f32, x: f32| (lo - x).max(0.0).max(x - hi);
    let (dx, dy, dz) = (
        d(b.lower_bound.x, b.upper_bound.x, p.x),
        d(b.lower_bound.y, b.upper_bound.y, p.y),
        d(b.lower_bound.z, b.upper_bound.z, p.z),
    );
    dx * dx + dy * dy + dz * dz
}

/// Every query, the closest query, both casts, gathering moved proxies, refit and clearing the moved marks agree
/// with brute force on a tree deeper than the stack.
fn check_walks(tree: &mut DynamicTree, boxes: &[Aabb], spine_right: bool) {
    let all: Vec<i32> = (0..boxes.len() as i32).collect();
    let end = LEVELS as f32;

    // Refit (the walk an unordered tree uses): spoil every internal box, refit, and compare with the rebuilt node.
    tree.dfs_ordered = false;
    for i in 0..tree.node_end as usize {
        if !tree.nodes[i].is_leaf() && i != 1 {
            tree.nodes[i].aabb = cube(v(0.0, 0.0, 0.0), 0.0);
        }
    }
    tree.refit();
    for i in (0..tree.node_end as usize).filter(|&i| i != 1 && !tree.nodes[i].is_leaf()) {
        let made = make_internal_node(&tree.nodes, tree.nodes[i].left_child());
        assert_eq!(tree.nodes[i].aabb, made.aabb, "refit: node {i}");
    }
    tree.dfs_ordered = true;

    // Queries.
    for q in [
        cube(v(0.5 * end, 0.0, 0.0), end),
        cube(v(10.2, 0.0, 0.0), 0.5),
        cube(v(0.5 * end + 0.1, 0.05, 0.0), 3.3),
        cube(v(end - 2.1, 0.0, -0.05), 1.7),
    ] {
        assert_eq!(query_ids(tree, q), brute(boxes, q), "query {q:?}");
    }

    // The closest query from beyond each end.
    for p in [v(end + 5.0, 0.3, 0.0), v(-5.0, -0.2, 0.1)] {
        let mut min_sqr = f32::MAX;
        let mut closest = -1;
        tree.query_closest(
            p,
            DEFAULT_MASK_BITS,
            false,
            |so_far, id, _| {
                let d = distance_sqr(&boxes[id as usize], p);
                if d < so_far {
                    closest = id;
                }
                d
            },
            &mut min_sqr,
        );
        let (want_id, want) = (0..boxes.len())
            .map(|i| (i as i32, distance_sqr(&boxes[i], p)))
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .unwrap();
        assert_eq!((closest, min_sqr), (want_id, want), "closest to {p:?}");
    }

    // Ray and box casts along the line, from both ends; -1 skips the hit, so every box on the line is visited.
    for (origin, translation) in [(v(end + 2.0, 0.0, 0.0), v(-end - 4.0, 0.0, 0.0)), (v(-2.0, 0.0, 0.0), v(end + 4.0, 0.0, 0.0))] {
        let mut ray_ids = Vec::new();
        let input = RayCastInput { origin, translation, max_fraction: 1.0 };
        tree.ray_cast(&input, DEFAULT_MASK_BITS, false, |_, id, _| {
            ray_ids.push(id);
            -1.0
        });
        ray_ids.sort_unstable();
        assert_eq!(ray_ids, all, "ray cast from {origin:?}");
        let mut box_ids = Vec::new();
        let input = BoxCastInput { box_: cube(origin, 0.05), translation, max_fraction: 1.0 };
        tree.box_cast(&input, DEFAULT_MASK_BITS, false, |_, id, _| {
            box_ids.push(id);
            -1.0
        });
        box_ids.sort_unstable();
        assert_eq!(box_ids, all, "box cast from {origin:?}");
    }

    // Moved marks: a new proxy is moved, so all are gathered; clearing leaves none.
    let mut moved = vec![0; boxes.len()];
    let n = tree.gather_moved_proxies(&mut moved) as usize;
    moved.truncate(n);
    moved.sort_unstable();
    assert_eq!(moved, all, "gather moved (spine right: {spine_right})");
    tree.clear_moved();
    let marked = (0..tree.node_end as usize).filter(|&i| tree.nodes[i].flag_index & MOVED_NODE != 0).count();
    assert_eq!(marked, 0, "nodes still marked after clear_moved");
}

#[test]
fn deep_tree_walks_agree_with_brute_force() {
    for spine_right in [true, false] {
        let (mut tree, boxes) = line_tree();
        lay_out(&mut tree, &caterpillar(line_subs(), spine_right));
        assert!(tree.height() as usize > TREE_STACK_SIZE, "height {}", tree.height());
        tree.validate();
        check_walks(&mut tree, &boxes, spine_right);

        // Rebuild. Spine on the left: nothing is moved and the tree is unordered, so the whole tree is one kept
        // subtree, copied (the copy waits on the subtrees). Spine on the right: a full build, whose gather waits on
        // them.
        let full = spine_right;
        if !full {
            tree.dfs_ordered = false;
        }
        tree.rebuild(full);
        tree.validate();
        assert_eq!(tree.proxy_count as usize, boxes.len());
        for (p, b) in boxes.iter().enumerate() {
            assert_eq!(tree.nodes[tree.proxies[p].node as usize].aabb, *b, "proxy {p} after the rebuild");
        }
        let end = LEVELS as f32;
        for q in [cube(v(0.5 * end, 0.0, 0.0), end), cube(v(300.2, 0.0, 0.0), 2.5)] {
            assert_eq!(query_ids(&tree, q), brute(&boxes, q), "query after the rebuild (full: {full})");
        }
    }
    // Counted on this test's thread, so another test's spill can't satisfy it.
    assert!(
        super::spill_stack::spills_on_this_thread() > 0,
        "no walk spilled: the trees aren't deep enough to test anything"
    );
}

/// The rebuild's build stack holds the path to the node being built, so it is as deep as the tree it builds. Leaves
/// spread on the three axes by powers of 2.001 make the midpoint split peel one leaf a level (the largest on the
/// longest axis), about 735 levels.
#[test]
fn rebuild_builds_a_tree_deeper_than_the_stack() {
    let mut tree = DynamicTree::new(16);
    let mut centers = Vec::new();
    for k in 0..245 {
        let x = 2.001f64.powi(k - 122) as f32;
        centers.extend([v(x, 0.0, 0.0), v(0.0, x, 0.0), v(0.0, 0.0, x)]);
    }
    for (i, _) in centers.iter().enumerate() {
        tree.create_proxy(cube(v(0.0, 0.0, 0.0), 1.0), DEFAULT_CATEGORY_BITS, i as u64);
    }
    // The leaves' boxes go straight into their nodes (a full rebuild reads only those), so insertion never sees them.
    let boxes: Vec<Aabb> = centers.iter().map(|&c| Aabb { lower_bound: c, upper_bound: c }).collect();
    for (p, b) in boxes.iter().enumerate() {
        let n = tree.proxies[p].node as usize;
        tree.nodes[n].aabb = *b;
    }
    tree.rebuild(true);
    tree.validate();
    assert!(tree.height() as usize > TREE_STACK_SIZE, "height {}", tree.height());
    let huge = 3.0e38;
    for q in [
        Aabb { lower_bound: v(-huge, -huge, -huge), upper_bound: v(huge, huge, huge) },
        Aabb { lower_bound: v(0.5, -1.0, -1.0), upper_bound: v(1.0e6, 1.0, 1.0) },
        Aabb { lower_bound: v(-1.0, -1.0, 1.0e-30), upper_bound: v(1.0, 1.0, 1.0e-10) },
    ] {
        assert_eq!(query_ids(&tree, q), brute(&boxes, q), "query {q:?}");
    }
}

/// Pair finding (the broad phase's self pass) in a world whose dynamic tree is two caterpillars side by side: the
/// cross walk between them waits on one subtree pair a level. The pairs must be those of the same world with its
/// own (shallow) tree.
#[test]
fn pair_finding_in_a_deep_tree_matches_a_shallow_one() {
    use crate::body::create_body;
    use crate::geometry::Sphere;
    use crate::math_functions::{Pos, VEC3_ZERO};
    use crate::shape::create_sphere_shape;
    use crate::types::{default_body_def, default_shape_def, default_world_def, BodyType};
    use crate::world::World;

    let build = |deep: bool| {
        let mut def = default_world_def();
        def.gravity = VEC3_ZERO;
        let mut world = World::new(&def);
        // Per level: caterpillar A's balls at k and k + 0.3, B's at k + 0.15 and k + 0.45 (proxies 4k .. 4k + 3).
        for k in 0..=LEVELS {
            for dx in [0.0, 0.15, 0.3, 0.45] {
                let mut body = default_body_def();
                body.type_ = BodyType::Dynamic;
                body.position = Pos { x: (k as f32 + dx) as _, y: 0.0, z: 0.0 };
                let id = create_body(&mut world, &body);
                create_sphere_shape(&mut world, id, &default_shape_def(), &Sphere { center: VEC3_ZERO, radius: 0.05 });
            }
        }
        if deep {
            let tree = &mut world.broad_phase.trees[BodyType::Dynamic as usize];
            for (p, proxy) in tree.proxies.iter().enumerate().take(4 * (LEVELS + 1)) {
                let c = tree.nodes[proxy.node as usize].aabb;
                let want = (p / 4) as f32 + [0.0, 0.15, 0.3, 0.45][p % 4];
                assert!((0.5 * (c.lower_bound.x + c.upper_bound.x) - want).abs() < 1e-3, "proxy {p} is not where expected");
            }
            let subs = |first: i32| -> Vec<Layout> {
                (0..=LEVELS as i32).map(|k| node(Layout::Leaf(4 * k + first), Layout::Leaf(4 * k + first + 2))).collect()
            };
            lay_out(tree, &node(caterpillar(subs(0), true), caterpillar(subs(1), true)));
            assert!(tree.height() as usize > TREE_STACK_SIZE, "height {}", tree.height());
        }
        world.step(1.0 / 60.0, 4);
        let mut pairs: Vec<(i32, i32)> = (world.contacts.iter())
            .filter(|c| c.contact_id != NULL_INDEX)
            .map(|c| (c.shape_id_a.min(c.shape_id_b), c.shape_id_a.max(c.shape_id_b)))
            .collect();
        pairs.sort_unstable();
        pairs
    };
    let (shallow, deep) = (build(false), build(true));
    assert!(shallow.len() > LEVELS, "too few pairs to test anything: {}", shallow.len());
    assert_eq!(deep, shallow, "pairs in the deep tree");
}
