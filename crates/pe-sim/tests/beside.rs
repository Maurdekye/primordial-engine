//! A measurement, no check: the same 100 boxes moving alone and beside others at rest, under ids spread as real ones are,
//! for the limit of Isolation Invariance (10 % more beside 100 times as many). The states of 20 frames are kept, and the time
//! takes in the oldest one's end:
//! * `write`: 100 rows written into one table, each found by its id, as a cut does it with 100 `BodyState` rows;
//! * `frame`: what a frame does for them: the rows of all of them found, checked and written, the maintenance pass;
//! * `frame4`: the same with every 4th state kept, as the replica does it: a mean, as only a frame after a kept one copies;
//! * `hashes`: 100 kept hashes made anew (the hash itself is a constant), as a cut does it.
//!
//!   cargo test -p pe-sim --release --test beside -- --ignored --nocapture
//!
//! `examples/store_bench.rs` runs it too.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Instant;

use pe_core::ObjectId;
use pe_core::rng::Rng;
use pe_sim::registry::Registry;
use pe_sim::{SimStore, Transform};

#[test]
#[ignore = "a measurement, run by name in release"]
fn a_hundred_boxes_alone_and_beside_others_at_rest() {
    all();
}

pub fn all() {
    // Twice, so the spread between two runs of one case is seen beside the difference between the cases.
    for n in [100usize, 4_100, 10_100, 40_100, 100_100].repeat(2) {
        beside(n);
    }
}

fn median_us(reps: usize, mut f: impl FnMut() -> u128) -> f64 {
    let mut v: Vec<u128> = (0..reps).map(|_| f()).collect();
    v.sort_unstable();
    v[v.len() / 2] as f64 / 1000.0
}

fn write(s: &mut SimStore, ids: &[ObjectId]) {
    for &id in ids {
        s.get_mut::<Transform>(id).expect("it has one").pos[1] += 0.001;
    }
}

/// 100 boxes that move, and `n - 100` at rest.
fn beside(n: usize) {
    let mut s = SimStore::new(Arc::new(Registry::new()), 7);
    let mut rng = Rng::stream(2, 2);
    let ids: Vec<ObjectId> =
        (0..n).map(|_| ObjectId::from_u128(u128::from(rng.next_u64()) << 64 | u128::from(rng.next_u64()))).collect();
    for (k, &id) in ids.iter().enumerate() {
        s.create(id).unwrap();
        s.insert(id, Transform::local([k as f64 * 0.001, 0.0, 0.0])).unwrap();
    }
    s.maintain_transforms();
    s.refresh_hashes(|_, _| [1; 32]);
    // In id order, as the write-back has them.
    let mut moving = ids[..100].to_vec();
    moving.sort_unstable();
    let mut run = |every: u32, work: &dyn Fn(&mut SimStore, &[ObjectId])| {
        let mut kept: VecDeque<SimStore> = (0..20).map(|_| s.clone()).collect();
        let mut one = || {
            let t = Instant::now();
            for n in 0..every {
                if n == 0 {
                    kept.push_back(s.clone());
                    kept.pop_front();
                }
                work(&mut s, &moving);
            }
            t.elapsed().as_nanos()
        };
        // The first ones fill the kept states with differing ones.
        median_us(40, &mut one);
        median_us(1001, one) / f64::from(every)
    };
    let writes = run(1, &write);
    let a_frame = |s: &mut SimStore, ids: &[ObjectId]| {
        let up = |t: &Transform| Transform { pos: [t.pos[0], t.pos[1] + 0.001, t.pos[2]], ..*t };
        let left = s.place_roots(ids, |_, t| Some(up(t)));
        assert_eq!(left, (vec![], vec![]), "all of them are written");
        s.maintain_transforms();
    };
    let (frame, frame4) = (run(1, &a_frame), run(4, &a_frame));
    let hashes = run(1, &|s, ids| {
        write(s, ids);
        s.refresh_hashes(|_, _| [2; 32]);
    }) - writes;
    println!(
        "RESULT beside objects={n} moving=100 write_us={writes:.2} frame_us={frame:.2} frame4_us={frame4:.2} hashes_us={hashes:.2}"
    );
}
