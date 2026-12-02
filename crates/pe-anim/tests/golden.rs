//! Golden vectors: a fixed sweep of two-bone and aim solves, hashed bit for bit. The same hash on every platform is
//! the determinism check (the 11-26 review's S5 proof asks for it on windows-x64, linux-x64, linux-arm64 and
//! macos-arm64: run it on each).

use pe_anim::ik::{aim, two_bone};

fn fnv(h: &mut u64, x: f32) {
    for b in x.to_bits().to_le_bytes() {
        *h ^= b as u64;
        *h = h.wrapping_mul(0x100_0000_01b3);
    }
}

/// A fixed, well-spread set of inputs: a small LCG, no platform RNG.
fn inputs(n: usize) -> Vec<[f32; 3]> {
    let mut s: u32 = 0x9e37_79b9;
    (0..n)
        .map(|_| {
            let mut v = [0.0f32; 3];
            for x in &mut v {
                s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                *x = (s >> 8) as f32 / (1u32 << 24) as f32 * 1.6 - 0.8;
            }
            v
        })
        .collect()
}

#[test]
fn the_two_bone_and_aim_sweep_hashes_to_its_golden_value() {
    let pts = inputs(4 * 512);
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for c in pts.chunks(4) {
        let (b, cc) = (c[0], [c[0][0] + c[1][0] * 0.4, c[0][1] + c[1][1] * 0.4, c[0][2] + c[1][2] * 0.4]);
        let t = two_bone([0.0; 3], b, cc, c[2], c[3]);
        for x in t.start.iter().chain(&t.mid) {
            assert!(x.is_finite());
            fnv(&mut h, *x);
        }
        fnv(&mut h, if t.reached { 1.0 } else { 0.0 });
        let q = aim(c[0], c[1], c[2], (c[3][0] + 0.8) / 1.6);
        for x in q {
            fnv(&mut h, x);
        }
    }
    eprintln!("golden {h:#018x}");
    assert_eq!(h, GOLDEN, "{h:#018x}");
}

/// Recorded on windows-x64 (2026-12-02); tier 2 runs it on Linux.
const GOLDEN: u64 = 0x75d1_ff18_cca5_b1ab;
