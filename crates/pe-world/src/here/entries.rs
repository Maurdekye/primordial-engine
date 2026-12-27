//! The entries of a map of cells ([`super::Here`]), which its copies share.
//!
//! Every state that is kept has a map of its own, and so has the part of every frame stated in the last ten minutes. While somebody walks, no two of
//! these are the same: some places came and some went. With all entries copied for each change, a state cost what is here, and not what is different in it.
//!
//! So they lie in order in pieces of at most [`MOST`]. A copy has the same pieces, and a change copies the one that it is in, beside the list of them.

use std::collections::HashMap;
use std::ops::{Bound, RangeBounds};
use std::sync::Arc;

use pe_core::coords::CellKey;

use super::Known;

/// The most entries in one piece. A full one is split in two.
const MOST: usize = 48;
/// One with fewer goes together with the one beside it, if both have room in one that isn't full by then.
const FEW: usize = MOST / 4;

type Piece = Arc<Vec<(CellKey, Known)>>;

/// What the same entries make of each piece they meet ([`Entries::say`]), by the piece and which of the entries meet it: the piece itself, so that no other can have its address,
/// what becomes of it, and the numbers of those that aren't in it.
#[derive(Debug, Default)]
#[allow(clippy::type_complexity, reason = "it is only written here")]
pub(super) struct Made(HashMap<(usize, usize, usize), (Piece, Piece, Vec<usize>)>);

/// In order, none twice; no piece is empty.
#[derive(Clone, Debug, Default)]
pub(super) struct Entries(Arc<Vec<Piece>>);

impl Entries {
    /// The piece that `cell` is in or would be: the last one that doesn't begin after it, or else the first.
    fn piece(&self, cell: &CellKey) -> usize {
        self.0.partition_point(|p| p[0].0 <= *cell).saturating_sub(1)
    }

    pub fn get(&self, cell: &CellKey) -> Option<&Known> {
        let piece = self.0.get(self.piece(cell))?;
        piece.binary_search_by(|e| e.0.cmp(cell)).ok().map(|n| &piece[n].1)
    }

    pub fn contains_key(&self, cell: &CellKey) -> bool {
        self.get(cell).is_some()
    }

    pub fn insert(&mut self, cell: CellKey, known: Known) {
        let at = self.piece(&cell);
        let Some(piece) = self.0.get(at) else {
            self.0 = Arc::new(vec![Arc::new(vec![(cell, known)])]);
            return;
        };
        let place = piece.binary_search_by(|e| e.0.cmp(&cell));
        if place.is_ok_and(|n| piece[n].1 == known) {
            return;
        }
        let pieces = Arc::make_mut(&mut self.0);
        let piece = Arc::make_mut(&mut pieces[at]);
        match place {
            Ok(n) => piece[n].1 = known,
            Err(n) => piece.insert(n, (cell, known)),
        }
        if piece.len() > MOST {
            let rest = piece.split_off(piece.len() / 2);
            piece.shrink_to_fit();
            pieces.insert(at + 1, Arc::new(rest));
        }
    }

    /// Sets those of `all`, which are in order and none twice, that have an entry here which says as much of what is in its cell. The numbers of the others go to `left`. Maps that share a
    /// piece share what becomes of it, as long as they are given the same `all` and `made`. Whether anything is another. It costs a look at each piece, and those that change.
    pub fn say(&mut self, all: &[(CellKey, Known)], made: &mut Made, left: &mut Vec<usize>) -> bool {
        let (mut from, mut other) = (0, Vec::new());
        for (n, piece) in self.0.iter().enumerate() {
            if from == all.len() {
                break;
            }
            let end = self.0.get(n + 1).map(|next| next[0].0);
            let to = end.map_or(all.len(), |end| from + all[from..].partition_point(|(c, _)| *c < end));
            if from == to {
                continue;
            }
            let key = (Arc::as_ptr(piece) as usize, from, to);
            let (_, is, rest) = made.0.entry(key).or_insert_with(|| said(piece, &all[from..to], from));
            if !Arc::ptr_eq(is, piece) {
                other.push((n, Arc::clone(is)));
            }
            left.extend_from_slice(rest);
            from = to;
        }
        left.extend(from..all.len());
        if other.is_empty() {
            return false;
        }
        let pieces = Arc::make_mut(&mut self.0);
        other.into_iter().for_each(|(n, piece)| pieces[n] = piece);
        true
    }

    pub fn remove(&mut self, cell: &CellKey) -> Option<Known> {
        let at = self.piece(cell);
        let n = self.0.get(at)?.binary_search_by(|e| e.0.cmp(cell)).ok()?;
        let pieces = Arc::make_mut(&mut self.0);
        let piece = Arc::make_mut(&mut pieces[at]);
        let (_, was) = piece.remove(n);
        let left = piece.len();
        if left < FEW {
            let fits = |i: usize| pieces.get(i).is_some_and(|p| p.len() + left <= MOST - FEW);
            if left == 0 {
                pieces.remove(at);
            } else if let Some(first) = [at.checked_sub(1), Some(at)]
                .into_iter()
                .flatten()
                .find(|&i| if i == at { fits(at + 1) } else { fits(i) })
            {
                let next = pieces.remove(first + 1);
                Arc::make_mut(&mut pieces[first]).extend_from_slice(&next);
            }
        }
        Some(was)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&CellKey, &Known)> {
        self.0.iter().flat_map(|p| p.iter()).map(|(c, k)| (c, k))
    }

    /// Those in `range`, in order. It costs them and a piece.
    pub fn range(&self, range: impl RangeBounds<CellKey>) -> impl Iterator<Item = (&CellKey, &Known)> {
        let (from, to) = (range.start_bound().cloned(), range.end_bound().cloned());
        let before = move |c: &CellKey| match from {
            Bound::Included(f) => *c < f,
            Bound::Excluded(f) => *c <= f,
            Bound::Unbounded => false,
        };
        let within = move |c: &CellKey| match to {
            Bound::Included(t) => *c <= t,
            Bound::Excluded(t) => *c < t,
            Bound::Unbounded => true,
        };
        let first = self.0.partition_point(|p| p.last().is_some_and(|e| before(&e.0)));
        let all = self.0[first..].iter().flat_map(|p| p.iter()).map(|(c, k)| (c, k));
        all.skip_while(move |(c, _)| before(c)).take_while(move |(c, _)| within(c))
    }

    /// How many bytes it has in pieces that `other` doesn't share, for tests.
    #[cfg(test)]
    pub fn own_bytes(&self, other: &Entries) -> usize {
        let shared: std::collections::BTreeSet<usize> = other.0.iter().map(|p| Arc::as_ptr(p) as usize).collect();
        let own = self.0.iter().filter(|p| !shared.contains(&(Arc::as_ptr(p) as usize)));
        let list = if Arc::ptr_eq(&self.0, &other.0) { 0 } else { self.0.len() * size_of::<Piece>() };
        list + own.map(|p| p.len() * size_of::<(CellKey, Known)>()).sum::<usize>()
    }
}

/// What `all`, the first of which has the number `first`, make of `piece` ([`Made`]).
fn said(piece: &Piece, all: &[(CellKey, Known)], first: usize) -> (Piece, Piece, Vec<usize>) {
    let (mut is, mut rest) = (Arc::clone(piece), Vec::new());
    for (n, (cell, known)) in all.iter().enumerate() {
        match piece.binary_search_by(|e| e.0.cmp(cell)) {
            Ok(at) if piece[at].1 == *known => {}
            Ok(at) if piece[at].1.within == known.within => Arc::make_mut(&mut is)[at].1 = *known,
            _ => rest.push(first + n),
        }
    }
    (Arc::clone(piece), is, rest)
}

impl Extend<(CellKey, Known)> for Entries {
    fn extend<I: IntoIterator<Item = (CellKey, Known)>>(&mut self, all: I) {
        all.into_iter().for_each(|(c, k)| self.insert(c, k));
    }
}

/// By what is in it, however it is cut into pieces.
impl PartialEq for Entries {
    fn eq(&self, other: &Entries) -> bool {
        Arc::ptr_eq(&self.0, &other.0) || self.iter().eq(other.iter())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::here::CellState;
    use pe_seams::Frame;

    /// Always the same numbers, without a pattern.
    fn numbers(mut seed: u64) -> impl FnMut(u64) -> u64 {
        move |n| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) % n
        }
    }

    fn known(n: u64) -> Known {
        Known { state: CellState::Whole { since: Frame(n) }, within: n.is_multiple_of(2) }
    }

    /// It says the same as an ordinary map after any changes, and its pieces are in order, none empty or too large. A copy from before stays as it was.
    #[test]
    fn it_is_a_map_like_any_other() {
        for seed in 1..=8 {
            let mut next = numbers(seed);
            let (mut a, mut b) = (Entries::default(), BTreeMap::new());
            let mut kept = Vec::new();
            for step in 0..6_000u64 {
                let cell = CellKey { level: next(4) as i32 - 6, c: std::array::from_fn(|_| i128::from(next(9)) - 4) };
                // Mostly more at first, and mostly fewer later on.
                if next(10) < if step < 3_000 { 7 } else { 2 } {
                    let k = known(next(5));
                    a.insert(cell, k);
                    b.insert(cell, k);
                } else {
                    assert_eq!(a.remove(&cell), b.remove(&cell));
                }
                assert_eq!((a.get(&cell), a.contains_key(&cell)), (b.get(&cell), b.contains_key(&cell)));
                if step % 100 == 0 {
                    assert!(a.iter().eq(b.iter()));
                    assert!(a.0.iter().all(|p| !p.is_empty() && p.len() <= MOST));
                    let (x, y) =
                        (cell, CellKey { level: cell.level + next(2) as i32, c: [i128::from(next(9)) - 4; 3] });
                    let (lo, hi) = (x.min(y), x.max(y));
                    assert!(a.range(lo..hi).eq(b.range(lo..hi)));
                    assert!(a.range(lo..=hi).eq(b.range(lo..=hi)));
                    assert!(a.range(lo..).eq(b.range(lo..)));
                    kept.push((a.clone(), b.clone()));
                }
            }
            assert!(kept.iter().all(|(a, b)| a.iter().eq(b.iter())));
            let anew = {
                let mut e = Entries::default();
                e.extend(b.iter().map(|(c, k)| (*c, *k)));
                e
            };
            assert!(anew == a);
        }
    }

    /// One change of 20,000 entries costs a copy a piece and the list of them. Red with all of them copied: 2 MB each time.
    #[test]
    fn a_copy_costs_what_changed_in_it() {
        let mut a = Entries::default();
        a.extend((0..20_000).map(|n| (CellKey { level: -5, c: [n / 400, n / 20 % 20, n % 20] }, known(0))));
        let mut b = a.clone();
        assert_eq!(b.own_bytes(&a), 0);
        b.insert(CellKey { level: -5, c: [7, 7, 7] }, known(1));
        b.remove(&CellKey { level: -5, c: [30, 1, 1] });
        assert!(b.own_bytes(&a) < 20_000, "{}", b.own_bytes(&a));
        // Said once more, nothing is another.
        let mut c = b.clone();
        c.insert(CellKey { level: -5, c: [7, 7, 7] }, known(1));
        assert_eq!(c.own_bytes(&b), 0);
    }
}
