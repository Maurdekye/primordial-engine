//! Snapshot, restore, serialization and hash costs of the sim store, against the spike's snapshot costs
//! (design 6.2). Run at low priority; timings on a busy machine are noisy:
//!
//!   cargo run -p pe-sim --release --example store_bench
//!
//! Each world has N objects, each with a hierarchy node, a Transform (80 B) and a 16 B velocity; half also
//! have a 16 B runtime-described component; a third are children of another object. Times are the median of
//! the repetitions.
//!
//! * `snapshot`: taking a snapshot (shares buffers).
//! * `write_transforms`: writing every Transform once, with nothing shared and right after a snapshot, when each block
//!   written is copied; `write_5` the same for five of them, and `find_5` finding those by comparing two states.
//! * `look_up_all` and `walk`: a look for every Transform by id, and a walk over them.
//! * `restore`, `hash`, `to_bytes`, `from_bytes`.
//!
//! Then the end of a frame (`maintain`): in worlds of roots at rest, writing some of the transforms one by one, and the
//! maintenance pass after it. The pass alone, and with the writes.
//!
//! Then `tests/beside.rs`: 100 boxes moving alone and beside others at rest.

use std::sync::Arc;
use std::time::Instant;

use bytemuck::{Pod, Zeroable};
use core::mem::offset_of;
use pe_core::ObjectId;
use pe_core::coords::{Offset, Pos};
use pe_core::rng::Rng;
use pe_sim::registry::{Component, ComponentDesc, ComponentId, FieldDesc, FieldKind, Registry};
use pe_sim::{SimStore, Snapshot, Transform};

#[path = "../tests/beside.rs"]
mod beside;

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
struct Velocity {
    v: [f32; 3],
    spin: f32,
}

impl Component for Velocity {
    const ID: ComponentId = ComponentId(1024);
    const NAME: &'static str = "Velocity";
    fn fields() -> Vec<FieldDesc> {
        vec![
            FieldDesc::new("v", FieldKind::F32, offset_of!(Velocity, v), 3),
            FieldDesc::new("spin", FieldKind::F32, offset_of!(Velocity, spin), 1),
        ]
    }
}

const EXTRA: ComponentId = ComponentId(1025);

fn world(n: usize) -> SimStore {
    let mut reg = Registry::new();
    reg.register_type::<Velocity>().unwrap();
    reg.register(
        ComponentDesc::new(
            EXTRA,
            "Extra",
            vec![FieldDesc::new("a", FieldKind::F64, 0, 1), FieldDesc::new("b", FieldKind::U64, 8, 1)],
        )
        .unwrap(),
    )
    .unwrap();
    let mut s = SimStore::new(Arc::new(reg), 7);
    let mut rng = Rng::stream(1, 1);
    let mut ids = Vec::with_capacity(n);
    for i in 0..n {
        let id = ObjectId::from_u128(i as u128 + 1);
        s.create(id).unwrap();
        s.insert(
            id,
            Transform::at(
                Pos::ORIGIN.checked_add(Offset([rng.next_f64() * 1000.0, 0.0, rng.next_f64() * 1000.0])).unwrap(),
            ),
        )
        .unwrap();
        s.insert(id, Velocity { v: [rng.next_f32(), 0.0, rng.next_f32()], spin: 0.0 }).unwrap();
        if i % 2 == 0 {
            let mut row = [0u8; 16];
            row[..8].copy_from_slice(&(i as f64).to_le_bytes());
            s.insert_raw(EXTRA, id, &row).unwrap();
        }
        if i % 3 == 2 {
            s.set_parent(id, Some(ids[rng.below(ids.len() as u64) as usize]), None).unwrap();
        }
        ids.push(id);
    }
    s
}

fn median_us(reps: usize, mut f: impl FnMut() -> Option<u128>) -> f64 {
    let mut v: Vec<u128> = (0..reps).filter_map(|_| f()).collect();
    v.sort_unstable();
    v[v.len() / 2] as f64 / 1000.0
}

fn time<T>(f: impl FnOnce() -> T) -> (T, u128) {
    let t = Instant::now();
    let r = f();
    (r, t.elapsed().as_nanos())
}

fn touch_transforms(s: &mut SimStore, ids: &[ObjectId]) {
    for &id in ids {
        s.get_mut::<Transform>(id).expect("it has one").pos[0] += 0.001;
    }
}

fn main() {
    let reps = 101;
    println!("RESULT store_bench reps={reps} (median, microseconds; low priority, noisy)");
    for n in [256usize, 1024, 4096, 100_000] {
        let mut s = world(n);
        let ids: Vec<ObjectId> = s.objects().collect();
        let snap = s.snapshot();
        let bytes = snap.to_bytes();
        let snapshot = median_us(reps, || Some(time(|| s.snapshot()).1));
        // Writes with no snapshot alive (the column is not shared), then right after one (it is copied).
        let write_unshared = median_us(reps, || Some(time(|| touch_transforms(&mut s, &ids)).1));
        let write_after_snapshot = median_us(reps, || {
            let keep = s.snapshot();
            let (_, ns) = time(|| touch_transforms(&mut s, &ids));
            drop(keep);
            Some(ns)
        });
        // Writes of a few, right after a snapshot, and finding them again by comparing.
        let few: Vec<ObjectId> = ids.iter().copied().step_by(n / 5).take(5).collect();
        let write_few = median_us(reps, || {
            let keep = s.snapshot();
            let (_, ns) = time(|| touch_transforms(&mut s, &few));
            drop(keep);
            Some(ns)
        });
        let find_few = median_us(reps, || {
            let kept = s.keep_rows(&[]);
            touch_transforms(&mut s, &few);
            let (found, ns) = time(|| s.changed_since(&kept, &[]).len());
            assert_eq!(found, few.len());
            Some(ns)
        });
        let look_up = median_us(reps, || Some(time(|| ids.iter().filter(|id| s.has::<Transform>(**id)).count()).1));
        let walk = median_us(reps, || Some(time(|| s.iter::<Transform>().map(|(_, t)| t.pos[0]).sum::<f64>()).1));
        let restore = median_us(reps, || Some(time(|| s.restore(&snap).unwrap()).1));
        let hash = median_us(reps, || Some(time(|| s.state_hash()).1));
        let to_bytes = median_us(reps, || Some(time(|| snap.to_bytes()).1));
        let from_bytes = median_us(reps, || Some(time(|| Snapshot::from_bytes(&bytes, s.registry()).unwrap()).1));
        println!(
            "RESULT store_bench objects={n} image_bytes={} data_bytes={} snapshot_us={snapshot:.3} write_transforms_unshared_us={write_unshared:.2} write_transforms_after_snapshot_us={write_after_snapshot:.2} write_5_after_snapshot_us={write_few:.2} find_5_us={find_few:.2} look_up_all_us={look_up:.2} walk_us={walk:.2} restore_us={restore:.3} hash_us={hash:.2} to_bytes_us={to_bytes:.2} from_bytes_us={from_bytes:.2}",
            bytes.len(),
            snap.data_bytes()
        );
    }
    for n in [343usize, 1012, 4048] {
        let mut s = SimStore::new(Arc::new(Registry::new()), 7);
        let ids: Vec<ObjectId> = (1..=n as u128).map(ObjectId::from_u128).collect();
        for (k, &id) in ids.iter().enumerate() {
            s.create(id).unwrap();
            s.insert(id, Transform::local([k as f64 * 0.1, 0.0, 0.0])).unwrap();
        }
        s.maintain_transforms();
        for moving in [0, 5, 75, n] {
            let mut frame = || {
                let (_, writes) = time(|| {
                    for &id in ids.iter().step_by(n / moving.max(1)).take(moving) {
                        s.get_mut::<Transform>(id).expect("it has one").pos[1] += 0.001;
                    }
                });
                let (_, pass) = time(|| s.maintain_transforms());
                (pass, writes + pass)
            };
            let pass = median_us(reps, || Some(frame().0));
            let both = median_us(reps, || Some(frame().1));
            println!("RESULT maintain objects={n} moving={moving} pass_us={pass:.2} writes_and_pass_us={both:.2}");
        }
    }
    beside::all();
}
