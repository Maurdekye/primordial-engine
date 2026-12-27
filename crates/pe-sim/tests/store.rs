//! Object table, columns, validation, hierarchy and transforms.

mod scenario;

use pe_core::{Error, ObjectId};
use pe_sim::registry::ComponentId;
use pe_sim::{Node, RowVersion, SimStore, Transform, WorldTransform};
use scenario::*;

fn kids(s: &SimStore, p: ObjectId) -> Vec<ObjectId> {
    s.children(p).collect()
}

#[test]
fn objects_by_given_id() {
    // Ids are derived by their creators (world-model.md 2.1); the store only refuses duplicates and NONE.
    let mut s = new_store();
    let (a, b) = (oid(5, 1), oid(5, 2));
    s.create(a).unwrap();
    s.create(b).unwrap();
    assert_eq!(s.create(a), Err(Error::DuplicateObject(a)));
    assert!(s.create(ObjectId::NONE).is_err());
    s.destroy(b).unwrap();
    assert!(!s.exists(b));
    s.create(b).unwrap(); // the store keeps no counter: re-creating a destroyed id is the caller's choice
    assert!(s.objects().eq([a, b]));
    assert_eq!(s.count(ComponentId::NODE), 2);
}

/// Many rows inserted together are the rows inserted one by one, and refused as those are.
#[test]
fn rows_inserted_together_are_those_inserted_one_by_one() {
    let mut s = new_store();
    let ids: Vec<ObjectId> = (1..=200).map(|n| s.mk(n)).collect();
    for id in ids.iter().step_by(2) {
        s.insert_raw(HEAT, *id, &heat_row(1.0, 0, false)).unwrap();
    }
    s.refresh_hashes(|_, _| [1; 32]);
    let kept = s.clone();
    let stale = |s: &SimStore| s.stale_hashes().map(|h| h.keys().copied().collect::<Vec<_>>());
    let row = heat_row(2.0, 3, true);
    let sets: [Vec<ObjectId>; 4] = [
        ids[20..120].to_vec(),
        ids[20..120].iter().step_by(2).copied().collect(),
        vec![ids[7]],
        ids.iter().rev().copied().collect(),
    ];
    for at in sets {
        let (mut together, mut alone) = (kept.clone(), kept.clone());
        let rows: Vec<(ObjectId, &[u8])> = at.iter().map(|&id| (id, &row[..])).collect();
        together.insert_rows(HEAT, &rows).unwrap();
        for (id, row) in rows {
            alone.insert_raw(HEAT, id, row).unwrap();
        }
        assert_eq!(together.snapshot().to_bytes(), alone.snapshot().to_bytes());
        assert_eq!(together.count(HEAT), alone.count(HEAT));
        assert_eq!(stale(&together), stale(&alone));
        assert!(!stale(&together).unwrap().is_empty());
        assert!(together.column_gens(HEAT).1 != kept.column_gens(HEAT).1);
    }
    assert_eq!(kept.get_raw(HEAT, ids[20]), Some(&heat_row(1.0, 0, false)[..]), "a copy keeps its own");
    let (ghost, short) = (oid(9, 9), [0u8; 8]);
    for (bad, with) in [(ghost, &row[..]), (ids[3], &short[..]), (ids[3], &heat_row(f64::INFINITY, 0, false)[..])] {
        let mut rows: Vec<(ObjectId, &[u8])> = vec![(ids[2], &row[..]), (bad, with)];
        rows.sort_by_key(|r| r.0);
        assert_eq!(kept.clone().insert_rows(HEAT, &rows), kept.clone().insert_raw(HEAT, bad, with));
    }
}

#[test]
fn components_typed_and_raw() {
    let mut s = new_store();
    let a = s.mk(1);
    let ghost = oid(9, 9);
    let v = Velocity { v: [1.0, 2.0, 3.0], spin: 0.5 };
    s.insert(a, v).unwrap();
    assert_eq!(s.get::<Velocity>(a), Some(&v));
    assert_eq!(s.get_raw(<Velocity as pe_sim::Component>::ID, a), Some(bytemuck::bytes_of(&v)));
    assert_eq!(s.insert(ghost, v), Err(Error::UnknownObject(ghost)));
    // Invalid values are refused at the boundary.
    let bad = Velocity { v: [f32::NAN, 0.0, 0.0], spin: 0.0 };
    assert!(matches!(s.insert(a, bad), Err(Error::InvalidValue { field, .. }) if field == "v"));
    assert!(matches!(s.insert_raw(HEAT, a, &heat_row(f64::INFINITY, 0, false)), Err(Error::InvalidValue { .. })));
    let mut bad_bool = heat_row(1.0, 0, false);
    bad_bool[12] = 7;
    assert!(s.insert_raw(HEAT, a, &bad_bool).is_err());
    assert!(matches!(s.insert_raw(HEAT, a, &[0u8; 8]), Err(Error::WrongSize { .. })));
    assert_eq!(s.insert_raw(ComponentId(4000), a, &[0u8; 8]), Err(Error::UnknownComponent(4000)));
    assert_eq!(
        s.insert_raw(ComponentId::NODE, a, bytemuck::bytes_of(&Node::ROOT)),
        Err(Error::Reserved { component: 1 })
    );
    assert_eq!(s.remove_raw(ComponentId::NODE, a), Err(Error::Reserved { component: 1 }));
    // Unvalidated writes are caught by the check pass.
    s.get_mut::<Velocity>(a).unwrap().spin = f32::INFINITY;
    assert!(matches!(s.check_values(), Err(Error::InvalidValue { object, .. }) if object == a));
    s.get_mut::<Velocity>(a).unwrap().spin = 1.0;
    assert_eq!(s.check_values(), Ok(()));
    assert_eq!(s.remove::<Velocity>(a), Ok(true));
    assert_eq!(s.remove::<Velocity>(a), Ok(false));
    assert!(!s.has::<Velocity>(a));
}

#[test]
fn columns_stay_sorted() {
    let mut s = new_store();
    let ids: Vec<ObjectId> = (0..50).map(|_| s.mk(2)).collect();
    // Insert in a scrambled order; iteration is always by id.
    for k in 0..50 {
        let i = (k * 37) % 50;
        s.insert(ids[i], Velocity { v: [i as f32, 0.0, 0.0], spin: 0.0 }).unwrap();
    }
    let got: Vec<(ObjectId, f32)> = s.iter::<Velocity>().map(|(id, v)| (id, v.v[0])).collect();
    let want: Vec<(ObjectId, f32)> = ids.iter().enumerate().map(|(i, &id)| (id, i as f32)).collect();
    assert_eq!(got, want);
    for i in (0..50).step_by(3) {
        s.destroy(ids[i]).unwrap();
    }
    assert!(s.iter::<Velocity>().map(|(id, _)| id).is_sorted());
    assert!(s.iter::<Velocity>().all(|(_, v)| !(v.v[0] as usize).is_multiple_of(3)));
}

#[test]
fn hierarchy_order_cycles_and_destroy() {
    let mut s = new_store();
    let [p, a, b, c, d] = [0; 5].map(|_| s.mk(1));
    s.set_parent(a, Some(p), None).unwrap();
    s.set_parent(b, Some(p), None).unwrap();
    s.set_parent_at(c, p, 1).unwrap();
    assert_eq!(kids(&s, p), vec![a, c, b]);
    s.set_parent_at(b, p, 0).unwrap();
    assert_eq!(kids(&s, p), vec![b, a, c]);
    s.set_parent(d, Some(a), None).unwrap();
    assert_eq!(s.set_parent(p, Some(d), None), Err(Error::Cycle { child: p, parent: d }));
    assert_eq!(s.set_parent(a, Some(a), None), Err(Error::Cycle { child: a, parent: a }));
    assert_eq!(s.depth_first(), vec![p, b, a, d, c]);
    assert_eq!(s.roots().collect::<Vec<_>>(), vec![p]);
    s.set_parent(a, None, None).unwrap();
    assert_eq!(kids(&s, p), vec![b, c]);
    assert_eq!(s.roots().collect::<Vec<_>>(), vec![p, a]);
    s.insert(d, Transform::IDENTITY).unwrap();
    s.destroy(a).unwrap();
    assert!(!s.exists(a) && !s.exists(d), "destroy removes the subtree");
    assert!(s.get::<Transform>(d).is_none());
    assert_eq!(s.count(ComponentId::NODE), 3);
    // Destroying a child leaves its sibling as it was.
    let was = s.node(c);
    s.destroy(b).unwrap();
    assert_eq!(kids(&s, p), vec![c]);
    assert_eq!(s.node(c), was);
}

#[test]
fn node_log_lists_only_what_a_hierarchy_op_moves() {
    // L4 (b): no record names a sibling or a child, so a reparent, a destroy or a create writes no object but its own.
    let mut s = new_store();
    let [p, q, a, b, c, x] = [0; 6].map(|_| s.mk(1));
    for o in [a, b, c] {
        s.set_parent(o, Some(p), None).unwrap();
    }
    s.set_parent(x, Some(b), None).unwrap();
    assert!(s.take_node_log().is_empty(), "off by default");

    s.begin_node_log();
    s.set_parent(b, Some(q), None).unwrap();
    assert_eq!(s.take_node_log(), vec![b], "the moved object; not its neighbours, parents or child x");
    s.set_parent_at(b, p, 1).unwrap();
    assert!(s.take_node_log().is_empty(), "taking the log stops it");

    s.begin_node_log();
    s.destroy(c).unwrap();
    assert!(s.take_node_log().is_empty(), "a destroy");

    s.begin_node_log();
    let n = s.mk(1);
    s.set_parent_at(n, p, 0).unwrap();
    assert_eq!(s.take_node_log(), vec![n], "a create under a parent");

    s.begin_node_log();
    let record = Node { version_op: 7, ..s.node(x) };
    assert!(s.set_node_record(x, &record));
    assert_eq!(s.take_node_log(), vec![x], "a record field set");

    // A clone made while the log is on keeps logging (pe-world's work copy).
    s.begin_node_log();
    let mut w = s.clone();
    w.set_parent(x, None, None).unwrap();
    assert_eq!(w.take_node_log(), vec![x]);
    assert!(s.take_node_log().is_empty(), "the original's log saw nothing");
}

#[test]
fn world_transforms_compose() {
    let mut s = new_store();
    let [root, mid, leaf, plain, under] = [0; 5].map(|_| s.mk(1));
    // Root: chunk (3, 0, -2), 1023.5 m into it, turned 90 degrees about +y, scaled x2.
    let q = [0.0, core::f32::consts::FRAC_1_SQRT_2, 0.0, core::f32::consts::FRAC_1_SQRT_2];
    // Build the hierarchy first, then give each object its local transform in its frame.
    s.set_parent(mid, Some(root), None).unwrap();
    s.set_parent(plain, Some(mid), None).unwrap();
    s.set_parent(under, Some(plain), None).unwrap();
    s.set_parent_at(leaf, mid, 0).unwrap();
    s.insert(root, Transform::at(wp([3, 0, -2], [1023.5, 0.0, 0.0])).with_rot(q).with_scale([2.0; 3])).unwrap();
    s.insert(mid, Transform::local([1.0, 0.0, 0.0])).unwrap();
    s.insert(leaf, Transform::local([0.0, 1.0, 0.0])).unwrap();
    // `under` sits below an object without a Transform: its frame is `mid`'s.
    s.insert(under, Transform::local([0.0, 0.0, 1.0])).unwrap();
    let mid_w = s.world_transform(mid).unwrap();
    // +x local, rotated 90 degrees about +y, is -z; scaled by 2.
    let d = dsub(mid_w.pos, wp([3, 0, -2], [1023.5, 0.0, 0.0]));
    assert!((d[0]).abs() < 1e-6 && (d[2] + 2.0).abs() < 1e-6, "{d:?}");
    assert_eq!(mid_w.pos.chunk_index(), [3, 0, -3], "the child crossed into the next chunk");
    let under_w = s.world_transform(under).unwrap();
    let d2 = dsub(under_w.pos, mid_w.pos);
    assert!((d2[0] - 2.0).abs() < 1e-6, "+z local under the turned root is +x, scaled by 2: {d2:?}");
    assert!(s.world_transform(plain).is_none());
    // The one-pass propagation gives exactly the same bits as the per-object composition.
    let all = s.world_transforms();
    assert_eq!(all.iter().map(|(id, _)| *id).collect::<Vec<_>>(), vec![root, mid, leaf, under]);
    for (id, w) in all {
        assert_eq!(Some(w), s.world_transform(id));
    }
}

fn close(a: &WorldTransform, b: &WorldTransform, tol: f64) -> bool {
    let d = dsub(a.pos, b.pos);
    d.iter().all(|x| x.abs() < tol)
        && a.rot.iter().zip(&b.rot).all(|(x, y)| (x - y).abs() < 1e-6)
        && a.scale.iter().zip(&b.scale).all(|(x, y)| (x - y).abs() < 1e-6 * x.abs().max(1.0))
}

/// Review P21-6: the keep-world edits (reparenting, and adding or removing an ancestor's Transform) keep
/// world transforms.
#[test]
fn keep_world_edits() {
    let mut s = new_store();
    let [far, near, obj, kid, holder] = [0; 5].map(|_| s.mk(1));
    let q = [0.0, 0.6, 0.0, 0.8];
    s.insert(far, Transform::at(wp([5_000_000_000, 0, -7], [10.0, 2.0, 3.0])).with_rot(q).with_scale([3.0, 1.0, 0.5]))
        .unwrap();
    // `near` is about 3 km from `far`, turned about another axis.
    let q2 = [0.28, 0.0, 0.96, 0.0];
    s.insert(near, Transform::at(wp([5_000_000_003, 0, -5], [500.0, 0.0, 9.0])).with_rot(q2)).unwrap();
    s.set_parent(obj, Some(far), None).unwrap();
    s.insert(obj, Transform::local([4.0, 1.0, -2.0]).with_scale([2.0; 3])).unwrap();
    s.set_parent(kid, Some(obj), None).unwrap();
    s.insert(kid, Transform::local([0.0, 0.0, 1.0])).unwrap();
    let (w_obj, w_kid) = (s.world_transform(obj).unwrap(), s.world_transform(kid).unwrap());
    // Detach to a root: placed in its world chunk, not at chunk 0.
    s.set_parent_keep_world(obj, None, None).unwrap();
    assert!(close(&s.world_transform(obj).unwrap(), &w_obj, 1e-9));
    assert_eq!(s.get::<Transform>(obj).unwrap().chunk, w_obj.pos.chunk_index());
    assert!(close(&s.world_transform(kid).unwrap(), &w_kid, 1e-9), "the subtree moves with it");
    // Under another parent, and under an object without a Transform (whose frame is `near`).
    s.set_parent(holder, Some(near), None).unwrap();
    s.set_parent_keep_world(obj, Some(holder), None).unwrap();
    assert!(close(&s.world_transform(obj).unwrap(), &w_obj, 1e-9));
    assert_eq!(s.get::<Transform>(obj).unwrap().chunk, [0; 3]);
    // `holder` gains a Transform: `obj` is rewritten for the new frame and stays put.
    s.insert_transform_keep_world(holder, Transform::local([7.0, 7.0, 7.0]).with_rot(q)).unwrap();
    assert!(close(&s.world_transform(obj).unwrap(), &w_obj, 1e-9));
    // ...and loses it again.
    assert_eq!(s.remove_transform_keep_world(holder), Ok(true));
    assert!(close(&s.world_transform(obj).unwrap(), &w_obj, 1e-9));
    // The kid sits 2 m out along `obj`'s rotation, which is stored as f32 and rounded on each rewrite:
    // about 1e-7 x 2 m.
    assert!(close(&s.world_transform(kid).unwrap(), &w_kid, 1e-6));
    // A move whose rewritten transform would exceed the limits (2^50 m from its new frame) is refused,
    // and nothing changes.
    let remote = s.mk(1);
    s.insert(remote, Transform::at(wp([2_000_000_000_000, 0, 0], [0.0; 3]))).unwrap();
    let before = s.state_hash();
    assert!(
        matches!(s.set_parent_keep_world(remote, Some(near), None), Err(Error::InvalidValue { field, .. }) if field == "pos")
    );
    assert_eq!(s.state_hash(), before);
    assert_eq!(s.parent(remote), None);
}

/// Review P21R-4: keep-world round trips under rotated, scaled frames 5 km away do not drift.
#[test]
fn keep_world_round_trips_do_not_drift() {
    let mut s = new_store();
    let [a, b, o] = [0; 3].map(|_| s.mk(1));
    let (sa, ca) = pe_core::dmath::sin_cos(0.7);
    let (sb, cb) = pe_core::dmath::sin_cos(-1.9);
    s.insert(a, Transform::at(wp([10, 0, 0], [3.0, 0.0, 0.0])).with_rot([0.0, sa, 0.0, ca]).with_scale([1.5; 3]))
        .unwrap();
    s.insert(b, Transform::at(wp([15, 1, 0], [9.0, 0.0, 0.0])).with_rot([sb, 0.0, 0.0, cb])).unwrap();
    s.insert(o, Transform::at(wp([12, 0, 2], [100.0, 5.0, 7.0]))).unwrap();
    let w0 = s.world_transform(o).unwrap();
    for _ in 0..50 {
        s.set_parent_keep_world(o, Some(a), None).unwrap();
        s.set_parent_keep_world(o, Some(b), None).unwrap();
        s.set_parent_keep_world(o, None, None).unwrap();
    }
    // 150 moves between frames about 5 km apart: about f64 rounding, not the 4e-7 x distance of an
    // unnormalized f32 quaternion (about 2 mm per round trip).
    let w = s.world_transform(o).unwrap();
    let d = dsub(w.pos, w0.pos);
    assert!(d.iter().all(|x| x.abs() < 1e-8), "position drifted by {d:?}");
    // The world rotation itself is stored as f32, so it carries f32 rounding per move.
    assert!(w.rot.iter().zip(&w0.rot).all(|(x, y)| (x - y).abs() < 1e-4));
}

/// Review P21R-3: plain edits are data edits, so a loader's insert order does not change the state.
#[test]
fn plain_edits_do_not_depend_on_order() {
    let reg = registry();
    let (p, c) = (oid(2, 5), oid(1, 9)); // the child's id sorts below its parent's
    let tp = Transform::at(wp([3, 0, 0], [1.0, 2.0, 3.0])).with_rot([0.0, 0.6, 0.0, 0.8]);
    let tc = Transform::local([4.0, 0.0, 0.0]);
    let build = |child_first: bool| {
        let mut s = SimStore::new(reg.clone(), SEED);
        s.create(p).unwrap();
        s.create(c).unwrap();
        s.set_parent(c, Some(p), None).unwrap();
        if child_first {
            s.insert(c, tc).unwrap();
            s.insert(p, tp).unwrap();
        } else {
            s.insert(p, tp).unwrap();
            s.insert(c, tc).unwrap();
        }
        s
    };
    let (x, y) = (build(true), build(false));
    assert_eq!(x.snapshot().to_bytes(), y.snapshot().to_bytes());
    assert_eq!(x.get::<Transform>(c), Some(&tc), "the child's local is stored as given");
    // Parenting before or after the transforms also gives the same state.
    let mut z = SimStore::new(reg.clone(), SEED);
    z.create(p).unwrap();
    z.create(c).unwrap();
    z.insert(c, tc).unwrap();
    z.insert(p, tp).unwrap();
    z.set_parent(c, Some(p), None).unwrap();
    assert_eq!(z.state_hash(), x.state_hash());
    // A plain move that would give a frame to an object with a non-zero chunk is refused.
    let r = z.mk(1);
    z.insert(r, Transform::at(wp([1, 0, 0], [0.0; 3]))).unwrap();
    assert_eq!(z.set_parent(r, Some(p), None), Err(Error::ChunkUnderFrame { object: r }));
    // The keep-world move recomputes the chunk instead (review P21S-2).
    let mut z2 = z.clone();
    z2.set_parent_keep_world(r, Some(p), None).unwrap();
    assert_eq!(z2.get::<Transform>(r).unwrap().chunk, [0; 3]);
    let g = z.mk(1);
    z.set_parent(r, Some(g), None).unwrap();
    assert_eq!(z.insert(g, Transform::IDENTITY), Err(Error::ChunkUnderFrame { object: r }));
}

/// Review P21-2 and P21R-1: finite but absurd transforms are refused at the boundary, the stored form is
/// the validated form, and propagation never panics.
#[test]
fn transform_limits() {
    let mut s = new_store();
    let [a, b] = [0; 2].map(|_| s.mk(1));
    let bad = |s: &mut SimStore, id, t: Transform| matches!(s.insert(id, t), Err(Error::InvalidValue { .. }));
    // Review P21-2's repro: chunk [1, 0, 0], local 1e300.
    assert!(bad(&mut s, a, Transform { chunk: [1, 0, 0], pos: [1e300, 0.0, 0.0], ..Transform::IDENTITY }));
    assert!(bad(&mut s, a, Transform { chunk: [i64::MAX, 0, 0], ..Transform::IDENTITY }));
    assert!(bad(&mut s, a, Transform::IDENTITY.with_rot([3.0, 0.0, 0.0, 0.0])));
    assert!(bad(&mut s, a, Transform::IDENTITY.with_scale([0.0, 1.0, 1.0])));
    assert!(bad(&mut s, a, Transform::IDENTITY.with_scale([1e30, 1.0, 1.0])));
    assert!(bad(&mut s, a, Transform { _pad: 1, ..Transform::IDENTITY }));
    s.insert(a, Transform::IDENTITY).unwrap();
    s.set_parent(b, Some(a), None).unwrap();
    assert!(bad(&mut s, b, Transform { chunk: [0, 0, 1], ..Transform::IDENTITY }), "a child's chunk must be zero");
    s.insert(b, Transform::local([1.0, 0.0, 0.0])).unwrap();
    // Review P21R-1's repro: a root at chunk 2^61 with pos 1024 is accepted, stays as stored (no rebase
    // past the limit), passes the check pass and loads.
    let edge = s.mk(1);
    s.insert(edge, Transform { chunk: [1 << 61, 0, 0], pos: [1024.0, 0.0, 0.0], ..Transform::IDENTITY }).unwrap();
    assert_eq!(s.check_values(), Ok(()));
    assert_eq!(s.maintain_transforms(), 0, "the rebased form would break the limit, so it is left as is");
    assert_eq!(s.get::<Transform>(edge).unwrap().chunk[0], 1 << 61);
    pe_sim::Snapshot::from_bytes(&s.snapshot().to_bytes(), s.registry()).unwrap();
    // Root positions are rebased into their chunk by the maintenance pass, exactly.
    let c = s.mk(1);
    s.insert(c, Transform { chunk: [0, 0, 0], pos: [5000.5, -1.0, 0.0], ..Transform::IDENTITY }).unwrap();
    assert_eq!(s.maintain_transforms(), 1);
    let t = *s.get::<Transform>(c).unwrap();
    assert_eq!((t.chunk, t.pos), ([4, -1, 0], [904.5, 1023.0, 0.0]));
    // Sim code can still write anything through get_mut: propagation refuses an out-of-range result (None)
    // instead of panicking or clamping (world-model.md 4.3), the check pass reports it, and the maintenance pass
    // repairs it (review P21R-5).
    s.get_mut::<Transform>(a).unwrap().pos = [1e300, 0.0, 0.0];
    s.get_mut::<Transform>(a).unwrap().rot = [1e30, 1e30, 0.0, 0.0];
    s.get_mut::<Transform>(b).unwrap().chunk = [7, 0, 0];
    assert!(s.world_transform(b).is_none_or(|w| w.rot.iter().all(|x| x.is_finite())));
    assert!(s.check_values().is_err());
    assert!(s.checked_state_hash().is_err());
    assert!(s.maintain_transforms() >= 2);
    assert_eq!(s.check_values(), Ok(()));
    // Review P21S-1: a tiny garbage rotation (q.q subnormal in f32) is repaired to a valid one in one pass.
    s.get_mut::<Transform>(a).unwrap().rot = [3e-23, 0.0, 0.0, 0.0];
    s.get_mut::<Transform>(b).unwrap().rot = [1e-45, 1e-45, 0.0, 0.0];
    assert!(s.maintain_transforms() >= 2);
    assert_eq!(s.check_values(), Ok(()));
    assert_eq!(s.get::<Transform>(b).unwrap().chunk, [0; 3]);
    pe_sim::Snapshot::from_bytes(&s.snapshot().to_bytes(), s.registry()).unwrap();
}

/// Review P21-1: loading a deep chain is linear, not quadratic.
#[test]
fn deep_chain_loads_in_linear_time() {
    let mut s = new_store();
    let chain: Vec<ObjectId> = (0..20_000).map(|_| s.mk(1)).collect();
    // Linked bottom-up, so each new parent is still a root.
    for i in (1..chain.len()).rev() {
        s.set_parent(chain[i], Some(chain[i - 1]), None).unwrap();
    }
    let bytes = s.snapshot().to_bytes();
    let t = std::time::Instant::now();
    let back = pe_sim::Snapshot::from_bytes(&bytes, s.registry()).unwrap();
    // Quadratic took 12.6 s at 16k objects in the review (release); linear is milliseconds.
    assert!(t.elapsed().as_secs_f64() < 5.0, "from_bytes took {:?}", t.elapsed());
    assert_eq!(back.state_hash(), s.state_hash());
}

#[test]
fn row_versions_sit_beside_rows() {
    // world-model.md 3.2, 7.3: each row keeps the version of the last edit that wrote it; only edits move it.
    use pe_sim::RowVersion;
    let mut s = new_store();
    let (a, b) = (oid(5, 1), oid(5, 2));
    s.create(a).unwrap();
    s.create(b).unwrap();
    let t = ComponentId::TRANSFORM;
    s.insert(a, Transform::IDENTITY).unwrap();
    assert_eq!(s.row_version(t, a), Some(RowVersion::NONE), "a new row has no edit version");
    assert_eq!(s.row_version(t, b), None);
    let v = RowVersion { entry: [7; 32], op: 3, tag: [9; 16], _pad: 0 };
    assert!(s.set_row_version(t, a, v));
    assert!(!s.set_row_version(t, b, v), "no row, no version");
    // A trusted overwrite (physics write-back, logic) keeps the version.
    s.insert(a, Transform::local([1.0, 0.0, 0.0])).unwrap();
    s.get_mut::<Transform>(a).unwrap().pos[1] = 2.0;
    assert_eq!(s.row_version(t, a), Some(v));
    // Rows inserted after and before it (index 0, ahead of `a`) shift it, and the version stays with its row.
    s.insert(b, Transform::IDENTITY).unwrap();
    let first = oid(5, 0);
    s.create(first).unwrap();
    s.insert(first, Transform::IDENTITY).unwrap();
    assert_eq!(
        (s.row_version(t, first), s.row_version(t, a), s.row_version(t, b)),
        (Some(RowVersion::NONE), Some(v), Some(RowVersion::NONE))
    );
    // Snapshots share and serialize them; the state hash covers them.
    let snap = s.snapshot();
    let h = s.state_hash();
    let back = pe_sim::Snapshot::from_bytes(&snap.to_bytes(), s.registry()).unwrap();
    let mut r = new_store();
    r.restore(&back).unwrap();
    assert_eq!(r.row_version(t, a), Some(v));
    assert_eq!(r.state_hash(), h);
    // A version's padding must be zero in serialized bytes (@chunks-reviewer's Low 2).
    let mut bad = snap.to_bytes();
    let at = bad.windows(32).position(|w| w == [7; 32]).expect("the version is serialized") + 32 + 4 + 16;
    bad[at] = 1;
    let err = pe_sim::Snapshot::from_bytes(&bad, s.registry()).map(|_| ()).unwrap_err();
    assert!(format!("{err:?}").contains("row version padding not zero"), "{err:?}");
    assert!(s.set_row_version(t, a, RowVersion { op: 4, ..v }));
    assert_ne!(s.state_hash(), h, "the hash covers row versions");
    assert!(s.set_row_version(t, a, RowVersion { tag: [8; 16], ..v }));
    assert_ne!(s.state_hash(), h, "and instance tags");
    assert_eq!(s.row_version(t, a).unwrap().tag(), u128::from_le_bytes([8; 16]));
    // Removing the row drops its version; a new row starts with none.
    s.remove::<Transform>(a).unwrap();
    s.insert(a, Transform::IDENTITY).unwrap();
    assert_eq!(s.row_version(t, a), Some(RowVersion::NONE));
}

#[test]
fn rows_match_the_typed_ones() {
    // WS-logic's N12: script components have no host type, so the batch runner reads rows as bytes.
    let mut s = new_store();
    let (a, b) = (s.mk(1), s.mk(2));
    let id = <Velocity as pe_sim::Component>::ID;
    assert_eq!(s.rows(id).count(), 0);
    s.insert(b, Velocity { v: [4.0, 5.0, 6.0], spin: 1.0 }).unwrap();
    s.insert(a, Velocity { v: [1.0, 2.0, 3.0], spin: 0.5 }).unwrap();
    assert_eq!(s.rows(id).len(), 2);
    assert!(s.rows(id).eq(s.iter::<Velocity>().map(|(id, v)| (id, bytemuck::bytes_of(v)))));
    assert!(s.rows(id).map(|(id, _)| id).eq([a, b]));
}

/// world-model.md 6.4: every write marks its object's cached hash stale, a restore marks them all, and a refresh
/// stores fresh hashes and drops the hashes of objects that are gone.
#[test]
fn cached_hashes_go_stale_on_every_write() {
    let mut s = new_store();
    let (a, b, c) = (oid(1, 1), oid(1, 2), oid(1, 3));
    for id in [a, b, c] {
        s.create(id).unwrap();
        s.insert(id, Velocity { v: [0.0; 3], spin: 0.0 }).unwrap();
    }
    // A hash of the object's id and the store's frame, enough to see which entries were recomputed.
    let tag = |s: &SimStore, id: ObjectId| {
        let mut h = [0u8; 32];
        h[..16].copy_from_slice(&id.to_u128().to_le_bytes());
        h[16..24].copy_from_slice(&s.frame().0.to_le_bytes());
        h
    };
    assert!(s.stale_hashes().is_none(), "a fresh store has nothing cached");
    assert_eq!(s.cached_hash(a), None);
    s.refresh_hashes(tag);
    assert!(s.stale_hashes().unwrap().is_empty());
    assert_eq!(s.cached_hash(a), Some(tag(&s, a)));
    let fresh = |s: &mut SimStore| {
        s.refresh_hashes(tag);
        assert!(s.stale_hashes().unwrap().is_empty());
    };
    let stale = |s: &SimStore| s.stale_hashes().unwrap().keys().copied().collect::<Vec<_>>();

    s.get_mut::<Velocity>(a).unwrap().spin = 1.0;
    assert_eq!(stale(&s), [a]);
    assert_eq!(s.cached_hash(a), None);
    assert!(s.cached_hash(b).is_some());
    fresh(&mut s);

    s.set_parent(c, Some(a), None).unwrap();
    assert_eq!(stale(&s), [c], "a move writes the `Node` row of what moves, and of nothing else");
    fresh(&mut s);

    let v = s.row_version(ComponentId::NODE, b).unwrap();
    s.set_row_version(ComponentId::NODE, b, v);
    assert_eq!(stale(&s), [b]);
    fresh(&mut s);

    let snap = s.snapshot();
    s.destroy(a).unwrap();
    assert!(stale(&s).contains(&a) && stale(&s).contains(&c), "a destroyed subtree is stale");
    s.set_frame(pe_core::Frame(5));
    fresh(&mut s);
    assert_eq!(s.cached_hash(a), None, "a destroyed object's hash is dropped");
    assert!(s.cached_hash(b).is_some());

    // A clone carries the cache with its rows; a restore makes every hash stale.
    let copy = s.clone();
    assert_eq!(copy.cached_hash(b), s.cached_hash(b));
    s.restore(&snap).unwrap();
    assert!(s.stale_hashes().is_none());
    assert_eq!(s.cached_hash(b), None);
}

/// A world that keeps making and destroying objects between two refreshes, as a script may for hours, keeps no mark for
/// each: the stale marks stay within the live objects and the stored hashes, and a refresh still drops the hash of an
/// object that went meanwhile. Red without the trim: 20,000 marks.
#[test]
fn objects_made_and_destroyed_between_refreshes_leave_no_marks_behind() {
    let mut s = new_store();
    let (kept, gone) = (oid(1, 1), oid(1, 2));
    s.create(kept).unwrap();
    s.create(gone).unwrap();
    let tag = |_: &SimStore, id: ObjectId| {
        let mut h = [0u8; 32];
        h[..16].copy_from_slice(&id.to_u128().to_le_bytes());
        h
    };
    s.refresh_hashes(tag);
    s.destroy(gone).unwrap();
    let mut most = 0;
    for i in 0..20_000 {
        let id = oid(2, i);
        s.create(id).unwrap();
        s.insert(id, Velocity { v: [0.0; 3], spin: 0.0 }).unwrap();
        s.destroy(id).unwrap();
        most = most.max(s.stale_hashes().unwrap().len());
    }
    assert!(most <= 1_100, "{most} stale marks with one live object");
    let last = oid(3, 1);
    s.create(last).unwrap();
    let listed = s.refresh_hashes(tag);
    assert!(listed.contains(&(gone, None)) && listed.contains(&(last, Some(tag(&s, last)))));
    assert_eq!((s.cached_hash(gone), s.cached_hash(kept)), (None, Some(tag(&s, kept))));
}

/// A script's tag (world-model.md 7.9): a zero-size component registered in a live world, with empty rows, whose
/// registration a restore of an earlier snapshot undoes, and which survives a snapshot's bytes.
#[test]
fn a_zero_size_component_registers_live_and_rolls_back() {
    use pe_sim::registry::ComponentDesc;
    use pe_sim::snapshot::Snapshot;
    let tag = ComponentId(1u128 << 40);
    let desc = ComponentDesc::new(tag, "pe.tag", vec![]).unwrap();
    assert_eq!(desc.size(), 0);
    let mut s = new_store();
    let a = s.mk(1);
    let before = s.snapshot();
    assert!(s.insert_raw(tag, a, &[]).is_err(), "not registered yet");
    s.register(desc.clone()).unwrap();
    s.register(desc.clone()).unwrap(); // the same description again is a no-op
    let other = ComponentDesc::new(tag, "pe.tag2", vec![]).unwrap();
    assert!(s.register(other).is_err(), "another description under the same id");
    assert!(s.register(ComponentDesc::new(ComponentId(7), "low", vec![]).unwrap()).is_err(), "engine space");
    s.insert_raw(tag, a, &[]).unwrap();
    assert_eq!(s.get_raw(tag, a), Some(&[][..]));
    assert!(s.insert_raw(tag, a, &[0]).is_err(), "a tag row is empty");
    let tagged = s.snapshot();
    // Bytes round-trip with the zero-size column.
    let parsed = Snapshot::from_bytes(&tagged.to_bytes(), s.registry()).unwrap();
    assert_eq!(parsed.state_hash(), tagged.state_hash());
    // Restoring the earlier snapshot drops the row and the registration; restoring the later one brings both back.
    s.restore(&before).unwrap();
    assert!(s.registry().get(tag).is_none());
    assert_eq!(s.get_raw(tag, a), None);
    s.restore(&parsed).unwrap();
    assert!(s.registry().get(tag).is_some());
    assert_eq!(s.get_raw(tag, a), Some(&[][..]));
    assert!(s.remove_raw(tag, a).unwrap());
    assert_eq!(s.get_raw(tag, a), None);
}

/// Column generations (E4): a row added or removed moves both, a write only `rows` (through `get_mut` or `insert` over a
/// row); two branches from one snapshot, each with one change, never share a value, and a restore
/// gives back the snapshot's.
#[test]
fn column_generations_move_with_every_change_and_never_repeat_across_branches() {
    let id = <Velocity as pe_sim::Component>::ID;
    let mut s = new_store();
    assert_eq!(s.column_gens(id), (0, 0), "no column");
    let (a, b) = (s.mk(1), s.mk(2));
    let v = Velocity { v: [1.0, 2.0, 3.0], spin: 0.5 };
    s.insert(a, v).unwrap();
    let g0 = s.column_gens(id);
    assert!(g0.0 != 0 && g0.1 != 0);
    s.get_mut::<Velocity>(a).unwrap().spin = 1.0;
    let g1 = s.column_gens(id);
    assert!(g1.0 == g0.0 && g1.1 != g0.1, "a write moves rows only: {g0:?} {g1:?}");
    s.insert(a, v).unwrap();
    assert!(s.column_gens(id).0 == g0.0 && s.column_gens(id).1 != g1.1, "an overwrite moves rows only");
    let g2 = s.column_gens(id);
    s.set_row_version(id, a, RowVersion { op: 1, ..RowVersion::NONE });
    assert_eq!(s.column_gens(id), g2, "an edit version isn't the row");
    let snap = s.snapshot();
    let at_snap = s.column_gens(id);
    s.insert(b, v).unwrap();
    let branch_1 = s.column_gens(id);
    s.restore(&snap).unwrap();
    assert_eq!(s.column_gens(id), at_snap, "a restore gives back the snapshot's generations");
    s.destroy(a).unwrap();
    let branch_2 = s.column_gens(id);
    assert!(
        branch_1.0 != branch_2.0 && branch_1.0 != at_snap.0 && branch_2.0 != at_snap.0,
        "{branch_1:?} {branch_2:?}"
    );
    // The hierarchy's column moves with objects made and destroyed.
    let n = s.column_gens(ComponentId::NODE).1;
    s.mk(3);
    assert_ne!(s.column_gens(ComponentId::NODE).1, n);
}

/// What a store that kept nothing between passes makes of `s`: the same bytes in a new store.
fn passed_afresh(s: &SimStore) -> (usize, u64) {
    let mut fresh = new_store();
    fresh.restore(&pe_sim::Snapshot::from_bytes(&s.snapshot().to_bytes(), s.registry()).unwrap()).unwrap();
    (fresh.maintain_transforms(), fresh.state_hash())
}

/// A maintenance pass on `s`, checked against [`passed_afresh`]. Returns its count.
fn pass(s: &mut SimStore) -> usize {
    let want = passed_afresh(s);
    let n = s.maintain_transforms();
    assert_eq!((n, s.state_hash()), want);
    n
}

/// Between passes the store keeps which objects have a frame. An object can get or lose its frame with no write to its
/// own `Transform`: it or a parent of its is moved, or a parent gets or loses a `Transform`. Each time the next pass
/// must see it: a root 5 km out is rebased into its chunk, the same row under a frame is not.
#[test]
fn a_maintenance_pass_sees_a_frame_gained_or_lost_without_a_write() {
    let far = Transform::local([5000.0, 0.0, 0.0]);
    let chunk = |s: &SimStore, o| s.get::<Transform>(o).unwrap().chunk[0];
    let mut s = new_store();
    // A frame, an object with no Transform under it, and a far object under that.
    let (frame, group, child) = (s.mk(1), s.mk(1), s.mk(1));
    s.insert(frame, Transform::IDENTITY).unwrap();
    s.set_parent(group, Some(frame), None).unwrap();
    s.set_parent(child, Some(group), None).unwrap();
    s.insert(child, far).unwrap();
    assert_eq!(pass(&mut s), 0, "under a frame it stays as it is");
    assert_eq!(pass(&mut s), 0);
    let under = s.clone();

    // Its parent is moved out of the frame.
    s.set_parent(group, None, None).unwrap();
    assert_eq!(pass(&mut s), 1, "the group moved: a root now");
    assert_eq!(chunk(&s, child), 4);

    // A rollback to before the move, and the move again: the same state, and the same as with other moves in between.
    let first = s.state_hash();
    let mut again = under.clone();
    assert_eq!(pass(&mut again), 0, "back under its frame");
    again.set_parent(group, None, None).unwrap();
    assert_eq!((pass(&mut again), again.state_hash()), (1, first));

    // The same through a snapshot's restore into the store that has passed since.
    s.restore(&under.snapshot()).unwrap();
    assert_eq!((pass(&mut s), chunk(&s, child)), (0, 0));

    // The object itself is moved.
    s.set_parent(child, None, None).unwrap();
    assert_eq!((pass(&mut s), chunk(&s, child)), (1, 4));

    // The frame loses its Transform, and gets it back.
    let mut s = under.clone();
    assert!(s.remove::<Transform>(frame).unwrap());
    assert_eq!((pass(&mut s), chunk(&s, child)), (1, 4), "no frame left above it");
    let mut s = under.clone();
    assert!(s.remove::<Transform>(frame).unwrap());
    s.insert(frame, Transform::IDENTITY).unwrap();
    assert_eq!((pass(&mut s), chunk(&s, child)), (0, 0));

    // An import that moves it: records as another member's world has them.
    let mut there = under.clone();
    there.set_parent(child, None, None).unwrap();
    let mut s = under.clone();
    for id in [group, child] {
        let rows = there.object_rows(id);
        s.import_object(id, &there.node(id), &rows).unwrap();
    }
    assert_eq!((pass(&mut s), chunk(&s, child)), (1, 4));

    // And one that removes the frame and leaves the rest as roots.
    let mut there = under.clone();
    there.set_parent(group, None, None).unwrap();
    there.destroy(frame).unwrap();
    let mut s = under;
    s.import_remove(frame);
    for id in [group, child] {
        let rows = there.object_rows(id);
        s.import_object(id, &there.node(id), &rows).unwrap();
    }
    assert_eq!((pass(&mut s), chunk(&s, child)), (1, 4));
}

/// A pass that finds nothing to do writes nothing, and one after any write looks again.
#[test]
fn a_maintenance_pass_after_a_write_looks_again() {
    let t = ComponentId::TRANSFORM;
    let mut s = new_store();
    let (a, b) = (s.mk(1), s.mk(1));
    s.insert(a, Transform::IDENTITY).unwrap();
    s.insert(b, Transform::local([1.0, 0.0, 0.0])).unwrap();
    assert_eq!(pass(&mut s), 0);
    let gens = s.column_gens(t);
    assert_eq!((pass(&mut s), s.column_gens(t)), (0, gens), "nothing written");
    s.get_mut::<Transform>(b).unwrap().pos[0] = 2048.5;
    assert_eq!(pass(&mut s), 1, "a write through get_mut");
    s.insert(a, Transform::local([0.0, 0.0, 1024.0])).unwrap();
    assert_eq!(pass(&mut s), 1, "an insert over a row");
    assert_eq!(pass(&mut s), 0);
    // Set back to what it was before a pass moved it into its chunk.
    let far = Transform::local([5000.0, 0.0, 0.0]);
    s.insert(b, far).unwrap();
    assert_eq!(pass(&mut s), 1);
    s.insert(b, far).unwrap();
    assert_eq!((pass(&mut s), pass(&mut s)), (1, 0), "the same row again needs the same again");
    // Out of the limits and as far as a repair goes: what it leaves needs no more.
    s.get_mut::<Transform>(a).unwrap().rot = [f32::NAN; 4];
    assert_eq!((s.maintain_transforms(), s.maintain_transforms()), (1, 0));
    assert_eq!(s.check_values(), Ok(()));
}

/// Random moves, writes, creations, removals, passes and rollbacks: every pass is the one a store that kept nothing
/// would make.
#[test]
fn maintenance_passes_match_ones_that_keep_nothing() {
    let mut x = 0x9E37_79B9_7F4A_7C15u64;
    let mut below = move |n: usize| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        (x % n as u64) as usize
    };
    let mut s = new_store();
    let ids: Vec<ObjectId> = (0..24).map(|_| s.mk(1)).collect();
    // Objects at rest.
    for k in 0..200 {
        let id = s.mk(1);
        s.insert(id, Transform::local([f64::from(k), 0.0, 1.0])).unwrap();
    }
    let mut kept = vec![s.clone()];
    let (mut changed, mut refused, mut many) = (0, 0, 0);
    for _ in 0..4000 {
        let (a, b) = (ids[below(ids.len())], ids[below(ids.len())]);
        let r = match below(17) {
            0 | 1 => s.set_parent(a, Some(b), None),
            2 => s.set_parent_at(a, b, below(5)),
            3 => s.set_parent(a, None, None),
            4 => {
                let first = s.place_at(b, a, 0).0;
                s.set_parent_keep_world(a, Some(b), Some(first))
            }
            5 | 6 => s.insert(a, Transform::local([below(9000) as f64 - 4500.0, 0.0, 1.0])),
            7 => s.remove::<Transform>(a).map(drop),
            8 => s.destroy(a),
            9 => s.create(a),
            10 => {
                kept.push(s.clone());
                Ok(())
            }
            11 => {
                if let Some(t) = s.get_mut::<Transform>(a) {
                    t.pos[1] = below(9000) as f64 - 4500.0;
                }
                Ok(())
            }
            12 => {
                // Many at once.
                let all: Vec<ObjectId> = s.iter::<Transform>().map(|(id, _)| id).skip(below(9)).step_by(3).collect();
                for id in all {
                    s.get_mut::<Transform>(id).expect("listed").pos[2] = below(9000) as f64 - 4500.0;
                }
                Ok(())
            }
            13 => {
                // A repair: the objects that differ from another state come in from it, and nothing else. One by one, or all
                // at once, even with others that are the same.
                let there = &kept[below(kept.len())];
                let differ = there.records_differ(&s);
                let mut all = s.clone();
                let more = ids.iter().copied().filter(|x| !differ.contains(x) && below(4) == 0).collect::<Vec<_>>();
                all.import_from(there, &[&more[..], &differ[..]].concat());
                for id in differ {
                    if there.exists(id) {
                        s.import_object(id, &there.node(id), &there.object_rows(id)).expect("a record it had");
                    } else {
                        s.import_remove(id);
                    }
                }
                assert_eq!(s.records_differ(there), []);
                assert_eq!((all.records_differ(there), all.state_hash()), (vec![], s.state_hash()));
                let listed = all.objects().collect::<Vec<_>>().into_iter().all(|x| all.check_links(x));
                assert!(listed, "every object is listed where it is");
                if below(2) == 0 {
                    s = all;
                }
                Ok(())
            }
            14 | 15 => {
                // The write-back's way for many roots at once: as an insert each. Some ids have no object, no
                // `Transform` or a parent, some places are far out of their chunk, and some outside the limits.
                let mut some: Vec<ObjectId> = s.objects().skip(below(9)).step_by(1 + below(4)).collect();
                some.extend(ids.iter().filter(|_| below(2) == 0));
                some.sort_unstable();
                some.dedup();
                let to: Vec<Transform> = some
                    .iter()
                    .map(|_| {
                        let x = if below(9) == 0 { f64::NAN } else { below(9000) as f64 - 4500.0 };
                        Transform { chunk: [below(3) as i64; 3], ..Transform::local([x, 0.0, 2.0]) }
                    })
                    .collect();
                if below(2) == 0 {
                    s.refresh_hashes(|_, _| [1; 32]);
                }
                let mut each = s.clone();
                let (mut others, mut not) = (Vec::new(), Vec::new());
                for (k, &id) in some.iter().enumerate() {
                    if !each.exists(id) || each.parent(id).is_some() {
                        others.push(k);
                    } else if !each.has::<Transform>(id) || each.insert(id, to[k]).is_err() {
                        not.push(k);
                    }
                }
                let kept_hashes = |s: &SimStore| s.stale_hashes().map(|h| h.keys().copied().collect::<Vec<_>>());
                assert_eq!(s.place_roots(&some, |k, _| Some(to[k])), (others, not));
                assert_eq!((s.state_hash(), kept_hashes(&s)), (each.state_hash(), kept_hashes(&each)));
                many += 1;
                Ok(())
            }
            _ => {
                s = kept[below(kept.len())].clone();
                Ok(())
            }
        };
        refused += usize::from(r.is_err());
        // What is kept beside the rows is what they say.
        assert!(s.roots().eq(s.iter::<Node>().filter(|(_, n)| n.parent.is_none()).map(|(id, _)| id)));
        let p = ids[below(ids.len())];
        let mut truth: Vec<_> = s.iter::<Node>().filter(|(_, n)| n.parent == p).map(|(id, n)| (n.place, id)).collect();
        truth.sort();
        assert!(s.children(p).eq(truth.into_iter().map(|(_, id)| id)));
        if below(3) == 0 {
            changed += pass(&mut s);
        }
    }
    assert!(changed > 100 && refused > 100, "{changed} rows changed, {refused} operations refused");
    assert!(many > 100, "{many} times many at once");
}
