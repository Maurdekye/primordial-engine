//! Primordial Engine fork (F2): the tree walks' stack. Upstream walks a tree with a fixed
//! `TREE_STACK_SIZE`-entry array and, when it is full, skips the branch (a `debug_assert` in debug
//! builds), so a release build silently loses pairs, query hits and cast hits in a tree that deep;
//! the rebuild's stacks index past the array and panic. The tree's shape is history (insertion
//! order, rotations, partial rebuilds), so whether a walk overflows is too: two worlds with equal
//! content could part. This stack keeps the fixed array and continues on the heap past it, in
//! exactly the order an unbounded stack would, so every walk is exact at any depth and a tree that
//! fits behaves as upstream. The first spill in a process logs one warning with the tree's height.

use std::sync::atomic::{AtomicBool, Ordering};

use super::{TreeNode, ROOT_NODE, TREE_STACK_SIZE};

/// Set by the first spill in the process (its warning is printed once).
static SPILLED: AtomicBool = AtomicBool::new(false);

/// A LIFO stack: the first `TREE_STACK_SIZE` entries in a fixed array, the rest in a vector.
pub(crate) struct SpillStack<T: Copy> {
    fixed: [T; TREE_STACK_SIZE],
    count: usize,
    spill: Vec<T>,
    /// The walked tree's height when the walk began, for the warning. For the rebuild's build
    /// stack that is the old tree's height, not the depth being built.
    height: i32,
}

impl<T: Copy> SpillStack<T> {
    /// An empty stack; `fill` initializes the fixed array, `height` is the walked tree's height when
    /// the walk begins (only the warning reads it).
    #[inline]
    pub(crate) fn new(fill: T, height: i32) -> Self {
        SpillStack { fixed: [fill; TREE_STACK_SIZE], count: 0, spill: Vec::new(), height }
    }

    #[inline]
    pub(crate) fn push(&mut self, item: T) {
        if self.count < TREE_STACK_SIZE {
            self.fixed[self.count] = item;
            self.count += 1;
        } else {
            if self.spill.is_empty() {
                note_spill(self.height);
                #[cfg(test)]
                SPILLS.with(|n| n.set(n.get() + 1));
            }
            self.spill.push(item);
        }
    }

    #[inline]
    pub(crate) fn pop(&mut self) -> Option<T> {
        if let Some(item) = self.spill.pop() {
            return Some(item);
        }
        if self.count == 0 {
            return None;
        }
        self.count -= 1;
        Some(self.fixed[self.count])
    }

    /// The top entry, to update in place.
    #[inline]
    pub(crate) fn top_mut(&mut self) -> Option<&mut T> {
        if let Some(item) = self.spill.last_mut() {
            return Some(item);
        }
        match self.count {
            0 => None,
            n => Some(&mut self.fixed[n - 1]),
        }
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.count + self.spill.len()
    }

    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// The height of the tree whose nodes are `nodes` (0 for an empty slice), for [`SpillStack::new`].
#[inline]
pub(crate) fn tree_height(nodes: &[TreeNode]) -> i32 {
    nodes.get(ROOT_NODE as usize).map_or(0, super::insert::get_node_height)
}

#[cold]
fn note_spill(height: i32) {
    if !SPILLED.swap(true, Ordering::Relaxed) {
        crate::warn(&format!(
            "box3d-fork: a tree walk outgrew its {TREE_STACK_SIZE}-entry stack and continued on the heap \
             (tree height {height} when the walk began); results are exact, this is a note that the \
             tree is very deep"
        ));
    }
}

#[cfg(test)]
thread_local! {
    /// Spills on this thread: each test runs on its own thread, so a test counts only its own walks'.
    static SPILLS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// How many times a walk on this thread has started to spill (for the deep-tree tests).
#[cfg(test)]
pub(crate) fn spills_on_this_thread() -> u64 {
    SPILLS.with(|n| n.get())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Past the fixed array the stack pops in exactly the order an unbounded stack does.
    #[test]
    fn spill_stack_is_an_exact_lifo_past_the_array() {
        let mut s = SpillStack::new(0u32, 0);
        let mut reference = Vec::new();
        let mut next = 0u32;
        // Grow well past the array, shrink back across the boundary, grow again, then drain.
        for (pushes, pops) in [(700, 300), (400, 600), (900, 0), (0, 1100)] {
            for _ in 0..pushes {
                s.push(next);
                reference.push(next);
                next += 1;
            }
            for _ in 0..pops {
                assert_eq!(s.pop(), reference.pop());
            }
            assert_eq!(s.len(), reference.len());
            if let (Some(t), Some(r)) = (s.top_mut(), reference.last_mut()) {
                *t += 1_000_000;
                *r += 1_000_000;
            }
        }
        assert!(s.is_empty());
        assert_eq!(s.pop(), None);
    }
}
