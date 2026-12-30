//! One component's rows, sorted by object id, in small blocks that copies of a store share.

use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};

use bytemuck::{Pod, Zeroable};
use pe_core::idmap::{IdTree, Leaf, Row};
use pe_core::{IdMap, ObjectId};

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

/// A few of a component's rows, in id order: one leaf of its table (while a table is built, any number of rows). They lie
/// in one piece of memory, the ids and then the rows back to back, both 8-byte aligned, so a row can be read as its type
/// (alignment up to 8). Copying a leaf is one allocation.
#[derive(Clone)]
pub(crate) struct Block {
    size: usize,
    n: usize,
    words: Vec<u64>,
}

/// The bytes of an id.
const ID: usize = size_of::<ObjectId>();

impl Block {
    /// `rows` holds `size` bytes for each of `ids`.
    pub fn of(size: usize, ids: &[ObjectId], rows: &[u8]) -> Block {
        assert_eq!(rows.len(), ids.len() * size, "a row for each id");
        let mut b = Block { size, n: ids.len(), words: vec![0; Block::words(size, ids.len())] };
        let (i, r) = b.parts_mut();
        i.copy_from_slice(ids);
        r.copy_from_slice(rows);
        b
    }

    fn words(size: usize, n: usize) -> usize {
        n * ID / 8 + (n * size).div_ceil(8)
    }

    fn all(&mut self) -> &mut [u8] {
        bytemuck::cast_slice_mut(&mut self.words)
    }

    fn ids(&self) -> &[ObjectId] {
        bytemuck::cast_slice(&self.words[..self.n * ID / 8])
    }

    fn bytes(&self) -> &[u8] {
        &bytemuck::cast_slice::<u64, u8>(&self.words)[self.n * ID..][..self.n * self.size]
    }

    fn parts_mut(&mut self) -> (&mut [ObjectId], &mut [u8]) {
        let (n, size) = (self.n, self.size);
        let (ids, rows) = self.words.split_at_mut(n * ID / 8);
        (bytemuck::cast_slice_mut(ids), &mut bytemuck::cast_slice_mut::<u64, u8>(rows)[..n * size])
    }

    fn row_mut(&mut self, i: usize) -> &mut [u8] {
        let s = self.size;
        &mut self.parts_mut().1[i * s..][..s]
    }
}

impl Leaf for Block {
    type Sum = ();
    type Ref<'a> = &'a [u8];
    type New<'a> = &'a [u8];
    /// Whether there was a row.
    type Old = bool;

    fn one(id: ObjectId, row: &[u8]) -> Block {
        Block::of(row.len(), &[id], row)
    }
    fn rows(&self) -> usize {
        self.n
    }
    fn id(&self, i: usize) -> &ObjectId {
        &self.ids()[i]
    }
    fn value(&self, i: usize) -> &[u8] {
        &self.bytes()[i * self.size..][..self.size]
    }
    fn find(&self, id: ObjectId) -> Result<usize, usize> {
        self.ids().binary_search(&id)
    }
    fn replace(&mut self, i: usize, row: &[u8]) -> bool {
        self.row_mut(i).copy_from_slice(row);
        true
    }
    fn insert(&mut self, i: usize, id: ObjectId, row: &[u8]) {
        assert_eq!(row.len(), self.size);
        let (n, s) = (self.n, self.size);
        self.words.resize(Block::words(s, n + 1), 0);
        // The rows begin one id later. From the last piece to the first, so none is written over before it has moved.
        let (from, to) = (n * ID, (n + 1) * ID);
        let b = self.all();
        b.copy_within(from + i * s..from + n * s, to + (i + 1) * s);
        b.copy_within(from..from + i * s, to);
        b.copy_within(i * ID..n * ID, (i + 1) * ID);
        self.n = n + 1;
        self.parts_mut().0[i] = id;
        self.row_mut(i).copy_from_slice(row);
    }
    fn remove(&mut self, i: usize) -> bool {
        let (n, s) = (self.n, self.size);
        let (from, to) = (n * ID, (n - 1) * ID);
        let b = self.all();
        b.copy_within((i + 1) * ID..n * ID, i * ID);
        b.copy_within(from..from + i * s, to);
        b.copy_within(from + (i + 1) * s..from + n * s, to + i * s);
        self.n = n - 1;
        self.words.truncate(Block::words(s, n - 1));
        true
    }
    fn split_off(&mut self, i: usize) -> Block {
        let (n, s) = (self.n, self.size);
        if i == 0 {
            return std::mem::replace(self, Block { size: s, n: 0, words: Vec::new() });
        }
        let high = Block::of(s, &self.ids()[i..], &self.bytes()[i * s..]);
        self.all().copy_within(n * ID..n * ID + i * s, i * ID);
        self.n = i;
        self.words.truncate(Block::words(s, i));
        high
    }
    fn append(&mut self, other: &Block) {
        let (n, m, s) = (self.n, other.n, self.size);
        self.words.resize(Block::words(s, n + m), 0);
        self.all().copy_within(n * ID..n * ID + n * s, (n + m) * ID);
        self.n = n + m;
        let (ids, rows) = self.parts_mut();
        ids[n..].copy_from_slice(other.ids());
        rows[n * s..].copy_from_slice(other.bytes());
    }
    fn fit(&mut self) {
        self.words.shrink_to_fit();
    }
    fn sum(_: &[u8]) {}
    fn same(a: &[u8], b: &[u8]) -> bool {
        a == b
    }
    fn differ(a: &Block, b: &Block, f: &mut dyn FnMut(usize)) -> bool {
        let ids = a.n * ID / 8;
        if (a.size, a.n) != (b.size, b.n) || a.words[..ids] != b.words[..ids] {
            return false;
        }
        if a.size > 0 {
            let rows = a.bytes().chunks_exact(a.size).zip(b.bytes().chunks_exact(a.size));
            rows.enumerate().filter(|(_, (x, y))| x != y).for_each(|(i, _)| f(i));
        }
        true
    }
}

impl Row for RowVersion {
    type Sum = ();
    fn sum(&self) {}
    fn same(&self, other: &RowVersion) -> bool {
        self == other
    }
}

/// One component's rows, sorted by object id, in the tree that copies of a store share ([`pe_core::idmap`]): a copy
/// costs nothing, a write copies the few rows of its leaf and the way there, and comparing two states costs what differs.
#[derive(Clone)]
pub(crate) struct Column {
    pub size: usize,
    pub rows: IdTree<Block>,
    /// The edit version of each row that has one: none stands for [`RowVersion::NONE`], which is never kept here. Beside
    /// the rows, not among them, so a comparison of the rows doesn't see it and a write of a row doesn't copy it.
    versions: IdMap<RowVersion>,
    /// A new generation ([`fresh_gen`]) whenever a row is added or removed: equal values mean the same ids.
    pub members_gen: u64,
    /// A new generation whenever a row may have been written, added or removed: equal values mean the same ids and
    /// rows. (Edit versions are not covered.)
    pub rows_gen: u64,
}

impl Column {
    pub fn new(size: usize) -> Self {
        let g = fresh_gen();
        Column { size, rows: IdTree::new(), versions: IdMap::new(), members_gen: g, rows_gen: g }
    }

    /// A column of the given rows, back to back and in id order, with their versions.
    pub fn of(size: usize, ids: &[ObjectId], rows: &[u8], versions: &[RowVersion]) -> Self {
        let versions = ids.iter().zip(versions).filter(|(_, v)| **v != RowVersion::NONE).map(|(id, v)| (*id, *v));
        Column { rows: IdTree::of(Block::of(size, ids, rows)), versions: versions.collect(), ..Column::new(size) }
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn has(&self, id: ObjectId) -> bool {
        self.rows.contains_key(&id)
    }

    pub fn get(&self, id: ObjectId) -> Option<&[u8]> {
        self.rows.get(&id)
    }

    /// The row, writable.
    pub fn get_mut(&mut self, id: ObjectId) -> Option<&mut [u8]> {
        let (leaf, i) = self.rows.leaf_mut(&id)?;
        self.rows_gen = fresh_gen();
        Some(leaf.row_mut(i))
    }

    /// The rows of `ids` (rising, none twice), writable, in one pass: `f` gets each one's place in `ids` and the row. An id
    /// without a row is passed over.
    pub fn rows_mut(&mut self, ids: &[ObjectId], mut f: impl FnMut(usize, &mut [u8])) {
        self.rows.leaves_mut(ids, |k, leaf, i| f(k, leaf.row_mut(i)));
        self.rows_gen = fresh_gen();
    }

    /// Sets a row; a new one has no edit version.
    pub fn put(&mut self, id: ObjectId, row: &[u8]) {
        assert_eq!(row.len(), self.size);
        let had = self.rows.insert(id, row);
        self.rows_gen = fresh_gen();
        if !had {
            self.members_gen = fresh_gen();
        }
    }

    /// Takes a row out. Returns whether there was one.
    pub fn remove(&mut self, id: ObjectId) -> bool {
        let had = self.rows.remove(&id);
        if had {
            self.versions.remove(&id);
            (self.members_gen, self.rows_gen) = (fresh_gen(), fresh_gen());
        }
        had
    }

    /// The edit version of a row it has.
    pub fn version(&self, id: ObjectId) -> RowVersion {
        self.versions.get(&id).copied().unwrap_or(RowVersion::NONE)
    }

    /// Sets the edit version of a row it has.
    pub fn set_version(&mut self, id: ObjectId, v: RowVersion) {
        if v == RowVersion::NONE {
            self.versions.remove(&id);
        } else {
            self.versions.insert(id, v);
        }
    }

    /// The ids whose row or edit version isn't the same in `other`, or that only one of them has. An id may come twice.
    pub fn differ(&self, other: &Column, out: &mut Vec<ObjectId>) {
        self.rows.diff(&other.rows, |id, _, _| out.push(id));
        self.versions.diff(&other.versions, |id, _, _| out.push(id));
    }

    /// Every row's edit version, in id order.
    pub fn versions(&self) -> impl Iterator<Item = RowVersion> + '_ {
        let mut edited = self.versions.iter();
        self.rows.keys().map(move |&id| edited.seek(id).copied().unwrap_or(RowVersion::NONE))
    }
}

impl fmt::Debug for Column {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Column").field("size", &self.size).field("rows", &self.len()).finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    /// Rows of several sizes, put in, written, taken out, split and joined in every order, against a plain map, with
    /// copies kept from in between.
    #[test]
    fn a_column_is_the_map_its_writes_say() {
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        let mut below = move |n: u64| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x % n
        };
        for size in [0usize, 1, 4, 12, 16, 80, 192] {
            let (mut col, mut truth) = (Column::new(size), BTreeMap::<ObjectId, (Vec<u8>, RowVersion)>::new());
            let mut kept = Vec::new();
            for round in 0..1500 {
                let id = ObjectId::from_u128(u128::from(below(120) + 1) << (64 * below(2)));
                let row = vec![below(256) as u8; size];
                match below(if round / 300 % 2 == 0 { 5 } else { 10 }) {
                    0 | 1 => {
                        col.put(id, &row);
                        truth.entry(id).or_insert((vec![], RowVersion::NONE)).0 = row;
                    }
                    2 => {
                        let had = col.get_mut(id).map(|r| r.copy_from_slice(&row)).is_some();
                        assert_eq!(had, truth.get_mut(&id).map(|t| t.0 = row).is_some());
                    }
                    3 => {
                        if let Some(t) = truth.get_mut(&id) {
                            t.1 = RowVersion { op: below(3) as u32, ..RowVersion::NONE };
                            col.set_version(id, t.1);
                        }
                    }
                    _ => assert_eq!(col.remove(id), truth.remove(&id).is_some()),
                }
                assert_eq!((col.get(id), col.has(id)), (truth.get(&id).map(|t| &t.0[..]), truth.contains_key(&id)));
                // Each with the one a write later, which has nearly the same leaves.
                if round % 100 < 2 {
                    kept.push((col.clone(), truth.clone()));
                }
            }
            kept.push((col, truth));
            for ((a, was), (b, now)) in kept.iter().zip(&kept[1..]) {
                let (mut told, mut differ) = (Vec::new(), BTreeMap::new());
                a.rows.diff(&b.rows, |id, x, y| told.push((id, (x.map(<[u8]>::to_vec), y.map(<[u8]>::to_vec)))));
                for id in was.keys().chain(now.keys()) {
                    let row = |t: &BTreeMap<ObjectId, (Vec<u8>, RowVersion)>| t.get(id).map(|t| t.0.clone());
                    if row(was) != row(now) {
                        differ.insert(*id, (row(was), row(now)));
                    }
                }
                assert!(told.into_iter().eq(differ), "size {size}: exactly the rows that differ, in order");
            }
            for (col, truth) in &kept {
                assert_eq!(col.len(), truth.len());
                assert!(col.rows.iter().eq(truth.iter().map(|(id, t)| (id, &t.0[..]))), "size {size}");
                assert!(col.versions().eq(truth.values().map(|t| t.1)), "size {size}");
                let (ids, rows): (Vec<ObjectId>, Vec<&[u8]>) = truth.iter().map(|(id, t)| (*id, &t.0[..])).unzip();
                let versions: Vec<RowVersion> = truth.values().map(|t| t.1).collect();
                let whole = Column::of(size, &ids, &rows.concat(), &versions);
                let mut differ = 0;
                whole.rows.diff(&col.rows, |_, _, _| differ += 1);
                assert!(differ == 0 && whole.versions().eq(col.versions()), "built at once, it is the same");
            }
        }
    }
}
