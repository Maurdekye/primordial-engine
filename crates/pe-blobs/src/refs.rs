//! The blob references a world names: in one transaction, in one object, in a whole snapshot. pe-app notes them
//! with the [`crate::Fetcher`], which wants those the store lacks.
//!
//! Every reference counts, whatever its class: one whose bytes travel in the entry (the inline class, a carried
//! simulation blob, a script's archive) is in the store by the time it is noted, so the fetcher only marks it as one
//! it may serve.

use pe_core::ObjectId;
use pe_world::edit::{Op, Transaction};
use pe_world::{BlobRef, Value, WorldSnapshot};

/// The references `tx`'s ops write (a `Create` row, a `SetRow`, a `SetField` of a blob field, a commit's archive),
/// read against `snap`, the state after it, so a component the transaction registers is known; and those of each
/// object an `Undelete` restores, read from `snap`. A `Copy` writes none: its rows' blobs are the source's, which
/// this world already named. Each once, in the order found.
pub fn of_transaction(snap: &WorldSnapshot, tx: &Transaction) -> Vec<BlobRef> {
    let mut out = Vec::new();
    let row = |out: &mut Vec<BlobRef>, c, bytes: &[u8]| {
        let found = snap.component_desc(c).and_then(|d| pe_world::inline::row_blobs(d, bytes));
        out.extend(found.unwrap_or_default().into_iter().map(|(r, _)| r));
    };
    for op in &tx.ops {
        match op {
            Op::Create { rows, .. } => rows.iter().for_each(|r| row(&mut out, r.component, &r.bytes)),
            Op::SetRow { row: r, .. } => row(&mut out, r.component, &r.bytes),
            Op::SetField { component, field, value, .. } => {
                let f = snap.component_desc(*component).and_then(|d| d.fields().get(*field as usize).cloned());
                if let Some(f) =
                    f.filter(|f| matches!(f.kind, pe_sim::FieldKind::BlobRef | pe_sim::FieldKind::SimBlobRef))
                {
                    out.extend(value.as_chunks::<40>().0.iter().take(f.count as usize).map(|b| ref_at(b)));
                }
            }
            Op::CommitScript { source, .. } => out.push(*source),
            Op::Undelete { id } => out.extend(of_object(snap, *id)),
            _ => {}
        }
    }
    dedup(out)
}

/// The references `id`'s rows hold in `snap`, in component and field order.
pub fn of_object(snap: &WorldSnapshot, id: ObjectId) -> Vec<BlobRef> {
    let mut out = Vec::new();
    for c in snap.components_on(id) {
        let has_blobs = snap.component_desc(c).is_some_and(|d| {
            d.fields().iter().any(|f| matches!(f.kind, pe_sim::FieldKind::BlobRef | pe_sim::FieldKind::SimBlobRef))
        });
        if has_blobs {
            for (_, v) in snap.fields_of(id, c).unwrap_or_default() {
                values(&v, &mut out);
            }
        }
    }
    out
}

/// Every reference `snap` holds: each live object's rows, and each script's active and pending source archive. What
/// a machine notes after it imports a state, or at startup. Each once.
pub fn of_snapshot(snap: &WorldSnapshot) -> Vec<BlobRef> {
    let mut out: Vec<BlobRef> = snap.all().iter().flat_map(|&id| of_object(snap, id)).collect();
    out.extend(snap.modules().values().map(|m| m.source));
    out.extend(snap.pending().values().map(|p| p.source));
    dedup(out)
}

fn values(v: &Value, out: &mut Vec<BlobRef>) {
    match v {
        Value::Blob(Some(r)) | Value::SimBlob(Some(r)) if !r.is_none() => out.push(*r),
        Value::List(vs) => vs.iter().for_each(|v| values(v, out)),
        _ => {}
    }
}

fn ref_at(b: &[u8]) -> BlobRef {
    BlobRef { hash: b[..32].try_into().expect("40 bytes"), len: u64::from_le_bytes(b[32..].try_into().expect("40")) }
}

fn dedup(v: Vec<BlobRef>) -> Vec<BlobRef> {
    let mut seen = std::collections::BTreeSet::new();
    v.into_iter().filter(|r| !r.is_none() && seen.insert(*r)).collect()
}
