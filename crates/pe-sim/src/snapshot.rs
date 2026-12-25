//! Snapshot, restore, serialization and the state hash (design 6.1, 9.1, 9.5).
//!
//! * A [`Snapshot`] shares the store's rows, so taking one costs one reference per column. A write afterwards
//!   copies the few rows that lie in one block with it, and never the rest of the column.
//! * [`SimStore::restore`] puts the snapshot's rows back: also one reference per column.
//! * [`Snapshot::to_bytes`] is the canonical serialization for state transfer and keyframes on disk;
//!   [`Snapshot::from_bytes`] validates everything it reads (sorted ids, schema, sizes, values), because the
//!   bytes may come from another peer.
//! * [`SimStore::state_hash`] hashes the canonical content, so it equals [`Snapshot::state_hash`] of a
//!   snapshot of the same state and of its serialized round trip. Empty columns are skipped, so a column
//!   that was emptied and one that never existed hash alike.

use std::sync::Arc;

use pe_core::hash::Hasher;
use pe_core::{Error, Frame, IdMap, ObjectId};

use crate::column::{Column, RowVersion};
use crate::hierarchy::Node;
use crate::order::{Lists, Place};
use crate::registry::{ComponentId, Registry};
use crate::store::SimStore;
use crate::transform::Transform;

// 02: 128-bit object and component ids, no counters; 03: row versions; 04: a place for each child, no sibling links.
const MAGIC: &[u8; 8] = b"PESNAP04";
const HASH_SEED: u64 = 0x5045_5354_4154_4531; // "PESTATE1"

#[derive(Clone, Debug)]
struct SnapColumn {
    id: ComponentId,
    schema_hash: u64,
    col: Column,
}

/// A copy of a store's state at one frame, its registry included: a component registered after the snapshot
/// (world-model.md 7.9) is gone again after a restore.
#[derive(Clone, Debug)]
pub struct Snapshot {
    registry: Arc<Registry>,
    frame: Frame,
    seed: u64,
    columns: Vec<SnapColumn>,
    /// The store's own ([`SimStore::roots`]).
    roots: IdMap<()>,
    lists: Lists,
}

/// The column that lists the objects: every one has a `Node` row.
fn objects<'a>(mut columns: impl Iterator<Item = (ComponentId, &'a Column)>) -> Option<&'a Column> {
    columns.find(|(id, _)| *id == ComponentId::NODE).map(|(_, col)| col)
}

fn hash_state<'a>(
    frame: Frame,
    seed: u64,
    columns: impl Iterator<Item = (ComponentId, u64, &'a Column)> + Clone,
) -> u64 {
    let mut h = Hasher::new(HASH_SEED);
    h.write_u64(frame.0);
    h.write_u64(seed);
    let objects = objects(columns.clone().map(|(id, _, col)| (id, col)));
    h.write_u64(objects.map_or(0, Column::len) as u64);
    for id in objects.into_iter().flat_map(|col| col.rows.keys()) {
        h.write(bytemuck::bytes_of(id));
    }
    for (id, schema, col) in columns {
        if col.len() == 0 {
            continue;
        }
        h.write(&id.0.to_le_bytes());
        h.write_u64(schema);
        h.write_u64(col.len() as u64);
        for id in col.rows.keys() {
            h.write(bytemuck::bytes_of(id));
        }
        for row in col.rows.values() {
            h.write(row);
        }
        for v in col.versions() {
            h.write(bytemuck::bytes_of(&v));
        }
    }
    h.finish()
}

impl SimStore {
    /// A snapshot of the current state. O(columns): the rows are shared, not copied.
    pub fn snapshot(&self) -> Snapshot {
        Snapshot {
            registry: Arc::clone(&self.registry),
            frame: self.frame,
            seed: self.seed,
            roots: self.roots.clone(),
            lists: self.lists.clone(),
            columns: self
                .columns
                .iter()
                .filter(|(_, c)| c.len() > 0)
                .map(|(&id, col)| SnapColumn {
                    id,
                    schema_hash: self.registry.get(id).expect("column of a registered component").schema_hash(),
                    col: col.clone(),
                })
                .collect(),
        }
    }

    /// Restores a snapshot of this world, its registry with it, so a registration since the snapshot is undone and
    /// one before it comes back. Fails, leaving the store unchanged, if the snapshot's registry and this store's give
    /// one id two descriptions (a snapshot of another world), or a column's schema is not its registry's.
    pub fn restore(&mut self, s: &Snapshot) -> Result<(), Error> {
        if let Some(d) = s.registry.iter().find(|d| self.registry.get(d.id()).is_some_and(|m| m != *d)) {
            return Err(Error::SchemaMismatch { component: d.id().0 });
        }
        for c in &s.columns {
            match s.registry.get(c.id) {
                Some(d) if d.schema_hash() == c.schema_hash => {}
                _ => return Err(Error::SchemaMismatch { component: c.id.0 }),
            }
        }
        self.registry = Arc::clone(&s.registry);
        self.frame = s.frame;
        self.seed = s.seed;
        self.roots = s.roots.clone();
        self.lists = s.lists.clone();
        self.columns = s.columns.iter().map(|c| (c.id, c.col.clone())).collect();
        self.touch_all();
        Ok(())
    }

    /// The state hash (9.1): frame, seed, objects and every non-empty column with its schema.
    pub fn state_hash(&self) -> u64 {
        let reg = &self.registry;
        hash_state(
            self.frame,
            self.seed,
            self.columns.iter().map(|(&id, col)| (id, reg.get(id).map_or(0, |d| d.schema_hash()), col)),
        )
    }
}

impl Snapshot {
    pub fn frame(&self) -> Frame {
        self.frame
    }

    pub fn state_hash(&self) -> u64 {
        hash_state(self.frame, self.seed, self.columns.iter().map(|c| (c.id, c.schema_hash, &c.col)))
    }

    /// Bytes of row data held (ids excluded): what a deep copy of this snapshot would copy.
    pub fn data_bytes(&self) -> usize {
        self.columns.iter().map(|c| c.col.len() * c.col.size).sum()
    }

    /// The canonical serialization (little-endian).
    pub fn to_bytes(&self) -> Vec<u8> {
        let objects = objects(self.columns.iter().map(|c| (c.id, &c.col)));
        let count = objects.map_or(0, Column::len);
        let mut out = Vec::with_capacity(
            64 + count * 16
                + self
                    .columns
                    .iter()
                    .map(|c| c.col.len() * (16 + size_of::<RowVersion>() + c.col.size) + 40)
                    .sum::<usize>(),
        );
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&self.frame.0.to_le_bytes());
        out.extend_from_slice(&self.seed.to_le_bytes());
        out.extend_from_slice(&(count as u64).to_le_bytes());
        for id in objects.into_iter().flat_map(|col| col.rows.keys()) {
            out.extend_from_slice(bytemuck::bytes_of(id));
        }
        out.extend_from_slice(&(self.columns.len() as u32).to_le_bytes());
        for c in &self.columns {
            out.extend_from_slice(&c.id.0.to_le_bytes());
            out.extend_from_slice(&c.schema_hash.to_le_bytes());
            out.extend_from_slice(&(c.col.size as u32).to_le_bytes());
            out.extend_from_slice(&(c.col.len() as u64).to_le_bytes());
            for id in c.col.rows.keys() {
                out.extend_from_slice(bytemuck::bytes_of(id));
            }
            for row in c.col.rows.values() {
                out.extend_from_slice(row);
            }
            for v in c.col.versions() {
                out.extend_from_slice(bytemuck::bytes_of(&v));
            }
        }
        out
    }

    /// Parses and validates [`Snapshot::to_bytes`] output against a registry.
    pub fn from_bytes(bytes: &[u8], registry: &Registry) -> Result<Snapshot, Error> {
        let mut r = Reader { b: bytes, at: 0 };
        if r.take(8)? != MAGIC {
            return Err(Error::Corrupt("bad magic"));
        }
        let frame = Frame(r.u64()?);
        if frame.0 > 1 << 62 {
            return Err(Error::Corrupt("frame beyond 2^62"));
        }
        let seed = r.u64()?;
        let objects = r.ids()?;
        if !strictly_sorted(&objects) || objects.iter().any(|o| o.is_none()) {
            return Err(Error::Corrupt("object table not sorted"));
        }
        let n = r.u32()? as usize;
        let mut columns: Vec<SnapColumn> = Vec::with_capacity(n.min(4096));
        // The two that are checked as a whole below.
        let (mut nodes, mut places): (Listed<Node>, Listed<Transform>) = Default::default();
        for _ in 0..n {
            let id = ComponentId(r.u128()?);
            let schema_hash = r.u64()?;
            let size = r.u32()? as usize;
            let desc = registry.get(id).ok_or(Error::UnknownComponent(id.0))?;
            if desc.schema_hash() != schema_hash {
                return Err(Error::SchemaMismatch { component: id.0 });
            }
            if size != desc.size() {
                return Err(Error::WrongSize { component: id.0, expected: desc.size(), got: size });
            }
            if columns.last().is_some_and(|c| c.id >= id) {
                return Err(Error::Corrupt("columns not sorted"));
            }
            let len = r.len()?;
            let ids = r.ids_n(len)?;
            if len == 0 || !strictly_sorted(&ids) || ids.iter().any(|i| objects.binary_search(i).is_err()) {
                return Err(Error::Corrupt("column ids not sorted, empty, or not live objects"));
            }
            let data = r.take(len.checked_mul(size).ok_or(Error::Corrupt("size overflow"))?)?;
            // A zero-size component's rows are all empty (and have no field to check).
            for (i, row) in data.chunks_exact(size.max(1)).enumerate().filter(|_| size > 0) {
                if let Some(f) = desc.invalid_field(row) {
                    return Err(Error::InvalidValue { component: id.0, object: ids[i], field: f.to_string() });
                }
            }
            let vbytes = r.take(len.checked_mul(size_of::<RowVersion>()).ok_or(Error::Corrupt("size overflow"))?)?;
            let versions: Vec<RowVersion> = vbytes
                .as_chunks::<{ size_of::<RowVersion>() }>()
                .0
                .iter()
                .map(|c| bytemuck::pod_read_unaligned(c))
                .collect();
            if versions.iter().any(|v| v._pad != 0) {
                return Err(Error::Corrupt("row version padding not zero"));
            }
            columns.push(SnapColumn { id, schema_hash, col: Column::of(size, &ids, data, &versions) });
            match id {
                ComponentId::NODE => nodes = (ids, typed(data)),
                ComponentId::TRANSFORM => places = (ids, typed(data)),
                _ => {}
            }
        }
        if r.at != bytes.len() {
            return Err(Error::Corrupt("trailing bytes"));
        }
        // Every live object has a hierarchy node, and the parents form a forest.
        if nodes.0.len() != objects.len() {
            return Err(Error::Corrupt("objects without hierarchy nodes"));
        }
        let up = check_forest(&nodes.0, &nodes.1)?;
        // Transforms within their limits, with the frame rule (review P21-2).
        let has_frame = frames(&nodes.0, &up, &places.0);
        for ((t, &object), has_frame) in places.1.iter().zip(&places.0).zip(has_frame) {
            if let Err(field) = t.validate(has_frame) {
                return Err(Error::InvalidValue {
                    component: ComponentId::TRANSFORM.0,
                    object,
                    field: field.to_string(),
                });
            }
        }
        let roots = nodes.0.iter().zip(&nodes.1).filter(|(_, n)| n.parent.is_none()).map(|(&id, _)| (id, ())).collect();
        let children = nodes.0.iter().zip(&nodes.1).filter_map(|(&id, n)| Some((id, n.parent.some()?, n.place)));
        let lists = Lists::of(children);
        Ok(Snapshot { registry: Arc::new(registry.clone()), frame, seed, columns, roots, lists })
    }
}

/// A column's ids, and its rows as their type.
type Listed<T> = (Vec<ObjectId>, Vec<T>);

/// Rows back to back, at any alignment.
fn typed<T: bytemuck::Pod>(rows: &[u8]) -> Vec<T> {
    rows.chunks_exact(size_of::<T>()).map(bytemuck::pod_read_unaligned).collect()
}

/// Checks the parents read from untrusted bytes: each is a live object, no object is its own ancestor, and an object
/// without one has no place. Gives the objects' indices parents first, each with its parent's. Traversals of a store that
/// passed this terminate.
fn check_forest(ids: &[ObjectId], nodes: &[Node]) -> Result<Vec<(usize, Option<usize>)>, Error> {
    let bad = |m| Err(Error::Corrupt(m));
    let mut up = Vec::with_capacity(nodes.len());
    for n in nodes {
        let p = n.parent.some().map(|p| ids.binary_search(&p));
        match p {
            Some(Err(_)) => return bad("hierarchy link to a missing object"),
            None if n.place != Place::NONE => return bad("hierarchy root with a place"),
            _ => up.push(p.and_then(Result::ok)),
        }
    }
    // No cycles, in O(n) (review P21-1): each object is put behind its parent once, by a walk up to the first that has
    // been. A walk that comes to one of its own is on a cycle.
    let mut order = Vec::with_capacity(ids.len());
    let mut seen = vec![usize::MAX; ids.len()];
    let mut way = Vec::new();
    for i in 0..ids.len() {
        let mut at = Some(i);
        while let Some(x) = at.filter(|&x| seen[x] == usize::MAX) {
            seen[x] = i;
            way.push(x);
            at = up[x];
        }
        // It stopped at one of this walk's own, which isn't put yet.
        if at.is_some_and(|x| seen[x] == i && !way.is_empty()) {
            return bad("hierarchy cycle");
        }
        order.extend(way.drain(..).rev().map(|x| (x, up[x])));
    }
    Ok(order)
}

/// For each object in `transformed` (sorted), whether it has a transformed ancestor. O(n log n), with the objects parents
/// first (`check_forest`).
fn frames(ids: &[ObjectId], up: &[(usize, Option<usize>)], transformed: &[ObjectId]) -> Vec<bool> {
    let has_t: Vec<bool> = ids.iter().map(|i| transformed.binary_search(i).is_ok()).collect();
    let mut framed = vec![false; ids.len()];
    for &(i, p) in up {
        framed[i] = p.is_some_and(|p| framed[p] || has_t[p]);
    }
    transformed.iter().map(|t| framed[ids.binary_search(t).unwrap()]).collect()
}

fn strictly_sorted(ids: &[ObjectId]) -> bool {
    ids.windows(2).all(|w| w[0] < w[1])
}

struct Reader<'a> {
    b: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], Error> {
        let end = self.at.checked_add(n).filter(|&e| e <= self.b.len()).ok_or(Error::Corrupt("truncated"))?;
        let s = &self.b[self.at..end];
        self.at = end;
        Ok(s)
    }

    fn u32(&mut self) -> Result<u32, Error> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    fn u128(&mut self) -> Result<u128, Error> {
        Ok(u128::from_le_bytes(self.take(16)?.try_into().unwrap()))
    }

    fn u64(&mut self) -> Result<u64, Error> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }

    /// A length: refused if it does not fit `usize`, so 32- and 64-bit peers accept the same bytes
    /// (review P21-9).
    fn len(&mut self) -> Result<usize, Error> {
        usize::try_from(self.u64()?).map_err(|_| Error::Corrupt("length beyond usize"))
    }

    fn ids_n(&mut self, n: usize) -> Result<Vec<ObjectId>, Error> {
        const W: usize = core::mem::size_of::<ObjectId>();
        let raw = self.take(n.checked_mul(W).ok_or(Error::Corrupt("size overflow"))?)?;
        Ok(raw.as_chunks::<W>().0.iter().map(|c| bytemuck::pod_read_unaligned::<ObjectId>(c)).collect())
    }

    fn ids(&mut self) -> Result<Vec<ObjectId>, Error> {
        let n = self.len()?;
        self.ids_n(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u32) -> ObjectId {
        ObjectId::from_u128(n as u128)
    }

    #[test]
    fn forest_check() {
        let ids = [id(1), id(2), id(3)];
        let under = |p| Node { parent: id(p), place: Place::from_u128(5), ..Node::ROOT };
        // 1 is under 3, and 3 under 2: parents first.
        let good = [under(3), Node::ROOT, under(2)];
        let order = check_forest(&ids, &good).unwrap();
        assert_eq!(order, [(1, None), (2, Some(1)), (0, Some(2))]);
        assert_eq!(frames(&ids, &order, &[id(1), id(2)]), [true, false]);
        assert_eq!(frames(&ids, &order, &[id(1), id(3)]), [true, false]);
        for bad in
            [[under(3), under(1), under(2)], [Node::ROOT, under(3), under(2)], [Node::ROOT, under(2), Node::ROOT]]
        {
            assert_eq!(check_forest(&ids, &bad), Err(Error::Corrupt("hierarchy cycle")));
        }
        let missing = [under(9), Node::ROOT, Node::ROOT];
        assert!(check_forest(&ids, &missing).is_err());
        let placed = [Node { place: Place::from_u128(5), ..Node::ROOT }, Node::ROOT, Node::ROOT];
        assert!(check_forest(&ids, &placed).is_err());
    }
}
