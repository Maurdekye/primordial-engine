//! What a machine states of its part of a world (agreement.md 3b, regions step 3d): the cells it shares with another member,
//! each with its hash, and what is common to everybody.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use pe_core::commit::Hasher;
use pe_core::coords::{CellKey, MAX_LEVEL};
use pe_core::{Frame, Hash, MemberKey, ObjectId};
use pe_seams::cubes::EVERYTHING;
use pe_seams::presence::walking::CellAsk;
use pe_seams::presence::{Presences, Range, Zone};
use pe_seams::statement::{CellIs, Guessed, Lack, Part, SharedCell, outermost, range_has_all};
use pe_seams::{Cubes, Trie};

use super::cells::Cells;
use super::{table, table_record, tries_of};
use crate::here::{CellState, Here};
use crate::leans::Leans;
use crate::old::WasOld;
use crate::open::Open;
use crate::stones::Stones;
use crate::walk::ALL_FROM;
use crate::world::World;

/// The tables that follow from the entries alone, so everybody has the same: who is a member with which role and rights, the
/// fields that are each player's own for a whole component, who is in range of what, which places began without their real
/// state, up to when all that somebody made is gone, what admins said of joining histories, what was called back, what was deleted with something hanging on it elsewhere, which body of each member's counts, and how hard each pushed in the last second, since a push counts whatever
/// comes of it. What an object's row says goes with the object.
///
/// What guests have made nobody sees all of, but whoever does says so, and everybody puts it in ([`World::count_in`]). Which
/// components and scripts there are and in which version, and where cycles of scripts are cut, follows from the entries as far as no
/// version is refused for what lies somewhere: where two differ in that, their parts don't fit. No world of parts has a record of an
/// offline player's branch: what they did is put in cell by cell.
const COMMON: [u8; 16] = [
    table::GOVERNANCE,
    table::PUSH_WINDOWS,
    table::FIELD_MODES,
    table::ROLES,
    table::CLEARED,
    table::PRESENCE,
    table::STARTED,
    table::ARRIVED,
    table::AGREED,
    table::CALLED,
    table::FREED,
    table::GUESTS,
    table::REGISTRY,
    table::MODULES,
    table::CYCLE_PINS,
    table::LINES,
];

/// Those of [`COMMON`] of which somebody who starts in a part is told by name if two members don't have the same
/// ([`World::apart_hashes`]): which components there are, a branch's record, versions of scripts, where their cycles are cut, and what
/// guests made.
pub const NAMED: [u8; 5] = [table::REGISTRY, table::LINES, table::MODULES, table::CYCLE_PINS, table::GUESTS];

/// What a statement of one state takes ([`Part`]): its hashes and where everything lies, and none of its rows. It shares
/// them with the states before and after it, so one costs what changed since the last.
#[derive(Clone, Debug)]
pub struct Parts {
    cells: Cells,
    common: Hash,
    presences: Presences,
    here: Here,
    /// Whether this machine has the whole domain, so that only what is on its way is missing ([`World::holds_all`]).
    has_all: bool,
    open: Arc<Open>,
    /// Those of them that are one only because they went by a copy.
    leans: Leans,
    /// What isn't where it is here any more ([`World::is_astray`]).
    astray: Arc<BTreeMap<ObjectId, crate::far::Astray>>,
    stones: Arc<Stones>,
    /// [`World::steps_before`].
    before: u64,
    /// What was only a copy; `None` in what is kept for looking back.
    old: Option<WasOld>,
    /// Where everybody holds the whole domain: what others had just told in that step.
    told: Option<Arc<BTreeSet<ObjectId>>>,
    /// Guesses for want of something that was done to them ([`World::were_changed_late`]).
    late: Arc<BTreeSet<ObjectId>>,
    /// Up to which frame all of the domain is right, and everybody's word ([`World::right_from`]).
    all_right: Frame,
    words: Arc<BTreeMap<MemberKey, Frame>>,
    /// Who came in after this frame did so a moment ago ([`Part::came_second`]).
    lately: Frame,
}

/// For how long somebody who comes into a place after others may state that they have it only as it was before, s. They are told after about two. What is still old then is stated as it is, and
/// put right as any other difference (@chunks-reviewer).
const SECOND_S: u64 = 10;

impl Part for Parts {
    fn common(&self) -> Hash {
        self.common
    }

    fn common_word(&self) -> Option<Hash> {
        let large = |c: &CellKey| c.level >= ALL_FROM;
        if self.open.arrivals.is_some() || self.open.cells.keys().any(large) {
            return None;
        }
        let mut found = Vec::new();
        Cubes::each_in(self.cells.cells.as_ref(), &large, &|c: &CellKey| large(c) && *c != EVERYTHING, &mut found);
        let mut found: Vec<(CellKey, Hash)> = found.into_iter().map(|(cell, w)| (cell, w.hash)).collect();
        found.sort_unstable();
        let mut h = Hasher::new("pe.stated.everywhere.v1");
        h.write_hash(&self.common).write_hash(&Trie::root_hash(self.cells.nowhere.as_ref()));
        for (cell, hash) in found {
            h.write(&cell.level.to_le_bytes());
            cell.c.iter().for_each(|x| {
                h.write(&x.to_le_bytes());
            });
            h.write_hash(&hash);
        }
        Some(h.finish())
    }

    fn lacks(&self, me: &MemberKey) -> Vec<Lack> {
        let has_all = self.has_all && !self.owes(me);
        self.has(me).map_or_else(Vec::new, |has| lacked(&has, &self.open, (&self.here, has_all)))
    }

    /// It costs the cells that `me` came into since [`Self::lately`] and that hold anything, whoever else is anywhere.
    fn came_second(&self, me: &MemberKey) -> Vec<Lack> {
        let Some(mine) = self.presences.range(me) else { return Vec::new() };
        let lately = |f: Option<Frame>| f.is_some_and(|f| f > self.lately);
        let of = self.old_with_somebody(me, &|cube| lately(mine.newest_in(cube, true)), &|c| lately(mine.since(c)));
        of.into_iter().map(|cell| Lack { cell, within: false }).collect()
    }

    fn stays_old(&self, me: &MemberKey) -> Vec<CellKey> {
        let Some(mine) = self.presences.range(me) else { return Vec::new() };
        let long = |c: &CellKey| mine.since(c).is_some_and(|f| f <= self.lately);
        self.old_with_somebody(me, &|cube| mine.meets(cube), &long)
    }

    fn open(&self) -> Vec<(ObjectId, Option<CellKey>)> {
        let places = &self.cells.places;
        let here = |x: &ObjectId| places.home(*x).map(|_| (*x, places.cell(*x)));
        self.open.asked().filter_map(|x| here(&x)).collect()
    }

    fn leaning(&self) -> Vec<ObjectId> {
        let here = |x: &ObjectId| self.cells.places.home(*x).is_some() && !self.open.silent.contains(x);
        if self.told.is_none() {
            return self.leans.keys().copied().filter(here).collect();
        }
        // Those that lean first: if not all can be named, those have always ended. One that is only a copy may end too, if it is the newest there is.
        let ends = |x: &ObjectId| !self.leans.contains_key(x);
        let first = self.leans.keys().copied().filter(here);
        first.chain(self.open.things.keys().copied().filter(|x| here(x) && ends(x))).collect()
    }

    fn knows(&self, me: &MemberKey, x: ObjectId) -> bool {
        // Whoever vouches for something that is only known to be elsewhere would keep whoever guesses where it is from ever being asked.
        let is_astray = || self.astray.contains_key(&x) && self.cells.places.home(x).is_some();
        if self.open.things.contains_key(&x) || is_astray() || self.owes(me) {
            return false;
        }
        // Being present there isn't enough: what is only a copy here nobody would be told of, and the difference would never show (@chunks-reviewer).
        !self.is_copy_or_left_one(x) && self.is_in_reach(me, x)
    }

    fn copy_of(&self, me: &MemberKey, x: ObjectId) -> Option<Frame> {
        if self.open.things.contains_key(&x) || !self.is_copy_or_left_one(x) || !self.is_in_reach(me, x) {
            return None;
        }
        // Of what has gone from an old place nothing is here that could count.
        let cell = self.cells.places.home(x).and_then(|_| self.cells.places.cell(x));
        Some(cell.map_or(Frame(0), |c| self.right_up_to(&c)))
    }

    fn guesses(&self) -> Vec<(ObjectId, Option<Frame>)> {
        if self.told.is_none() {
            return Vec::new();
        }
        let here = |x: &ObjectId| self.cells.places.home(*x).is_some() && !self.open.silent.contains(x);
        // Whoever was there all the while has all that others did there, but for what came too late.
        let all_the_while = |x: ObjectId, since: Frame| {
            !self.late.contains(&x) && self.old.as_ref().is_some_and(|o| o.followed(x, since))
        };
        let things = self.open.things.iter().filter(|(x, _)| here(x));
        things.map(|(x, since)| (*x, Some(*since).filter(|since| !all_the_while(*x, *since)))).collect()
    }

    /// It costs the cells there are in both ranges, whatever lies in them and whatever there is elsewhere. Of two who are everywhere it costs the places left out: all others
    /// are said in as few pieces as can be ([`Cubes::outside_of`]).
    fn cells(&self, a: &MemberKey, b: &MemberKey, left: &[Lack]) -> Vec<SharedCell> {
        let (Some(a), Some(b)) = (self.has(a), self.has(b)) else { return Vec::new() };
        let nowhere = Trie::root_hash(self.cells.nowhere.as_ref());
        if a.range.is_everywhere() && b.range.is_everywhere() {
            let mut found = Vec::new();
            Cubes::outside_of(self.cells.cells.as_ref(), left, &|c| c.hash, &mut found);
            found.sort_unstable();
            // The node that holds everything has the place of what lies nowhere.
            let mut h = Hasher::new("pe.stated.all.v1");
            h.write_hash(&nowhere);
            for (_, hash) in found.extract_if(.., |(c, _)| *c == EVERYTHING) {
                h.write_hash(&hash);
            }
            let mut out: Vec<SharedCell> = found.into_iter().map(|(cell, hash)| SharedCell { cell, hash }).collect();
            out.push(SharedCell { cell: EVERYTHING, hash: h.finish() });
            out.sort_unstable();
            return out;
        }
        let meets = |cube: &CellKey| a.meets(cube) && b.meets(cube);
        let holds = |cell: &CellKey| both_hold(&a, &b, cell, left);
        let mut found = Vec::new();
        Cubes::each_in(self.cells.cells.as_ref(), &meets, &holds, &mut found);
        let mut out: Vec<SharedCell> = found.into_iter().map(|(cell, w)| SharedCell { cell, hash: w.hash }).collect();
        out.push(SharedCell { cell: EVERYTHING, hash: nowhere });
        out.sort_unstable();
        out
    }

    fn shares(&self, a: &MemberKey, b: &MemberKey, cell: &CellKey, left: &[Lack]) -> bool {
        self.has(a).zip(self.has(b)).is_some_and(|(a, b)| both_hold(&a, &b, cell, left))
    }

    fn thing(&self, x: ObjectId) -> Option<(CellKey, Hash)> {
        let t = self.cells.places.home(x)?.thing?;
        Some((self.cells.places.thing(t)?.cell, self.cells.thing_hash(t)?))
    }

    fn asked(&self, ask: &CellAsk, zone: &Zone) -> Hash {
        crate::walk::hash_of(ask, zone, |meets, holds| {
            let mut found = Vec::new();
            Cubes::each_in(self.cells.cells.as_ref(), meets, holds, &mut found);
            let mut out: Vec<(CellKey, Hash)> = found.into_iter().map(|(cell, w)| (cell, w.hash)).collect();
            out.sort_unstable();
            out
        })
    }

    fn changed(&self, than: Option<&dyn Part>) -> Vec<CellIs> {
        let than = than.and_then(|p| p.as_any()?.downcast_ref::<Parts>());
        let mut cells = BTreeSet::new();
        Cubes::diff(self.cells.cells.as_ref(), than.and_then(|t| t.cells.cells.as_ref()), &mut cells);
        let guess = self.guessed_cells();
        if let Some(t) = than {
            cells.extend(guess.symmetric_difference(&t.guessed_cells()));
        }
        cells.retain(|c| c.level <= MAX_LEVEL && self.here.has(c));
        self.as_they_are(&cells, &guess)
    }

    fn cells_as_they_are(&self, cells: &BTreeSet<CellKey>) -> Vec<CellIs> {
        self.as_they_are(cells, &self.guessed_cells())
    }

    /// Without the map of what is here: while somebody walks each state has another. The rest it shares with the states around it.
    fn for_looking_back(&self) -> Option<Arc<dyn Part>> {
        Some(Arc::new(Parts {
            here: Here::default(),
            leans: Leans::default(),
            old: None,
            told: None,
            late: Arc::default(),
            ..self.clone()
        }))
    }

    fn is_old(&self, cell: &CellKey) -> bool {
        self.old.as_ref().is_none_or(|o| o.place(cell))
    }

    fn is_lean(&self) -> bool {
        self.old.is_none()
    }

    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }

    fn alone(&self, who: &MemberKey, cell: &CellKey) -> bool {
        self.presences.ranges().all(|(m, r)| r.holds(cell) == (m == who)) && self.presences.range(who).is_some()
    }

    fn has_all(&self, by: &MemberKey, of: &MemberKey, lack: &Lack) -> bool {
        match (self.has(by), self.has(of)) {
            // What `of` is linked to there, `by` has to have as well.
            (Some(by), Some(of)) => {
                let theirs = |c: &&CellKey| lack.covers(&Lack { cell: **c, within: false });
                let one = !lack.within && by.holds(&lack.cell);
                (one || range_has_all(by.range, of.range, lack)) && of.links.iter().filter(theirs).all(|c| by.holds(c))
            }
            // Who is nowhere should have nothing.
            (_, None) => true,
            (None, _) => false,
        }
    }

    fn waits_for_silent(&self, what: Guessed, unsure: &BTreeSet<MemberKey>, silent: &BTreeSet<MemberKey>) -> bool {
        // In what is kept for looking back nothing says any more why something is a guess.
        if self.told.is_none() || self.is_lean() {
            return false;
        }
        let asks = Asks { unsure, silent };
        match what {
            Guessed::Thing(x) => self.thing_waits(&asks, x),
            Guessed::Place(l) if !l.within => self.place_waits(&asks, &l.cell),
            // Many are named by a cube around them.
            Guessed::Place(l) => {
                let covers = |c: &CellKey| l.covers(&Lack { cell: *c, within: false });
                let mut guessed = self.open.cells.keys().filter(|c| covers(c)).peekable();
                let is_here = !self.here.coming().iter().any(covers);
                is_here && guessed.peek().is_some() && guessed.all(|c| self.place_waits(&asks, c))
            }
        }
    }
}

/// Those who might know better than whoever guesses something: who hasn't said that they don't, and who is silent.
struct Asks<'a> {
    unsure: &'a BTreeSet<MemberKey>,
    silent: &'a BTreeSet<MemberKey>,
}

impl Asks<'_> {
    /// Whether there is anybody among `who` who might, and all of them are silent.
    fn are_silent(&self, who: impl IntoIterator<Item = MemberKey>) -> bool {
        let mut might = who.into_iter().filter(|m| !self.unsure.contains(m)).peekable();
        might.peek().is_some() && might.all(|m| self.silent.contains(&m))
    }
}

/// What somebody has: their range, and the cells they are linked to elsewhere (world-model.md 3.5b).
struct Has<'a> {
    range: &'a Range,
    links: Vec<CellKey>,
}

impl Has<'_> {
    fn holds(&self, cell: &CellKey) -> bool {
        self.range.holds(cell) || self.links.contains(cell)
    }

    fn meets(&self, cube: &CellKey) -> bool {
        self.range.meets(cube)
            || self.links.iter().any(|&cell| Lack { cell: *cube, within: true }.covers(&Lack { cell, within: false }))
    }
}

impl Parts {
    /// Of the cells that `me` is in, that hold anything and that `holds` says, those that are old here though somebody else who is heard is in them too, and came in before `me`. In order.
    fn old_with_somebody(
        &self,
        me: &MemberKey,
        meets: &dyn Fn(&CellKey) -> bool,
        holds: &dyn Fn(&CellKey) -> bool,
    ) -> Vec<CellKey> {
        // Only where everybody holds the whole domain: else what isn't as it really is is missing.
        let old = self.old.as_ref().filter(|_| self.told.is_some());
        let (Some(old), Some(mine)) = (old, self.presences.range(me)) else { return Vec::new() };
        let is = |c: &CellKey| {
            let Some(came) = mine.since(c).filter(|_| holds(c)) else { return false };
            let first = |(m, f): (MemberKey, Frame)| (m != *me && f < came).then_some(m);
            let first: Vec<MemberKey> = self.presences.in_cell(c).filter_map(first).collect();
            // Whoever isn't heard states nothing, so nobody would have it.
            !first.is_empty() && old.place(c) && {
                let unheard = old.unheard(c);
                first.iter().any(|m| !unheard.contains(m))
            }
        };
        let mut found = Vec::new();
        Cubes::each_in(self.cells.cells.as_ref(), &meets, &is, &mut found);
        let mut out: Vec<CellKey> = found.into_iter().map(|(cell, _)| cell).collect();
        out.sort_unstable();
        out
    }

    fn is_coming(&self, c: &CellKey) -> bool {
        self.here.known(c).is_some_and(|k| k.state == CellState::Coming)
    }

    /// Whether `c` is old here, and only somebody silent could still say how it is: they are there, or were after the frame that it is right as of.
    fn is_theirs(&self, asks: &Asks, c: &CellKey) -> bool {
        let there = self.presences.in_cell(c).map(|(m, _)| m);
        let unheard = || self.old.as_ref().map(|o| o.unheard(c)).unwrap_or_default();
        !self.is_coming(c) && self.is_old(c) && asks.are_silent(there.chain(unheard()))
    }

    fn thing_waits(&self, asks: &Asks, x: ObjectId) -> bool {
        // For something that isn't here at all: that may still come.
        if self.open.away.contains(&x) {
            return false;
        }
        let Some(on) = self.leans.get(&x) else {
            return self.cells.places.cell(x).is_some_and(|c| self.is_theirs(asks, &c));
        };
        // As [`World::is_all_said`], but for whom it waits. If for nobody, it ends by itself.
        let mut waits = false;
        for (c, who) in on.who() {
            if self.is_coming(c) {
                return false;
            }
            if !self.is_old(c) || self.right_up_to(c) >= on.last() {
                continue;
            }
            let owes = |m: &MemberKey| self.words.get(m).is_none_or(|w| *w < on.last());
            if !asks.are_silent(who.iter().copied().filter(owes)) {
                return false;
            }
            waits = true;
        }
        waits
    }

    /// The same for a place that is a guess. It may be one only for the things that lay in it, and then it waits for whom those wait.
    fn place_waits(&self, asks: &Asks, c: &CellKey) -> bool {
        if self.is_theirs(asks, c) {
            return true;
        }
        if !self.open.visited.contains(c) {
            return false;
        }
        let there = self.open.been.iter().filter(|(x, b)| b.cells.contains(c) && self.open.things.contains_key(x));
        let mut there = there.map(|(x, _)| *x).peekable();
        there.peek().is_some() && there.all(|x| self.thing_waits(asks, x))
    }

    /// [`World::right_up_to`].
    fn right_up_to(&self, c: &CellKey) -> Frame {
        let since = match self.here.known(c).map(|k| k.state) {
            Some(CellState::Whole { since } | CellState::Started { since }) => since,
            _ => Frame(0),
        };
        self.old.as_ref().map_or(since, |o| o.right(c, since, self.all_right, &self.words))
    }

    /// Whether `me` knows how `x` is, by where they are and what is here of it, as long as that isn't old.
    fn is_in_reach(&self, me: &MemberKey, x: ObjectId) -> bool {
        let sure = |c: &CellKey| crate::still::is_sure(&self.here, (&self.stones, self.before), &self.presences, me, c);
        if !self.cells.places.cell(x).is_none_or(|c| sure(&c)) {
            return false;
        }
        match self.cells.places.home(x) {
            Some(_) => true,
            None => self.here.is_all() || self.stones.has(&x),
        }
    }

    /// Whether `x` is only a copy here, or gone from a place that is old itself.
    fn is_copy_or_left_one(&self, x: ObjectId) -> bool {
        let went_from = || self.stones.cell_of(&x).filter(|_| self.cells.places.home(x).is_none());
        let left_old = || went_from().is_some_and(|c| self.old.as_ref().is_some_and(|o| o.place(&c)));
        self.told.is_some() && (self.is_only_copy(x) || left_old())
    }

    /// [`World::is_only_copy`].
    fn is_only_copy(&self, x: ObjectId) -> bool {
        let is_told = || self.told.as_ref().is_some_and(|t| t.contains(&x));
        self.old.as_ref().is_some_and(|o| o.runs_elsewhere(x)) && !is_told()
    }

    fn as_they_are(&self, cells: &BTreeSet<CellKey>, guess: &BTreeSet<CellKey>) -> Vec<CellIs> {
        let is = |cell: &CellKey| CellIs {
            cell: *cell,
            hash: Cubes::get(self.cells.cells.as_ref(), cell).map_or(Hash::ZERO, |w| w.hash),
            // That nothing of a place on its way is here says nothing of what lies there, nor does what only stands in for it.
            sure: !guess.contains(cell)
                && self.here.has(cell)
                && !crate::still::stands_in(&self.here, &self.presences, cell),
        };
        cells.iter().map(is).collect()
    }

    /// The cells of which something is a guess, or that one lies in. As many as there are guesses.
    fn guessed_cells(&self) -> BTreeSet<CellKey> {
        let places = &self.cells.places;
        self.open.cells.keys().copied().chain(self.open.things.keys().filter_map(|x| places.cell(*x))).collect()
    }

    /// Whether `me`, who is everywhere, hasn't heard yet from somebody what they did before that. Then any place may be an old copy, and nothing says which. Of whoever was
    /// nowhere before that, or came to be everywhere at the same frame from a world that all had whole, there is nothing to hear.
    ///
    /// Whoever is silent isn't waited for, as nothing else that is settled waits for them (@chunks-reviewer): else one who falls silent just then would keep `me` from ever stating anything. Those who
    /// are heard were mostly everywhere too, and name what the silent one did as well as what they did themselves. If the distance has only just grown they may have nothing but an old copy of where that
    /// one was, and don't name it: then nobody vouches for it ([`Part::knows`]), and what the silent one did goes in when they are back. What differs shows, whoever has it.
    fn owes(&self, me: &MemberKey) -> bool {
        self.has_all && owes(me, &self.presences, &self.words, self.old.as_ref())
    }

    fn has(&self, who: &MemberKey) -> Option<Has<'_>> {
        has_of(&self.presences, who)
    }
}

fn has_of<'a>(presences: &'a Presences, who: &MemberKey) -> Option<Has<'a>> {
    let links = presences.links(who).map(|(c, _)| c).collect();
    presences.range(who).map(|range| Has { range, links })
}

/// Whether somebody who isn't silent hasn't said yet what they did before `me` came to be everywhere ([`Parts::owes`]).
fn owes(me: &MemberKey, presences: &Presences, words: &BTreeMap<MemberKey, Frame>, old: Option<&WasOld>) -> bool {
    let Some(since) = presences.range(me).filter(|r| r.is_everywhere()).map(Range::signed_at) else { return false };
    let silent = |m: &MemberKey| old.is_some_and(|o| o.is_silent(m));
    let others = presences.ranges().filter(|(m, r)| *m != me && r.told_since() < since && !silent(m));
    others.into_iter().any(|(m, _)| words.get(m).is_none_or(|word| *word < since))
}

/// What of `has` is missing `here`, or a guess. Whoever `has_all` of the domain, and is everywhere, misses only what is on its way to them.
fn lacked(Has { range, links }: &Has<'_>, open: &Open, (here, has_all): (&Here, bool)) -> Vec<Lack> {
    let has = |c: &CellKey| range.holds(c) || links.contains(c);
    let guessed = open.cells.keys().filter(|c| has(c)).map(|&cell| Lack { cell, within: false });
    let mut lacks: Vec<Lack> = guessed.collect();
    // A place they are linked to is that one cell, without the smaller ones in it.
    lacks.extend(links.iter().filter(|c| !here.has(c)).map(|&cell| Lack { cell, within: false }));
    match here.all_from() {
        None => {}
        Some(_) if range.is_everywhere() && has_all => {
            lacks.extend(here.coming().iter().map(|&cell| Lack { cell, within: false }));
        }
        Some(_) if range.is_everywhere() => lacks.push(Lack { cell: EVERYTHING, within: true }),
        Some(_) => {
            let counted = here.lacks_in(range);
            if lacks.is_empty() {
                return counted.to_vec();
            }
            lacks.extend(counted.iter());
        }
    }
    outermost(lacks)
}

/// Whether both have `cell`, and neither misses anything there.
fn both_hold(a: &Has, b: &Has, cell: &CellKey, left: &[Lack]) -> bool {
    let one = Lack { cell: *cell, within: false };
    a.holds(cell) && b.holds(cell) && !left.iter().any(|l| l.covers(&one))
}

impl World {
    /// The places that `me` should have in this very state and doesn't, as a statement of it names them ([`Part::lacks`]). It takes nothing that has to be worked out first.
    pub fn lacks_of(&self, me: &MemberKey) -> Vec<Lack> {
        let presences = self.presences();
        let owes = || owes(me, &presences, &self.all_words(), Some(&self.was_old()));
        let has_all = self.holds_all().is_some() && !owes();
        has_of(&presences, me).map_or_else(Vec::new, |has| lacked(&has, &self.open, (&self.here, has_all)))
    }

    /// What a statement of this state takes, once its root has been taken; `None` in a world that is there whole for
    /// everybody.
    pub fn parts(&self) -> Option<Parts> {
        let mut cells = tries_of(self).cells.filter(|_| self.in_parts())?;
        // Only what follows from it is kept, or it would hold every row of every state that is stated.
        cells.places = cells.places.without_rows();
        Some(Parts {
            cells,
            common: self.common_hash(),
            presences: self.presences(),
            here: self.here.clone(),
            has_all: self.holds_all().is_some(),
            open: self.open.clone(),
            leans: self.leaning_by(),
            astray: Arc::clone(&self.old.astray),
            stones: self.tombstones.clone(),
            before: self.steps_before(),
            old: Some(self.was_old()),
            told: self.holds_all().map(|_| self.near_and_told().1),
            late: Arc::clone(&self.old.late),
            all_right: self.is_all_right_as_of(),
            words: self.all_words(),
            lately: Frame(self.store.frame().0.saturating_sub(SECOND_S * u64::from(self.rate().hz()))),
        })
    }

    /// The hash over what lies in no cell and follows from the entries alone: the world's settings and [`COMMON`].
    pub fn common_hash(&self) -> Hash {
        let mut h = Hasher::new("pe.stated.common.v1");
        h.write_len_prefixed(&self.config_bytes());
        for t in COMMON {
            h.write_u8(t);
            match self.dated_hash(t) {
                Some(hash) => h.write(&hash.0),
                None => h.write_len_prefixed(&table_record(&self.entries_of_no_object(t))),
            };
        }
        h.finish()
    }

    /// The hash of each of [`NAMED`], in their order.
    pub fn apart_hashes(&self) -> [Hash; 5] {
        NAMED.map(|t| {
            let mut h = Hasher::new("pe.stated.apart.v1");
            h.write_u8(t).write_len_prefixed(&table_record(&self.entries_of_no_object(t)));
            h.finish()
        })
    }

    /// The rows of table `t` that name no object, at their cost.
    pub(crate) fn entries_of_no_object(&self, t: u8) -> super::Entries {
        match super::TABLE_SIDES[usize::from(t)] {
            super::TableSide::Object(_) => self.object_tables().leaf_rows(t, ObjectId::NONE),
            super::TableSide::NoObject => self.table_entries(t),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::here::{CellState, Known};
    use crate::{BlobStore, GENESIS};
    use pe_core::coords::{Offset, Pos};
    use pe_seams::cubes::cubes_hashed;
    use pe_seams::presence::{Centres, Event, Reach, Trail};
    use pe_sim::Transform;

    const ME: MemberKey = MemberKey([1; 32]);
    const YOU: MemberKey = MemberKey([2; 32]);

    fn oid(n: u128) -> ObjectId {
        ObjectId::from_u128(n)
    }

    fn pos(x: f64) -> Pos {
        Pos::ORIGIN.checked_add(Offset([x, 1.0, 1.0])).expect("in range")
    }

    /// `n` boxes in a row, one in each cell of 32 m.
    fn row(n: u128) -> World {
        let mut w = World::new(1, BlobStore::default());
        w.register_folders();
        for id in 1..=n {
            w.create(oid(id), None, ME, GENESIS).expect("made");
            w.insert(oid(id), Transform::at(pos(id as f64 * 32.0 - 16.0))).expect("placed");
        }
        w
    }

    /// Two players stand at these places, each with two cells on every side.
    fn stand(w: &mut World, me: f64, you: f64) {
        let mut t = Trail::new(60, Frame(0), Presences::default());
        t.add(Frame(0), 0, Event::Reach { reach: Reach::NEAR, members: vec![ME, YOU] });
        for (who, x) in [(ME, me), (YOU, you)] {
            let centres = Centres::of(pos(x), -5).expect("a place");
            t.add(Frame(1), 1, Event::Signed { who, centres, jumps: false });
        }
        w.present.at = t.at(Frame(1));
    }

    /// What the two share, with `left` left out.
    fn both(w: &World, left: &[Lack]) -> Vec<SharedCell> {
        let parts = w.parts().expect("a part");
        let shared = parts.cells(&ME, &YOU, left);
        assert_eq!(shared, parts.cells(&YOU, &ME, left), "the same for both");
        shared
    }

    /// The cell of 32 m that lies `x` along.
    fn cell(x: i128) -> CellKey {
        CellKey { level: -5, c: [x, 0, 0] }
    }

    /// These cells are old here, and nobody hears from those.
    #[derive(Debug)]
    struct AreOld(Vec<CellKey>, Vec<MemberKey>);

    impl crate::stage_part::Others for AreOld {
        fn thing(&self, _: ObjectId) -> bool {
            false
        }
        fn runs_elsewhere(&self, _: ObjectId) -> bool {
            false
        }
        fn followed_since(&self, _: ObjectId, _: Frame) -> bool {
            true
        }
        fn place(&self, c: &CellKey) -> bool {
            self.0.contains(c)
        }
        fn around(&self, _: Pos, _: f32) -> bool {
            false
        }
        fn unheard(&self, _: &CellKey) -> Vec<MemberKey> {
            self.1.clone()
        }
    }

    /// (@chunks-reviewer, @engine-architect) Two come along the row to the same places, one after the other, and those are old for `ME`. They name them only if the other one is in them in that very state, came first and is
    /// heard, and for ten seconds. Each cell by itself. Later they stand in the log. Red with whoever was there at any time, with both who come at once, and without the ten seconds.
    #[test]
    fn whoever_comes_into_a_place_second_names_it_for_a_moment() {
        // Where each stands in cells of 32 m, from which frame on.
        let named = |stands: &[(MemberKey, u64, f64)], at: u64, unheard: &[MemberKey]| {
            let mut w = row(20);
            w.hold_all(Frame(0));
            let mut t = Trail::new(60, Frame(0), Presences::default());
            t.add(Frame(0), 0, Event::Reach { reach: Reach::NEAR, members: vec![ME, YOU] });
            for (n, (who, from, x)) in stands.iter().enumerate() {
                let centres = Centres::of(pos(x * 32.0 + 1.0), -5).expect("a place");
                t.add(Frame(*from), 1 + n as u64, Event::Signed { who: *who, centres, jumps: true });
            }
            w.present.at = t.at(Frame(at));
            w.store.set_frame(Frame(at));
            w.set_others(Some(Arc::new(AreOld((0..20).map(cell).collect(), unheard.to_vec()))));
            let p = w.parts().expect("a part");
            let of = |who: &MemberKey| p.came_second(who).iter().map(|l| (l.cell.c[0], l.within)).collect::<Vec<_>>();
            let old = p.stays_old(&ME).iter().map(|c| c.c[0]).collect::<Vec<_>>();
            assert!(p.lacks(&ME).is_empty(), "nothing is missing");
            (of(&ME), of(&YOU), old)
        };
        let three = vec![(8, false), (9, false), (10, false)];
        // `YOU` has the cells 8 to 12 from the start. `ME` comes from 2, and has 6 to 10 then.
        let comes = [(ME, 1, 2.0), (YOU, 1, 10.0), (ME, 900, 8.0)];
        assert_eq!(named(&comes, 800, &[]), (vec![], vec![], vec![]), "not there yet");
        assert_eq!(named(&comes, 901, &[]), (three.clone(), vec![], vec![]));
        assert_eq!(named(&comes, 900 + 599, &[]), (three, vec![], vec![]));
        assert_eq!(named(&comes, 900 + 600, &[]), (vec![], vec![], vec![8, 9, 10]), "after ten seconds");
        assert_eq!(named(&comes, 901, &[YOU]), (vec![], vec![], vec![]), "nobody hears from the other one");
        // The other one has walked on: nobody has it whole in this state.
        let goes_on = [(ME, 1, 2.0), (YOU, 1, 10.0), (ME, 900, 8.0), (YOU, 910, 16.0)];
        assert_eq!(named(&goes_on, 920, &[]).0, vec![]);
        // Both at once, from two sides.
        let at_once = [(ME, 1, 2.0), (YOU, 1, 16.0), (ME, 900, 8.0), (YOU, 900, 10.0)];
        assert_eq!(named(&at_once, 901, &[]), (vec![], vec![], vec![]));
    }

    fn cells(all: &[SharedCell]) -> Vec<i128> {
        all.iter().filter(|c| c.cell.level == -5).map(|c| c.cell.c[0]).collect()
    }

    /// Nothing is old, and nobody hears from this one.
    struct Silent(Option<MemberKey>);

    impl crate::stage_part::Others for Silent {
        fn thing(&self, _: ObjectId) -> bool {
            false
        }
        fn runs_elsewhere(&self, _: ObjectId) -> bool {
            false
        }
        fn place(&self, _: &CellKey) -> bool {
            false
        }
        fn followed_since(&self, _: ObjectId, _: Frame) -> bool {
            true
        }
        fn around(&self, _: Pos, _: f32) -> bool {
            false
        }
        fn is_silent(&self, who: &MemberKey) -> bool {
            self.0 == Some(*who)
        }
    }

    /// Two who are everywhere state one piece, however much there is; with something left out a few. Something that changed shows. Whoever has the whole domain misses only what is on its way to
    /// them, and whoever hasn't misses everything. So does whoever comes in, until the others have said what they did before. Red with a cell named each, with everything missing as soon as there is a map, and with an
    /// old copy stated as right.
    #[test]
    fn two_who_are_everywhere_state_all_there_is_in_one_piece() {
        let mut w = row(400);
        w.present.at.set_reach(Reach::All, [ME, YOU], Frame(0));
        let shared = both(&w, &[]);
        assert!(shared.len() <= 2, "{shared:?}");
        let left = Lack { cell: cell(200), within: false };
        let few = both(&w, &[left]);
        assert!(few.len() > 2 && few.len() < 30, "{}", few.len());
        let mut other = w.clone();
        other.insert(oid(201), Transform::at(pos(200.0 * 32.0 + 17.0))).expect("moved");
        assert_ne!(both(&other, &[]), shared);
        assert_eq!(both(&other, &[left]), few, "it lies in the place left out");
        other.insert(oid(7), Transform::at(pos(6.0 * 32.0 + 17.0))).expect("moved");
        assert_ne!(both(&other, &[left]), few);

        w.set_here(crate::here::Here::of_whole(w.top_cubes(), 2, Frame(0)));
        assert_eq!(w.parts().unwrap().lacks(&ME), [Lack { cell: EVERYTHING, within: true }]);
        w.hold_all(Frame(0));
        assert_eq!(w.parts().unwrap().lacks(&ME), []);
        // Somebody comes in later: until the other one has said what they did before that, any of it may be old.
        let mut late = w.clone();
        late.present.at.leave(&ME);
        late.present.at.sign(ME, Centres::of(pos(0.0), -5).unwrap(), false, Frame(90), 60).unwrap();
        assert_eq!(late.parts().unwrap().lacks(&ME), [Lack { cell: EVERYTHING, within: true }]);
        assert!(!late.parts().unwrap().knows(&ME, oid(3)));
        for (word, lacks) in [(89, 1), (90, 0)] {
            late.begins_with_words([(YOU, Frame(word))].into());
            let parts = late.parts().unwrap();
            assert_eq!((parts.lacks(&ME).len(), parts.knows(&ME, oid(3))), (lacks, lacks == 0), "{word}");
        }
        assert_eq!(late.parts().unwrap().lacks(&YOU), [], "whoever was there owes nothing");
        // A third one was there as well and says nothing: as long as they are heard they are waited for.
        const THIRD: MemberKey = MemberKey([3; 32]);
        late.present.at.leave(&ME);
        late.present.at.sign(THIRD, Centres::of(pos(0.0), -5).unwrap(), false, Frame(80), 60).unwrap();
        late.present.at.sign(ME, Centres::of(pos(0.0), -5).unwrap(), false, Frame(90), 60).unwrap();
        for (silent, lacks) in [(false, 1), (true, 0)] {
            late.set_others(Some(Arc::new(Silent(silent.then_some(THIRD)))));
            assert_eq!(late.parts().unwrap().lacks(&ME).len(), lacks, "silent {silent}");
        }
        late.set_others(Some(Arc::new(Silent(Some(ME)))));
        late.begins_with_words([(THIRD, Frame(90))].into());
        assert_eq!(late.parts().unwrap().lacks(&ME).len(), 1, "the other one is heard, and their word isn't in");
        let mut here = w.here().clone();
        here.set(cell(9), Known { state: CellState::Coming, within: false });
        w.set_here(here);
        assert_eq!(w.parts().unwrap().lacks(&ME), [Lack { cell: cell(9), within: false }]);
    }

    /// Two who stand five cells apart have no cell in common, and three apart two of them. A change elsewhere changes nothing
    /// of what they share, one in a shared cell that one alone. Red with the other one's range left out.
    #[test]
    fn only_what_both_have_is_shared() {
        let mut w = row(20);
        assert!(w.parts().is_none(), "everybody has all of it");
        stand(&mut w, 10.0 * 32.0 + 1.0, 13.0 * 32.0 + 1.0);
        let shared = both(&w, &[]);
        assert_eq!(cells(&shared), [11, 12]);
        assert_eq!(shared.last().map(|c| c.cell), Some(EVERYTHING));
        let mut far = w.clone();
        stand(&mut far, 0.0, 15.0 * 32.0 + 1.0);
        assert_eq!(cells(&both(&far, &[])), [] as [i128; 0]);
        // Box 14 lies in cell 13, box 12 in cell 11.
        w.insert(oid(14), Transform::at(pos(13.0 * 32.0 + 17.0))).expect("moved");
        assert_eq!(both(&w, &[]), shared);
        w.insert(oid(12), Transform::at(pos(11.0 * 32.0 + 17.0))).expect("moved");
        let now = both(&w, &[]);
        let differ: Vec<_> = now.iter().zip(&shared).filter(|(a, b)| a != b).map(|(a, _)| a.cell.c[0]).collect();
        assert_eq!((now.len(), differ), (shared.len(), vec![11]));
        // One of them misses something there.
        assert_eq!(cells(&both(&w, &[Lack { cell: cell(11), within: false }])), [12]);
        let larger = Lack { cell: CellKey { level: -4, c: [6, 0, 0] }, within: true };
        assert_eq!(cells(&both(&w, &[larger])), [11]);
        // Which cell a thing lies in, and its hash, for the things that two compute outside those cells.
        let parts = w.parts().expect("a part");
        let (at, hash) = parts.thing(oid(14)).expect("here");
        assert_eq!(at, cell(13));
        assert!(!parts.shares(&ME, &YOU, &at, &[]) && parts.shares(&ME, &YOU, &cell(12), &[]));
        w.insert(oid(14), Transform::at(pos(13.0 * 32.0 + 18.0))).expect("moved");
        assert_ne!(w.parts().expect("a part").thing(oid(14)), Some((at, hash)));
    }

    /// Whoever stores this place is told of the cells that changed, of a cell that is empty now, and of one that isn't a guess any more; not
    /// of what isn't here. In order. Red with the cells that aren't here named too, and with the guesses left out.
    #[test]
    fn it_names_the_cells_that_changed() {
        let mut w = row(20);
        stand(&mut w, 10.0 * 32.0 + 1.0, 13.0 * 32.0 + 1.0);
        let before = w.parts().expect("a part");
        let named = |cells: Vec<CellIs>| -> Vec<_> {
            cells.iter().map(|c| (c.cell.c[0], c.hash != Hash::ZERO, c.sure)).collect()
        };
        assert!(before.changed(Some(&before)).is_empty(), "nothing did");
        let all = before.changed(None);
        assert!(all.len() == 20 && all.is_sorted_by_key(|c| c.cell), "{all:?}");
        // Box 12 goes from cell 11 to the empty one at 25, and box 5 moves within cell 4.
        w.insert(oid(12), Transform::at(pos(25.0 * 32.0 + 16.0))).expect("moved");
        w.insert(oid(5), Transform::at(pos(4.0 * 32.0 + 17.0))).expect("moved");
        let now = w.parts().expect("a part");
        let changed = |p: &Parts| named(p.changed(Some(&before)));
        assert_eq!(changed(&now), [(4, true, true), (11, false, true), (25, true, true)]);
        // The cell at 4 isn't here any more, and the one at 7 has become a guess.
        let mut here = Here::only_from(-4);
        let known = Known { state: CellState::Whole { since: Frame(0) }, within: true };
        [7, 11, 25].into_iter().for_each(|c| here.set(cell(c), known));
        w.set_here(here);
        Arc::make_mut(&mut w.open).cells.insert(cell(7), Frame(3));
        let guess = w.parts().expect("a part");
        assert_eq!(changed(&guess), [(7, true, false), (11, false, true), (25, true, true)]);
        Arc::make_mut(&mut w.open).cells.remove(&cell(7));
        let settled = w.parts().expect("a part");
        assert_eq!(named(settled.changed(Some(&guess))), [(7, true, true)]);
        // Once the frame can't be stated any more, all else that is asked of it has the same answer without the map of what is here.
        let back = guess.for_looking_back().expect("a leaner one");
        assert_eq!(named(settled.changed(Some(&*back))), [(7, true, true)]);
        assert!(!guess.cells(&ME, &YOU, &[]).is_empty() && back.cells(&ME, &YOU, &[]) == guess.cells(&ME, &YOU, &[]));
        assert_eq!((back.common(), back.thing(oid(5))), (guess.common(), guess.thing(oid(5))));
        // But not what changed in it itself: only the full part knows that the place at 12 wasn't here.
        assert!(
            named(back.changed(None)).iter().any(|c| c.0 == 12)
                && !named(guess.changed(None)).iter().any(|c| c.0 == 12)
        );
        for c in (0..20).map(cell) {
            let lack = Lack { cell: c, within: false };
            assert_eq!(back.alone(&ME, &c), guess.alone(&ME, &c));
            assert_eq!(back.has_all(&YOU, &ME, &lack), guess.has_all(&YOU, &ME, &lack));
        }
    }

    /// (The lost marks' game, @domain-eng) Nobody is sure of a place that is on its way: that nothing of it is here says nothing of what lies there. It is named all the same, so whoever has it otherwise asks for it and
    /// doesn't take this player's silence for "nothing has changed there" (@world-model). An empty one that is here is sure. Red with a place on its way as sure as any: two who both waited for the same place each heard
    /// from the other that it was empty there too, and had it for certain, with nothing in it.
    #[test]
    fn nobody_is_sure_of_a_place_that_is_on_its_way() {
        let mut w = row(4);
        stand(&mut w, 1.0, 33.0);
        let asked: BTreeSet<CellKey> = [2, 9, 12].map(cell).into();
        let named = |w: &World| -> Vec<_> {
            let all = w.parts().expect("a part").cells_as_they_are(&asked);
            all.iter().map(|c| (c.cell.c[0], c.hash != Hash::ZERO, c.sure)).collect()
        };
        assert_eq!(named(&w), [(2, true, true), (9, false, true), (12, false, true)]);
        let mut here = Here::only_from(-4);
        let known = |state| Known { state, within: false };
        [2, 12].into_iter().for_each(|c| here.set(cell(c), known(CellState::Whole { since: Frame(0) })));
        here.set(cell(9), known(CellState::Coming));
        w.set_here(here);
        assert_eq!(named(&w), [(2, true, true), (9, false, false), (12, false, true)]);
    }

    /// Nor of one in which an older copy, or nothing, only stands in, since nobody could give the place. Where somebody is, that is how it goes on, and they are sure of it. Red with a stand-in as sure as any.
    #[test]
    fn nobody_is_sure_of_a_place_that_something_stands_in_for() {
        let mut w = row(4);
        stand(&mut w, 1.0, 33.0);
        let asked: BTreeSet<CellKey> = [2, 9].map(cell).into();
        assert_eq!([2, 9].map(|c| w.presences().runs([cell(c)])), [true, false], "it tests nothing");
        let mut here = Here::only_from(-4);
        let started = Known { state: CellState::Started { since: Frame(0) }, within: false };
        asked.iter().for_each(|c| here.set(*c, started));
        w.set_here(here);
        let all = w.parts().expect("a part").cells_as_they_are(&asked);
        assert_eq!(all.iter().map(|c| (c.cell.c[0], c.sure)).collect::<Vec<_>>(), [(2, true), (9, false)]);
    }

    /// How long the first question takes on the simulation's thread, each thing in a cell of its own, and one in a world where one changed.
    /// `cargo test --release -p pe-world how_long_a_list_takes -- --ignored --nocapture`
    #[test]
    #[ignore = "a measurement"]
    fn how_long_a_list_takes() {
        for n in [1_000, 4_000] {
            let mut w = row(n);
            stand(&mut w, 16.0, 48.0);
            let before = w.parts().expect("a part");
            w.insert(oid(5), Transform::at(pos(4.0 * 32.0 + 17.0))).expect("moved");
            let now = w.parts().expect("a part");
            for (what, than) in [("all", None), ("one", Some(&before as &dyn Part))] {
                let mut ms: Vec<f64> = (0..51)
                    .map(|_| {
                        let t = std::time::Instant::now();
                        assert!(!std::hint::black_box(now.changed(than)).is_empty());
                        t.elapsed().as_secs_f64() * 1e3
                    })
                    .collect();
                ms.sort_by(f64::total_cmp);
                println!("LIST {n} things, {what}: median {:.3} ms, worst {:.3} ms", ms[25], ms[50]);
            }
        }
    }

    /// Somebody linked to a cell far from them shares it with whoever is there, misses it until they have it, and nobody has it
    /// for them who hasn't got it. Red with their range alone.
    #[test]
    fn a_cell_somebody_is_linked_to_is_shared() {
        let mut w = row(20);
        stand(&mut w, 1.0, 10.0 * 32.0 + 1.0);
        assert_eq!(cells(&both(&w, &[])), [] as [i128; 0]);
        w.present.at.link(ME, &[cell(9)], Frame(2), 60).expect("a cell");
        assert_eq!(cells(&both(&w, &[])), [9]);
        assert_eq!(cells(&both(&w, &[Lack { cell: cell(9), within: false }])), [] as [i128; 0]);
        let parts = w.parts().expect("a part");
        assert!(parts.shares(&ME, &YOU, &cell(9), &[]) && !parts.shares(&ME, &YOU, &cell(10), &[]));
        let there = |x, within| Lack { cell: cell(x), within };
        assert!(parts.has_all(&ME, &YOU, &there(9, false)) && !parts.has_all(&ME, &YOU, &there(10, false)));
        let around = Lack { cell: CellKey { level: -3, c: [2, 0, 0] }, within: true };
        assert!(parts.has_all(&YOU, &ME, &around), "it is there itself");
        assert!(!parts.has_all(&ME, &YOU, &around), "one cell of it alone");
        // From 64 m on everything is here, and of the smaller cells what is in its range.
        let mut here = Here::only_from(-4);
        let known = Known { state: CellState::Whole { since: Frame(0) }, within: true };
        let range = w.present.at.range(&ME).expect("signed").clone();
        range.cells(-5).for_each(|c| here.set(c, known));
        w.set_here(here.clone());
        assert_eq!(w.parts().expect("a part").lacks(&ME), [there(9, false)]);
        here.set(cell(9), known);
        w.set_here(here);
        assert!(w.parts().expect("a part").lacks(&ME).is_empty());
    }

    /// What isn't here is named with every smaller cell in it, unless something smaller in it is here; what is a guess, alone.
    /// Red with `within` always set.
    #[test]
    fn it_names_the_places_that_it_misses() {
        let mut w = row(20);
        stand(&mut w, 10.0 * 32.0 + 1.0, 13.0 * 32.0 + 1.0);
        let lacks = |w: &World| w.parts().expect("a part").lacks(&ME);
        assert!(lacks(&w).is_empty());
        // From 64 m on everything is here, and of the cells of 32 m all but two.
        let mut here = Here::only_from(-4);
        let known = Known { state: CellState::Whole { since: Frame(0) }, within: true };
        let range = w.present.at.range(&ME).expect("signed").clone();
        range.cells(-5).filter(|c| ![cell(9), cell(12)].contains(c)).for_each(|c| here.set(c, known));
        w.set_here(here.clone());
        assert_eq!(lacks(&w), [9, 12].map(|x| Lack { cell: cell(x), within: true }));
        // One of the smaller cells in range is here, in a range that has those too.
        let mut t = Trail::new(60, Frame(0), Presences::default());
        t.add(Frame(0), 0, Event::Reach { reach: Reach::NEAR, members: vec![ME] });
        let centres = Centres::of(pos(10.0 * 32.0 + 1.0), -6).expect("a place");
        t.add(Frame(1), 1, Event::Signed { who: ME, centres, jumps: false });
        w.present.at = t.at(Frame(1));
        // The second half of cell 9.
        let small = CellKey { level: -6, c: [19, 0, 0] };
        here.set(small, known);
        w.set_here(here);
        let named = lacks(&w);
        assert!(named.contains(&Lack { cell: cell(9), within: false }), "{named:?}");
        assert!(named.contains(&Lack { cell: cell(12), within: true }), "{named:?}");
        assert!(!named.iter().any(|l| l.covers(&Lack { cell: small, within: false })), "{named:?}");

        // A guess: the box in cell 10, and the cell.
        let mut w = row(20);
        stand(&mut w, 10.0 * 32.0 + 1.0, 13.0 * 32.0 + 1.0);
        w.mark_open([oid(11)], Frame(3));
        let parts = w.parts().expect("a part");
        assert_eq!(parts.lacks(&ME), [Lack { cell: cell(10), within: false }]);
        assert!(parts.lacks(&YOU).is_empty(), "it isn't in their range");
        assert_eq!(parts.open(), [(oid(11), Some(cell(10)))]);
        assert!(!parts.knows(&ME, oid(11)) && parts.knows(&ME, oid(12)));
        // It went from there, and nobody has said where to. Red with only its place asked about.
        assert!(w.has_surely(&ME, oid(12)));
        w.are_astray([(oid(12), None)], Frame(4));
        assert!(!w.has_surely(&ME, oid(12)) && !w.parts().expect("a part").knows(&ME, oid(12)));

        // Boxes 14 and 15 lie in cells 13 and 14, where nobody is, and box 17 where `YOU` is. `ME` hears of all that comes to where nobody is, but only since they came.
        // The home was played before, and the marks of cells count all steps there have been.
        let with = |f: u64, stands: u64| {
            let mut w = row(20);
            w.set_steps_before(50_000);
            w.stands_from(&[cell(13)], 50_000 + stands);
            // `ME` came at frame 1, and walked from ten cells farther on.
            let mut t = Trail::new(60, Frame(0), Presences::default());
            t.add(Frame(0), 0, Event::Reach { reach: Reach::NEAR, members: vec![YOU] });
            for (at, who, x) in [(1, ME, 20), (1, YOU, 17), (4, ME, 10)] {
                let centres = Centres::of(pos(f64::from(x) * 32.0 + 1.0), -5).expect("a place");
                t.add(Frame(at), at, Event::Signed { who, centres, jumps: false });
            }
            w.present.at = t.at(Frame(4));
            let mut here = Here::only_from(-4);
            let known = Known { state: CellState::Whole { since: Frame(f) }, within: false };
            (0..20).for_each(|x| here.set(cell(x), known));
            w.set_here(here);
            let since = w.presences().range(&ME).expect("signed").told_since();
            (since, w.parts().expect("a part"))
        };
        let since = with(0, 0).0;
        let knows = |f: u64, n: u128| with(f, 0).1.knows(&ME, oid(n));
        assert!(!with(4, 5).1.knows(&ME, oid(14)) && with(5, 5).1.knows(&ME, oid(14)), "somebody was in it until then");
        assert!([13, 14, 15].iter().all(|n| knows(since.0, *n)), "in range, and where nobody is");
        assert!(since.0 > 0 && !knows(since.0 - 1, 14) && knows(since.0 - 1, 13), "an older copy counts only in range");
        assert!(!knows(since.0, 17), "nobody tells them what somebody else does there");

        // Of what went only a trace is left after a while: it is known to be gone, in a part as well. Red with only whole marks counted.
        let trace = crate::stones::Trace { by: crate::GENESIS.entry, frame: Frame(3), ends: Frame(9_000), cell: None };
        Arc::make_mut(&mut w.tombstones).leave(oid(98), trace);
        w.set_here(Here::only_from(-4));
        // Also if it was gone from its place before that, and nobody had said where to.
        w.are_astray([(oid(98), None)], Frame(2));
        let parts = w.parts().expect("a part");
        assert!(parts.knows(&ME, oid(98)) && !parts.knows(&ME, oid(99)));
    }

    /// What [`Part::lacks`] says, by one look for each cell in range: what is stated is signed, so it has to be this to the bit.
    fn lacks_cell_by_cell(p: &Parts, me: &MemberKey) -> Vec<Lack> {
        let Some(Has { range, links }) = p.has(me) else { return Vec::new() };
        let has = |c: &CellKey| range.holds(c) || links.contains(c);
        let one = |cell: &CellKey| Lack { cell: *cell, within: false };
        let mut lacks: Vec<Lack> = p.open.cells.keys().filter(|c| has(c)).map(one).collect();
        lacks.extend(links.iter().filter(|c| !p.here.has(c)).map(one));
        let mut partly = BTreeSet::new();
        for level in range.floor()..p.here.all_from().expect("a part") {
            for cell in range.cells(level) {
                let (here, below) = (p.here.has(&cell), partly.contains(&cell));
                if here || below {
                    partly.insert(CellKey { level: level + 1, c: cell.c.map(|c| c >> 1) });
                }
                if !here {
                    lacks.push(Lack { cell, within: !below });
                }
            }
        }
        outermost(lacks)
    }

    /// In any map, for any range up to the widest, with guesses and links, a statement names the same places as one look for each cell
    /// does, also after a change in place, after a step and once more without either. Red with the kept answer given for another range or
    /// for the map from before a change, and with a cube named whole though something in it is here.
    #[test]
    fn a_statement_lacks_what_each_cell_by_itself_says() {
        use crate::here::levels::tests::{change, random, some, walks};
        let (mut named, mut partly, mut alone) = (0, 0, 0);
        for seed in 0..90u64 {
            let cells = [1, 2, 3, 4, 8][if seed < 84 { seed as usize % 4 } else { 4 }];
            let mut next = random(seed + 1);
            let range = walks(&mut next, cells, -5);
            let mut w = row(1);
            stand(&mut w, 0.0, 0.0);
            let mut parts = w.parts().expect("a part");
            parts.here = some(&mut next, &range);
            let mut around = range;
            for _ in 0..6 {
                match next(3) {
                    0 => change(&mut next, &mut parts.here, &around),
                    1 => around = walks(&mut next, cells, -5),
                    _ => {}
                }
                let any = |next: &mut dyn FnMut(u64) -> u64| {
                    let c: [i128; 3] = std::array::from_fn(|_| i128::from(next(12)) - 6);
                    CellKey { level: -5 + next(3) as i32, c }
                };
                let mut t = Trail::new(60, Frame(0), Presences::default());
                t.add(Frame(0), 0, Event::Reach { reach: Reach::Cells(cells), members: vec![ME] });
                let centres = around.centres().expect("somewhere").clone();
                t.add(Frame(1), 1, Event::Signed { who: ME, centres, jumps: false });
                let links: BTreeSet<CellKey> = (0..next(4)).map(|_| any(&mut next)).collect();
                t.add(Frame(2), 2, Event::Linked { who: ME, cells: links.into_iter().collect() });
                parts.presences = t.at(Frame(2));
                let open = Arc::make_mut(&mut parts.open);
                open.cells = (0..next(4)).map(|_| (any(&mut next), Frame(1))).collect();
                let lacks = parts.lacks(&ME);
                assert_eq!(lacks, lacks_cell_by_cell(&parts, &ME), "seed {seed}, {cells} cells");
                named += lacks.len();
                partly += lacks.iter().filter(|l| !l.within).count();
                alone += parts.presences.links(&ME).count();
            }
        }
        assert!(named > 5_000 && partly > 500 && alone > 300, "{named}, {partly}, {alone}");
    }

    /// (Isolation Invariance) What two share costs what is in both their ranges, not what the world holds.
    #[test]
    fn it_costs_what_is_shared() {
        let looked = [40, 4_000].map(|n| {
            let mut w = row(n);
            stand(&mut w, 10.0 * 32.0 + 1.0, 13.0 * 32.0 + 1.0);
            w.root_hash(pe_seams::DomainId(0));
            let (from, looked) = (cubes_hashed(), crate::places::looked());
            let parts = w.parts().expect("a part");
            assert_eq!((cubes_hashed(), crate::places::looked()), (from, looked), "nothing is worked out again");
            let [me, you] = [ME, YOU].map(|m| parts.presences.range(&m).expect("signed").clone());
            let count = std::cell::Cell::new(0);
            let meets = |cube: &CellKey| {
                count.set(count.get() + 1);
                me.meets(cube) && you.meets(cube)
            };
            Cubes::each_in(parts.cells.cells.as_ref(), &meets, &|c| me.holds(c) && you.holds(c), &mut Vec::new());
            count.get()
        });
        // A row a hundred times as long has seven more levels to walk down, with eight cubes at most looked at on each.
        assert!(looked[1] <= looked[0] + 7 * 8, "{looked:?}");
    }

    /// Every table goes with its objects or is common to all. A new one has to say which.
    #[test]
    fn every_table_is_compared() {
        for t in (0..table::COUNT as u8).filter(|t| !table::UNUSED.contains(t)) {
            let by_object = matches!(super::super::TABLE_SIDES[t as usize], super::super::TableSide::Object(_));
            let ways = [by_object && t != table::FIELD_MODES, COMMON.contains(&t)];
            assert_eq!(ways.iter().filter(|w| **w).count(), 1, "table {t}: {ways:?}");
        }
    }

    #[test]
    fn what_is_common_changes_with_rights_and_settings_alone() {
        let mut w = row(3);
        let before = w.common_hash();
        w.insert(oid(2), Transform::at(pos(5.0))).expect("moved");
        assert_eq!(w.common_hash(), before);
        w.set_agree_settings(b"other");
        assert_ne!(w.common_hash(), before);
        let settings = w.common_hash();
        std::sync::Arc::make_mut(&mut w.members).insert(ME, pe_seams::ROLE_ADMIN);
        assert_ne!(w.common_hash(), settings);
    }
}
