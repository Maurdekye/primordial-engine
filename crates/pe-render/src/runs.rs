//! Where the inputs of players' shaders lie in the one table on the card that all of them share (materials.rs): a run of
//! words for each row of inputs.
//!
//! - **A run given back** is taken again by the next of the same length: a script that changes an input needs one like it.
//! - **When the table is full** the runs are laid out anew without gaps, and it doubles if that leaves too little room. So
//!   lengths that never come back don't fill it.
//! - **It has an upper end.** A row that finds no room there has zeros for its inputs, until a quarter of the table is free
//!   again.

use std::collections::{BTreeMap, HashMap};

/// The most words a shader's inputs may have, 64 KiB. As many zeros are at the start of the table.
pub(crate) const MOST_WORDS: u32 = 16 << 10;
/// The most the table takes on the card, bytes [I].
const MOST_BYTES: u64 = 64 << 20;

struct Run {
    first: u32,
    len: u32,
    /// Not the zeros.
    own: bool,
}

pub(crate) struct Runs {
    at: HashMap<u32, Run>,
    /// Those given back, by their length.
    free: BTreeMap<u32, Vec<u32>>,
    end: u32,
    /// How many words the runs in use have.
    held: u32,
    /// How many rows have none.
    without: u32,
    /// How many words the table has, and may have.
    size: u32,
    most: u32,
    crowded: bool,
}

impl Runs {
    /// `most`: the bytes a buffer may have here.
    pub fn new(most: u64) -> Runs {
        let size = 2 * MOST_WORDS;
        let most = (most.min(MOST_BYTES) / 4) as u32;
        Runs {
            at: HashMap::new(),
            free: BTreeMap::new(),
            end: MOST_WORDS,
            held: 0,
            without: 0,
            size,
            most: most.max(size),
            crowded: false,
        }
    }

    pub fn bytes(&self) -> u64 {
        u64::from(self.size) * 4
    }

    /// Where the words of `row` are, and whether they are its own and to be written.
    pub fn of(&self, row: u32) -> Option<(u32, bool)> {
        self.at.get(&row).map(|r| (r.first, r.own))
    }

    /// Whether `held` words leave a quarter of the table free. In a full one that can't grow, laying out is only worth it
    /// then: else one row too many would have all of them written in every picture. Afterwards it is as good as full, or
    /// every row has its run.
    fn has_room(&self, held: u32) -> bool {
        u64::from(held) * 4 <= u64::from(self.size - MOST_WORDS) * 3
    }

    /// A run of `len` words for `row`, [`MOST_WORDS`] at most. It may have none until [`Runs::lay_out`].
    pub fn take(&mut self, row: u32, len: u32) {
        let mut first = self.free.get_mut(&len).and_then(Vec::pop);
        if first.is_none() && self.end + len <= self.size {
            first = Some(self.end);
            self.end += len;
        }
        match first {
            Some(_) => self.held += len,
            None => {
                self.without += 1;
                self.crowded |= self.size < self.most || self.has_room(self.held + len);
            }
        }
        self.at.insert(row, Run { first: first.unwrap_or(0), len, own: first.is_some() });
    }

    pub fn give_back(&mut self, row: u32) {
        let Some(r) = self.at.remove(&row) else { return };
        if r.own {
            self.free.entry(r.len).or_default().push(r.first);
            self.held -= r.len;
        } else {
            self.without -= 1;
        }
        self.crowded |= self.without > 0 && self.has_room(self.held);
    }

    /// If a row found no room: gives every row a place anew. All are to be written again then.
    pub fn lay_out(&mut self) -> bool {
        if !std::mem::take(&mut self.crowded) {
            return false;
        }
        let needed = u64::from(MOST_WORDS) + self.at.values().map(|r| u64::from(r.len)).sum::<u64>();
        while self.size < self.most && needed * 4 > u64::from(self.size) * 3 {
            self.size = self.size.saturating_mul(2).min(self.most);
        }
        (self.end, self.held, self.without, self.free) = (MOST_WORDS, 0, 0, BTreeMap::new());
        for r in self.at.values_mut() {
            r.own = self.end + r.len <= self.size;
            r.first = if r.own { self.end } else { 0 };
            if r.own {
                self.end += r.len;
                self.held += r.len;
            } else {
                self.without += 1;
            }
        }
        true
    }

    pub fn rows(&self) -> impl Iterator<Item = u32> + '_ {
        self.at.keys().copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// No two rows share a word, none is past the end or in the zeros, and those without a run read zeros.
    #[track_caller]
    fn sound(r: &Runs) {
        let mut all: Vec<(u32, u32)> = r.at.values().filter(|a| a.own).map(|a| (a.first, a.len)).collect();
        all.sort_unstable();
        assert!(all.windows(2).all(|w| w[0].0 + w[0].1 <= w[1].0), "two rows share words");
        assert!(all.iter().all(|a| a.0 >= MOST_WORDS && a.0 + a.1 <= r.size), "outside the table");
        assert!(r.at.values().all(|a| a.own || a.first == 0) && r.size <= r.most);
        assert_eq!(all.iter().map(|a| a.1).sum::<u32>(), r.held);
        assert_eq!(r.at.len() - all.len(), r.without as usize);
    }

    /// One thing changes how many inputs it has in every picture, beside a thousand that rest: the table stays as small as
    /// it was, and the thousand are seldom moved.
    #[test]
    fn lengths_that_never_come_back_don_t_fill_the_table() {
        let mut r = Runs::new(1 << 30);
        (1..=1_000).for_each(|row| r.take(row, 10));
        r.lay_out();
        let (size, mut moved) = (r.size, 0);
        for k in 0..20_000 {
            let row = 1_001 + k;
            r.take(row, 1 + k * 7 % 400);
            moved += u32::from(r.lay_out());
            sound(&r);
            assert!(r.of(row).unwrap().1, "it has a run");
            if k >= 8 {
                r.give_back(row - 8);
            }
        }
        assert!(r.size <= 2 * size, "{} words, from {size}", r.size);
        assert!(moved < 600, "laid out {moved} times in 20,000 pictures");
    }

    /// More than fits: the table stops at its end, what is too much reads zeros, and the rest isn't laid out again for each
    /// one. With room again, those without a run have theirs, though nothing new comes, and still not at each one that goes.
    #[test]
    fn the_table_has_an_end() {
        let mut r = Runs::new(1 << 20);
        let mut laid = 0;
        for row in 1..=100 {
            r.take(row, MOST_WORDS);
            laid += u32::from(r.lay_out());
            sound(&r);
        }
        assert_eq!(r.bytes(), 1 << 20);
        let with = (1..=100).filter(|row| r.of(*row).unwrap().1).count();
        assert_eq!(with, 15, "all but the zeros of 16 times 64 KiB");
        assert!(laid <= 6, "laid out {laid} times");
        for _ in 0..8 {
            let row = (1..=100).find(|row| r.of(*row).is_some_and(|a| a.1)).unwrap();
            r.give_back(row);
            laid += u32::from(r.lay_out());
            sound(&r);
        }
        let with = (1..=100).filter(|row| r.of(*row).is_some_and(|a| a.1)).count();
        assert_eq!(with, 15, "eight went, and eight of those that waited have their place");
        assert!(laid <= 8, "laid out {laid} times");
        (1..=100).for_each(|row| r.give_back(row));
        r.take(101, 7);
        r.lay_out();
        sound(&r);
        assert!(r.of(101).unwrap().1);
    }
}
