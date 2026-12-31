//! (Regions, D2; agreement.md 4.0) Reads every entry once nothing can come before it any more, and checks that the places each
//! names follow on from its author's previous entries there ([`pe_seams::acting`]). As long as everybody gets every entry
//! (until step 5 is on), nothing may ever be wrong with them: whoever counts one has found a mistake. Afterwards one that names
//! an entry that isn't here says which one is missing ([`Lacking`]), and [`crate::lacks`] asks for it.
//!
//! An entry may still come for a frame read long ago: its author took it to be no business of this member's. Then all from
//! there on is read again ([`Follows::go_back`]).

use std::collections::{BTreeMap, BTreeSet};

use pe_core::coords::CellKey;
use pe_seams::acting::{ActAt, ActPlaces, Acting, ActsOf, ActsThere, AskActs, MAX_ACT_FRAMES, MAX_ACT_RUNS, Misfit};
use pe_seams::presence::Centres;
use pe_seams::statement::Lack;
use pe_seams::{ChainId, EntrySource, Frame, MemberKey, SignedEntry};

/// How often, in frames, what is past is forgotten.
const FORGET_EVERY: u64 = 1_024;
/// How far beside the frames of an answer, in frames, it is looked where an entry that isn't here belongs ([`known_to`]).
const BESIDE: u64 = 120;

/// How many entries named places, and what was wrong with them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FollowCounts {
    pub named: u64,
    /// Places in all of them.
    pub places: u64,
    /// Entries of whose author nobody knows where they were, so that their numbers say nothing.
    pub nowhere: u64,
    /// Places that aren't there, or that name another entry than the author's last one there.
    pub wrong: u64,
    /// The first of those: whose, its number, and what is wrong.
    pub first_wrong: Option<(MemberKey, u64, Misfit)>,
}

/// An entry that a later one names as its author's last in `cell`, and that wasn't there; or as what brings something to `cell`, there or not.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lacking {
    pub what: ActAt,
    pub cell: CellKey,
    /// The stamp of the one that names it.
    pub named_at: Frame,
    /// The stamp of its author's last one there that is here. It is no older than that. `None` if nothing is known of that place.
    pub after: Option<Frame>,
}

/// An entry that isn't here, and that somebody has. It is stamped at `from` or later and before `to`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Open {
    pub at: ActAt,
    pub from: Frame,
    pub to: Frame,
}

/// Up to where an answer about the frames from `from` on that ends at `to` may say that it names all, though `open` isn't here yet: none of those is stamped before that. The numbers of
/// a chain rise with its stamps, so each lies between its neighbours that are here. What can't lie in those frames doesn't count. An answer is never about more than [`MAX_ACT_FRAMES`], so no more
/// are looked at, whatever was asked: `from` came over the network, and may be the first frame of all. Of what may lie before them, only what is known of it already counts.
pub fn known_to(source: &dyn EntrySource, (from, to): (Frame, Frame), open: &[Open]) -> Frame {
    if open.is_empty() || from >= to {
        return to;
    }
    let mut here: BTreeMap<ChainId, BTreeMap<u64, Frame>> =
        open.iter().map(|o| (o.at.chain, BTreeMap::new())).collect();
    let first = from.0.max(to.0.saturating_sub(MAX_ACT_FRAMES)).saturating_sub(BESIDE);
    for f in (first..to.0.saturating_add(BESIDE)).map(Frame) {
        for e in source.entries_at(f).unwrap_or_default().iter().map(|e| &e.entry) {
            if let Some(chain) = here.get_mut(&e.chain) {
                chain.insert(e.seq, f);
            }
        }
    }
    let first = |o: &Open| {
        let chain = &here[&o.at.chain];
        let after = chain.range(..o.at.seq).next_back().map_or(o.from, |(_, f)| o.from.max(*f));
        let last = o.to.0.saturating_sub(1);
        let upto = chain.range(o.at.seq..).next().map_or(last, |(_, f)| last.min(f.0));
        (after < to && upto >= from.0).then(|| after.max(from))
    };
    open.iter().filter_map(first).min().unwrap_or(to)
}

#[derive(Clone, Debug, Default)]
struct Chain {
    /// Where the author stands from which entry on, by those that said so: their stamps and numbers, ascending.
    stands: Vec<(Frame, u64, Centres)>,
    /// Read from its first entry on. If not, the first in each place says what came before it.
    whole: bool,
    acting: Acting,
}

/// Where the author of `stands` stood when they signed the entry `seq`: what its numbers go by.
fn stood(stands: &[(Frame, u64, Centres)], seq: u64) -> Option<&Centres> {
    let n = stands.partition_point(|(_, s, _)| *s < seq);
    stands[..n].last().map(|(.., c)| c)
}

/// The places in all entries up to a frame.
#[derive(Clone, Debug, Default)]
pub struct Follows {
    of: BTreeMap<ChainId, Chain>,
    /// The next frame to read.
    next: Frame,
    /// Up to where each has been counted: what is read again isn't counted again.
    counted: Frame,
    /// Before it only the last in each place is known.
    forgotten: Frame,
    lacking: Vec<Lacking>,
    counts: FollowCounts,
}

impl Follows {
    pub fn counts(&self) -> FollowCounts {
        self.counts
    }

    /// What was named and missing in all that was read since the last call.
    pub fn take_lacking(&mut self) -> Vec<Lacking> {
        std::mem::take(&mut self.lacking)
    }

    /// Something came in for `from`, or went: from there on all is read again.
    pub fn go_back(&mut self, from: Frame) {
        let from = from.max(self.forgotten);
        if from >= self.next {
            return;
        }
        for c in self.of.values_mut() {
            c.acting.forget_from(from);
            c.stands.truncate(c.stands.partition_point(|(at, ..)| *at < from));
        }
        self.next = from;
    }

    /// Reads all that is new up to `upto`, before which nothing that was sent here will come any more. What a source no
    /// longer keeps isn't read, so whoever comes in later begins with what is there. Nothing at all comes before `settled`: of
    /// that only the last in each place is kept.
    pub fn read(&mut self, source: &dyn EntrySource, upto: Frame, settled: Frame) {
        self.next = self.next.max(source.kept_from());
        while self.next < upto {
            let Some(all) = source.entries_at(self.next) else { return };
            // Of one author's, the earlier first: a frame's own order is another.
            let mut all: Vec<&SignedEntry> = all.iter().collect();
            all.sort_unstable_by_key(|e| (e.entry.chain, e.entry.seq));
            for e in all {
                self.take(e);
            }
            self.next = self.next.next();
            self.counted = self.counted.max(self.next);
        }
        let old = settled.min(self.next);
        if old.0 >= self.forgotten.0 + FORGET_EVERY {
            self.forgotten = old;
            for c in self.of.values_mut() {
                c.acting.forget_below(old);
                let gone = c.stands.partition_point(|(at, ..)| *at < old).saturating_sub(1);
                drop(c.stands.drain(..gone));
            }
        }
    }

    fn take(&mut self, e: &SignedEntry) {
        let (e, c) = (&e.entry, &mut self.counts);
        let new = e.stamp >= self.counted;
        if new && !e.places.is_empty() {
            c.named += 1;
            c.places += e.places.len() as u64;
            let known = self.of.get(&e.chain).is_some_and(|chain| stood(&chain.stands, e.seq).is_some());
            if !known {
                c.nowhere += 1;
            }
        }
        // Things are brought to these cells by the entry before (world-model.md 7.8c), which goes only to who is there. Whoever is, and has
        // it, finds that out ([`crate::lacks`]).
        if e.seq > 1 {
            let what = ActAt { author: e.author, chain: e.chain, seq: e.seq - 1 };
            let to = pe_world::called::brings_to(e).into_iter();
            self.lacking.extend(to.map(|cell| Lacking { what, cell, named_at: e.stamp, after: None }));
        }
        let at = pe_world::presence::stands_in(e);
        if e.seq > 1 && e.places.is_empty() && at.is_none() {
            return;
        }
        let chain = self.of.entry(e.chain).or_default();
        chain.whole |= e.seq == 1;
        if let Some(stands) = stood(&chain.stands, e.seq) {
            for m in chain.acting.take(stands, (e.seq, e.stamp), &e.places) {
                if !chain.whole && matches!(m, Misfit::Other { have: 0, .. }) {
                    continue;
                }
                if new {
                    c.wrong += 1;
                    c.first_wrong = c.first_wrong.or(Some((e.author, e.seq, m)));
                }
                if let Misfit::Other { cell, named, have } = m
                    && named > have
                {
                    let what = ActAt { author: e.author, chain: e.chain, seq: named };
                    let after = chain.acting.stamp_in(&cell, have);
                    self.lacking.push(Lacking { what, cell, named_at: e.stamp, after });
                }
            }
        }
        if let Some(at) = at {
            chain.stands.push((e.stamp, e.seq, at));
        }
    }

    /// The answer to `ask`: every entry in those frames that acts in one of its places, or that names none, so that everybody is
    /// to have it. Where they are those that both had, `both` says of a cell whether they had it then. `needed`: those that concern
    /// whoever asks by what they did, though they may name other places ([`pe_seams::told::Tells::needed_by`]). Up to where all is read,
    /// which is where nothing more comes: whoever needs the rest asks again. The earlier ones, if there is no room for all. What
    /// lies before all that is known here is left out without a word.
    pub fn acted(
        &self,
        source: &dyn EntrySource,
        ask: &AskActs,
        both: impl Fn(Frame, &CellKey) -> bool,
        needed: &BTreeSet<(ChainId, u64)>,
    ) -> ActsThere {
        let mut out: Vec<ActAt> = Vec::new();
        let from = ask.from.max(source.kept_from()).max(self.forgotten);
        let to = ask.to.min(self.next).min(Frame(from.0.saturating_add(MAX_ACT_FRAMES)));
        let there = |upto: Frame, out: Vec<ActAt>| ActsThere { nr: ask.nr, upto, acts: ActsOf::runs(out) };
        let acts = |f: Frame, c: &CellKey| match &ask.places {
            ActPlaces::Both { wide } => both(f, c) || *wide && beside(c).any(|n| both(f, &n)),
            ActPlaces::In(cells) => cells.iter().any(|l| l.covers(&Lack { cell: *c, within: false })),
        };
        let mut left = MAX_ACT_RUNS;
        for f in (from.0..to.0).map(Frame) {
            let mut here = Vec::new();
            for e in source.entries_at(f).unwrap_or_default().iter().map(|e| &e.entry) {
                let at = self.of.get(&e.chain).and_then(|c| stood(&c.stands, e.seq));
                let cells: Option<Vec<CellKey>> = e.places.iter().map(|b| at?.numbered(b.place)).collect();
                // One whose numbers say nothing is for everybody, like one that names none. But if it isn't known here where its author stands, that says nothing of the action: whoever has just come has none of what somebody
                // said who has stood there for long, and named all that they did since to whom it didn't fit with (`l46-1157d`). Then only whom it did concern counts.
                let unknown = at.is_none() && !e.places.is_empty() && matches!(ask.places, ActPlaces::Both { .. });
                let there = !unknown && cells.is_none_or(|all| all.is_empty() || all.iter().any(|c| acts(f, c)));
                if there || needed.contains(&(e.chain, e.seq)) {
                    here.push(e);
                }
            }
            // No more runs than entries, and a frame whole or not at all, but for one that alone is too much.
            if here.len() > left && f > from {
                return there(f, out);
            }
            left = left.saturating_sub(here.len());
            let at = |e: &pe_seams::Entry| ActAt { author: e.author, chain: e.chain, seq: e.seq };
            out.extend(here.into_iter().take(MAX_ACT_RUNS).map(at));
        }
        there(to, out)
    }
}

/// The cells around `c` on its level.
fn beside(c: &CellKey) -> impl Iterator<Item = CellKey> + use<> {
    let c = *c;
    (0..27).filter(|n| *n != 13).filter_map(move |n| {
        let by = [n % 3 - 1, n / 3 % 3 - 1, n / 9 - 1];
        let mut out = c;
        for (x, by) in out.c.iter_mut().zip(by) {
            *x = x.checked_add(by)?;
        }
        Some(out)
    })
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use pe_core::coords::{Offset, Pos};
    use pe_seams::presence::ORDINARY;
    use pe_seams::test_util::{EntryBuilder, TestKeys};
    use pe_seams::{Before, Class};
    use pe_world::Input;

    use super::*;

    #[derive(Default)]
    struct Source(BTreeMap<Frame, Vec<SignedEntry>>);

    impl EntrySource for Source {
        fn entries_at(&self, frame: Frame) -> Option<&[SignedEntry]> {
            Some(self.0.get(&frame).map_or(&[][..], Vec::as_slice))
        }
        fn kept_from(&self) -> Frame {
            Frame(0)
        }
        fn take_changed_from(&mut self) -> Option<Frame> {
            None
        }
    }

    fn at(x: f64) -> Pos {
        Pos::ORIGIN.checked_add(Offset([x, 1.0, 1.0])).expect("in range")
    }

    fn cell(x: f64) -> CellKey {
        at(x).cell(ORDINARY).expect("a level there is")
    }

    /// The script of one player's entries, two a frame from frame 10 on: where they go, or in which cells they act.
    fn script(b: &mut EntryBuilder, all: &[(Option<f64>, &[f64])]) -> Vec<SignedEntry> {
        let (mut acting, mut stands) = (Acting::default(), None::<Centres>);
        let mut out = Vec::new();
        for (n, (goes, acts)) in all.iter().enumerate() {
            let centres = goes.map(|x| Centres::of(at(x), ORDINARY).expect("a place"));
            let payload = match &centres {
                Some(c) => Input::Present { centres: c.clone(), jumps: true, angle: None }.encode(),
                None => vec![9],
            };
            let mut e = b.next_unsigned(Class::Input, Frame(10 + n as u64 / 2), Bytes::from(payload));
            if let Some(c) = &stands {
                e.places = acting.before(c, acts.iter().map(|x| cell(*x))).expect("near");
                acting.take(c, (e.seq, e.stamp), &e.places);
            }
            stands = centres.or(stands);
            out.push(b.sign(e));
        }
        out
    }

    fn source<'a>(of: impl IntoIterator<Item = &'a SignedEntry>) -> Source {
        let mut s = Source::default();
        of.into_iter().for_each(|e| s.0.entry(e.entry.stamp).or_default().push(e.clone()));
        s
    }

    /// Something is called back to two cells: the entry before the call is what brings it there. Nothing else says so.
    #[test]
    fn a_call_names_the_entry_before_it() {
        let keys = TestKeys::new(4, 1);
        let mut b = EntryBuilder::new(&keys, 0);
        let edit = b.next(Class::Edit, Frame(10), Bytes::from(vec![1]));
        let mut cells = vec![cell(16.0), cell(400.0)];
        cells.sort_unstable();
        let calls = pe_world::called::Calls {
            by: edit.id(),
            cells: cells.clone(),
            ids: vec![pe_core::ObjectId::from_u128(3 << 100)],
        };
        let call = b.next(Class::Input, Frame(10), Bytes::from(Input::Calls(calls).encode()));
        let other = b.next(Class::Input, Frame(11), Bytes::from(vec![9]));
        let mut f = Follows::default();
        f.read(&source([&call, &other]), Frame(20), Frame(0));
        let what = ActAt { author: keys.key(0), chain: edit.entry.chain, seq: 1 };
        assert_eq!(
            f.take_lacking(),
            cells.into_iter().map(|cell| Lacking { what, cell, named_at: Frame(10), after: None }).collect::<Vec<_>>()
        );
    }

    /// The third entry of a player never came. The two later ones in its cells name it, each from its own cell. Once it is here all
    /// from its frame on is read again: nothing is missing then, and nothing is counted twice.
    #[test]
    fn what_was_named_and_missing_is_named_no_more_once_it_came() {
        let keys = TestKeys::new(4, 1);
        let all = script(&mut EntryBuilder::new(&keys, 0), &WAY);
        let chain = all[0].entry.chain;
        let third = ActAt { author: keys.key(0), chain, seq: 3 };
        let mut f = Follows::default();
        f.read(&source(all.iter().filter(|e| e.entry.seq != 3)), Frame(20), Frame(0));
        let by = |x: f64, at: u64, after| Lacking { what: third, cell: cell(x), named_at: Frame(at), after };
        assert_eq!(f.take_lacking(), [by(40.0, 12, None), by(16.0, 13, Some(Frame(10)))], "at 16 m the second is here");
        assert!(f.take_lacking().is_empty(), "each once");
        let counts = f.counts();

        let whole = source(&all);
        let which = |f: &Follows, from: u64, to: u64, wide: bool, has: &[f64]| {
            let has: Vec<CellKey> = has.iter().map(|x| cell(*x)).collect();
            let ask = AskActs { nr: 9, from: Frame(from), to: Frame(to), places: ActPlaces::Both { wide } };
            let there = f.acted(&whole, &ask, |_, c| has.contains(c), &BTreeSet::new());
            assert_eq!((there.nr, there.upto), (9, Frame(to.min(20))), "as far as it is read");
            there.acts.into_iter().map(|a| (a.author, a.runs)).collect::<Vec<_>>()
        };
        f.go_back(Frame(11));
        f.read(&whole, Frame(20), Frame(0));
        assert!(f.take_lacking().is_empty());
        assert_eq!(f.counts(), counts, "read again, not counted again");

        // Those that act where both are, and those that act nowhere: the first and the fourth say where they go.
        let me = keys.key(0);
        assert_eq!(which(&f, 0, 99, false, &[40.0]), [(me, vec![(1, 1), (3, 5)])]);
        assert_eq!(which(&f, 0, 99, false, &[16.0]), [(me, vec![(1, 4), (7, 7)])]);
        assert_eq!(which(&f, 11, 12, false, &[16.0]), [(me, vec![(3, 4)])], "in those frames alone");
        assert_eq!(which(&f, 0, 99, true, &[70.0]), [(me, vec![(1, 1), (3, 6)])], "and beside it, at 40 m and 100 m");
        assert!(which(&f, 12, 99, false, &[1_000.0]).is_empty());
        // In cells that are named, whoever had them: one alone, or all in one around it.
        let there = |cells: Vec<Lack>| {
            let ask = AskActs { nr: 0, from: Frame(0), to: Frame(99), places: ActPlaces::In(cells) };
            let there = f.acted(&whole, &ask, |_, _| panic!("nobody asks who had them"), &BTreeSet::new());
            there.acts.into_iter().map(|a| a.runs).collect()
        };
        let runs: Vec<Vec<(u64, u64)>> = there(vec![Lack { cell: cell(40.0), within: false }]);
        assert_eq!(runs, [vec![(1, 1), (3, 5)]]);
        let around = CellKey { level: cell(40.0).level + 1, c: cell(40.0).c.map(|c| c >> 1) };
        let runs: Vec<Vec<(u64, u64)>> = there(vec![Lack { cell: around, within: true }]);
        assert_eq!(runs, [vec![(1, 5), (7, 7)]], "from 0 to 64 m");
        // One that names the cell at 100 m alone, and concerns whoever asks all the same, wherever they were.
        for places in [ActPlaces::Both { wide: false }, ActPlaces::In(vec![Lack { cell: cell(16.0), within: false }])] {
            let ask = AskActs { nr: 0, from: Frame(12), to: Frame(13), places };
            let runs = |needed: &[(ChainId, u64)]| {
                let there = f.acted(&whole, &ask, |_, _| false, &needed.iter().copied().collect());
                there.acts.into_iter().flat_map(|a| a.runs).collect::<Vec<_>>()
            };
            assert_eq!(runs(&[(chain, 6)]).len(), runs(&[]).len() + 1);
            assert_eq!(runs(&[(chain, 7)]), runs(&[]), "of those frames alone");
        }
        // What is settled is forgotten, but for the last in each place.
        f.read(&whole, Frame(5_000), Frame(5_000));
        f.go_back(Frame(0));
        let ask = AskActs { nr: 0, from: Frame(0), to: Frame(99), places: ActPlaces::Both { wide: false } };
        assert!(f.acted(&whole, &ask, |_, _| true, &BTreeSet::new()).acts.is_empty());
        assert!(f.take_lacking().is_empty());
    }

    /// (`l46-1157d`) Somebody has stood at one spot for long and said so before all that whoever answers has: from the numbers of what they do nothing follows then. It is named to somebody who doesn't fit with whoever
    /// answers only if it concerned them. As soon as they say where they stand it goes by the places again. Red with all of it named.
    #[test]
    fn what_somebody_did_isn_t_named_for_not_knowing_where_they_stand() {
        let (mut f, mut s) = (Follows::default(), Source::default());
        let (mut by, centres) = (EntryBuilder::new(&TestKeys::new(3, 1), 0), |x: f64| {
            Centres::of(Pos::ORIGIN.checked_add(Offset([x, 1.0, 1.0])).expect("in range"), ORDINARY).expect("a place")
        });
        let number = centres(16.0).number(&cell(16.0)).expect("in range");
        let mut chain = None;
        for n in 1..=4u64 {
            let stands = Input::Present { centres: centres(16.0), jumps: false, angle: None }.encode();
            let (payload, places) = match n {
                1 | 3 => (stands, vec![]),
                _ => (vec![255], vec![Before { place: number, last: 0 }]),
            };
            let mut e = by.next(Class::Input, Frame(10 + n), Bytes::from(payload));
            e.entry.places = places;
            chain = Some(e.entry.chain);
            // The first of them isn't here.
            if n > 1 {
                s.0.insert(Frame(10 + n), vec![e]);
            }
        }
        let chain = chain.expect("some");
        f.read(&s, Frame(20), Frame(0));
        let ask = |places| AskActs { nr: 1, from: Frame(0), to: Frame(20), places };
        let named = |ask: &AskActs, needed: &[(ChainId, u64)]| -> Vec<u64> {
            let there = f.acted(&s, ask, |_, c| *c == cell(16.0), &needed.iter().copied().collect());
            there.acts.into_iter().flat_map(|a| a.runs).flat_map(|(from, to)| from..=to).collect()
        };
        let both = ask(ActPlaces::Both { wide: false });
        assert_eq!(named(&both, &[]), [3, 4], "the second one's place isn't known");
        assert_eq!(named(&both, &[(chain, 2)]), [2, 3, 4], "it did concern them");
        let there = ask(ActPlaces::In(vec![Lack { cell: cell(16.0), within: false }]));
        assert_eq!(named(&there, &[]), [2, 3, 4], "whoever wasn't there yet is told all that may be");
    }

    /// The way of a player's entries that act at 16 m and 40 m, then at 40 m, 100 m and 16 m from where they stand at 80 m.
    const WAY: [(Option<f64>, &[f64]); 7] = [
        (Some(16.0), &[]),
        (None, &[16.0]),
        (None, &[16.0, 40.0]),
        (Some(80.0), &[]),
        (None, &[40.0]),
        (None, &[100.0]),
        (None, &[16.0]),
    ];

    /// What acts at `x` metres in the frames from `from` on and before 14, by `f`: up to which frame that is all, and the numbers.
    fn acts_at(f: &Follows, s: &Source, x: f64, from: Frame) -> (Frame, Vec<(u64, u64)>) {
        let places = ActPlaces::In(vec![Lack { cell: cell(x), within: false }]);
        let there = f.acted(s, &AskActs { nr: 1, from, to: Frame(14), places }, |_, _| false, &BTreeSet::new());
        (there.upto, there.acts.into_iter().flat_map(|a| a.runs).collect())
    }

    /// Somebody gets a cell, and is there from frame 14 on. The giver has read up to frame 12, and an action of that frame is still on
    /// its way to them. Their answer ends there, and the next one from there on has it. Red with an answer that says it is
    /// complete up to the frame asked for: then nobody asks again, and the action is lost.
    #[test]
    fn what_comes_after_an_answer_is_in_the_next_one() {
        let keys = TestKeys::new(4, 1);
        let all = script(&mut EntryBuilder::new(&keys, 0), &WAY);
        let mut f = Follows::default();
        let early = source(all.iter().filter(|e| e.entry.seq != 5));
        f.read(&early, Frame(12), Frame(0));
        // Those that say where somebody goes name no cell, and are for everybody.
        let (upto, first) = acts_at(&f, &early, 40.0, Frame(10));
        assert_eq!((upto, first), (Frame(12), vec![(1, 1), (3, 4)]));
        let whole = source(&all);
        f.read(&whole, Frame(20), Frame(0));
        assert_eq!(acts_at(&f, &whole, 40.0, upto), (Frame(14), vec![(5, 5)]));
    }

    /// Two entries a frame. Whoever lacks some says that they know all up to the last one before the first of those, and no less because of what can't lie in the frames asked about. Red with the end of
    /// the question whatever is missing, and with its beginning as soon as anything is.
    #[test]
    fn nobody_knows_more_than_up_to_what_they_lack() {
        let keys = TestKeys::new(4, 2);
        let mut b = EntryBuilder::new(&keys, 0);
        let all: Vec<SignedEntry> =
            (0..600).map(|n| b.next(Class::Input, Frame(n / 2), Bytes::from(vec![9]))).collect();
        let (author, chain) = (keys.key(0), all[0].entry.chain);
        let open = |seq| Open { at: ActAt { author, chain, seq }, from: Frame(0), to: Frame(u64::MAX) };
        let to = |lacks: &[u64], ask: (u64, u64)| {
            let here = source(all.iter().filter(|e| !lacks.contains(&e.entry.seq)));
            let open: Vec<Open> = lacks.iter().map(|s| open(*s)).collect();
            known_to(&here, (Frame(ask.0), Frame(ask.1)), &open).0
        };
        assert_eq!(to(&[], (100, 200)), 200);
        // The entry n is stamped at (n - 1) / 2.
        assert_eq!(to(&[301, 302, 303], (100, 200)), 149, "150 isn't whole, and it may be in 149");
        assert_eq!(to(&[302], (100, 200)), 150);
        assert_eq!(to(&[303, 390], (100, 200)), 150, "the first counts");
        for beside in [180, 420] {
            assert_eq!(to(&[beside], (100, 200)), 200, "{beside} is stamped before that, or after it");
        }
        assert_eq!(to(&[180, 303], (100, 200)), 150);
        // Nothing of its chain is here: only what is known of it counts.
        let other = |from, to| Open {
            at: ActAt { chain: ChainId(pe_seams::Hash([1; 32])), ..open(5).at },
            from: Frame(from),
            to: Frame(to),
        };
        let of = |o: Open| known_to(&source(&all), (Frame(100), Frame(200)), &[o]).0;
        assert_eq!([(0, 900), (130, 900), (0, 100), (200, 900)].map(|(f, t)| of(other(f, t))), [100, 130, 200, 200]);
        // From long ago: no more is looked at than one answer is about, and what may lie before that still counts.
        assert_eq!(to(&[], (0, 9_000)), 9_000);
        assert_eq!(to(&[303], (0, 9_000)), 0, "it may lie anywhere");
        assert_eq!(known_to(&source(&all), (Frame(0), Frame(9_000)), &[other(130, 900)]).0, 130);
        assert_eq!(to(&[303], (0, 2_400)), 150, "the longest answer from there on");
    }

    /// Where somebody says that they stand came late. The cells of their later entries go by it, so all from there on is read again. Red
    /// with nothing read again: the sixth acts at 100 m, and is looked for beside where they stood before.
    #[test]
    fn where_somebody_stands_may_come_late() {
        let keys = TestKeys::new(4, 1);
        let all = script(&mut EntryBuilder::new(&keys, 0), &WAY);
        let mut f = Follows::default();
        f.read(&source(all.iter().filter(|e| e.entry.seq != 4)), Frame(20), Frame(0));
        let whole = source(&all);
        f.go_back(Frame(11));
        f.read(&whole, Frame(20), Frame(0));
        assert_eq!(acts_at(&f, &whole, 100.0, Frame(10)), (Frame(14), vec![(1, 1), (4, 4), (6, 6)]));
    }

    /// Player 0 stands at 16 m and later at 80 m, and acts in one or two cells at a time. All of it follows. Then one entry is left
    /// out, one names a place there isn't, and one comes before its author said where they are. Whoever begins in the middle
    /// takes the first in each place as it is.
    #[test]
    fn named_places_follow_and_what_does_not_is_counted() {
        let keys = TestKeys::new(3, 1);
        let mut b = EntryBuilder::new(&keys, 0);
        let (mut acting, mut stands, mut s) = (Acting::default(), None, Source::default());
        let mut all = Vec::new();
        let script: [(Option<f64>, &[f64]); 7] = [
            (Some(16.0), &[]),
            (None, &[16.0]),
            (None, &[16.0, 40.0]),
            (Some(80.0), &[]),
            (None, &[40.0]),
            (None, &[]),
            (None, &[16.0]),
        ];
        for (n, (goes, acts)) in script.into_iter().enumerate() {
            let stamp = Frame(10 + n as u64 / 2);
            let centres = goes.map(|x| Centres::of(at(x), ORDINARY).expect("a place"));
            let payload = match &centres {
                Some(c) => Input::Present { centres: c.clone(), jumps: true, angle: None }.encode(),
                None => vec![9],
            };
            let mut e = b.next_unsigned(Class::Input, stamp, Bytes::from(payload));
            if let Some(c) = &stands {
                e.places = acting.before(c, acts.iter().map(|x| cell(*x))).expect("near");
                assert!(acting.take(c, (e.seq, e.stamp), &e.places).is_empty());
            }
            stands = centres.or(stands);
            let e = b.sign(e);
            s.0.entry(stamp).or_default().insert(0, e.clone());
            all.push(e);
        }
        let read = |s: &Source, settled: u64| {
            let mut f = Follows::default();
            f.read(s, Frame(settled), Frame(0));
            f.read(s, Frame(settled), Frame(0));
            f.counts()
        };
        let good = FollowCounts { named: 4, places: 5, ..FollowCounts::default() };
        assert_eq!(read(&s, 99), good);
        assert_eq!(read(&s, 12).named, 2, "no further than what is settled, each once");
        let without = |out: &[u64]| {
            let mut s = Source::default();
            for e in all.iter().filter(|e| !out.contains(&e.entry.seq)) {
                s.0.entry(e.entry.stamp).or_default().push(e.clone());
            }
            read(&s, 99)
        };
        // Its fifth acts at 40 m after the third, its seventh at 16 m after that one too.
        let c = without(&[3]);
        assert_eq!((c.named, c.wrong), (3, 2));
        let first = (keys.key(0), 5, Misfit::Other { cell: cell(40.0), named: 3, have: 0 });
        assert_eq!(c.first_wrong, Some(first));
        assert_eq!(without(&[1]), FollowCounts { named: 4, places: 5, nowhere: 2, ..FollowCounts::default() });
        // From the fourth on, where they say where they are.
        assert_eq!(without(&[1, 2, 3]), FollowCounts { named: 2, places: 2, ..FollowCounts::default() });
        let mut odd = all[4].entry.clone();
        odd.places = vec![Before { place: 1 << 30, last: 3 }];
        let mut bad = Source(s.0.clone());
        let slot = bad.0.values_mut().flatten().find(|e| e.entry.seq == 5).expect("there");
        *slot = b.sign(odd);
        let c = read(&bad, 99);
        assert_eq!((c.wrong, c.first_wrong.map(|w| w.2)), (1, Some(Misfit::NoPlace(1 << 30))));
    }
}
