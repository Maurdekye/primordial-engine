//! (Regions, D2; agreement.md 4.0) Where the entries of one chain act. Each names the cells it acts in, and for each its author's
//! previous entry there ([`Before`]). So whoever gets only what concerns some places sees whether one is missing, and
//! two signed entries that don't follow each other prove that their author named one wrong.

use std::collections::{BTreeMap, BTreeSet};

use crate::entry::{Before, MAX_PLACES};
use crate::ids::{CellKey, ChainId, Frame, MemberKey};
use crate::presence::Centres;
use crate::statement::Lack;

/// The most frames in one [`AskActs`], and the most entries that the answer names in all, so no more runs of numbers either.
pub const MAX_ACT_FRAMES: u64 = 2_400;
pub const MAX_ACT_RUNS: usize = 4_096;
/// The number of an [`ActsThere`] nobody asked for: entries of somebody who isn't heard from, about things that whoever sends it
/// doesn't have. Their author may have been wrong about where those are, and can't send them on any more.
pub const LEFT: u32 = u32::MAX;

/// Whoever asks this of somebody wants to know which entries act in some places, stamped at `from` or later and before `to`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AskActs {
    /// The answer names it.
    pub nr: u32,
    pub from: Frame,
    pub to: Frame,
    pub places: ActPlaces,
}

/// The places of an [`AskActs`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActPlaces {
    /// Where both of them were at the entry's frame. An entry that its author wrongly took to be no business of somebody's shows
    /// in nothing they have but the statements. `wide`: those too that name a cell beside one that both had, since its author
    /// may have named the wrong one.
    Both { wide: bool },
    /// These cells, whoever had them: whoever asks has got them as of `from`, and came there in the frame before `to`. What was
    /// done there in between was sent to those who were there. As [`crate::statement::outermost`] leaves them.
    In(Vec<Lack>),
}

/// The answer to an [`AskActs`]: every such entry that is stamped before `upto`, by its place in its chain. With the number
/// [`LEFT`] it answers nothing, and `upto` is the frame after the first one's stamp.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActsThere {
    pub nr: u32,
    pub upto: Frame,
    pub acts: Vec<ActsOf>,
}

/// Entries of one chain by their numbers, from the first to the last of each run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActsOf {
    pub author: MemberKey,
    pub chain: ChainId,
    pub runs: Vec<(u64, u64)>,
}

/// One entry, by its place in its author's chain.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ActAt {
    pub author: MemberKey,
    pub chain: ChainId,
    pub seq: u64,
}

impl ActsThere {
    /// How many entries it names, a run however long by its length.
    pub fn named(&self) -> u64 {
        let runs = self.acts.iter().flat_map(|a| &a.runs);
        runs.map(|(first, last)| last.saturating_sub(*first).saturating_add(1)).fold(0, u64::saturating_add)
    }
}

impl ActsOf {
    /// `all` in as few runs as they make, one of these for each chain.
    pub fn runs(all: impl IntoIterator<Item = ActAt>) -> Vec<ActsOf> {
        let mut out: Vec<ActsOf> = Vec::new();
        for ActAt { author, chain, seq } in all.into_iter().collect::<BTreeSet<_>>() {
            match out.last_mut().filter(|o| (o.author, o.chain) == (author, chain)) {
                Some(o) => match o.runs.last_mut().filter(|r| r.1 + 1 == seq) {
                    Some(r) => r.1 = seq,
                    None => o.runs.push((seq, seq)),
                },
                None => out.push(ActsOf { author, chain, runs: vec![(seq, seq)] }),
            }
        }
        out
    }
}

/// The places of one chain, each with its entries there: their stamps and numbers, ascending.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Acting {
    of: BTreeMap<CellKey, Vec<(Frame, u64)>>,
}

/// What doesn't fit in the places an entry names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Misfit {
    /// There is no such place in the author's range.
    NoPlace(u32),
    /// The last one here that acted in `cell` is `have`, 0 for none, and it says `named`.
    Other { cell: CellKey, named: u64, have: u64 },
}

impl Acting {
    /// What the chain's next entry names if it acts in `cells`, signed by somebody whose last presence is `centres`. `None` if one
    /// has no number there or they are too many: then it names none, and everybody gets it.
    pub fn before(&self, centres: &Centres, cells: impl IntoIterator<Item = CellKey>) -> Option<Vec<Before>> {
        let one = |c: CellKey| Some((centres.number(&c)?, self.last_in(&c)));
        let all: BTreeMap<u32, u64> = cells.into_iter().map(one).collect::<Option<_>>()?;
        (all.len() <= MAX_PLACES).then(|| all.into_iter().map(|(place, last)| Before { place, last }).collect())
    }

    /// Takes in the entry `seq`, stamped `stamp`, that names `places`. It is taken in as it is, whatever doesn't fit.
    pub fn take(&mut self, centres: &Centres, (seq, stamp): (u64, Frame), places: &[Before]) -> Vec<Misfit> {
        let mut out = Vec::new();
        for b in places {
            let Some(cell) = centres.numbered(b.place) else {
                out.push(Misfit::NoPlace(b.place));
                continue;
            };
            let have = self.last_in(&cell);
            if have != b.last {
                out.push(Misfit::Other { cell, named: b.last, have });
            }
            self.of.entry(cell).or_default().push((stamp, seq));
        }
        out
    }

    /// The last entry that acts in `cell`; 0 if none does.
    pub fn last_in(&self, cell: &CellKey) -> u64 {
        self.of.get(cell).and_then(|v| v.last()).map_or(0, |(_, seq)| *seq)
    }

    /// The stamp of the entry `seq` if it acts in `cell` and isn't forgotten.
    pub fn stamp_in(&self, cell: &CellKey, seq: u64) -> Option<Frame> {
        self.of.get(cell)?.iter().rev().find(|(_, s)| *s == seq).map(|(f, _)| *f)
    }

    /// Those stamped before `before` that act in `cell`, ascending, but for the ones forgotten.
    pub fn acted_in(&self, cell: &CellKey, before: Frame) -> impl Iterator<Item = (Frame, u64)> + '_ {
        self.of.get(cell).into_iter().flatten().copied().take_while(move |(f, _)| *f < before)
    }

    /// Forgets the entries stamped at `f` or later: they are read anew.
    pub fn forget_from(&mut self, f: Frame) {
        self.of.retain(|_, v| {
            v.truncate(v.partition_point(|(at, _)| *at < f));
            !v.is_empty()
        });
    }

    /// Forgets the entries stamped before `f`, but for the last one in each place: the next one there names it.
    pub fn forget_below(&mut self, f: Frame) {
        for v in self.of.values_mut() {
            let gone = v.partition_point(|(at, _)| *at < f).min(v.len() - 1);
            drop(v.drain(..gone));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presence::ORDINARY;
    use pe_core::coords::{Offset, Pos};

    fn at(x: f64) -> Pos {
        Pos::ORIGIN.checked_add(Offset([x, 1.0, 1.0])).expect("in range")
    }

    fn cell(x: f64) -> CellKey {
        at(x).cell(ORDINARY).expect("a level there is")
    }

    /// Somebody acts here and there, walks on, and comes back. Whoever has only one of the places can tell that nothing of it is
    /// missing, though the numbers mean other cells after each step.
    #[test]
    fn whoever_has_one_place_sees_a_gap_in_it() {
        let stand = |x: f64| Centres::of(at(x), ORDINARY).expect("a place");
        let script: [(f64, &[f64]); 6] = [
            (16.0, &[16.0]),
            (16.0, &[16.0, 40.0]),
            (48.0, &[70.0]),
            (80.0, &[40.0]),
            (80.0, &[16.0, 70.0]),
            (16.0, &[16.0]),
        ];
        let (mut author, mut all, mut entries) = (Acting::default(), Acting::default(), Vec::new());
        for (n, (x, acts)) in script.into_iter().enumerate() {
            let (seq, stamp, centres) = (n as u64 + 1, Frame(10 * n as u64), stand(x));
            let places = author.before(&centres, acts.iter().map(|x| cell(*x))).expect("all near");
            assert!(author.take(&centres, (seq, stamp), &places).is_empty());
            assert!(all.take(&centres, (seq, stamp), &places).is_empty(), "entry {seq}");
            entries.push((centres, seq, stamp, places));
        }
        assert_eq!(author, all);
        assert_eq!([16.0, 40.0, 70.0, 100.0].map(|x| all.last_in(&cell(x))), [6, 4, 5, 0]);
        assert_eq!(
            all.acted_in(&cell(16.0), Frame(50)).collect::<Vec<_>>(),
            [(Frame(0), 1), (Frame(10), 2), (Frame(40), 5)]
        );
        // Without the fifth, the sixth doesn't follow; the others lack nothing.
        let mut some = Acting::default();
        for (centres, seq, stamp, places) in entries.iter().filter(|e| e.1 != 5) {
            let bad = some.take(centres, (*seq, *stamp), places);
            let want = Misfit::Other { cell: cell(16.0), named: 5, have: 2 };
            assert_eq!(bad, if *seq == 6 { vec![want] } else { vec![] }, "entry {seq}");
        }
        // Read anew from a frame on, it is as if nothing had come after.
        let mut early = all.clone();
        early.forget_from(Frame(40));
        assert_eq!([16.0, 40.0, 70.0].map(|x| early.last_in(&cell(x))), [2, 4, 3]);
        for (centres, seq, stamp, places) in &entries[4..] {
            assert!(early.take(centres, (*seq, *stamp), places).is_empty(), "entry {seq}");
        }
        assert_eq!(early, all);
        // Forgotten is what is past, but never the last one in a place.
        all.forget_below(Frame(45));
        assert_eq!(all.acted_in(&cell(16.0), Frame(99)).collect::<Vec<_>>(), [(Frame(50), 6)]);
        assert_eq!((all.last_in(&cell(40.0)), all.last_in(&cell(70.0))), (4, 5));
        // What is far away has no number, and a number may stand for no cell.
        let far = CellKey { level: ORDINARY, c: [500, 0, 0] };
        assert_eq!(all.before(&stand(16.0), [cell(16.0), far]), None);
        let odd = [Before { place: u32::MAX, last: 0 }];
        assert_eq!(all.take(&stand(16.0), (7, Frame(60)), &odd), [Misfit::NoPlace(u32::MAX)]);
    }
}
