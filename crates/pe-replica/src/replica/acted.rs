//! (Regions, step 5) What two members were both to have of the actions: for each frame and each of the others, a hash over the
//! entries that act in a cell which this machine's player and that one both had, or in none, so that everybody has them. A
//! running hash over those ([`super::telling`], as over what was told) is what the two compare in their statements.
//!
//! It goes by the cells an entry names ([`pe_seams::acting`]) and by who had them when the frame began, so it is the same on both
//! machines whether or not either has the entry's other half:
//! - an entry that names a cell too many costs its bytes there and nothing else;
//! - one that leaves out a cell in which it acts isn't in the hash of those who share only that one. What they hold there differs
//!   then ([`pe_seams::statement::shared`]), and [`super::sending`] counts it.
//!
//! Whoever comes into a cell later has got it with all that happened before, and compares nothing of that.

use pe_core::coords::CellKey;
use pe_seams::Hasher;
use pe_seams::presence::{Centres, Presences, Range};

use super::*;

/// An entry as a step took it.
#[derive(Debug)]
struct Entry {
    chain: ChainId,
    seq: u64,
    author: MemberKey,
    id: EntryRef,
    /// By their numbers in its author's range.
    places: Vec<u32>,
    /// Where its author is from then on, if it says so.
    stands: Option<Centres>,
}

/// The entries of the frame that is being stepped, and who had what when it began.
#[derive(Debug)]
pub(super) struct Acted {
    pub(super) before: Presences,
    entries: Vec<Entry>,
    /// After which entries more was noted of what guests made, and how much there was then ([`super::counted`]).
    pub(super) counted: Vec<(Option<EntryRef>, usize)>,
}

/// By whom they are shared with, over the entries of one frame.
pub(super) type Shared = BTreeMap<MemberKey, Hash>;

impl Acted {
    /// `counted`: how much was noted before any entry.
    pub(super) fn new(before: Presences, counted: usize) -> Acted {
        Acted { before, entries: Vec::new(), counted: vec![(None, counted)] }
    }

    /// `counted`: how much is noted now of what guests made.
    pub(super) fn take(&mut self, e: &SignedEntry, counted: usize) {
        if counted > self.counted.last().map_or(0, |(_, n)| *n) {
            self.counted.push((Some(e.id()), counted));
        }
        let places = e.entry.places.iter().map(|b| b.place).collect();
        let (chain, seq, author, id) = (e.entry.chain, e.entry.seq, e.entry.author, e.id());
        self.entries.push(Entry { chain, seq, author, id, places, stands: pe_world::presence::stands_in(&e.entry) });
    }

    /// The cells in which each entry acts, without one that names none, or whose numbers say nothing.
    ///
    /// Also after time has ended because of its author: what they did after the last frame that they have part in counts, and goes to
    /// whoever has its places. Taken as naming none, it would be shared with everybody for whoever has it, and with nobody for all others.
    pub(super) fn acts_in(&self) -> BTreeMap<EntryRef, Vec<CellKey>> {
        // In the order of each chain, which isn't that of the frame: an entry's numbers go by where its author stood just before.
        let mut entries: Vec<&Entry> = self.entries.iter().collect();
        entries.sort_unstable_by_key(|e| (e.chain, e.seq));
        let mut stands: BTreeMap<ChainId, &Centres> = BTreeMap::new();
        let mut out = BTreeMap::new();
        for e in entries {
            let at = stands.get(&e.chain).copied().or_else(|| self.before.signed(&e.author));
            let cells: Option<Vec<CellKey>> = e.places.iter().map(|n| at?.numbered(*n)).collect();
            if let Some(cells) = cells.filter(|c| !c.is_empty()) {
                out.insert(e.id, cells);
            }
            if let Some(at) = &e.stands {
                stands.insert(e.chain, at);
            }
        }
        out
    }

    /// What `me` shares of them with each of the others.
    pub(super) fn shared(mut self, me: &MemberKey) -> Shared {
        let acts_in = self.acts_in();
        let Some(mine) = self.before.range(me) else { return Shared::new() };
        let has = |who: &MemberKey, range: &Range, cell: &CellKey| {
            range.holds(cell) || self.before.linked(who, cell).is_some()
        };
        self.entries.sort_unstable_by_key(|e| (e.chain, e.seq));
        let mut with: BTreeMap<MemberKey, Hasher> = BTreeMap::new();
        for e in &self.entries {
            // One that names none goes to everybody.
            let cells = acts_in.get(&e.id);
            for (who, range) in self.before.ranges().filter(|(who, _)| *who != me) {
                let both = |c: &CellKey| has(me, mine, c) && has(who, range, c);
                if cells.is_none_or(|all| all.iter().any(both)) {
                    let h = with.entry(*who).or_insert_with(|| Hasher::new("pe.acted.frame.v1"));
                    h.write_hash(&e.id.0);
                }
            }
        }
        with.into_iter().map(|(who, h)| (who, h.finish())).collect()
    }
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use pe_seams::presence::{ORDINARY, Reach};
    use pe_seams::test_util::{EntryBuilder, TestKeys};
    use pe_seams::{Before, Class, Offset, Pos};
    use pe_world::Input;

    use super::*;

    fn stand(x: f64) -> Centres {
        let at = Pos::ORIGIN.checked_add(Offset([x, 1.0, 1.0])).expect("in range");
        Centres::of(at, ORDINARY).expect("a place")
    }

    /// Player 0 stands at 0 m, 1 at 100 m and 2 far away; each has two cells of 32 m on every side. What acts in a cell that two
    /// have is shared by those two, the same on both machines, and what names no cell by all. Red with only the author's own
    /// range asked, with the frame's order taken for the chain's, and with an entry that names none left out.
    #[test]
    fn two_share_what_acts_where_both_are() {
        let keys = TestKeys::new(5, 3);
        let who = [0, 1, 2].map(|i| keys.key(i));
        let mut before = Presences::default();
        before.set_reach(Reach::Cells(2), [], Frame(0));
        for (m, x) in who.iter().zip([0.0, 100.0, 1.0e6]) {
            before.sign(*m, stand(x), false, Frame(1), 60).expect("the first");
        }
        let mut by = EntryBuilder::new(&keys, 0);
        let mut entry = |cells: &[f64], from: f64, goes: Option<f64>| {
            let payload =
                goes.map_or(vec![9], |x| Input::Present { centres: stand(x), jumps: false, angle: None }.encode());
            let mut e = by.next_unsigned(Class::Input, Frame(5), Bytes::from(payload));
            let number =
                |x: &f64| stand(from).number(&stand(*x).at(ORDINARY).expect("a level there is")).expect("near");
            e.places = cells.iter().map(|x| Before { place: number(x), last: 0 }).collect();
            by.sign(e)
        };
        // In both their ranges; only in their author's; one of each; in none.
        let [near, own, both, none] = [
            entry(&[40.0], 0.0, None),
            entry(&[-40.0], 0.0, None),
            entry(&[-40.0, 40.0], 0.0, None),
            entry(&[], 0.0, None),
        ];
        let shared = |me: usize, of: &[&SignedEntry]| {
            let mut a = Acted::new(before.clone(), 0);
            of.iter().for_each(|e| a.take(e, 0));
            let s = a.shared(&who[me]);
            [0, 1, 2].map(|q| s.get(&who[q]).copied())
        };
        for (e, with) in [(&near, true), (&own, false), (&both, true)] {
            let (a, b) = (shared(0, &[e]), shared(1, &[e]));
            assert_eq!((a[1].is_some(), a[1] == b[0], a[2], b[2]), (with, true, None, None));
        }
        let all = [&near, &own, &both, &none];
        assert_eq!(
            shared(0, &all)[1],
            shared(1, &[&both, &none, &near])[0],
            "in any order, and one of them never got its own"
        );
        assert_ne!(shared(0, &all)[1], shared(1, &[&both, &none])[0]);
        assert_eq!(shared(2, &all), [shared(0, &all)[2], shared(1, &all)[2], None]);
        assert!(shared(2, &all)[0].is_some());
        // Its author goes away and acts there, all in one frame. In a frame's order what they sign comes before all else.
        let mut by_there = entry(&[], 0.0, Some(300.0));
        let goes = std::mem::replace(&mut by_there, entry(&[300.0], 300.0, None));
        assert_eq!(shared(0, &[&near, &goes, &by_there])[1], shared(0, &[&goes, &near, &by_there])[1]);
        assert_eq!(
            shared(1, &[&goes, &near])[0],
            shared(0, &[&near, &goes, &by_there])[1],
            "at 300 m only one of them is"
        );
    }

    /// (505, 500 part 4) Time has ended because of player 0, and what they did after that is still here. Player 1 stands beside them and has all of it, and player 2 far away only what
    /// names no place. Those two share the same all the same, or nothing would settle for them any more. Red with an end that takes the places from what its player did.
    #[test]
    fn two_share_the_same_of_somebody_whose_time_has_ended() {
        let keys = TestKeys::new(5, 3);
        let who = [0, 1, 2].map(|i| keys.key(i));
        let mut before = Presences::default();
        before.set_reach(Reach::Cells(2), [], Frame(0));
        for (m, x) in who.iter().zip([0.0, 100.0, 1.0e6]) {
            before.sign(*m, stand(x), false, Frame(1), 60).expect("the first");
        }
        let mut by = EntryBuilder::new(&keys, 0);
        let mut entry = |cells: &[f64]| {
            let mut e = by.next_unsigned(Class::Input, Frame(5), Bytes::from(vec![9]));
            let number = |x: &f64| stand(0.0).number(&stand(*x).at(ORDINARY).expect("a level there is")).expect("near");
            e.places = cells.iter().map(|x| Before { place: number(x), last: 0 }).collect();
            by.sign(e)
        };
        let [near, none] = [entry(&[40.0]), entry(&[])];
        let shared = |before: &Presences, me: usize, with: usize, of: &[&SignedEntry]| {
            let mut a = Acted::new(before.clone(), 0);
            of.iter().for_each(|e| a.take(e, 0));
            a.shared(&who[me]).get(&who[with]).copied()
        };
        let running = before.clone();
        before.end(who[0]);
        for b in [&running, &before] {
            let (beside, far) = (shared(b, 1, 2, &[&near, &none]), shared(b, 2, 1, &[&none]));
            assert!(far.is_some() && beside == far, "{beside:?} and {far:?}");
            assert_eq!(shared(b, 1, 2, &[&near]), None, "it is nobody's far away");
        }
    }
}
