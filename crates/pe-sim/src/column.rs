//! One component's rows, sorted by object id, in copy-on-write buffers.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use bytemuck::{Pod, Zeroable};
use pe_core::ObjectId;

/// A row's edit version (world-model.md 3.2, 7.3): the `EntryRef` bytes of the last edit that wrote the row and the
/// op's index, and the row's instance tag, 56 bytes with no padding. All zero means "never written by an edit".
/// Only edits move it: trusted writes (physics write-back, logic, inputs) keep it as it is.
///
/// The tag (7.6) names one addition of the row: pe-world sets it when an edit adds the row where there was none, and
/// keeps it while edits overwrite the row, so a `RemoveRow` that names it cannot remove a row added again later.
/// pe-sim only stores it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Pod, Zeroable)]
#[repr(C)]
pub struct RowVersion {
    pub entry: [u8; 32],
    pub op: u32,
    /// The instance tag, a `u128` in little-endian bytes; zero for a row no edit added.
    pub tag: [u8; 16],
    /// Always zero.
    pub _pad: u32,
}

impl RowVersion {
    pub const NONE: RowVersion = RowVersion { entry: [0; 32], op: 0, tag: [0; 16], _pad: 0 };

    /// Whether an edit ever wrote the row (the entry and op are not all zero).
    pub fn edited(&self) -> bool {
        self.entry != [0; 32] || self.op != 0
    }

    pub fn tag(&self) -> u128 {
        u128::from_le_bytes(self.tag)
    }
}

/// The source of columns' generations ([`Column::members_gen`], [`Column::rows_gen`]): each value is handed out once in
/// the process, so two columns, or two states of one column, share a generation only if one is a copy of the other.
static NEXT_GEN: AtomicU64 = AtomicU64::new(1);

/// A generation no column has had.
pub(crate) fn fresh_gen() -> u64 {
    NEXT_GEN.fetch_add(1, Ordering::Relaxed)
}

/// Rows are stored back to back in a `u64` buffer, so the bytes are 8-byte aligned and typed views
/// (`bytemuck::cast_slice`) work for any component with alignment up to 8. Bytes past the last row are
/// always zero.
#[derive(Clone, Debug)]
pub(crate) struct Column {
    pub size: usize,
    /// Whatever writes `ids` or `data` takes the new generations below in the same step, and notes the row in `passed` or
    /// drops that. World state rests on it: `SimStore::maintain_transforms` skips the rows it takes for unchanged, so a
    /// write that forgets leaves this member with other rows than the rest.
    pub ids: Arc<Vec<ObjectId>>,
    pub data: Arc<Vec<u64>>,
    /// One per row, beside it: the row's edit version.
    pub versions: Arc<Vec<RowVersion>>,
    /// A new generation ([`fresh_gen`]) whenever a row is added or removed: equal values mean the same ids.
    pub members_gen: u64,
    /// A new generation whenever a row may have been written, added or removed: equal values mean the same ids and
    /// rows. (Edit versions are not covered.)
    pub rows_gen: u64,
    /// What the last maintenance pass over these rows left to look at; `None` for all of them. Local: never hashed, saved
    /// or sent.
    pub passed: Option<Passed>,
}

/// A maintenance pass found nothing to change in any row of a column but these ([`SimStore::maintain_transforms`]).
///
/// [`SimStore::maintain_transforms`]: crate::SimStore::maintain_transforms
#[derive(Clone, Debug)]
pub(crate) struct Passed {
    /// The generation of the `Node` rows it was made with.
    pub nodes: u64,
    /// The objects whose rows were written since, in the order of the writes. One can be here twice.
    pub written: Arc<Vec<ObjectId>>,
}

/// The most writes a [`Passed`] over `rows` rows keeps: past an eighth of them, going over all costs less than looking
/// each up.
fn most_written(rows: usize) -> usize {
    (rows / 8).max(16)
}

fn words(bytes: usize) -> usize {
    bytes.div_ceil(8)
}

impl Column {
    pub fn new(size: usize) -> Self {
        Column::of(size, Arc::new(Vec::new()), Arc::new(Vec::new()), Arc::new(Vec::new()))
    }

    /// A column of the given rows, with new generations.
    pub fn of(size: usize, ids: Arc<Vec<ObjectId>>, data: Arc<Vec<u64>>, versions: Arc<Vec<RowVersion>>) -> Self {
        let g = fresh_gen();
        Column { size, ids, data, versions, members_gen: g, rows_gen: g, passed: None }
    }

    pub fn len(&self) -> usize {
        self.ids.len()
    }

    pub fn find(&self, id: ObjectId) -> Result<usize, usize> {
        self.ids.binary_search(&id)
    }

    /// The used bytes: `len * size`.
    pub fn bytes(&self) -> &[u8] {
        &bytemuck::cast_slice::<u64, u8>(&self.data)[..self.len() * self.size]
    }

    /// The ids, and the used bytes, writable: any row may be written. Copies the buffer first if a snapshot shares it.
    pub fn all_mut(&mut self) -> (&[ObjectId], &mut [u8]) {
        self.passed = None;
        self.rows_gen = fresh_gen();
        let n = self.len() * self.size;
        let data: &mut Vec<u64> = Arc::make_mut(&mut self.data);
        (&self.ids, &mut bytemuck::cast_slice_mut::<u64, u8>(data.as_mut_slice())[..n])
    }

    /// The used bytes, for [`Column::row_mut`].
    fn bytes_mut(&mut self) -> &mut [u8] {
        self.rows_gen = fresh_gen();
        let n = self.len() * self.size;
        let data: &mut Vec<u64> = Arc::make_mut(&mut self.data);
        &mut bytemuck::cast_slice_mut::<u64, u8>(data.as_mut_slice())[..n]
    }

    pub fn row(&self, i: usize) -> &[u8] {
        &self.bytes()[i * self.size..][..self.size]
    }

    pub fn row_mut(&mut self, i: usize) -> &mut [u8] {
        let (id, most) = (self.ids[i], most_written(self.len()));
        self.passed = self.passed.take().filter(|p| p.written.len() < most);
        if let Some(p) = &mut self.passed {
            Arc::make_mut(&mut p.written).push(id);
        }
        let s = self.size;
        &mut self.bytes_mut()[i * s..][..s]
    }

    pub fn version(&self, i: usize) -> RowVersion {
        self.versions[i]
    }

    pub fn set_version(&mut self, i: usize, v: RowVersion) {
        Arc::make_mut(&mut self.versions)[i] = v;
    }

    /// Inserts a row at position `at` (from `find`'s `Err`), with no edit version.
    pub fn insert(&mut self, at: usize, id: ObjectId, row: &[u8]) {
        debug_assert_eq!(row.len(), self.size);
        self.passed = None;
        (self.members_gen, self.rows_gen) = (fresh_gen(), fresh_gen());
        let (n, s) = (self.len(), self.size);
        Arc::make_mut(&mut self.ids).insert(at, id);
        Arc::make_mut(&mut self.versions).insert(at, RowVersion::NONE);
        let data = Arc::make_mut(&mut self.data);
        data.resize(words((n + 1) * s), 0);
        let bytes = bytemuck::cast_slice_mut::<u64, u8>(data);
        bytes.copy_within(at * s..n * s, (at + 1) * s);
        bytes[at * s..(at + 1) * s].copy_from_slice(row);
    }

    /// Removes the row at position `at`.
    pub fn remove(&mut self, at: usize) {
        self.passed = None;
        (self.members_gen, self.rows_gen) = (fresh_gen(), fresh_gen());
        let (n, s) = (self.len(), self.size);
        Arc::make_mut(&mut self.ids).remove(at);
        Arc::make_mut(&mut self.versions).remove(at);
        let data = Arc::make_mut(&mut self.data);
        let bytes = bytemuck::cast_slice_mut::<u64, u8>(data);
        bytes.copy_within((at + 1) * s..n * s, at * s);
        bytes[(n - 1) * s..n * s].fill(0);
        data.truncate(words((n - 1) * s));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ComponentId, Registry, SimStore, Transform};

    /// What the next maintenance pass goes over: only the rows written since the last one, in any copy of the store, and
    /// all of them once an eighth was written or the column's ids changed.
    #[test]
    fn a_pass_leaves_only_the_written_rows_to_look_at() {
        let mut s = SimStore::new(Arc::new(Registry::new()), 0);
        let ids: Vec<ObjectId> = (1..=200).map(ObjectId::from_u128).collect();
        for &id in &ids {
            s.create(id).unwrap();
            s.insert(id, Transform::local([1.0, 0.0, 0.0])).unwrap();
        }
        let left = |s: &SimStore| s.columns[&ComponentId::TRANSFORM].passed.as_ref().map(|p| p.written.to_vec());
        assert_eq!(left(&s), None);
        assert_eq!((s.maintain_transforms(), left(&s)), (0, Some(vec![])));
        s.get_mut::<Transform>(ids[7]).unwrap().pos[0] = 5000.0;
        s.insert(ids[3], Transform::IDENTITY).unwrap();
        assert_eq!(left(&s), Some(vec![ids[7], ids[3]]));
        let mut copy = s.clone();
        for s in [&mut s, &mut copy] {
            assert_eq!(
                (s.maintain_transforms(), left(s)),
                (1, Some(vec![ids[7]])),
                "its own change is looked at once more"
            );
            assert_eq!((s.maintain_transforms(), left(s)), (0, Some(vec![])));
        }
        for (k, &id) in ids.iter().enumerate().take(26) {
            assert!(left(&s).is_some_and(|w| w.len() == k), "{k}");
            s.insert(id, Transform::IDENTITY).unwrap();
        }
        assert_eq!(left(&s), None, "more than an eighth");
        s.maintain_transforms();
        s.column_mut::<Transform>();
        assert_eq!(left(&s), None);
        s.maintain_transforms();
        s.remove::<Transform>(ids[0]).unwrap();
        assert_eq!(left(&s), None);
    }
}
