//! (`103-saved-to-merge-later.md`, 8a) How places really were that aren't right in the state that a merge later starts from ([`OldPlace`]): asked of whoever is there, as soon as somebody is apart.
//!
//! - **As of the frame of that state** if whoever is asked can still go back to it, or else as of the newest that is certain for them, with its own frame: a merge can go on from there.
//! - **Only what is certain for whoever gives it.** If it isn't, the next one is asked. If nobody has it, the place keeps its mark, and it is tried again a few times.
//! - **Nothing is kept that isn't what its giver says.** Each answer is looked at on a thread of its own first ([`Asks::checked`]). If one doesn't fit, the next player is asked.
//! - **A few at a time,** one question for each player, and nothing while somebody's return goes in: the game's own questions go first. An answer begins small, and gets larger where the line is quick.
//! - **It never goes into the running world,** but into the log and the version's file alone ([`super::apart::Real`]).

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use bytes::Bytes;
use pe_seams::cubes::cube_at;
use pe_seams::presence::walking::{CellAsk, Says, Zone};
use pe_seams::returning::{OldIs, OldPlace};
use pe_seams::{CellKey, Frame, Hash, MemberKey};

/// It begins so long after the parting, in seconds: many a line is back by then.
const AFTER_S: u64 = 2;
/// How many places are asked for in one question, and how many questions are open in all.
const PLACES: usize = 32;
const OPEN: usize = 4;
/// About how many bytes an answer brings: the first of somebody, the least, and the most. After one that came within [`QUICK_S`] it is twice as many, and half as many if one took more than half of [`ANSWERS_S`] or
/// didn't come. So a slow line isn't filled with answers that come too late (@chunks-reviewer).
const FIRST: usize = 32 << 10;
const LEAST: usize = 8 << 10;
const MOST: usize = 256 << 10;
const QUICK_S: u64 = 4;
/// How many places come about at most by asking for one in parts, and how many bytes are taken in all, for one state. Somebody with a game that isn't honest could otherwise make the list longer and longer by saying
/// "too much" to everything, or fill the drive. An honest domain is far below both: what lies beyond keeps its mark.
const PARTS: usize = 1 << 14;
const BYTES: u64 = 1 << 30;
/// So many of those that wait are looked at each time.
const LOOKS: usize = 512;
/// Without an answer for so long somebody else is asked.
const ANSWERS_S: u64 = 20;
/// How soon somebody is asked again who has it in a moment, and how often.
const SOON_S: u64 = 5;
const SOON: u8 = 6;
/// Once nobody has it, everybody is asked again after so long, and so many times in all.
const AGAIN_S: u64 = 60;
const ROUNDS: u8 = 5;

/// An answer.
pub struct Came {
    pub from: MemberKey,
    pub at: Frame,
    /// Whether whoever it is from signed it.
    pub signed: bool,
    pub says: Vec<(CellAsk, Says)>,
    pub zone: Zone,
    /// Over what comes along and lies in none of the places.
    pub rest: Hash,
    pub bytes: Bytes,
}

/// A place that is still to be had, with all that is smaller in it or without.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Place {
    cell: CellKey,
    within: bool,
    /// Who hasn't got it.
    tried: BTreeSet<MemberKey>,
    /// How often somebody said "in a moment", and how often all were asked.
    soon: u8,
    rounds: u8,
    not_before: Frame,
}

impl Place {
    fn new(cell: CellKey, within: bool, not_before: Frame) -> Place {
        Place { cell, within, tried: BTreeSet::new(), soon: 0, rounds: 0, not_before }
    }
}

/// What of an answer counts once it was looked at, and the number of that look.
#[derive(Debug, PartialEq, Eq)]
pub struct Took {
    pub look: u64,
    /// The places that are in it, each with the hash of what was given.
    pub cells: Vec<(CellKey, bool, Hash)>,
}

/// What is still to be asked for one state.
#[derive(Clone, Default)]
pub struct Asks {
    /// The state's frame, once it has begun.
    of: Option<Frame>,
    todo: VecDeque<Place>,
    /// What each was asked for, and when.
    open: BTreeMap<MemberKey, (Vec<Place>, Frame)>,
    next: Frame,
    /// What came and is being looked at, by the number of the look: from whom, and which places.
    looks: BTreeMap<u64, (MemberKey, Vec<Place>)>,
    look: u64,
    /// How much an answer of each may bring now.
    paces: BTreeMap<MemberKey, usize>,
    /// How many places came about by [`PARTS`], and how many bytes came.
    parts: usize,
    bytes: u64,
}

/// Whether somebody is in a place now.
pub type Near<'a> = &'a dyn Fn(&MemberKey, &CellKey) -> bool;

/// A question: to whom, as of which frame if they can, for which places, and about how many bytes the answer may have.
pub type Ask = (MemberKey, Frame, Vec<(CellKey, bool)>, usize);

impl Asks {
    /// For another state it starts anew, and what is still being looked at for the one before no longer counts.
    pub fn begin(&mut self, at: Frame, old: &[OldPlace], present: Frame, hz: u64) {
        if self.of.replace(at) == Some(at) {
            return;
        }
        let from = Frame(present.0 + AFTER_S * hz);
        (self.parts, self.bytes) = (0, 0);
        self.looks.clear();
        // What only stood still can be stepped again from the others' actions, so it comes last.
        let (stood, first): (Vec<&OldPlace>, Vec<_>) = old.iter().partition(|p| p.is == OldIs::Stood);
        self.todo = first.into_iter().chain(stood).map(|p| Place::new(p.cell, p.within, from)).collect();
        self.open.clear();
        self.next = from;
    }

    /// What is asked for now. `linked`: those on this side whom this player has a link to.
    pub fn next(
        &mut self,
        (at, old): (Frame, &[OldPlace]),
        linked: &[MemberKey],
        near: Near<'_>,
        (present, hz): (Frame, u64),
    ) -> Vec<Ask> {
        self.begin(at, old, present, hz);
        if present < self.next || self.todo.is_empty() && self.open.is_empty() || self.bytes >= BYTES {
            return Vec::new();
        }
        self.next = Frame(present.0 + hz / 4);
        let late: Vec<MemberKey> = self
            .open
            .iter()
            .filter(|(k, (_, since))| !linked.contains(k) || present.0 > since.0 + ANSWERS_S * hz)
            .map(|(k, _)| *k)
            .collect();
        for k in late {
            let (places, _) = self.open.remove(&k).unwrap_or_default();
            self.goes_slower(k);
            for mut p in places {
                p.tried.insert(k);
                self.todo.push_back(p);
            }
        }
        let mut asks: BTreeMap<MemberKey, Vec<Place>> = BTreeMap::new();
        for _ in 0..self.todo.len().min(LOOKS) {
            let Some(mut p) = self.todo.pop_front() else { break };
            if p.not_before > present || linked.is_empty() {
                self.todo.push_back(p);
                continue;
            }
            let left = |k: &&MemberKey| !p.tried.contains(*k);
            let Some(who) = linked.iter().filter(left).min_by_key(|k| (!near(k, &p.cell), **k)).copied() else {
                p.rounds += 1;
                // Then the mark is all that is said of it.
                if p.rounds < ROUNDS {
                    p.tried.clear();
                    p.soon = 0;
                    p.not_before = Frame(present.0 + AGAIN_S * hz);
                    self.todo.push_back(p);
                }
                continue;
            };
            let n = asks.len() + self.open.len();
            let has_room = !self.open.contains_key(&who)
                && asks.get(&who).map_or(n < OPEN, |of| of.len() < PLACES && of[0].rounds == p.rounds);
            match has_room {
                true => asks.entry(who).or_default().push(p),
                false => self.todo.push_back(p),
            }
        }
        let mut out = Vec::new();
        for (who, places) in asks {
            // Whoever couldn't go back to that frame then won't be able to later.
            let first = places[0].rounds == 0 && places.iter().all(|p| p.soon == 0);
            let as_of = if first { at } else { Frame(0) };
            let most = self.paces.get(&who).copied().unwrap_or(FIRST);
            out.push((who, as_of, places.iter().map(|p| (p.cell, p.within)).collect(), most));
            self.open.insert(who, (places, present));
        }
        out
    }

    fn goes_slower(&mut self, who: MemberKey) {
        let pace = self.paces.entry(who).or_insert(FIRST);
        *pace = (*pace / 2).max(LEAST);
    }

    /// Whether it is an answer to what was asked here, and what of it is to be looked at. Until that is done ([`Self::checked`]) its places are asked of nobody else.
    pub fn takes(&mut self, came: &Came, (present, hz): (Frame, u64)) -> Option<Took> {
        let is_it = |(places, _): &(Vec<Place>, Frame)| {
            let same = |(p, (a, _)): (&Place, &(CellAsk, Says))| (p.cell, p.within) == (a.cell, a.within);
            places.len() == came.says.len() && places.iter().zip(&came.says).all(same)
        };
        let base = self.of?;
        self.open.get(&came.from).filter(|o| is_it(o))?;
        let (places, since) = self.open.remove(&came.from)?;
        match present.0.saturating_sub(since.0) {
            quick if quick <= QUICK_S * hz => {
                let pace = self.paces.entry(came.from).or_insert(FIRST);
                *pace = (*pace * 2).min(MOST);
            }
            slow if slow > ANSWERS_S * hz / 2 => self.goes_slower(came.from),
            _ => {}
        }
        // The next question at once.
        self.next = present;
        let (mut out, mut given) = (Vec::new(), Vec::new());
        // Whoever is honest says so only beside something else: the first place always goes in, however large it is.
        let nothing_else = came.says.iter().all(|(_, s)| *s == Says::NoRoom);
        for (mut p, (_, says)) in places.into_iter().zip(&came.says) {
            let soon = Frame(present.0 + SOON_S * hz);
            match says {
                Says::Here(hash) if came.signed && came.at >= base => {
                    out.push((p.cell, p.within, *hash));
                    given.push(p);
                    continue;
                }
                // There was no room beside the others: it is the next. If there is nothing but that in the answer, they count as asked, or it would never end (@chunks-reviewer).
                Says::NoRoom if !nothing_else => {
                    self.todo.push_front(p);
                    continue;
                }
                // In parts: what lies in it itself, and each eighth of it. The smallest has none. A part may be there where the whole isn't, so nobody counts as having been asked for it, but the rounds go on.
                Says::TooMuch if p.within && self.parts + 9 <= PARTS => {
                    let parts = (0..8).filter_map(|n| Some((cube_at(&p.cell, n)?, true))).chain([(p.cell, false)]);
                    let before = self.todo.len();
                    self.todo
                        .extend(parts.map(|(c, within)| Place { rounds: p.rounds, ..Place::new(c, within, present) }));
                    self.parts += self.todo.len() - before;
                    continue;
                }
                // It will be there in a moment, or theirs is still from before the state that it is for.
                Says::NotYet | Says::Here(_) if came.signed && p.soon < SOON => {
                    p.soon += 1;
                    p.not_before = soon;
                }
                _ => _ = p.tried.insert(came.from),
            }
            self.todo.push_back(p);
        }
        self.look += 1;
        if !given.is_empty() {
            // Also if it turns out not to fit: it came over the line all the same.
            self.bytes += came.bytes.len() as u64;
            self.looks.insert(self.look, (came.from, given));
        }
        Some(Took { look: self.look, cells: out })
    }

    /// It was looked at. If it isn't what they said it is, its places are still to be had, from somebody else. Whether anybody still waits for it: not if it was for an earlier state.
    pub fn checked(&mut self, look: u64, fits: bool) -> bool {
        let Some((from, places)) = self.looks.remove(&look) else { return false };
        for mut p in places.into_iter().filter(|_| !fits) {
            p.tried.insert(from);
            self.todo.push_back(p);
        }
        true
    }

    /// How many places are still to be had, for the log.
    pub fn lacks(&self) -> usize {
        self.todo.len() + self.open.values().map(|(p, _)| p.len()).sum::<usize>()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HZ: u64 = 60;
    const BASE: Frame = Frame(1_000);

    fn cell(x: i128) -> CellKey {
        CellKey { level: 0, c: [x, 0, 0] }
    }

    fn old(x: i128, within: bool, is: OldIs) -> OldPlace {
        OldPlace { cell: cell(x), within, upto: Frame(900), is }
    }

    fn who(n: u8) -> MemberKey {
        MemberKey([n; 32])
    }

    fn says(from: MemberKey, at: Frame, asked: &Ask, all: &[Says]) -> Came {
        let of = |(&(cell, within), says): (&(CellKey, bool), &Says)| (CellAsk { cell, within, have: None }, *says);
        let says = asked.2.iter().zip(all).map(of).collect();
        let centres = pe_seams::presence::Centres::of(pe_seams::Pos::ORIGIN, pe_seams::presence::ORDINARY);
        let zone = Zone { centres: centres.expect("a place"), cells: 0 };
        Came { from, at, signed: true, says, zone, rest: Hash::ZERO, bytes: Bytes::from_static(b"what was given") }
    }

    /// The places of an answer that are to be looked at, which fits.
    fn takes(a: &mut Asks, came: &Came, now: (Frame, u64)) -> Option<Vec<(CellKey, bool, Hash)>> {
        let took = a.takes(came, now)?;
        let gave = !took.cells.is_empty();
        assert_eq!(a.checked(took.look, true), gave, "somebody waits for what was given");
        Some(took.cells)
    }

    /// Whoever is there is asked first, and then the next one. What is only a guess for them, or not signed, isn't taken; what is, is asked for no more.
    #[test]
    fn whoever_is_there_is_asked_first_and_only_what_is_certain_counts() {
        let (all, h) = ([old(1, false, OldIs::Stood), old(2, false, OldIs::Unsure)], Hash([7; 32]));
        let near = |k: &MemberKey, c: &CellKey| (*k, *c) == (who(2), cell(2));
        let linked = [who(1), who(2)];
        let mut a = Asks::default();
        let next = |a: &mut Asks, f: u64| a.next((BASE, &all), &linked, &near, (Frame(f), HZ));
        assert!(next(&mut a, 1_100).is_empty(), "a line may be back at once");
        let first = next(&mut a, 1_100 + AFTER_S * HZ);
        assert_eq!(
            first,
            [(who(1), BASE, vec![(cell(1), false)], FIRST), (who(2), BASE, vec![(cell(2), false)], FIRST)]
        );
        let now = (Frame(1_300), HZ);
        assert_eq!(
            takes(&mut a, &says(who(1), BASE, &first[1], &[Says::Here(h)]), now),
            None,
            "not what they were asked"
        );
        assert_eq!(
            takes(&mut a, &says(who(1), Frame(1_250), &first[0], &[Says::Here(h)]), now),
            Some(vec![(cell(1), false, h)])
        );
        assert_eq!(takes(&mut a, &says(who(2), BASE, &first[1], &[Says::Guess(h)]), now), Some(vec![]));
        let second = next(&mut a, 1_300);
        assert_eq!(
            (second.len(), second[0].0, second[0].1, &second[0].2[..]),
            (1, who(1), BASE, &[(cell(2), false)][..]),
            "the next one"
        );
        let unsigned = Came { signed: false, ..says(who(1), BASE, &second[0], &[Says::Here(h)]) };
        assert_eq!(takes(&mut a, &unsigned, now), Some(vec![]));
        assert!(next(&mut a, 1_300).is_empty() && next(&mut a, 1_400).is_empty(), "nobody has it");
        let again = next(&mut a, 1_300 + AGAIN_S * HZ);
        assert_eq!(
            (again.len(), again[0].0, again[0].1, &again[0].2[..]),
            (1, who(2), Frame(0), &[(cell(2), false)][..]),
            "as they have it by then"
        );
        assert_eq!(
            takes(&mut a, &says(who(2), Frame(5_000), &again[0], &[Says::Here(h)]), now),
            Some(vec![(cell(2), false, h)])
        );
        assert_eq!(a.lacks(), 0);
    }

    /// A place that is too much for one answer is asked for in parts, one that found no room comes next, and what is older than the state isn't taken. Nobody is asked for ever.
    #[test]
    fn what_is_too_much_comes_in_parts_and_it_ends_once_nobody_has_it() {
        let all = [old(1, true, OldIs::Unsure), old(5, false, OldIs::Unsure)];
        let (near, linked) = (|_: &MemberKey, _: &CellKey| true, [who(1)]);
        let mut a = Asks::default();
        let mut f = 1_100;
        let next = |a: &mut Asks, f: u64| a.next((BASE, &all), &linked, &near, (Frame(f), HZ));
        next(&mut a, f);
        f += AFTER_S * HZ;
        let asked = next(&mut a, f);
        assert_eq!(asked[0].2, [(cell(1), true), (cell(5), false)]);
        assert_eq!(
            takes(&mut a, &says(who(1), BASE, &asked[0], &[Says::TooMuch, Says::NoRoom]), (Frame(f), HZ)),
            Some(vec![])
        );
        let parts = next(&mut a, f);
        assert_eq!((parts[0].2.len(), parts[0].2[0]), (10, (cell(5), false)));
        let of = |c: &CellKey| CellKey { level: c.level + 1, c: c.c.map(|c| c >> 1) } == cell(1);
        assert_eq!(parts[0].2.iter().filter(|(c, within)| *within && of(c)).count(), 8);
        let before = vec![Says::Here(Hash([1; 32])); 10];
        assert_eq!(takes(&mut a, &says(who(1), Frame(990), &parts[0], &before), (Frame(f), HZ)), Some(vec![]));
        assert!(next(&mut a, f).is_empty(), "it is newer in a moment");
        let mut n = 0;
        while a.lacks() > 0 {
            f += HZ;
            assert!(f < 100_000, "it never ends");
            for ask in next(&mut a, f) {
                n += 1;
                let no = vec![Says::NotWhole; ask.2.len()];
                assert_eq!(takes(&mut a, &says(who(1), Frame(f), &ask, &no), (Frame(f), HZ)), Some(vec![]));
            }
        }
        assert_eq!(n, usize::from(ROUNDS), "once in each round");
    }

    /// Whoever says nothing or is gone holds nothing up.
    #[test]
    fn whoever_is_silent_is_followed_by_the_next_one() {
        let all = [old(1, false, OldIs::NoFrame)];
        let near = |_: &MemberKey, _: &CellKey| false;
        let mut a = Asks::default();
        let next = |a: &mut Asks, linked: &[MemberKey], f: u64| a.next((BASE, &all), linked, &near, (Frame(f), HZ));
        let both = [who(1), who(2)];
        next(&mut a, &both, 1_000);
        assert_eq!(next(&mut a, &both, 1_200)[0].0, who(1));
        assert!(next(&mut a, &both, 1_300).is_empty());
        assert_eq!(next(&mut a, &both, 1_201 + ANSWERS_S * HZ)[0].0, who(2));
        assert_eq!(next(&mut a, &both[..1], 1_300 + ANSWERS_S * HZ), [], "the first one had their turn");
        assert_eq!(a.lacks(), 1);
    }

    /// (@chunks-reviewer) What isn't what its giver says doesn't count as had: the next one is asked. While it is looked at nobody else is. Red with it counted as it comes.
    #[test]
    fn what_does_not_fit_is_asked_of_the_next_one() {
        let (all, near) = ([old(1, false, OldIs::Unsure)], |k: &MemberKey, _: &CellKey| *k == who(1));
        let linked = [who(1), who(2)];
        let mut a = Asks::default();
        let next = |a: &mut Asks, f: u64| a.next((BASE, &all), &linked, &near, (Frame(f), HZ));
        next(&mut a, 1_000);
        let first = next(&mut a, 1_200);
        assert_eq!(first[0].0, who(1));
        let here = [Says::Here(Hash([7; 32]))];
        let took = a.takes(&says(who(1), BASE, &first[0], &here), (Frame(1_210), HZ)).expect("an answer");
        assert_eq!(took.cells.len(), 1);
        assert_eq!((next(&mut a, 1_300), a.lacks()), (vec![], 0));
        a.checked(took.look, false);
        assert_eq!(a.lacks(), 1);
        let second = next(&mut a, 1_400);
        assert_eq!((second[0].0, &second[0].2), (who(2), &first[0].2));
        let took = a.takes(&says(who(2), BASE, &second[0], &here), (Frame(1_410), HZ)).expect("an answer");
        a.checked(took.look, true);
        assert_eq!((next(&mut a, 1_500), a.lacks()), (vec![], 0));
    }

    /// (@chunks-reviewer) Somebody says "too much" to everything. The list gets only so long, and it ends. Red without a ceiling for the parts.
    #[test]
    fn too_much_of_everything_ends() {
        let all: Vec<OldPlace> = (0..40)
            .map(|x| OldPlace { cell: CellKey { level: 6, c: [x, 0, 0] }, ..old(x, true, OldIs::Unsure) })
            .collect();
        let (near, linked) = (|_: &MemberKey, _: &CellKey| true, [who(1)]);
        let mut a = Asks::default();
        let (mut f, mut most, mut n) = (1_000, 0, 0);
        a.next((BASE, &all), &linked, &near, (Frame(f), HZ));
        while a.lacks() > 0 {
            f += HZ;
            assert!(f < 3_000_000, "it never ends: {} places", a.lacks());
            for ask in a.next((BASE, &all), &linked, &near, (Frame(f), HZ)) {
                n += 1;
                let much = vec![Says::TooMuch; ask.2.len()];
                assert_eq!(takes(&mut a, &says(who(1), Frame(f), &ask, &much), (Frame(f), HZ)), Some(vec![]));
            }
            most = most.max(a.lacks());
        }
        assert!(most > 1_000, "it tests nothing");
        assert!(most <= PARTS + all.len(), "{most} places");
        println!("{n} questions, {most} places at most, {} s", (f - 1_000) / HZ);
    }

    /// (@chunks-reviewer) Somebody says "no room" to everything. Then the next one is asked, and it ends. Red if such a place is simply the next one again.
    #[test]
    fn no_room_for_anything_ends() {
        let all: Vec<OldPlace> = (0..40).map(|x| old(x, false, OldIs::Unsure)).collect();
        let (near, linked) = (|k: &MemberKey, _: &CellKey| *k == who(1), [who(1), who(2)]);
        let mut a = Asks::default();
        let (mut f, mut second) = (1_000, 0);
        a.next((BASE, &all), &linked, &near, (Frame(f), HZ));
        while a.lacks() > 0 {
            f += HZ;
            assert!(f < 100_000, "it never ends: {} places", a.lacks());
            for ask in a.next((BASE, &all), &linked, &near, (Frame(f), HZ)) {
                second += usize::from(ask.0 == who(2));
                let none = vec![Says::NoRoom; ask.2.len()];
                assert_eq!(takes(&mut a, &says(ask.0, Frame(f), &ask, &none), (Frame(f), HZ)), Some(vec![]));
            }
        }
        assert!(second > 0, "the second one was never asked");
    }

    /// (@chunks-reviewer) An answer begins small. Where the line is quick it gets larger, and where it is slow, or nothing comes in time, smaller. Red with the same for everybody.
    #[test]
    fn a_slow_line_gets_smaller_answers() {
        let all: Vec<OldPlace> = (0..2_000).map(|x| old(x, false, OldIs::Unsure)).collect();
        let (near, linked) = (|_: &MemberKey, _: &CellKey| true, [who(1)]);
        let paces = |after: Option<u64>| {
            let mut a = Asks::default();
            let mut f = 1_000;
            a.next((BASE, &all), &linked, &near, (Frame(f), HZ));
            let mut out = Vec::new();
            while out.len() < 5 {
                f += HZ;
                assert!(f < 100_000, "nobody is asked any more");
                for ask in a.next((BASE, &all), &linked, &near, (Frame(f), HZ)) {
                    out.push(ask.3);
                    if let Some(s) = after {
                        f += s * HZ;
                        let here = vec![Says::Here(Hash([7; 32])); ask.2.len()];
                        assert!(takes(&mut a, &says(who(1), BASE, &ask, &here), (Frame(f), HZ)).is_some());
                    }
                }
            }
            out
        };
        assert_eq!(paces(Some(1)), [FIRST, 2 * FIRST, 4 * FIRST, MOST, MOST]);
        assert_eq!(paces(Some(7)), [FIRST; 5]);
        assert_eq!(paces(Some(15)), [FIRST, FIRST / 2, LEAST, LEAST, LEAST]);
        assert_eq!(paces(None)[..3], [FIRST, FIRST / 2, LEAST], "nothing comes at all");
    }
}
