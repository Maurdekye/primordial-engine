// Tree rebuild with the median-split heuristic from dynamic_tree.c. The rebuild puts the
// whole tree in DFS order and retains unmoved subtrees. The SAH heuristic
// (B3_TREE_HEURISTIC == 1) is compiled out upstream and is not ported.
//
// Primordial Engine fork: upstream copies the retained subtrees too, so a rebuild goes over the whole tree however
// little moved. Here they stay where they are if few nodes are marked: the nodes above them are built anew in the
// pairs of those that are taken apart, which are exactly as many. The tree has the same shape either way (the same
// build leaves, in the same order, split alike), only its nodes lie elsewhere, and only the sweep refit reads their
// order (`dfs_ordered`). With many marked nodes the whole tree is put in order, as upstream. A world does this under
// the canonical rules (`World::canonical_contact_order`), under which no order of nodes or slots reaches a result; one
// without them keeps upstream's way, and its images' bytes.
//
// SPDX-FileCopyrightText: 2025 Erin Catto
// SPDX-License-Identifier: MIT

use super::insert::make_internal_node;
use super::{
    make_empty_node, tree_height, DynamicTree, SpillStack, TreeNode, MANY, MOVED_NODE,
    NODE_INDEX_MASK, ROOT_NODE,
};
use crate::core::NULL_INDEX;
use crate::math_functions::{aabb_center, add, max, min, mul_sv, sub, Vec3};

/// Primordial Engine fork: a tree in order has two nodes for each proxy. Past this many its array is put in order.
const MOST_HOLES: i32 = 4;

/// Median split heuristic. (static b3PartitionMid)
fn partition_mid(indices: &mut [i32], centers: &mut [Vec3]) -> i32 {
    let count = indices.len();

    // Handle trivial case
    if count <= 2 {
        return (count / 2) as i32;
    }

    let mut lower_bound = centers[0];
    let mut upper_bound = centers[0];

    for center in centers.iter().skip(1) {
        lower_bound = min(lower_bound, *center);
        upper_bound = max(upper_bound, *center);
    }

    let d = sub(upper_bound, lower_bound);
    let c = mul_sv(0.5, add(lower_bound, upper_bound));

    // Partition longest axis using the Hoare partition scheme
    // https://en.wikipedia.org/wiki/Quicksort
    // https://nicholasvadivelu.com/2021/01/11/array-partition/
    let (mut i1, mut i2) = (0usize, count);
    if d.x >= d.y && d.x >= d.z {
        let pivot = c.x;

        while i1 < i2 {
            while i1 < i2 && centers[i1].x < pivot {
                i1 += 1;
            }

            while i1 < i2 && centers[i2 - 1].x >= pivot {
                i2 -= 1;
            }

            if i1 < i2 {
                // Swap indices and centers
                indices.swap(i1, i2 - 1);
                centers.swap(i1, i2 - 1);

                i1 += 1;
                i2 -= 1;
            }
        }
    } else if d.y >= d.z {
        let pivot = c.y;

        while i1 < i2 {
            while i1 < i2 && centers[i1].y < pivot {
                i1 += 1;
            }

            while i1 < i2 && centers[i2 - 1].y >= pivot {
                i2 -= 1;
            }

            if i1 < i2 {
                indices.swap(i1, i2 - 1);
                centers.swap(i1, i2 - 1);

                i1 += 1;
                i2 -= 1;
            }
        }
    } else {
        let pivot = c.z;

        while i1 < i2 {
            while i1 < i2 && centers[i1].z < pivot {
                i1 += 1;
            }

            while i1 < i2 && centers[i2 - 1].z >= pivot {
                i2 -= 1;
            }

            if i1 < i2 {
                indices.swap(i1, i2 - 1);
                centers.swap(i1, i2 - 1);

                i1 += 1;
                i2 -= 1;
            }
        }
    }
    debug_assert!(i1 == i2);

    if i1 > 0 && i1 < count {
        i1 as i32
    } else {
        (count / 2) as i32
    }
}

/// Temporary data used to track the rebuild of a tree node. (struct b3RebuildItem)
#[derive(Clone, Copy, Default)]
struct RebuildItem {
    // Where this node is written and the pair its children go in.
    node_index: i32,
    pair: i32,
    child_count: i32,

    // Leaf indices
    start_index: i32,
    split_index: i32,
    end_index: i32,
}

/// (struct b3CopyItem)
#[derive(Clone, Copy, Default)]
struct CopyItem {
    old_pair: i32,
    new_index: i32,
}

/// (static b3SetLeftChild)
#[inline]
fn set_left_child(node: &mut TreeNode, pair: i32) {
    node.flag_index = (node.flag_index & !NODE_INDEX_MASK) | pair as u32;
}

impl DynamicTree {
    /// Bump allocate a pair of sibling nodes. Returns index to the first one.
    /// (static b3BumpPair)
    #[inline]
    fn bump_pair(&mut self, parent: i32) -> i32 {
        let pair = self.node_end;
        debug_assert!(pair + 2 <= self.node_capacity());
        self.node_end += 2;
        self.parents[pair as usize] = parent;
        self.parents[pair as usize + 1] = parent;
        pair
    }

    /// Copy a retained subtree from the old array into the rebuilt DFS array using a bump
    /// allocator. (static b3CopySubtree)
    fn copy_subtree(&mut self, mut node: TreeNode, new_index: i32) {
        if node.is_leaf() {
            self.swap_nodes[new_index as usize] = node;
            self.proxies[node.proxy_id() as usize].node = new_index;
            return;
        }

        let mut stack = SpillStack::new(CopyItem::default(), tree_height(&self.nodes));

        let mut old_pair = node.left_child();
        let mut new_pair = self.bump_pair(new_index);
        set_left_child(&mut node, new_pair);

        // Copy the subtree root. This can be a left or right sibling (even or odd).
        self.swap_nodes[new_index as usize] = node;

        loop {
            let np = new_pair as usize;

            // Copy the siblings.
            self.swap_nodes[np] = self.nodes[old_pair as usize];
            self.swap_nodes[np + 1] = self.nodes[old_pair as usize + 1];

            let right = self.swap_nodes[np + 1];
            if right.is_leaf() {
                // Hook up proxy on right sibling.
                let proxy_id = right.proxy_id();
                self.proxies[proxy_id as usize].node = new_pair + 1;
            } else {
                // Push the left child of the right sibling.
                let left_child = right.left_child();
                stack.push(CopyItem {
                    old_pair: left_child,
                    new_index: new_pair + 1,
                });
            }

            let left = self.swap_nodes[np];
            if !left.is_leaf() {
                // Descend into left subtree.
                let left_index = new_pair;
                old_pair = left.left_child();
                new_pair = self.bump_pair(left_index);
                set_left_child(&mut self.swap_nodes[left_index as usize], new_pair);
                continue;
            }

            // Hook up proxy on left sibling.
            self.proxies[left.proxy_id() as usize].node = new_pair;

            // Descend a right subtree that was previously pushed.
            let Some(item) = stack.pop() else {
                break;
            };
            old_pair = item.old_pair;
            new_pair = self.bump_pair(item.new_index);
            set_left_child(&mut self.swap_nodes[item.new_index as usize], new_pair);
        }
    }

    /// Primordial Engine fork: a build leaf put at `new_index` of the same array, its subtree staying where it is.
    fn place_leaf_in_place(&mut self, leaf: TreeNode, new_index: i32) {
        self.nodes[new_index as usize] = leaf;
        if leaf.is_leaf() {
            self.proxies[leaf.proxy_id() as usize].node = new_index;
        } else {
            let pair = leaf.left_child() as usize;
            self.parents[pair] = new_index;
            self.parents[pair + 1] = new_index;
        }
    }

    /// Primordial Engine fork: [`Self::build_tree`] in the array the tree is in. `pairs` are those of the nodes taken
    /// apart, one less than the build leaves.
    fn build_in_place(&mut self, leaf_count: i32, pairs: &[i32]) {
        debug_assert!(leaf_count as usize == pairs.len() + 1 && leaf_count >= 2);
        let mut pairs = pairs.iter();
        let mut take_pair = |tree: &mut DynamicTree, parent: i32| {
            let pair = *pairs.next().expect("a pair for each node above two others");
            tree.parents[pair as usize] = parent;
            tree.parents[pair as usize + 1] = parent;
            pair
        };

        let mut stack = SpillStack::new(RebuildItem::default(), tree_height(&self.nodes));
        let mut item = RebuildItem { node_index: ROOT_NODE, start_index: 0, end_index: leaf_count, ..Default::default() };
        loop {
            // A node above more than one build leaf: split them, and go on with the first half.
            let range = item.start_index as usize..item.end_index as usize;
            let split = partition_mid(&mut self.leaf_indices[range.clone()], &mut self.leaf_centers[range]);
            item.split_index = item.start_index + split;
            item.pair = take_pair(self, item.node_index);
            item.child_count = -1;
            stack.push(item);

            // The top item is the node being built; it pops once both its children are written.
            let next = loop {
                let Some(top) = stack.top_mut() else { return };
                top.child_count += 1;
                let top = *top;
                if top.child_count == 2 {
                    self.nodes[top.node_index as usize] = make_internal_node(&self.nodes, top.pair);
                    stack.pop();
                    continue;
                }
                let (start_index, end_index) = if top.child_count == 0 {
                    (top.start_index, top.split_index)
                } else {
                    (top.split_index, top.end_index)
                };
                debug_assert!(end_index > start_index);
                let node_index = top.pair + top.child_count;
                if end_index - start_index == 1 {
                    let leaf = self.leaf_nodes[self.leaf_indices[start_index as usize] as usize];
                    self.place_leaf_in_place(leaf, node_index);
                    continue;
                }
                break RebuildItem { node_index, start_index, end_index, ..Default::default() };
            };
            item = next;
        }
    }

    /// (static b3PlaceLeaf)
    fn place_leaf(&mut self, leaf: TreeNode, new_index: i32) {
        if leaf.is_leaf() {
            self.swap_nodes[new_index as usize] = leaf;
            self.proxies[leaf.proxy_id() as usize].node = new_index;
        } else {
            self.copy_subtree(leaf, new_index);
        }
    }

    /// (static b3BuildTree)
    fn build_tree(&mut self, leaf_count: i32) {
        // Bump allocation into the swap nodes.
        self.node_end = 2;
        self.swap_nodes[ROOT_NODE as usize + 1] = make_empty_node();
        self.parents[ROOT_NODE as usize] = NULL_INDEX;
        self.parents[ROOT_NODE as usize + 1] = NULL_INDEX;

        if leaf_count == 1 {
            let leaf = self.leaf_nodes[self.leaf_indices[0] as usize];
            self.place_leaf(leaf, ROOT_NODE);
            return;
        }

        let mut stack = SpillStack::new(RebuildItem::default(), tree_height(&self.nodes));

        let pair = self.bump_pair(ROOT_NODE);
        let split_index = partition_mid(
            &mut self.leaf_indices[..leaf_count as usize],
            &mut self.leaf_centers[..leaf_count as usize],
        );
        stack.push(RebuildItem {
            node_index: ROOT_NODE,
            pair,
            child_count: -1,
            start_index: 0,
            split_index,
            end_index: leaf_count,
        });

        // The top item is the node being built; it pops once both its children are written.
        while let Some(item) = stack.top_mut() {
            item.child_count += 1;

            if item.child_count == 2 {
                // Both children written, so the parent node can be finalized.
                let item = *item;
                self.swap_nodes[item.node_index as usize] =
                    make_internal_node(&self.swap_nodes, item.pair);
                stack.pop();
                continue;
            }

            let item = *item;
            let slot = item.child_count;
            let start_index = if slot == 0 {
                item.start_index
            } else {
                item.split_index
            };
            let end_index = if slot == 0 {
                item.split_index
            } else {
                item.end_index
            };
            let count = end_index - start_index;
            debug_assert!(count > 0);

            let node_index = item.pair + slot;
            if count == 1 {
                let leaf = self.leaf_nodes[self.leaf_indices[start_index as usize] as usize];
                self.place_leaf(leaf, node_index);
                continue;
            }

            let pair = self.bump_pair(node_index);
            let range = start_index as usize..end_index as usize;
            let split = partition_mid(
                &mut self.leaf_indices[range.clone()],
                &mut self.leaf_centers[range],
            );
            stack.push(RebuildItem {
                node_index,
                pair,
                child_count: -1,
                start_index,
                split_index: start_index + split,
                end_index,
            });
        }
    }

    /// Rebuild the stale parts of the tree. The entire tree is put into DFS order. This
    /// makes refitting much faster. This is done async with threading, so the cost is
    /// hidden. Not safe to access tree during this operation. Returns the number of build
    /// leaves. (b3DynamicTree_Rebuild)
    pub fn rebuild(&mut self, full_build: bool) -> i32 {
        self.rebuild_with(full_build, None)
    }

    /// Primordial Engine fork: [`Self::rebuild`] of the stale parts, in place if they're few (the top of this file). An
    /// unordered tree with nothing moved is left as it is.
    pub(crate) fn rebuild_moved(&mut self) -> i32 {
        self.rebuild_with(false, Some(MANY))
    }

    fn push_build_leaf(&mut self, node: TreeNode) {
        self.leaf_indices.push(self.leaf_nodes.len() as i32);
        self.leaf_centers.push(aabb_center(node.aabb));
        self.leaf_nodes.push(node);
    }

    /// [`Self::rebuild_moved`] with `in_place`, else [`Self::rebuild`]: in place while fewer than one in that many of
    /// the proxies are build leaves, and no more than [`MOST_HOLES`] nodes lie in the array for each proxy.
    pub(crate) fn rebuild_with(&mut self, full_build: bool, in_place: Option<usize>) -> i32 {
        let proxy_count = self.proxy_count;
        if proxy_count == 0 {
            return 0;
        }

        // An unordered tree is rebuilt even when nothing moved, the sweep refit needs the
        // order. (Not for a rebuild in place: the fork's refit doesn't.)
        let root = self.nodes[ROOT_NODE as usize];
        if !full_build && !root.is_moved() && (self.dfs_ordered || in_place.is_some()) {
            return 0;
        }

        // Upstream makes room for every proxy here. These grow with the build leaves instead, since a tree just read
        // from an image has none and would pay for all of it at its first step.
        self.leaf_indices.clear();
        self.leaf_nodes.clear();
        self.leaf_centers.clear();

        // Gather build leaves. A marked internal node is descended and abandoned in the old
        // array. Everything else is a build leaf, kept subtrees included. A leaf root, or an
        // unmarked root on an unordered array, is the one build leaf.
        let mut pairs = std::mem::take(&mut self.pair_buffer);
        pairs.clear();
        let mut stack = SpillStack::new(0i32, tree_height(&self.nodes));
        if !root.is_leaf() && (full_build || root.is_moved()) {
            stack.push(root.left_child());
        } else {
            let mut node = root;
            if !full_build {
                node.flag_index &= !MOVED_NODE;
            }
            self.push_build_leaf(node);
        }

        while let Some(pair) = stack.pop() {
            pairs.push(pair);
            for i in 0..2 {
                let mut node = self.nodes[pair as usize + i];
                if !node.is_leaf() && (full_build || node.is_moved()) {
                    stack.push(node.left_child());
                    continue;
                }

                if !full_build {
                    node.flag_index &= !MOVED_NODE;
                }
                self.push_build_leaf(node);
            }
        }

        let leaf_count = self.leaf_nodes.len();
        debug_assert!(0 < leaf_count && leaf_count as i32 <= proxy_count);

        self.gone_over += 2 * leaf_count as u64;
        // Only a whole rebuild gives back the room of what is gone, so one is due once most of the nodes are holes.
        let holes = self.node_end > MOST_HOLES * proxy_count;
        let few = in_place.is_some_and(|many| leaf_count * many < proxy_count as usize) && !holes;
        if !full_build && !pairs.is_empty() && few {
            self.build_in_place(leaf_count as i32, &pairs);
            self.dfs_ordered = false;
            self.pair_buffer = pairs;

            self.validate();
            self.validate_no_moved();
            return leaf_count as i32;
        }
        self.pair_buffer = pairs;
        self.gone_over += self.node_end as u64;

        if self.swap_nodes.is_empty() {
            self.swap_nodes = vec![TreeNode::zeroed(); self.nodes.len()];
        }
        self.build_tree(leaf_count as i32);

        // The spare is now the tree and the old array is the spare. The build is dense, so
        // the stale tail of the old array sits above the end and is never read.
        core::mem::swap(&mut self.nodes, &mut self.swap_nodes);
        self.pair_free_list = NULL_INDEX;
        self.dfs_ordered = true;

        self.validate();
        if !full_build {
            self.validate_no_moved();
        }

        leaf_count as i32
    }
}
