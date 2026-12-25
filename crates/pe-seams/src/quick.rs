//! Tables by place that are looked into thousands of times in one tick ([`QuickMap`]).

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

/// A table for keys that nobody can choose freely, such as the cells around a place: its hash takes a few nanoseconds where the ordinary one, which holds out
/// against chosen keys, takes most of the time of a look.
pub type QuickMap<K, V> = HashMap<K, V, BuildHasherDefault<Quick>>;

/// Each eight bytes are added and multiplied in.
#[derive(Clone, Copy, Debug, Default)]
pub struct Quick(u64);

impl Quick {
    fn add(&mut self, x: u64) {
        self.0 = (self.0.rotate_left(5) ^ x).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
}

impl Hasher for Quick {
    fn write(&mut self, bytes: &[u8]) {
        let mut eights = bytes.chunks_exact(8);
        for x in &mut eights {
            self.add(u64::from_le_bytes(x.try_into().expect("eight bytes")));
        }
        let rest = eights.remainder();
        if !rest.is_empty() {
            let mut last = [0; 8];
            last[..rest.len()].copy_from_slice(rest);
            self.add(u64::from_le_bytes(last));
        }
    }

    fn write_u8(&mut self, x: u8) {
        self.add(x.into());
    }

    fn write_u32(&mut self, x: u32) {
        self.add(x.into());
    }

    fn write_u64(&mut self, x: u64) {
        self.add(x);
    }

    fn write_usize(&mut self, x: usize) {
        self.add(x as u64);
    }

    fn finish(&self) -> u64 {
        // The best mixed bits are the highest; the table goes by the lowest ones too.
        self.0 ^ self.0 >> 32
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::hash::{BuildHasher, BuildHasherDefault};

    use pe_core::coords::CellKey;

    use super::*;

    /// Cells that lie side by side, on both sides of the origin and on every level, spread over the table: hardly more of them share a
    /// slot than if they had been thrown in. Red with the highest bits left out of the lowest.
    #[test]
    fn cells_side_by_side_are_spread_over_the_table() {
        let quick = BuildHasherDefault::<Quick>::default();
        for far in [0, 1 << 40] {
            let cells = (-3..13).flat_map(|level| {
                (-8..8).flat_map(move |x| {
                    (-8..8).flat_map(move |y| (-8..8).map(move |z| CellKey { level, c: [x + far, y - far, z] }))
                })
            });
            let hashes: Vec<u64> = cells.map(|c| quick.hash_one(c)).collect();
            let n = hashes.len();
            assert_eq!(n, 1 << 16);
            assert_eq!(hashes.iter().collect::<BTreeSet<_>>().len(), n, "no two are the same");
            // Thrown in, 63 % of the slots have at least one.
            let slots = hashes.iter().map(|h| h & (n as u64 - 1)).collect::<BTreeSet<_>>().len();
            assert!(slots > n * 55 / 100, "{far}: {slots} slots of {n}");
            // The table's first look at a slot goes by the highest seven.
            let tops = hashes.iter().map(|h| h >> 57).collect::<BTreeSet<_>>().len();
            assert_eq!(tops, 128);
        }
    }
}
