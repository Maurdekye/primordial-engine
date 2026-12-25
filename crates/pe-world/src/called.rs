//! Things are called back from wherever they are (world-model.md 7.8c), when an admin puts a place back to how it was: what was carried
//! away from there since comes back with it, also out of somebody's hands.
//!
//! - **Whoever puts it back can't know where such a thing is now,** nor whether it was removed there. So an edit brings it back as it
//!   was ([`crate::edit::Op::Bring`]), for those who have the place, and takes it out if it is here. In the same frame, behind it in
//!   the author's chain, an [`crate::Input::Calls`] names the thing and that edit. Everybody gets that, and whoever still has the
//!   thing as something else than what the edit brought takes it out. So it is never there twice, and nobody takes anything out
//!   that isn't there for others by then: without the edit, no call behind it counts for anybody who should have it.
//! - **What hangs on it and wasn't called stays where it is,** without a parent. So do players' bodies and hands.
//! - **It leaves no mark,** as with anything that goes to another cell: it isn't gone.
//! - **The table** ([`Called`]) keeps the step for each, for places that stood still or weren't here then: they lose what was called
//!   since as their time goes on ([`World::call_late`]). The oldest rows go first, past [`ROWS`].

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use pe_core::coords::CellKey;
use pe_core::{EntryRef, Frame, Hash, MemberKey, ObjectId};
use pe_seams::presence::{read_cell, write_cell};
use pe_seams::{Class, Entry, Reason};

use crate::apply::Footprint;
use crate::freed::Falls;
use crate::world::{World, perm};

/// The step ([`World::steps`]) at which each was called back last.
pub type Called = BTreeMap<ObjectId, u64>;

/// The most that one entry names, and the most rows there are.
pub const MOST: usize = 4096;
pub const ROWS: usize = 65_536;
pub const MOST_CELLS: usize = 64;

/// An [`crate::Input::Calls`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Calls {
    /// The author's edit that brings them: the entry right before this one in its chain, of the same frame.
    pub by: EntryRef,
    /// Where that edit brings them, in order, [`MOST_CELLS`] at the most: whoever is there and lacks it asks for it.
    pub cells: Vec<CellKey>,
    /// In order, each once, [`MOST`] at the most.
    pub ids: Vec<ObjectId>,
}

/// `the edit's id 32 ‖ how many cells u8 ‖ the cells ‖ how many u32 ‖ the ids u128, in order`.
pub(crate) fn encode(c: &Calls, out: &mut Vec<u8>) {
    out.extend(c.by.0.0);
    out.push(c.cells.len().min(255) as u8);
    c.cells.iter().for_each(|c| write_cell(out, c));
    out.extend((c.ids.len() as u32).to_le_bytes());
    c.ids.iter().for_each(|x| out.extend(x.to_u128().to_le_bytes()));
}

/// `None` for anything [`encode`] wouldn't write of one to [`MOST`] ids, in order and each once.
pub(crate) fn decode(b: &mut &[u8]) -> Option<Calls> {
    let (by, rest) = b.split_first_chunk::<32>()?;
    let (&n, rest) = rest.split_first()?;
    *b = rest;
    let cells = (0..n).map(|_| read_cell(b)).collect::<Option<Vec<_>>>()?;
    (cells.len() <= MOST_CELLS && cells.is_sorted_by(|a, b| a < b)).then_some(())?;
    decode_ids(b).map(|ids| Calls { by: EntryRef(Hash(*by)), cells, ids })
}

fn decode_ids(b: &mut &[u8]) -> Option<Vec<ObjectId>> {
    let (n, rest) = b.split_first_chunk::<4>()?;
    let n = Some(u32::from_le_bytes(*n) as usize).filter(|n| (1..=MOST).contains(n))?;
    let (ids, rest) = rest.split_at_checked(n * 16)?;
    let ids: Vec<ObjectId> =
        ids.as_chunks::<16>().0.iter().map(|x| ObjectId::from_u128(u128::from_le_bytes(*x))).collect();
    *b = rest;
    (ids.is_sorted_by(|a, b| a < b) && ids.iter().all(|x| crate::content::is_real(*x))).then_some(ids)
}

/// The table's entries (6.6): the id `u128`, and the step `u64`.
pub(crate) fn entries(t: &Called) -> Vec<(Vec<u8>, Vec<u8>)> {
    t.iter().map(|(x, step)| (x.to_u128().to_le_bytes().to_vec(), step.to_le_bytes().to_vec())).collect()
}

/// The table from its entries; `None` for any [`entries`] wouldn't write.
pub(crate) fn from_entries(entries: &[(&[u8], &[u8])]) -> Option<Called> {
    let mut out = Called::new();
    for (k, v) in entries {
        let id = ObjectId::from_u128(u128::from_le_bytes((*k).try_into().ok()?));
        if id.is_none() || out.insert(id, u64::from_le_bytes((*v).try_into().ok()?)).is_some() {
            return None;
        }
    }
    (out.len() <= ROWS).then_some(out)
}

/// If `e` is an [`crate::Input::Calls`], the cells to which the entry right before it in its chain brings what it calls.
pub fn brings_to(e: &Entry) -> Vec<CellKey> {
    if e.class != Class::Input || e.payload.first() != Some(&crate::input::TAG_CALLS) {
        return Vec::new();
    }
    match crate::Input::decode(&e.payload) {
        Some(crate::Input::Calls(c)) => c.cells,
        _ => Vec::new(),
    }
}

impl World {
    /// What was called back, and at which step.
    pub fn called(&self) -> &Called {
        &self.called
    }

    /// An admin's `Calls`.
    pub(crate) fn calls_input(
        &mut self,
        frame: Frame,
        author: MemberKey,
        c: &Calls,
        fp: &mut Footprint,
    ) -> Result<(), Reason> {
        if !self.permits(author, perm::ADMIN) {
            return Err(Reason::NoPermission);
        }
        let step = self.steps_before.saturating_add(frame.0);
        let t = Arc::make_mut(&mut self.called);
        t.extend(c.ids.iter().map(|x| (*x, step)));
        if let Some(over) = t.len().checked_sub(ROWS).filter(|n| *n > 0) {
            let mut oldest: Vec<(u64, ObjectId)> = t.iter().map(|(x, s)| (*s, *x)).collect();
            oldest.sort_unstable();
            oldest[..over].iter().for_each(|(_, x)| {
                t.remove(x);
            });
        }
        c.ids.iter().for_each(|x| self.store.note_new(*x));
        let brought = |x: &ObjectId| self.store.node(*x).version_entry == c.by.0.0;
        let elsewhere: Vec<ObjectId> = c.ids.iter().copied().filter(|x| !brought(x)).collect();
        let (before, mut went) = (self.clone(), Footprint::default());
        self.take_called(elsewhere.into_iter(), &mut went);
        self.settle_made(&before, &went);
        fp.reparented.extend(went.reparented);
        fp.removed.extend(went.removed);
        fp.touched.extend(went.touched);
        Ok(())
    }

    /// Takes from `ids`, objects that last took part in step `stood`, those that were called back since, before they go on. By now
    /// each is where it was brought.
    pub fn call_late(&mut self, ids: &[ObjectId], stood: u64) -> Footprint {
        let mut fp = Footprint::default();
        if !self.called.is_empty() {
            let since = |x: &ObjectId| self.called.get(x).is_some_and(|step| *step > stood);
            let since: Vec<ObjectId> = ids.iter().copied().filter(since).collect();
            let before = self.clone();
            self.take_called(since.into_iter(), &mut fp);
            self.settle_made(&before, &fp);
        }
        fp
    }

    /// Those of `ids` that are here go, alone. In a part of a world too it is no miss that one isn't: whoever has it takes it out. Nor
    /// that others hang on it elsewhere: whoever has one of those has this one above it, and lets it hang nowhere as well.
    /// What guests made is counted by the caller ([`World::fall`]).
    pub(crate) fn take_called(&mut self, ids: impl Iterator<Item = ObjectId>, fp: &mut Footprint) {
        let s = &self.store;
        let ids = ids.inspect(|&x| s.note_new(x));
        let go: BTreeSet<ObjectId> = ids.filter(|&x| s.exists(x) && self.placed_by_logic(x).is_none()).collect();
        if go.is_empty() {
            return;
        }
        let stay = go.iter().flat_map(|&x| s.children(x)).filter(|c| !go.contains(c));
        let stay: Vec<ObjectId> = stay.filter(|&c| self.placed_by_logic(c).is_none()).collect();
        self.fall(&Falls { go: go.into_iter().collect(), stay, let_go: Vec::new() }, fp);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The entry's ids and the table come back from their bytes, and nothing else does.
    #[test]
    fn the_codec_is_strict() {
        let oid = |x: u128| ObjectId::from_u128(x << 100);
        let (by, cell) = (EntryRef(Hash([6; 32])), CellKey { level: -5, c: [0, -1, 2] });
        let read = |b: &[u8]| {
            let mut b = b;
            decode(&mut b).filter(|_| b.is_empty()).map(|c| (c.by, c.cells, c.ids))
        };
        let of = |ids: &[u128]| {
            let mut out = Vec::new();
            encode(&Calls { by, cells: vec![cell], ids: ids.iter().map(|x| oid(*x)).collect() }, &mut out);
            out
        };
        assert_eq!(read(&of(&[3, 7])), Some((by, vec![cell], vec![oid(3), oid(7)])));
        // No id of a world's object is this small.
        assert_eq!(read(&[&[6; 32][..], &[0, 1, 0, 0, 0, 7], &[0; 15]].concat()), None);
        for wrong in [&[][..], &[0, 7], &[7, 3], &[7, 7]] {
            assert_eq!(read(&of(wrong)), None, "{wrong:?}");
        }
        assert_eq!(read(&of(&[3, 7])[..of(&[3, 7]).len() - 1]), None);
        let most: Vec<u128> = (1..=MOST as u128 + 1).collect();
        assert!(read(&of(&most[..MOST])).is_some() && read(&of(&most)).is_none());

        let t: Called = [(oid(3), 5), (oid(7), 1 << 40)].into();
        let rows = entries(&t);
        let rows: Vec<(&[u8], &[u8])> = rows.iter().map(|(k, v)| (&k[..], &v[..])).collect();
        assert_eq!(from_entries(&rows), Some(t));
        assert_eq!(from_entries(&[rows[0], rows[0]]), None);
        assert_eq!(from_entries(&[(rows[0].0, &rows[0].1[1..])]), None);
    }
}
