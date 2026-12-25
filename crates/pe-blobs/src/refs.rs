//! The blob references a world names: in one transaction, in one object, in a whole snapshot. pe-app notes them
//! with the [`crate::Fetcher`], which wants those the store lacks.
//!
//! Every reference counts, whatever its class: one whose bytes travel in the entry (the inline class, a carried
//! simulation blob, a script's archive) is in the store by the time it is noted, so the fetcher only marks it as one
//! it may serve.

use pe_core::ObjectId;
use pe_world::edit::{Op, Transaction};
use pe_world::file::takes_files;
use pe_world::{BlobRef, WorldSnapshot, inline};

/// A reference and whether it names a file: its manifest ([`pe_world::file`]), whose chunks are fetched too.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Named {
    pub r: BlobRef,
    pub file: bool,
}

/// The references `tx`'s ops write (a row of a `Create` or a `Bring`, a `SetRow`, a `SetField` or `SetFieldIn` of a blob
/// field, a commit's archive),
/// read against `snap`, the state after it, so a component the transaction registers is known; and those of each
/// object an `Undelete` restores, read from `snap`. A `Copy` writes none: its rows' blobs are the source's, which
/// this world already named. Each once, in the order found.
pub fn of_transaction(snap: &WorldSnapshot, tx: &Transaction) -> Vec<Named> {
    let mut out = Vec::new();
    let row = |out: &mut Vec<Named>, c, bytes: &[u8]| {
        out.extend(
            snap.component_desc(c).filter(|d| d.size() == bytes.len()).into_iter().flat_map(|d| in_row(d, bytes)),
        );
    };
    for op in &tx.ops {
        match op {
            Op::Create { rows, .. } | Op::Bring { rows, .. } => {
                rows.iter().for_each(|r| row(&mut out, r.component, &r.bytes))
            }
            Op::SetRow { row: r, .. } => row(&mut out, r.component, &r.bytes),
            Op::SetField { component, field, value, .. } | Op::SetFieldIn { component, field, value, .. } => {
                let f = snap.component_desc(*component).and_then(|d| d.fields().get(*field as usize).cloned());
                if let Some(f) =
                    f.filter(|f| matches!(f.kind, pe_sim::FieldKind::BlobRef | pe_sim::FieldKind::SimBlobRef))
                {
                    let file = takes_files(&f);
                    let refs = value.as_chunks::<40>().0.iter().take(f.count as usize).map(|b| ref_at(b));
                    out.extend(refs.map(|r| Named { r, file }));
                }
            }
            Op::CommitScript { source, .. } | Op::CommitShader { source, .. } => {
                out.push(Named { r: *source, file: false })
            }
            Op::Undelete { id } => out.extend(of_object(snap, *id)),
            // They name none that isn't here. By name, so that a new operation has to say it too.
            Op::Delete { .. }
            | Op::RemoveRow { .. }
            | Op::Reparent { .. }
            | Op::Copy { .. }
            | Op::Register { .. }
            | Op::AttestBuild { .. }
            | Op::BuildFailed { .. }
            | Op::SetFieldMode { .. }
            | Op::SetLink { .. }
            | Op::SetAsset { .. }
            | Op::RestoreFeed { .. }
            | Op::SetCycleBreak { .. }
            | Op::RemoveScript { .. } => {}
        }
    }
    dedup(out)
}

/// The references `id`'s rows hold in `snap`, in component and field order.
pub fn of_object(snap: &WorldSnapshot, id: ObjectId) -> Vec<Named> {
    let mut out = Vec::new();
    for c in snap.components_on(id) {
        if let (Some(d), Some(row)) = (snap.component_desc(c), snap.raw_row(id, c)) {
            out.extend(in_row(d, row));
        }
    }
    out
}

/// The source archives of `snap`'s scripts, active and pending.
pub fn of_scripts(snap: &WorldSnapshot) -> Vec<Named> {
    let sources = snap.modules().values().map(|m| m.source).chain(snap.pending().values().map(|p| p.source));
    dedup(sources.map(|r| Named { r, file: false }).collect())
}

/// Every reference `snap` holds: each live object's rows, and each script's active and pending source archive. Each
/// once. It goes over the whole world: [`crate::names::Names`] keeps the same from state to state.
pub fn of_snapshot(snap: &WorldSnapshot) -> Vec<Named> {
    let mut out: Vec<Named> = snap.all().iter().flat_map(|&id| of_object(snap, id)).collect();
    out.extend(of_scripts(snap));
    dedup(out)
}

/// The references in a row of `d`, in field order.
fn in_row(d: &pe_sim::ComponentDesc, row: &[u8]) -> impl Iterator<Item = Named> + use<> {
    inline::named(d, row).into_iter().map(|n| Named { r: n.r, file: n.file })
}

fn ref_at(b: &[u8]) -> BlobRef {
    BlobRef { hash: b[..32].try_into().expect("40 bytes"), len: u64::from_le_bytes(b[32..].try_into().expect("40")) }
}

/// Each once: a reference held both as a file and as something else is listed as each.
fn dedup(v: Vec<Named>) -> Vec<Named> {
    let mut seen = std::collections::BTreeSet::new();
    v.into_iter().filter(|n| !n.r.is_none() && seen.insert(*n)).collect()
}

#[cfg(test)]
mod tests {
    use pe_core::{Frame, MemberKey};
    use pe_sim::{Component, Transform};
    use pe_world::components::Name;
    use pe_world::edit::{Actor, Row, Target};
    use pe_world::{BlobStore, World};

    use super::*;

    /// (@design-reviewer) What is put back names its files like what is made: whoever let them go has to ask for them. Red with a `Bring` naming
    /// none.
    #[test]
    fn what_is_put_back_names_its_files() {
        // Its rows are those that such an object has.
        let (mut w, id, key) = (World::new(1, BlobStore::default()), ObjectId::from_u128(7 << 64), MemberKey([1; 32]));
        let r = BlobRef::of(b"a name that this store lacks");
        w.create(id, None, key, pe_world::GENESIS).expect("made");
        w.insert(id, Transform::IDENTITY).expect("placed");
        w.insert(id, Name { text: r }).expect("named");
        let row = |c| Row { component: c, instance: 0, bytes: w.store().get_raw(c, id).expect("a row").to_vec() };
        let rows = vec![row(Transform::ID), row(Name::ID)];
        let bring = Op::Bring { id, parent: Target::Root, index: None, creator: key, made: 3, rows };
        let tx = Transaction {
            actor: Actor::Person,
            label: None,
            preconditions: vec![],
            ops: vec![bring],
            blobs: vec![],
            inline: vec![],
        };
        assert_eq!(of_transaction(&w.snapshot(Frame(1)), &tx), [Named { r, file: false }]);
    }
}
