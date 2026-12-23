//! How often this thread went over a whole physics world: what a test of Isolation Invariance counts, since a time
//! depends on the machine (docs: the user's rule that untouched objects cost nothing).

use std::cell::Cell;

thread_local! {
    static WALKS: Cell<u64> = const { Cell::new(0) };
}

/// One more pass over a whole world: its bytes written or read, or its state encoded for a hash.
pub(crate) fn walk() {
    WALKS.with(|n| n.set(n.get() + 1));
}

/// The passes over a whole world on this thread so far.
pub fn whole_walks() -> u64 {
    WALKS.with(Cell::get)
}
