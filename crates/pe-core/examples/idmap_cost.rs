//! What [`pe_core::IdMap`]'s operations cost by size, with shared values as the saved groups are: for choosing
//! [`pe_core::idmap::BITS`] and [`pe_core::idmap::LEAF_ROWS`]. Beside it a `BTreeMap` copied for each saved state, as before.
//! `cargo run --release -p pe-core --example idmap_cost`

use std::collections::BTreeMap;
use std::hint::black_box;
use std::sync::Arc;
use std::time::Instant;

use pe_core::ObjectId;
use pe_core::idmap::{BITS, IdMap, LEAF_ROWS, Row, Sum};

#[derive(Clone, Copy, Default)]
struct Total([usize; 4]);
impl Sum for Total {
    fn add(self, o: Total) -> Total {
        Total(std::array::from_fn(|i| self.0[i] + o.0[i]))
    }
}

#[derive(Clone)]
struct Group(Arc<[u64; 40]>);
impl Row for Group {
    type Sum = Total;
    fn sum(&self) -> Total {
        Total([1, self.0[0] as usize, 1, 0])
    }
    fn same(&self, other: &Group) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// Splitmix64, twice: spread as the engine's ids are.
fn id(n: u64) -> ObjectId {
    let mix = |x: u64| {
        let mut z = x.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    };
    ObjectId::from_u128((u128::from(mix(n + 1)) << 64) | u128::from(mix(!n)))
}

fn main() {
    println!("{BITS} levels a branch, leaves of {LEAF_ROWS}; microseconds, the median of the rounds");
    println!(
        "rows | build | walk | 1000 lookups | clone and 1 edit | clone and 20 edits | difference after 20 | BTreeMap: clone and 20 edits"
    );
    let median = |mut t: Vec<f64>| {
        t.sort_by(f64::total_cmp);
        t[t.len() / 2]
    };
    for n in [250u64, 1_000, 4_000, 16_000, 100_000, 1_000_000] {
        let rows: Vec<(ObjectId, Group)> = (0..n).map(|i| (id(i), Group(Arc::new([i; 40])))).collect();
        let rounds = if n > 100_000 { 5 } else { 41 };
        let mut t: [Vec<f64>; 7] = Default::default();
        let tree: BTreeMap<ObjectId, Group> = rows.iter().cloned().collect();
        let mut map: IdMap<Group> = rows.iter().cloned().collect();
        for round in 0..rounds as u64 {
            let mut time = |i: usize, f: &mut dyn FnMut()| {
                let s = Instant::now();
                f();
                t[i].push(s.elapsed().as_secs_f64() * 1e6);
            };
            if round < 5 {
                time(0, &mut || drop(black_box(rows.iter().cloned().collect::<IdMap<Group>>())));
                time(1, &mut || {
                    black_box(map.values().map(|g| g.0[1]).sum::<u64>());
                });
            }
            time(2, &mut || {
                for i in 0..1000 {
                    black_box(map.get(&id((i * 7919 + round) % n)));
                }
            });
            // The edited rows' values are made before the clock starts.
            let edits: Vec<(ObjectId, Group)> =
                (0..20).map(|i| (id((i * 104_729 + round * 31) % n), Group(Arc::new([round; 40])))).collect();
            let mut one = map.clone();
            time(3, &mut || {
                one = map.clone();
                one.insert(edits[0].0, edits[0].1.clone());
            });
            black_box(&one);
            let mut twenty = map.clone();
            time(4, &mut || {
                twenty = map.clone();
                for (i, g) in &edits {
                    twenty.insert(*i, g.clone());
                }
            });
            let mut found = 0;
            time(5, &mut || map.diff(&twenty, |_, _, _| found += 1));
            assert!(found > 15 && found <= 20);
            let mut copy = BTreeMap::new();
            time(6, &mut || {
                copy = tree.clone();
                for (i, g) in &edits {
                    copy.insert(*i, g.clone());
                }
            });
            black_box(&copy);
            map = twenty;
        }
        println!("{n} | {}", t.map(|t| format!("{:.2}", median(t))).join(" | "));
    }
}
