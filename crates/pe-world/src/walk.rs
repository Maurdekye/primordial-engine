//! (Regions, step 3c; world-model.md 3.5a) A player's part of the world while they walk: what of it is missing or may be old, and
//! what of a cube this machine can give. The words are pe-seams' ([`pe_seams::presence::walking`]).

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use pe_core::commit::Hasher;
use pe_core::coords::{CellKey, MAX_LEVEL, MIN_LEVEL};
use pe_core::{Hash, ObjectId};
use pe_seams::Frame;
use pe_seams::cubes::{EVERYTHING, octant_of};
use pe_seams::presence::walking::{CellAsk, MayBeOld, Sees, Zone};
use pe_seams::presence::{Centres, ORDINARY, Reach};

use crate::here::{CellState, Here, Known};
use crate::open::CellHash;
use crate::tree::Filled;
use crate::world::World;

/// Whether what is here of a cell, whole since that frame, is as everybody has it.
type IsSure<'a> = dyn Fn(&CellKey, Frame) -> bool + 'a;

/// Every cell of this level and the larger ones is here in every part: cells of 32 km, for things of half a kilometre and more.
/// There are few of those, and mostly nothing moves them.
pub const ALL_FROM: i32 = 5;

/// So many cubes at most are looked into for what may be old in them ([`World::old_places`]): of whatever is left after that, all counts as old. For each player who is somewhere it
/// is about a thousand. If everybody was everywhere once, it would be all the empty space there is.
const MOST_LOOKED_INTO: usize = 4_096;

/// An empty cube of this level, 128 m wide, or a smaller one is named whole if anything in it may be old. Else each player would bring a few hundred more on every smaller level: 28,000
/// were named when a third player came in (case 27).
const EMPTY_AS_ONE: i32 = ORDINARY + 2;

/// A look for what is lacking goes into so many cubes at most ([`World::lacks`]), and names whatever is left after that whole. The widest range there is has some 40,000 cells around it. Without this a
/// look that nothing else ends would go on for good: a cube that may have something old in it is gone into, down to the smallest there are.
const MOST_SEEN: usize = 1 << 18;

/// The eight cubes in `c`.
fn eight(c: &CellKey) -> impl Iterator<Item = CellKey> + use<> {
    let (level, c) = (c.level - 1, c.c);
    (0..8i128).map(move |n| CellKey { level, c: [2 * c[0] + (n & 1), 2 * c[1] + (n >> 1 & 1), 2 * c[2] + (n >> 2)] })
}

/// Whether `inner` is `outer` or lies in it.
fn lies_in(inner: &CellKey, outer: &CellKey) -> bool {
    let up = outer.level - inner.level;
    up >= 0 && (0..3).all(|a| inner.c[a] >> up == outer.c[a])
}

/// The frame from which on a cell here is known to be right.
pub fn since(k: &Known) -> Option<Frame> {
    match k.state {
        CellState::Whole { since } | CellState::Started { since } => Some(since),
        CellState::Coming => None,
    }
}

/// Whether `ask` speaks of `cell`: it is the one asked for, or lies in it and in the zone.
fn asks_for(ask: &CellAsk, zone: &Zone, cell: &CellKey) -> bool {
    *cell == ask.cell || ask.within && lies_in(cell, &ask.cell) && zone.holds(cell)
}

/// The hash over what lies in the cells that `ask` speaks of, from a tree whose cells `each` lists by what [`World::cells_that_hold`]
/// asks for: the same for whoever has the same there, whatever else they have.
pub(crate) fn hash_of(
    ask: &CellAsk,
    zone: &Zone,
    each: impl FnOnce(&dyn Fn(&CellKey) -> bool, &dyn Fn(&CellKey) -> bool) -> Vec<(CellKey, Hash)>,
) -> Hash {
    let cube = ask.cell;
    // Down to the cube, and in it wherever the zone reaches. Everything lies in the cube above the largest cells.
    let meets =
        |c: &CellKey| c.level > MAX_LEVEL || lies_in(&cube, c) || ask.within && lies_in(c, &cube) && zone.meets(c);
    let mut h = Hasher::new("pe.walk.cells.v1");
    for (c, hash) in each(&meets, &|c| asks_for(ask, zone, c)) {
        h.write(&c.level.to_le_bytes());
        c.c.iter().for_each(|v| {
            h.write(&v.to_le_bytes());
        });
        h.write_hash(&hash);
    }
    h.finish()
}

/// The hash of a question about a cell in which nothing lies and from which nothing went: it is the same for each of them ([`CellsNow::hash_alone`]).
pub fn hash_of_nothing() -> Hash {
    let nowhere = Zone { centres: Centres::of(pe_core::Pos::ORIGIN, ORDINARY).expect("a place"), cells: 0 };
    hash_of(&CellAsk { cell: EVERYTHING, within: false, have: None }, &nowhere, |_, _| Vec::new())
}

impl Here {
    /// The map of a machine that had the whole world until `since` and has a part from now on: each of `tops`, cubes one level
    /// below [`ALL_FROM`], is here with all in it, and so are those at most `beside` from it: this machine knows that nothing lies
    /// there. Without them whatever comes near such a border would look into a place that isn't here. And whoever walks asks for all
    /// cubes as far around them as anybody keeps: if nobody knew of one that it is empty, nobody could say so. All the space there is farther out is noted too,
    /// in one piece: somebody may go there, or be everywhere, and whoever has the whole domain knows that nothing lies there.
    pub fn of_whole(tops: impl IntoIterator<Item = CellKey>, beside: u32, since: Frame) -> Here {
        let mut here = Here::only_from(ALL_FROM);
        let n = i128::from(beside);
        let around = |c: CellKey| {
            let one = move |a: usize| c.c[a] - n..=c.c[a] + n;
            one(0).flat_map(move |x| one(1).flat_map(move |y| one(2).map(move |z| CellKey { c: [x, y, z], ..c })))
        };
        let cubes: BTreeSet<CellKey> = tops.into_iter().flat_map(around).collect();
        for &c in &cubes {
            here.set(c, Known { state: CellState::Whole { since }, within: true });
        }
        let end = 1i128 << (MAX_LEVEL - (ALL_FROM - 1));
        here.with_beyond([-end; 3], [end - 1; 3], since)
    }
}

impl World {
    /// Every cell that holds anything. It costs all there is: for what is done once, as when somebody comes back.
    pub fn all_that_hold(&self) -> Vec<CellKey> {
        self.cells_that_hold(&|_| true, &|_| true).into_iter().map(|(c, _)| c).collect()
    }

    /// The cubes one level below [`ALL_FROM`] in which anything lies.
    pub fn top_cubes(&self) -> BTreeSet<CellKey> {
        let small = |c: &CellKey| c.level < ALL_FROM;
        let up = |c: CellKey| CellKey { level: ALL_FROM - 1, c: c.c.map(|v| v >> (ALL_FROM - 1 - c.level)) };
        self.cells_that_hold(&|_| true, &small).into_iter().map(|(c, _)| up(c)).collect()
    }

    /// The map's entries, and of the cubes that are here without one ([`Here::with_beyond`]) those in which something lies or lay: a
    /// player went there and built, or something was thrown that far. With `empty` also those that somebody present has in range,
    /// though there is nothing in them: that it is empty is known, too. For whoever goes through all that is here. It costs the
    /// entries, the largest cells and what lies in those cubes, not what else there is.
    pub fn known_cells(&self, empty: bool) -> Vec<(CellKey, Known)> {
        let here = self.here();
        let mut out: Vec<(CellKey, Known)> = here.entries().collect();
        if !here.has_beyond() {
            return out;
        }
        let up = |c: &CellKey| CellKey { level: ALL_FROM - 1, c: c.c.map(|v| v >> (ALL_FROM - 1 - c.level)) };
        let beyond = |c: &CellKey| c.level < ALL_FROM && here.is_beyond(&up(c));
        let held = self.cells_that_hold(&|c| c.level >= ALL_FROM || beyond(c), &beyond);
        let mut cubes: BTreeSet<CellKey> = held.iter().map(|(c, _)| up(c)).collect();
        let presences = self.presences();
        if let (true, Reach::Cells(cells)) = (empty, presences.reach()) {
            let zones = presences.ranges().filter_map(|(_, r)| Some(Zone { centres: r.centres()?.clone(), cells }));
            cubes.extend(zones.flat_map(|z| z.on(ALL_FROM - 1)).filter(|c| here.is_beyond(c)));
        }
        out.extend(cubes.iter().filter_map(|c| Some((*c, here.known(c)?))));
        out
    }

    /// What `sees` wants that isn't here or may be old, the largest cubes first: at most `most`. A cube in the zone is named
    /// once, with all in it.
    ///
    /// Where others were before everything here was right ([`World::everything_right_as_of`]) is in here: no place is asked for because of it, and nobody
    /// goes through it. Most places are from when this player began, and all that somebody beside them walked since then took up to half a second a look.
    pub fn lacks(&self, sees: &dyn Sees, most: usize) -> Vec<CellAsk> {
        let mut out = Vec::new();
        let Some(from) = self.here().all_from() else { return out };
        let least = self.everything_right_as_of();
        let mut left = MOST_SEEN;
        for c in self.may_lack(sees, from - 1, least) {
            self.lacks_in(&c, sees, (least, most), &mut left, &mut out);
        }
        for &(c, _) in sees.alone().iter().filter(|(c, _)| c.level < from) {
            let since = self.here().known(&c).as_ref().and_then(since);
            let right = since.is_some_and(|s| !sees.doubts(&c, s.max(least)));
            let ask = CellAsk { cell: c, within: false, have: None };
            if !right && !sees.comes_by_itself(&ask) && out.iter().all(|a| a.cell != c) {
                out.push(ask);
            }
        }
        out.sort_by_key(|a| std::cmp::Reverse(a.cell.level));
        out
    }

    /// The cubes of the zone on `level`, the largest that isn't always here, of which something may be lacking, in order. A wide range has
    /// thousands of them. Mostly each is here with all in it, all of them are right as of one frame, and nobody was near since: that is
    /// asked for 64 of them at once, then for 8, and only of the rest one by one.
    fn may_lack(&self, sees: &dyn Sees, level: i32, least: Frame) -> Vec<CellKey> {
        let mut out = Vec::new();
        let zone = sees.zone();
        self.here().each_level(
            level,
            |level| zone.span(level),
            |cubes| {
                let right = |(cube, since): &(CellKey, Option<Frame>)| {
                    since.is_some_and(|s| !sees.doubts_in(cube, s.max(least)))
                };
                let large: BTreeSet<CellKey> = cubes.alike(2).into_iter().filter(right).map(|(c, _)| c).collect();
                let half = |c: &CellKey| CellKey { level: c.level + 1, c: c.c.map(|x| x >> 1) };
                let small = cubes.alike(1).into_iter().filter(|c| !large.contains(&half(&c.0)) && !right(c));
                out.extend(small.flat_map(|(c, _)| eight(&c)).filter(|c| cubes.has(c)));
            },
        );
        out.sort_unstable();
        out
    }

    /// `least`: everything here is right as of that frame.
    /// `left`: into how many more cubes this look may go.
    fn lacks_in(
        &self,
        c: &CellKey,
        sees: &dyn Sees,
        (least, most): (Frame, usize),
        left: &mut usize,
        out: &mut Vec<CellAsk>,
    ) {
        if out.len() >= most || !sees.wants(c) {
            return;
        }
        let Some(rest) = left.checked_sub(1) else {
            sees.too_many(c);
            out.push(CellAsk { cell: *c, within: sees.zone().holds(c), have: None });
            return;
        };
        *left = rest;
        let known = self.here().known(c);
        let right = known.as_ref().and_then(since).map(|s| s.max(least)).filter(|s| !sees.doubts(c, *s));
        match (known, right) {
            // One entry for all in it, and nobody was anywhere in it since.
            (Some(k), Some(s)) if k.within && !sees.doubts_in(c, s) => return,
            (_, Some(_)) => {}
            _ => {
                // One outside the zone is asked for alone, and what is in it once that is here: there may be any number of cells.
                let near = sees.zone().holds(c);
                let apart = near && sees.apart(c);
                let ask = CellAsk { cell: *c, within: near && !apart, have: None };
                if !sees.comes_by_itself(&ask) {
                    out.push(ask);
                }
                if !apart {
                    return;
                }
            }
        }
        if c.level > MIN_LEVEL {
            eight(c).for_each(|c| self.lacks_in(&c, sees, (least, most), left, out));
        }
    }

    /// The cells of which something is a guess ([`World::open`]), or in which such a thing lies. As many as there are guesses.
    pub fn guessed_cells(&self) -> BTreeSet<CellKey> {
        let places = self.places();
        self.open().cells.keys().copied().chain(self.open().things.keys().filter_map(|x| places.cell(*x))).collect()
    }

    /// All that lies in any cell, and what is left of whatever went from one.
    pub fn all_placed(&self) -> BTreeSet<ObjectId> {
        let all = [(EVERYTHING, true)];
        self.things_in(&all).into_iter().chain(self.gone_in(&all)).collect()
    }

    /// The cells here in which something may be another by now than it is here, is a guess, or isn't where it is here ([`World::is_astray`]): each by itself
    /// or, with `true`, with all that is smaller in it, and with the frame up to which it was right. That is before `at`, or 0 if nobody knows. All others are right as of `at`. For whoever is given all of
    /// this world ([`pe_seams::presence::walking::Walks::give_all`]).
    ///
    /// It costs the map's entries and the cells it names, not what lies in them, and it looks into [`MOST_LOOKED_INTO`] cubes at most.
    pub fn old_places(&self, at: Frame, old: MayBeOld<'_>) -> Vec<(CellKey, bool, Frame)> {
        let places = self.places();
        let mut guessed = self.guessed_cells();
        guessed.extend(self.not_as_their_places().filter_map(|x| places.cell(x)));
        let asks = self.has_others();
        let mut above = BTreeSet::new();
        for c in &guessed {
            let up =
                (1..ALL_FROM.saturating_sub(c.level)).map(|n| CellKey { level: c.level + n, c: c.c.map(|v| v >> n) });
            above.extend(up);
        }
        let before = |f: Frame| Frame(f.0.min(at.0.saturating_sub(1)));
        // What was old as this machine began stays so until it comes anew, and what a round has brought up to date is right as of that.
        let began = self.holds_all().unwrap_or(Frame(0)).max(old.before);
        let filled = self.cubes();
        let mut out = Vec::new();
        // The largest first, so that whatever is left in the end is as small as it can be.
        let mut left: BTreeMap<CellKey, Known> = self.known_cells(true).into_iter().collect();
        let mut looked_into = 0;
        while let Some((c, known)) = left.pop_last() {
            let Some(s) = since(&known).map(|s| self.right_from(&c, s)).filter(|s| *s >= began) else {
                // On its way, or old already where this machine got it from: then all of it is.
                out.push((c, known.within, since(&known).map_or(Frame(0), before)));
                continue;
            };
            // In a cube there may be a place that somebody still owes a word on, though the cube itself isn't one. Whoever hasn't been near it doesn't count, whatever they owe.
            let asked = s.min(self.right_in(&c, since(&known).unwrap_or(s)));
            if known.within && asked < began {
                // It was old already where this machine got it from, and somebody still owes a word, mostly as they have just come in. Of frames from before its start this
                // machine only knows that everything was old then: to ask about each cube in it would get that for all of them, down to the smallest. So it may name
                // more than is old, until that word is in.
                out.push((c, true, before(asked)));
                continue;
            }
            let in_it = known.within && (above.contains(&c) || (old.cube)(&c, asked));
            let is_one = || c.level <= EMPTY_AS_ONE && filled.count_in(&c, 1) == 0;
            if in_it && (c.level <= old.floor.max(MIN_LEVEL) || looked_into >= MOST_LOOKED_INTO || is_one()) {
                out.push((c, true, before(asked)));
                continue;
            }
            if guessed.contains(&c) || (old.cell)(&c, s) || asks && self.is_old(&c) {
                out.push((c, false, before(s)));
            }
            if in_it {
                looked_into += 1;
                left.extend(eight(&c).map(|c| (c, known)));
            }
        }
        if looked_into >= MOST_LOOKED_INTO {
            (old.cut)(out.len(), self.everything_right_as_of());
        }
        for (c, within, f) in &out {
            (old.named)(*c, *within, *f, guessed.contains(c) || *within && above.contains(c));
        }
        out.sort_unstable();
        out
    }

    /// What is here of any number of cells and cubes, and what they hold.
    pub fn cells_now(&self) -> CellsNow<'_> {
        CellsNow { world: self, filled: Cow::Owned(self.cubes()) }
    }

    /// The same looked up already, by [`Self::cells_to_keep`] of this very world.
    pub fn cells_kept<'a>(&'a self, kept: &'a CellsKept) -> CellsNow<'a> {
        CellsNow { world: self, filled: Cow::Borrowed(&kept.0) }
    }

    /// For whoever keeps a world as it is and is asked about it again and again. All worlds of a machine share the trees that were looked at last, so each look compares this world
    /// with whichever that was, and checks some entries: a millisecond or more, for as little as one cell.
    pub fn cells_to_keep(&self) -> CellsKept {
        CellsKept(self.cubes())
    }
}

/// The cells of a world as they are now ([`World::cells_now`]): looked up once, for as many questions as there are.
pub struct CellsNow<'a> {
    world: &'a World,
    filled: Cow<'a, Filled>,
}

/// [`World::cells_to_keep`].
pub struct CellsKept(Filled);

impl CellsNow<'_> {
    /// The hash over what lies in the cells that `ask` speaks of ([`pe_seams::Part::asked`]).
    pub fn hash_asked(&self, ask: &CellAsk, zone: &Zone) -> Hash {
        hash_of(ask, zone, |meets, holds| self.filled.that_hold(meets, holds))
    }

    /// What a statement says of `cell` by itself.
    pub fn hash_alone(&self, cell: &CellKey) -> Hash {
        let nowhere = Zone { centres: Centres::of(pe_core::Pos::ORIGIN, ORDINARY).expect("a place"), cells: 0 };
        self.hash_asked(&CellAsk { cell: *cell, within: false, have: None }, &nowhere)
    }

    /// Whether nothing lies in this very cell, nor the mark of anything that went from it. Also `true` of a cell that isn't here at all.
    pub fn is_empty(&self, cell: &CellKey) -> bool {
        self.filled.hash_of(cell).is_none()
    }

    /// The cells that hold anything and for which `holds`. It costs the cubes that `meets` lets through, which it has to for every
    /// cube around such a cell ([`pe_seams::Cubes::each_in`]).
    pub fn cells_for(&self, meets: &dyn Fn(&CellKey) -> bool, holds: &dyn Fn(&CellKey) -> bool) -> Vec<CellKey> {
        self.filled.that_hold(meets, holds).into_iter().map(|(c, _)| c).collect()
    }

    /// How many cells in `cube` hold anything, counted up to `most`.
    pub fn cells_held_in(&self, cube: &CellKey, most: usize) -> usize {
        self.filled.count_in(cube, most)
    }

    /// [`World::cell_hash`].
    pub fn hash(&self, cell: &CellKey) -> CellHash {
        if self.world.here().has(cell) { self.hash_sent(cell) } else { CellHash::NotHere }
    }

    /// The same of a world that somebody sent, which has the map of whoever read it: a place that is still on its way there is here in this one ([`World::from_records`]).
    pub fn hash_sent(&self, cell: &CellKey) -> CellHash {
        if let Some(&since) = self.world.open().cells.get(cell) {
            return CellHash::Open(since);
        }
        self.filled.hash_of(cell).map_or(CellHash::Empty, CellHash::Is)
    }

    /// [`World::things_in`].
    pub fn things_in(&self, cells: &[(CellKey, bool)]) -> BTreeSet<ObjectId> {
        self.filled.things_in(cells)
    }

    /// [`World::gone_in`].
    pub fn gone_in(&self, cells: &[(CellKey, bool)]) -> BTreeSet<ObjectId> {
        self.filled.gone_in(cells)
    }

    /// What lies in this very cell, and what went from it: [`World::things_in`] and [`World::gone_in`].
    pub fn named_in(&self, cell: &CellKey) -> BTreeSet<ObjectId> {
        self.filled.named_in(cell)
    }

    /// Whether nothing here lies in `cube` on any smaller level.
    pub fn nothing_smaller(&self, cube: &CellKey) -> bool {
        self.filled.nothing_smaller(cube)
    }

    /// The cells that `ask` speaks of as this machine has them, those with nothing smaller in them each for all in it. `None`
    /// if one of them is missing, a guess, or not `sure` to be right still.
    pub fn asked(&self, ask: &CellAsk, zone: &Zone, sure: &IsSure<'_>) -> Option<Vec<(CellKey, Known)>> {
        let mut out = Vec::new();
        self.asked_in(&ask.cell, ask, zone, (sure, false), &mut out).then_some(out)
    }

    /// The same with those that are a guess, for whoever stores them.
    pub fn asked_to_store(&self, ask: &CellAsk, zone: &Zone, sure: &IsSure<'_>) -> Option<Vec<(CellKey, Known)>> {
        let mut out = Vec::new();
        self.asked_in(&ask.cell, ask, zone, (sure, true), &mut out).then_some(out)
    }

    /// Of a cube of a size that is here on every machine it names none of the cubes between it and the largest that may be missing: there are some 60 levels of them, and with a wide zone thousands on
    /// each. Whoever asks for such a cube only compares ([`Self::answers`] would miss them).
    fn asked_in(
        &self,
        c: &CellKey,
        ask: &CellAsk,
        zone: &Zone,
        (sure, guesses): (&IsSure<'_>, bool),
        out: &mut Vec<(CellKey, Known)>,
    ) -> bool {
        let known = match self.world.here().all_from() {
            Some(from) if c.level < from => self.world.here().known(c),
            // Everything of that size is here, on every machine.
            all => Some(Known { state: CellState::Whole { since: self.world.store().frame() }, within: all.is_none() }),
        };
        let Some(known) = known.filter(|k| since(k).is_some_and(|s| sure(c, s))) else { return false };
        if !guesses && self.world.open().cells.contains_key(c) {
            return false;
        }
        let within = known.within && self.nothing_smaller(c);
        out.push((*c, Known { within, ..known }));
        if within || !ask.within || c.level == MIN_LEVEL {
            return true;
        }
        if let Some(from) = self.world.here().all_from().filter(|from| c.level >= *from) {
            let below = match zone.is_all() {
                // It says nothing of the space around it, so it can't say that nothing is there.
                true if !self.world.here().has_beyond() => return false,
                true => self.known_below(c, from),
                false => zone.on(from - 1).into_iter().filter(|b| octant_of(c, b).is_some()).collect(),
            };
            return below.iter().all(|c| self.asked_in(c, ask, zone, (sure, guesses), out));
        }
        eight(c).filter(|c| zone.holds(c)).all(|c| self.asked_in(&c, ask, zone, (sure, guesses), out))
    }

    /// The cubes in `cube`, one level below that from which on every cell is here, that the map has anything of or in which something lies. For a question about all there is: a cube of light-years has
    /// no end of others in it, and whoever has the whole domain knows that nothing lies there ([`Here::of_whole`]).
    fn known_below(&self, cube: &CellKey, from: i32) -> BTreeSet<CellKey> {
        let up = |c: CellKey| CellKey { level: from - 1, c: c.c.map(|v| v >> (from - 1 - c.level).min(127)) };
        let lies_in = |c: &CellKey| octant_of(cube, c).is_some();
        let meets = |c: &CellKey| c == cube || lies_in(c) || octant_of(c, cube).is_some();
        let held = self.filled.that_hold(&meets, &|c| c.level < from && lies_in(c));
        let entries = self.world.here().entries().map(|(c, _)| c).filter(|c| c.level < from);
        held.into_iter().map(|(c, _)| c).chain(entries).map(up).filter(lies_in).collect()
    }

    /// Whether `cells`, which came with this world, are the ones that `ask` speaks of: each of them, and none twice over with a
    /// cube that is said to hold nothing smaller and does. Those it found go to `seen`.
    pub fn answers(
        &self,
        ask: &CellAsk,
        zone: &Zone,
        cells: &BTreeMap<CellKey, Known>,
        seen: &mut BTreeSet<CellKey>,
    ) -> bool {
        self.answers_in(&ask.cell, ask, zone, cells, seen)
    }

    fn answers_in(
        &self,
        c: &CellKey,
        ask: &CellAsk,
        zone: &Zone,
        cells: &BTreeMap<CellKey, Known>,
        seen: &mut BTreeSet<CellKey>,
    ) -> bool {
        let Some(k) = cells.get(c) else { return false };
        seen.insert(*c);
        if k.within {
            return self.nothing_smaller(c);
        }
        !ask.within
            || c.level == MIN_LEVEL
            || eight(c).filter(|c| zone.holds(c)).all(|c| self.answers_in(&c, ask, zone, cells, seen))
    }
}

#[cfg(test)]
mod tests {
    use pe_core::MemberKey;
    use pe_core::coords::{Offset, Pos};
    use pe_seams::presence::walking::MOST_ZONE;
    use pe_seams::presence::{Centres, ORDINARY};
    use pe_sim::Transform;

    use std::sync::Arc;

    use super::*;
    use crate::{BlobStore, GENESIS};

    const ME: MemberKey = MemberKey([1; 32]);

    fn pos(x: f64) -> Pos {
        Pos::ORIGIN.checked_add(Offset([x, 1.0, 1.0])).expect("in range")
    }

    /// `n` ordinary boxes in a row, one in each cell of 32 m, from the first on.
    fn row(n: u128) -> World {
        let mut w = World::new(1, BlobStore::default());
        w.register_folders();
        for id in 1..=n {
            let id = pe_core::ObjectId::from_u128(id);
            w.create(id, None, ME, GENESIS).expect("made");
            w.insert(id, Transform::at(pos(id.to_u128() as f64 * 32.0 - 16.0))).expect("placed");
        }
        w
    }

    /// A player at `x` who wants `n` cells on every side, on this level and the three below it.
    struct Walker {
        zone: Zone,
        /// Cells that somebody else was in, all along.
        others: Vec<CellKey>,
        apart: Vec<CellKey>,
        /// What comes by itself.
        own: Vec<CellKey>,
    }

    impl Walker {
        fn at(x: f64, n: u32) -> Walker {
            let centres = Centres::of(pos(x), ORDINARY - 3).expect("a place");
            Walker { zone: Zone { centres, cells: n }, others: Vec::new(), apart: Vec::new(), own: Vec::new() }
        }
    }

    impl Sees for Walker {
        fn wants(&self, cell: &CellKey) -> bool {
            self.zone.holds(cell)
        }
        fn zone(&self) -> &Zone {
            &self.zone
        }
        fn doubts(&self, cell: &CellKey, _: Frame) -> bool {
            self.others.contains(cell)
        }
        fn doubts_in(&self, cube: &CellKey, _: Frame) -> bool {
            self.others.iter().any(|c| lies_in(c, cube))
        }
        fn apart(&self, cube: &CellKey) -> bool {
            self.apart.contains(cube)
        }
        fn comes_by_itself(&self, ask: &CellAsk) -> bool {
            self.own.contains(&ask.cell)
        }
    }

    fn cell(x: i128) -> CellKey {
        CellKey { level: ORDINARY, c: [x, 0, 0] }
    }

    fn sure(_: &CellKey, _: Frame) -> bool {
        true
    }

    /// `w`, of which only the cells are here that `walker` has when they stand there.
    fn part(w: &World, walker: &Walker) -> World {
        let mut p = w.clone();
        let mut here = Here::only_from(ALL_FROM);
        for top in walker.zone.on(ALL_FROM - 1) {
            let ask = CellAsk { cell: top, within: true, have: None };
            for (c, known) in w.cells_now().asked(&ask, &walker.zone, &sure).expect("all of it is there") {
                here.set(c, known);
            }
        }
        p.set_here(here);
        p
    }

    /// A machine with everything gives it to somebody who starts: a place in which somebody else has been since, a smaller one in it, one that is a guess, and one that is on
    /// its way are named, each with a frame from before, and so is one with a thing in it that is somewhere else by now, and nothing else. In a map made from that
    /// these are old and all others right as of the start. Red with a guess left out, with such a thing's place left out, with the smaller cells of a cube not looked at, and with a frame as late as the start.
    #[test]
    fn whoever_is_given_everything_hears_what_is_old_in_it() {
        const AT: Frame = Frame(100);
        let mut w = row(40);
        let mut here = Here::of_whole(w.top_cubes(), 1, Frame(7));
        here.set(cell(9), Known { state: CellState::Coming, within: false });
        here.set(cell(11), Known { state: CellState::Whole { since: Frame(100) }, within: false });
        w.set_here(here);
        w.open_cells([cell(5)].into(), Frame(20));
        w.are_astray([(ObjectId::from_u128(8), None)], Frame(60));
        assert_eq!(w.places().cell(ObjectId::from_u128(8)), Some(cell(7)));
        let small = CellKey { level: ORDINARY - 2, c: [3 * 4, 0, 0] };
        assert!(lies_in(&small, &cell(3)));
        let others = [cell(3), small, cell(11)];
        let guesses = std::cell::RefCell::new(BTreeMap::new());
        let named = |c: CellKey, _: bool, _: Frame, guess: bool| _ = guesses.borrow_mut().insert(c, guess);
        let old = |of: &World, before: Frame| {
            let is = |c: &CellKey, _: Frame| others.contains(c);
            let are_in = |c: &CellKey, _: Frame| others.iter().any(|o| lies_in(o, c));
            of.old_places(
                AT,
                MayBeOld { cell: &is, cube: &are_in, before, floor: ORDINARY - 2, cut: &|_, _| (), named: &named },
            )
        };
        let found = old(&w, Frame(0));
        let has = |c: CellKey| found.iter().find(|(is, ..)| *is == c).map(|(_, within, f)| (*within, f.0));
        assert_eq!(
            [cell(3), cell(5), cell(9), cell(11)].map(has),
            [(false, 7), (false, 7), (false, 0), (false, 99)].map(Some)
        );
        // Whoever hears of them is told which of them hold a guess, or something that is gone from there. Red with either left out.
        let is_guess = |c: CellKey| guesses.borrow().get(&c).copied();
        assert_eq!(
            [cell(3), cell(5), cell(7), cell(9), cell(11)].map(is_guess),
            [false, true, true, false, false].map(Some)
        );
        assert_eq!(guesses.borrow().len(), found.len());
        let around = CellKey { level: small.level + 1, c: small.c.map(|v| v >> 1) };
        assert_eq!(has(around), Some((true, 7)), "nothing lies there, so it is named with all in it");
        assert_eq!(has(cell(7)), Some((false, 7)), "nobody knows where that is");
        assert_eq!(found.len(), 6, "{found:?}");

        let mut there = Here::of_whole(w.top_cubes(), 1, AT);
        found.iter().for_each(|&(c, within, since)| there.set(c, Known { state: CellState::Whole { since }, within }));
        let is_old = |c: CellKey| there.known(&c).as_ref().and_then(since).expect("everything is here") < AT;
        assert_eq!([2, 3, 4, 5, 6, 9, 11].map(|x| is_old(cell(x))), [false, true, false, true, false, true, true]);
        assert!(is_old(small) && !is_old(CellKey { c: [3 * 4 + 2, 0, 0], ..small }));

        // Somebody who began themselves with a world in which something was old gives that on as old, without a look at each of its cells.
        w.hold_all(Frame(50));
        let mut here = Here::of_whole(w.top_cubes(), 1, Frame(50));
        here.set(CellKey { level: 2, c: [0; 3] }, Known { state: CellState::Whole { since: Frame(30) }, within: true });
        w.set_here(here);
        w.close_cells(&[(cell(5), false)].into());
        let found = old(&w, Frame(0));
        assert!(found.contains(&(CellKey { level: 2, c: [0; 3] }, true, Frame(30))) && found.len() < 20, "{found:?}");
    }

    /// Somebody owes a word as of `0`, and everybody else's are in.
    struct Owes(Frame);

    impl crate::stage_part::Others for Owes {
        fn thing(&self, _: ObjectId) -> bool {
            false
        }
        fn runs_elsewhere(&self, _: ObjectId) -> bool {
            false
        }
        fn followed_since(&self, _: ObjectId, _: Frame) -> bool {
            true
        }
        fn place(&self, _: &CellKey) -> bool {
            false
        }
        fn around(&self, _: Pos, _: f32) -> bool {
            false
        }
        fn owed(&self, _: Frame, _: &std::collections::BTreeMap<MemberKey, Frame>) -> Option<Frame> {
            Some(self.0)
        }
    }

    /// Whether `cell` counts as old by what is named.
    fn is_named(found: &[(CellKey, bool, Frame)], cell: &CellKey) -> bool {
        found.iter().any(|(c, within, _)| c == cell || *within && lies_in(cell, c))
    }

    /// Whoever got the whole domain as of frame 50 gives it to the next one, while somebody owes a word: one from long before, since they are gone, or none has come yet, since they have
    /// just come in. Of a frame from before its start a machine's trail says "old" wherever it is asked. A cube that was old already when it came is named once, as a whole, and nothing
    /// else is. Red with each cube in it asked about by itself: all of empty space was named, down to the smallest places, and a game's memory ran full (batch 416, three players).
    #[test]
    fn a_word_from_before_the_start_makes_old_only_what_was_old_then() {
        for word in [20, 0] {
            let mut w = row(40);
            w.hold_all(Frame(50));
            w.all_right_as_of(Frame(90));
            w.set_others(Some(Arc::new(Owes(Frame(word)))));
            let was_old = CellKey { level: 2, c: [0; 3] };
            let mut here = Here::of_whole(w.top_cubes(), 1, Frame(50));
            here.set(was_old, Known { state: CellState::Whole { since: Frame(30) }, within: true });
            w.set_here(here);
            let asked = std::cell::Cell::new(0);
            let by_trail = |_: &CellKey, since: Frame| {
                asked.set(asked.get() + 1);
                assert!(asked.get() < 10_000, "it never ends");
                since < Frame(50)
            };
            let cut = |_: usize, _: Frame| panic!("nothing is cut here");
            let old = MayBeOld {
                cell: &by_trail,
                cube: &by_trail,
                before: Frame(50),
                floor: ORDINARY - 2,
                cut: &cut,
                named: &|_, _, _, _| (),
            };
            let found = w.old_places(Frame(100), old);
            assert_eq!(found, [(was_old, true, Frame(30))], "{word}");
            // The cube is 128 of these wide.
            assert!(is_named(&found, &cell(3)) && !is_named(&found, &cell(128)), "it tests nothing");
        }
    }

    /// Somebody owes a word from long ago, and has been in one place only since. Another one, whose word is in, was in another place before that. Only the first is named: a word that is
    /// missing makes nothing old where whoever owes it wasn't. Red with the oldest word there is asked about everywhere.
    #[test]
    fn a_missing_word_makes_old_only_where_that_player_was() {
        /// The word as of 60 is owed, by somebody who was in that cell.
        struct Was(CellKey);
        impl crate::stage_part::Others for Was {
            fn thing(&self, _: ObjectId) -> bool {
                false
            }
            fn runs_elsewhere(&self, _: ObjectId) -> bool {
                false
            }
            fn followed_since(&self, _: ObjectId, _: Frame) -> bool {
                true
            }
            fn place(&self, _: &CellKey) -> bool {
                false
            }
            fn around(&self, _: Pos, _: f32) -> bool {
                false
            }
            fn right(&self, cell: &CellKey, since: Frame, all: Frame, _: &BTreeMap<MemberKey, Frame>) -> Frame {
                if *cell == self.0 { since.max(Frame(60)) } else { since.max(all) }
            }
            fn owed(&self, _: Frame, _: &BTreeMap<MemberKey, Frame>) -> Option<Frame> {
                Some(Frame(60))
            }
            fn owed_in(&self, cube: &CellKey, since: Frame, _: Frame, _: &BTreeMap<MemberKey, Frame>) -> Option<Frame> {
                lies_in(&self.0, cube).then_some(since.max(Frame(60)))
            }
        }
        let mut w = row(40);
        w.hold_all(Frame(50));
        w.all_right_as_of(Frame(90));
        w.set_here(Here::of_whole(w.top_cubes(), 1, Frame(50)));
        w.set_others(Some(Arc::new(Was(cell(30)))));
        // One was in the first of these up to frame 80, the other in the second and is there still.
        let was = |c: &CellKey, since: Frame, in_it: bool| {
            let is = |x: i128| if in_it { lies_in(&cell(x), c) } else { cell(x) == *c };
            since < Frame(80) && is(9) || is(30)
        };
        let (is, are_in) = (|c: &CellKey, f: Frame| was(c, f, false), |c: &CellKey, f: Frame| was(c, f, true));
        let looked = std::cell::Cell::new(0);
        let counts = |c: &CellKey, f: Frame| {
            looked.set(looked.get() + usize::from(lies_in(&cell(9), c) && !lies_in(&cell(30), c) && are_in(c, f)));
            are_in(c, f)
        };
        let cut = |_: usize, _: Frame| panic!("nothing is cut here");
        let old = MayBeOld {
            cell: &is,
            cube: &counts,
            before: Frame(50),
            floor: ORDINARY,
            cut: &cut,
            named: &|_, _, _, _| (),
        };
        let found = w.old_places(Frame(100), old);
        assert!(is_named(&found, &cell(30)) && !is_named(&found, &cell(9)), "{found:?}");
        assert_eq!(looked.get(), 0, "nobody owes anything there");
    }

    /// Three others stand in a row of boxes, each in a few cells on every level down to the smallest that players have. The bound isn't reached, all that lies near them is named,
    /// and it stays a few thousand places. Red with empty cubes looked into, however small.
    #[test]
    fn whoever_stands_somewhere_makes_a_few_thousand_places_old() {
        let mut w = row(40);
        w.set_here(Here::of_whole(w.top_cubes(), 1, Frame(7)));
        let floor = ORDINARY - 6;
        let there = [160.0, 640.0, 1_100.0].map(|x| Centres::of(pos(x), floor).expect("a place"));
        let near = |c: &CellKey| {
            let by = |at: CellKey| (0..3).all(|i| (at.c[i] - c.c[i]).abs() <= 3);
            there.iter().any(|t| t.at(c.level).is_some_and(by))
        };
        let is = |c: &CellKey, _: Frame| near(c);
        let cut = |named: usize, _: Frame| panic!("cut at {named}");
        let old = MayBeOld { cell: &is, cube: &is, before: Frame(0), floor, cut: &cut, named: &|_, _, _, _| () };
        let found = w.old_places(Frame(100), old);
        assert!((0..40).filter(|x| near(&cell(*x))).all(|x| is_named(&found, &cell(x))));
        println!("{} places are named", found.len());
        assert!(found.len() < 6_000, "{}", found.len());
    }

    /// Several were there as the range came into force, and until each has signed where they are, everybody counts as everywhere: then anything anywhere may be old. It ends all the
    /// same, everything old is among what is named, and nothing much larger than the rest is: the newcomer stands somewhere, too. It is said once, for the log. Red with
    /// no bound, and with whatever comes last looked into first.
    #[test]
    fn where_everything_may_be_old_it_ends_all_the_same() {
        let mut w = row(40);
        w.set_here(Here::of_whole(w.top_cubes(), 1, Frame(7)));
        let (asked, cuts) = (std::cell::Cell::new(0), std::cell::Cell::new(0));
        let always = |_: &CellKey, _: Frame| {
            asked.set(asked.get() + 1);
            assert!(asked.get() < 200_000, "it never ends");
            true
        };
        let cut = |_: usize, _: Frame| cuts.set(cuts.get() + 1);
        let old = MayBeOld {
            cell: &always,
            cube: &always,
            before: Frame(0),
            floor: ORDINARY - 2,
            cut: &cut,
            named: &|_, _, _, _| (),
        };
        let found = w.old_places(Frame(100), old);
        assert_eq!(cuts.get(), 1);
        assert!((0..40).all(|x| is_named(&found, &cell(x))));
        let whole = || found.iter().filter(|(_, within, _)| *within).map(|(c, ..)| c.level);
        let (least, most) = (whole().min().expect("some"), whole().max().expect("some"));
        assert!(most - least <= 1, "from level {least} to {most}");
    }

    /// Everything here lies on one side of a border between the largest cubes. Whoever had it all knows that there's nothing on the other
    /// side. Red where only cubes with something in them are listed.
    #[test]
    fn whoever_had_the_whole_world_knows_what_is_empty() {
        let w = row(40);
        let here = Here::of_whole(w.top_cubes(), 1, Frame(7));
        let at = |x: f64| Pos::ORIGIN.checked_add(Offset([x; 3])).expect("in range");
        assert!(!w.top_cubes().contains(&CellKey { level: ALL_FROM - 1, c: [-1; 3] }), "nothing lies there");
        assert!(here.around(at(-3.0), at(3.0)).is_here());
        // However far: somebody may be everywhere.
        let wide = pe_core::coords::cell_size(ALL_FROM - 1).expect("a level");
        for far in [40_000.0, f64::from(MOST_ZONE + 2) * wide, 1.0e12] {
            assert!(here.around(at(-far), at(1.0 - far)).is_here(), "{far} m off");
        }
    }

    /// And they can say of every cube that somebody who walks there asks for that it is empty. Red with only the next cubes listed.
    #[test]
    fn whoever_had_the_whole_world_can_give_what_is_empty() {
        let mut w = row(40);
        let walker = Walker::at(320.0, 2);
        w.set_here(Here::of_whole(w.top_cubes(), 2, Frame(7)));
        assert_eq!(w.lacks(&walker, 1_000), []);
        let ask = |cell| CellAsk { cell, within: true, have: None };
        assert!(
            walker
                .zone
                .on(ALL_FROM - 1)
                .into_iter()
                .all(|c| w.cells_now().asked(&ask(c), &walker.zone, &sure).is_some())
        );
    }

    /// Somebody who walks asks after a good hundred cubes with thousands of cells in them, a few times a second. Red with the tree brought
    /// up to date for each cell.
    #[test]
    fn the_tree_is_looked_up_once_for_all_questions() {
        let mut w = row(40);
        let walker = Walker::at(320.0, 2);
        w.set_here(Here::of_whole(w.top_cubes(), 2, Frame(7)));
        let before = crate::tree::taken();
        let now = w.cells_now();
        let of =
            |cell| now.asked(&CellAsk { cell, within: true, have: None }, &walker.zone, &sure).expect("it is here");
        let cells: usize = walker.zone.on(ALL_FROM - 1).into_iter().map(|c| of(c).len()).sum();
        assert!(cells > 100, "{cells}");
        assert_eq!(crate::tree::taken() - before, 1);
    }

    /// What lies far from everything, in a cube without an entry, is found by whoever goes through all that is here, and so is what lies
    /// near. Red with the entries alone: a player who built out there would lose it without a word when they go on with the others'
    /// part, and it would never go from memory.
    #[test]
    fn what_was_built_far_from_everything_is_among_what_is_here() {
        let mut w = row(4);
        w.set_here(Here::of_whole(w.top_cubes(), 2, Frame(7)));
        let near = w.here().entries().count();
        assert_eq!(
            (w.known_cells(false).len(), w.known_cells(true).len()),
            (near, near),
            "nobody and nothing is out there"
        );
        let far = pe_core::ObjectId::from_u128(100);
        w.create(far, None, ME, GENESIS).expect("made");
        w.insert(far, Transform::at(pos(100_000.0))).expect("placed");
        let cube = CellKey { level: ALL_FROM - 1, c: [6, 0, 0] };
        assert!(w.top_cubes().contains(&cube) && w.here().is_beyond(&cube));
        let known = Known { state: CellState::Whole { since: Frame(7) }, within: true };
        let all = w.known_cells(false);
        assert!(all.len() == near + 1 && all.contains(&(cube, known)), "{} and {near}", all.len());
        // Once it has been let go, it isn't here in any way.
        let mut here = w.here().clone();
        here.forget(cube, true);
        w.set_here(here);
        assert_eq!(w.known_cells(false).len(), near);
    }

    /// What the map of empty cubes costs, by how far it goes: made once, and copied when a kept state shares it and one entry changes.
    #[test]
    #[ignore = "a measurement: run with --release --ignored --nocapture"]
    fn what_the_empty_cubes_cost() {
        let w = row(40);
        // As at two cells today, and with an entry for each cube as far as any range asks.
        for beside in [4, MOST_ZONE] {
            let time = |mut f: Box<dyn FnMut()>| {
                let mut all: Vec<f64> = (0..50)
                    .map(|_| {
                        let t = std::time::Instant::now();
                        f();
                        t.elapsed().as_secs_f64() * 1e3
                    })
                    .collect();
                all.sort_by(f64::total_cmp);
                (all[25], all[49])
            };
            let tops = w.top_cubes();
            let here = Here::of_whole(tops.clone(), beside, Frame(7));
            let n = here.entries().count();
            let made =
                time(Box::new(move || drop(std::hint::black_box(Here::of_whole(tops.clone(), beside, Frame(7))))));
            let (kept, k) = (here.clone(), here.known(&cell(3)).expect("here"));
            let changed = time(Box::new(move || {
                let mut h = kept.clone();
                h.set(cell(3), Known { within: false, ..k });
                std::hint::black_box(h);
            }));
            println!(
                "{beside} beside: {n} cubes, made in {made:.3?} ms, copied for one change in {changed:.3?} ms (middle, most)"
            );
        }
    }

    /// Whoever has a whole world and lets go of a part lacks nothing where they stand. Two cells further on they lack the cells that
    /// are new there and nothing else: one question for each cube, with all in it.
    #[test]
    fn a_step_further_the_new_cells_are_lacking_and_no_others() {
        let w = row(40);
        assert!(w.lacks(&Walker::at(320.0, 2), 1_000).is_empty(), "it is all here");
        let stands = Walker::at(10.0 * 32.0 + 1.0, 2);
        let p = part(&w, &stands);
        assert_eq!(p.lacks(&stands, 1_000), []);
        let goes = Walker::at(11.0 * 32.0 + 1.0, 2);
        let lacks = p.lacks(&goes, 1_000);
        assert!(!lacks.is_empty() && lacks.iter().all(|a| a.within && goes.zone.holds(&a.cell)), "{lacks:?}");
        assert!(lacks.iter().any(|a| lies_in(&cell(13), &a.cell)), "{lacks:?}");
        assert!(lacks.iter().all(|a| !lies_in(&cell(10), &a.cell)), "{lacks:?}");
        assert_eq!(p.lacks(&goes, 3).len(), 3);
        // Once they are here nothing is lacking.
        let mut here = p.here().clone();
        for a in &lacks {
            w.cells_now().asked(a, &goes.zone, &sure).expect("whole").into_iter().for_each(|(c, k)| here.set(c, k));
        }
        let mut q = p.clone();
        q.set_here(here);
        assert_eq!(q.lacks(&goes, 1_000), []);
    }

    /// What comes from this machine itself isn't named, and doesn't count among the most that are: behind any number of those the one that
    /// somebody else has is found. Red with them taken out of what was found: then nothing seems to be lacking (@engine-architect).
    #[test]
    fn what_comes_by_itself_hides_nothing_that_is_lacking() {
        let w = row(40);
        let p = part(&w, &Walker::at(10.0 * 32.0 + 1.0, 2));
        let mut goes = Walker::at(11.0 * 32.0 + 1.0, 2);
        // Each cell by itself.
        let all = loop {
            let all = p.lacks(&goes, 100_000);
            let whole: Vec<CellKey> = all.iter().filter(|a| a.within).map(|a| a.cell).collect();
            if whole.is_empty() {
                break all;
            }
            goes.apart.extend(whole);
        };
        let most = all.len() / 2;
        let found = p.lacks(&goes, most);
        // One step further that is only the row of cubes at the edge.
        assert!(most > 1 && found.len() == most, "{} of {}", found.len(), all.len());
        let hidden = *all.iter().find(|a| !found.contains(a)).expect("one that a look doesn't get to");
        goes.own = all.iter().map(|a| a.cell).filter(|c| *c != hidden.cell).collect();
        assert_eq!(p.lacks(&goes, most), [hidden]);
    }

    /// (The games without a limit of batch 1437) Every cell is wanted, and each cube may have something old in it, though none of them is old by itself. Whatever wants that, a look ends, says so, and
    /// leaves nothing out: what it didn't go into is named whole. Red, for longer than anybody waits, without [`MOST_SEEN`].
    #[test]
    fn a_look_ends_whoever_wants_what() {
        struct Wants(Zone, std::cell::Cell<usize>, std::cell::Cell<usize>);
        impl Sees for Wants {
            fn wants(&self, _: &CellKey) -> bool {
                self.1.set(self.1.get() + 1);
                assert!(self.1.get() < 10 * MOST_SEEN, "it doesn't end");
                true
            }
            fn zone(&self) -> &Zone {
                &self.0
            }
            fn doubts(&self, _: &CellKey, _: Frame) -> bool {
                false
            }
            fn doubts_in(&self, _: &CellKey, _: Frame) -> bool {
                true
            }
            fn apart(&self, _: &CellKey) -> bool {
                false
            }
            fn too_many(&self, _: &CellKey) {
                self.2.set(self.2.get() + 1);
            }
        }
        let mut w = row(40);
        w.set_here(Here::of_whole(w.top_cubes(), 1, Frame(7)));
        let near = Zone { centres: Centres::of(pos(5.0), ORDINARY - 2).expect("a place"), cells: 3 };
        for (zone, any) in [(near, true), (Zone::all(), false)] {
            let sees = Wants(zone, Default::default(), Default::default());
            let lacks = w.lacks(&sees, 64);
            // Somebody without a zone looks for nothing here: all of space comes by the lists.
            assert_eq!((lacks.len(), sees.2.get()), if any { (64, 64) } else { (0, 0) }, "after {}", sees.1.get());
        }
    }

    /// Whatever is asked of everything there is comes to an end: of a world that is here whole and has no map, of one with a map, and of one whose map ends somewhere. It is asked about no more cells
    /// than there are cubes around what lies there and in the map. Red, for longer than anybody waits, with a cube gone into in which there is nothing.
    #[test]
    fn whatever_is_asked_of_everything_ends() {
        let mut whole = row(40);
        let far = pe_core::ObjectId::from_u128(1_000);
        whole.create(far, None, ME, GENESIS).expect("made");
        whole.insert(far, Transform::at(pos(-3.0e9))).expect("placed");
        let mut known = whole.clone();
        known.set_here(Here::of_whole(known.top_cubes(), 1, Frame(7)));
        let mut ends = whole.clone();
        ends.set_here(Here::only_from(ALL_FROM));
        for (what, w) in [("whole", &whole), ("with a map", &known), ("a map that ends", &ends)] {
            assert_eq!(w.here().all_from().is_none(), what == "whole");
            let asked = std::cell::Cell::new(0);
            let count = || {
                asked.set(asked.get() + 1);
                assert!(asked.get() < 100_000, "{what}: it doesn't end");
            };
            let sure = |_: &CellKey, _: Frame| {
                count();
                true
            };
            let now = w.cells_now();
            let largest = (0..8).filter_map(|n| pe_seams::cubes::cube_at(&EVERYTHING, n));
            for cell in largest.chain([EVERYTHING, CellKey { level: ALL_FROM, c: [0; 3] }]) {
                let ask = CellAsk { cell, within: true, have: None };
                let had = now.asked(&ask, &Zone::all(), &sure);
                assert_eq!(now.asked_to_store(&ask, &Zone::all(), &sure), had);
                now.hash_asked(&ask, &Zone::all());
                now.cells_held_in(&cell, usize::MAX);
                let cells: BTreeMap<CellKey, Known> = had.into_iter().flatten().collect();
                now.answers(&ask, &Zone::all(), &cells, &mut BTreeSet::new());
            }
            let old = MayBeOld {
                cell: &|_, _| {
                    count();
                    false
                },
                cube: &|_, _| {
                    count();
                    true
                },
                before: Frame(0),
                floor: ORDINARY,
                cut: &|_, _| (),
                named: &|_, _, _, _| (),
            };
            w.old_places(Frame(9), old);
        }
    }

    /// Asked for many cubes at once, the same is lacking as with each asked for by itself: in any map, wherever somebody was, and
    /// whenever. Red with cubes taken for right that aren't here or are from another frame than those beside them.
    #[test]
    fn what_is_lacking_is_the_same_asked_for_many_at_once() {
        use crate::here::levels::tests::{random, some, walks};
        /// Somebody was in these cells until that frame.
        struct Was(Walker, Frame);
        impl Sees for Was {
            fn wants(&self, cell: &CellKey) -> bool {
                self.0.wants(cell)
            }
            fn zone(&self) -> &Zone {
                self.0.zone()
            }
            fn doubts(&self, cell: &CellKey, since: Frame) -> bool {
                since < self.1 && self.0.doubts(cell, since)
            }
            fn doubts_in(&self, cube: &CellKey, since: Frame) -> bool {
                since < self.1 && self.0.doubts_in(cube, since)
            }
            fn apart(&self, cube: &CellKey) -> bool {
                self.0.apart(cube)
            }
        }
        let (mut lacking, mut spared, mut all) = (0, 0, 0);
        for seed in 0..80u64 {
            let cells = [1, 2, 4, 8][seed as usize % 4];
            let mut next = random(seed + 1);
            let range = walks(&mut next, cells, ORDINARY);
            let zone = Zone { centres: range.centres().expect("somewhere").clone(), cells: cells + 1 };
            let here = some(&mut next, &range);
            let from = here.all_from().expect("a part");
            let mut near = |n: u64| {
                let one = |next: &mut dyn FnMut(u64) -> u64| {
                    let level = ORDINARY + next((from - ORDINARY) as u64) as i32;
                    let of = zone.on(level);
                    of[next(of.len() as u64) as usize]
                };
                (0..next(n)).map(|_| one(&mut next)).collect::<Vec<_>>()
            };
            let (others, apart) = (near(5), near(3));
            let was = Was(Walker { zone: zone.clone(), others, apart, own: Vec::new() }, Frame(200));
            let mut w = row(1);
            w.set_here(here);
            let mut each = Vec::new();
            zone.on(from - 1)
                .iter()
                .for_each(|c| w.lacks_in(c, &was, (Frame(0), usize::MAX), &mut { usize::MAX }, &mut each));
            each.sort_by_key(|a| std::cmp::Reverse(a.cell.level));
            assert_eq!(w.lacks(&was, usize::MAX), each, "seed {seed}");
            let looked = w.may_lack(&was, from - 1, Frame(0)).len();
            (lacking, spared) = (lacking + each.len(), spared + zone.on(from - 1).len() - looked);
            all += zone.on(from - 1).len();
        }
        assert!(lacking > 1_000 && spared > 1_000, "{lacking}, {spared} of {all}");
    }

    /// Somebody was in a place after this player's copy of it, but before all that they did up to a later frame came in: it is right, isn't asked for, and nobody
    /// is asked about any earlier frame. Once they were there later than that, it is asked for, and so it is if somebody else still owes a word from before.
    /// Red with each place taken as of its own frame, and with what is still owed left out.
    #[test]
    fn what_is_in_by_somebodys_word_is_not_lacking() {
        /// Somebody was in cell 12 until `until`. `asked`: the earliest frame that anything was asked about.
        struct Was {
            walker: Walker,
            until: Frame,
            asked: std::cell::Cell<Frame>,
        }
        impl Was {
            fn is(&self, since: Frame) -> bool {
                self.asked.set(self.asked.get().min(since));
                since < self.until
            }
        }
        impl Sees for Was {
            fn wants(&self, cell: &CellKey) -> bool {
                self.walker.wants(cell)
            }
            fn zone(&self) -> &Zone {
                self.walker.zone()
            }
            fn doubts(&self, cell: &CellKey, since: Frame) -> bool {
                self.is(since) && self.walker.doubts(cell, since)
            }
            fn doubts_in(&self, cube: &CellKey, since: Frame) -> bool {
                self.is(since) && self.walker.doubts_in(cube, since)
            }
            fn apart(&self, cube: &CellKey) -> bool {
                self.walker.apart(cube)
            }
        }
        /// Somebody's word goes only up to that frame, and they were somewhere since.
        struct Owes(Frame);
        impl crate::stage_part::Others for Owes {
            fn thing(&self, _: ObjectId) -> bool {
                false
            }
            fn runs_elsewhere(&self, _: ObjectId) -> bool {
                false
            }
            fn followed_since(&self, _: ObjectId, _: Frame) -> bool {
                true
            }
            fn place(&self, _: &CellKey) -> bool {
                false
            }
            fn around(&self, _: Pos, _: f32) -> bool {
                false
            }
            fn owed(&self, all: Frame, _: &BTreeMap<MemberKey, Frame>) -> Option<Frame> {
                Some(self.0).filter(|f| *f < all)
            }
        }
        let mut w = row(40);
        w.set_here(Here::of_whole(w.top_cubes(), 2, Frame(7)));
        let look = |w: &World, until: u64| {
            let walker = Walker { others: vec![cell(12)], ..Walker::at(320.0, 2) };
            let was = Was { walker, until: Frame(until), asked: std::cell::Cell::new(Frame(u64::MAX)) };
            let lacks = w.lacks(&was, 1_000);
            assert!(lacks.iter().all(|a| a.cell == cell(12) || lies_in(&cell(12), &a.cell)), "{lacks:?}");
            (!lacks.is_empty(), was.asked.get().0)
        };
        assert_eq!(look(&w, 200), (true, 7), "nobody has said anything yet");
        w.all_right_as_of(Frame(199));
        assert_eq!(look(&w, 200), (true, 199));
        w.all_right_as_of(Frame(200));
        assert_eq!(look(&w, 200), (false, 200));
        assert_eq!(look(&w, 201), (true, 200), "they were there again");
        w.set_others(Some(Arc::new(Owes(Frame(150)))));
        assert_eq!(look(&w, 200), (true, 150), "somebody still owes a word");
        assert_eq!(look(&w, 150), (false, 150));
    }

    /// What a player costs their own machine by the width of their range, whatever lies in it: what a statement says is lacking, for the
    /// first time and again, and what a round of walking asks for.
    #[test]
    #[ignore = "a measurement: run with --release --ignored --nocapture"]
    fn what_the_cells_of_a_range_cost() {
        use crate::here::levels::tests::{random, walks};
        let time = |f: &mut dyn FnMut()| {
            let mut all: Vec<f64> = (0..50)
                .map(|_| {
                    let t = std::time::Instant::now();
                    f();
                    t.elapsed().as_secs_f64() * 1e3
                })
                .collect();
            all.sort_by(f64::total_cmp);
            (all[25], all[49])
        };
        let w = row(40);
        for (cells, small) in [(2, false), (4, false), (8, false), (8, true)] {
            let range = walks(&mut random(3), cells, ORDINARY);
            let zone = Zone { centres: range.centres().expect("somewhere").clone(), cells: cells + 1 };
            let mut here = Here::of_whole(w.top_cubes(), 2 + cells, Frame(7));
            if small {
                // Somebody who came in bit by bit has an entry for each cell of the smallest level.
                let known = Known { state: CellState::Whole { since: Frame(8) }, within: true };
                zone.on(ORDINARY).into_iter().for_each(|c| here.set(c, known));
            }
            let mut p = w.clone();
            p.set_here(here.clone());
            let first = time(&mut || {
                // Another map, so that nothing is kept.
                let mut h = here.clone();
                h.rule_out(&[pe_core::ObjectId::from_u128(1)].into(), &BTreeSet::new());
                std::hint::black_box(h.lacks_in(&range));
            });
            let copied = time(&mut || {
                let mut h = here.clone();
                h.rule_out(&[pe_core::ObjectId::from_u128(1)].into(), &BTreeSet::new());
                std::hint::black_box(h);
            });
            let again = time(&mut || drop(std::hint::black_box(here.lacks_in(&range))));
            let walker = Walker { zone: zone.clone(), others: Vec::new(), apart: Vec::new(), own: Vec::new() };
            let round = time(&mut || drop(std::hint::black_box(p.lacks(&walker, 512))));
            let renewed = time(&mut || {
                let mut n = 0;
                here.each_level(
                    ORDINARY,
                    |level| zone.span(level),
                    |l| {
                        let rows = |a: usize| -> Vec<Option<Frame>> {
                            l.along(a).map(|x| range.along_ring(l.level(), a, x)).collect()
                        };
                        n += l.each_since(&std::array::from_fn(rows)).count();
                    },
                );
                std::hint::black_box(n);
            });
            println!(
                "CELLS range {cells}, {} entries: lacks {first:.3?} (of it copying the map {copied:.3?}), again {again:.4?}, a round {round:.3?}, renewing {renewed:.3?} ms (middle, most)",
                here.entries().count()
            );
        }
    }

    /// Where somebody else was meanwhile, what is here is asked for again, also a small cell that one entry of a larger one stood
    /// for. Red if an entry for all in it ends the search.
    #[test]
    fn where_somebody_was_meanwhile_is_asked_for_again() {
        let w = row(40);
        let mut stands = Walker::at(10.0 * 32.0 + 1.0, 2);
        let p = part(&w, &stands);
        let small = CellKey { level: ORDINARY - 2, c: [41, 0, 0] };
        assert!(stands.zone.holds(&small) && p.here().known(&small).is_some_and(|k| k.within));
        stands.others = vec![small, cell(12), cell(30)];
        let asks: Vec<CellKey> = p.lacks(&stands, 1_000).iter().map(|a| a.cell).collect();
        assert_eq!(asks, [cell(12), small], "and not where they aren't");
        // Nobody has all of cell 12, so its cells are asked for one by one: itself alone, as none of the smaller ones is wanted.
        stands.apart = vec![cell(12)];
        stands.others = vec![cell(12)];
        assert_eq!(p.lacks(&stands, 1_000), [CellAsk { cell: cell(12), within: false, have: None }]);
    }

    /// A cell of which something is a guess is given only to whoever stores it, and it is said which that are: also one in which a thing
    /// lies that is a guess. What is missing, or may be old, they don't get either. Red with the guesses given to everybody.
    #[test]
    fn a_guess_is_given_only_to_be_stored() {
        let mut w = row(9);
        w.go_by_cell(true);
        w.mark_open([pe_core::ObjectId::from_u128(3)], Frame(4));
        Arc::make_mut(&mut w.open).cells.insert(cell(5), Frame(4));
        assert_eq!(w.guessed_cells(), [cell(2), cell(5)].into());
        let zone = Walker::at(5.0 * 32.0, 2).zone;
        let ask = |x| CellAsk { cell: cell(x), within: false, have: None };
        let given = |w: &World, x: i128| {
            let now = w.cells_now();
            (now.asked(&ask(x), &zone, &sure).is_some(), now.asked_to_store(&ask(x), &zone, &sure).is_some())
        };
        assert_eq!((given(&w, 4), given(&w, 5)), ((true, true), (false, true)));
        assert!(w.cells_now().asked_to_store(&ask(5), &zone, &|_, _| false).is_none(), "it may be old");
        w.set_here(Here::only_from(-4));
        assert_eq!(given(&w, 4), (false, false), "it isn't here");
    }

    /// Two who are everywhere compare all there is, down from the eight largest cubes: that goes through what is here, and not through all the space there is. Whoever lacks one place in it, or isn't sure of it, says so
    /// of the cube that it lies in, and of no other. Red, for longer than anybody waits, with each of a cube's eight parts gone into.
    #[test]
    fn a_question_about_all_there_is_goes_through_what_is_here() {
        let mut w = row(40);
        let far = pe_core::ObjectId::from_u128(1_000);
        w.create(far, None, ME, GENESIS).expect("made");
        w.insert(far, Transform::at(pos(-3.0e9))).expect("placed");
        let whole = w.clone();
        w.set_here(Here::of_whole(w.top_cubes(), 1, Frame(7)));
        let largest: Vec<CellKey> = (0..8).filter_map(|n| pe_seams::cubes::cube_at(&EVERYTHING, n)).collect();
        let has = |w: &World, sure: &dyn Fn(&CellKey, Frame) -> bool| -> Vec<bool> {
            let now = w.cells_now();
            let of = |cell: &CellKey| now.asked(&CellAsk { cell: *cell, within: true, have: None }, &Zone::all(), sure);
            largest.iter().map(|c| of(c).is_some_and(|all| all.len() < 5_000)).collect()
        };
        assert_eq!(largest.len(), 8);
        assert_eq!((has(&w, &sure), has(&whole, &sure)), (vec![true; 8], vec![true; 8]));
        let lies = w.places().cell(far).expect("a cell");
        let but = |c: &CellKey, _: Frame| *c != lies;
        let one: Vec<bool> = largest.iter().map(|c| octant_of(c, &lies).is_none()).collect();
        assert_eq!((has(&w, &but), one.iter().filter(|is| !**is).count()), (one.clone(), 1), "not sure of it");
        let mut here = w.here().clone();
        here.forget(lies, true);
        w.set_here(here);
        assert_eq!(has(&w, &sure), one, "it isn't here");
        w.set_here(Here::only_from(ALL_FROM));
        assert_eq!(has(&w, &sure), vec![false; 8], "its map says nothing of what is around it");
    }

    /// Of somebody with a range, a cube of light-years costs the zone's cells on one level, and is here if all of those are. Red with each of the levels above them gone through.
    #[test]
    fn a_question_about_a_large_cube_goes_through_the_zone_once() {
        let mut w = row(40);
        w.set_here(Here::of_whole(w.top_cubes(), 1, Frame(7)));
        let zone = Zone { centres: Centres::of(pos(3.0e6), ORDINARY).expect("a place"), cells: 4 };
        let middle = zone.centres.at(ALL_FROM - 1).expect("a level");
        let mut all = (0..8).filter_map(|n| pe_seams::cubes::cube_at(&EVERYTHING, n));
        let largest = all.find(|c| octant_of(c, &middle).is_some()).expect("a cube");
        let near: Vec<CellKey> =
            zone.on(ALL_FROM - 1).into_iter().filter(|c| octant_of(&largest, c).is_some()).collect();
        let has = |w: &World, cell: CellKey| {
            w.cells_now().asked(&CellAsk { cell, within: true, have: None }, &zone, &sure).map(|all| all.len())
        };
        assert!(near.len() > 100, "{}", near.len());
        assert_eq!(has(&w, largest), Some(near.len() + 1));
        let mut here = w.here().clone();
        here.forget(near[3], true);
        w.set_here(here);
        assert_eq!(has(&w, largest), None, "one of them isn't here");
    }

    /// What a giver says of a cube is what the asker finds in what comes, and two who have the same there give the same hash,
    /// whatever else they have. Red with a cell left out, one too many, and one said to hold nothing smaller that does.
    #[test]
    fn an_answer_has_every_cell_that_was_asked_for() {
        let mut w = row(40);
        // A grain beside the box in cell 12, in a small cell of the walker's.
        let grain = pe_core::ObjectId::from_u128(1_000);
        w.create(grain, None, ME, GENESIS).expect("made");
        w.insert(grain, Transform::at(pos(12.0 * 32.0 + 3.0))).expect("placed");
        w.insert(grain, crate::components::SimSize { metres: 1.0 / 16.0 }).expect("sized");
        let small = w.places().cell(grain).expect("a cell");
        assert!(small.level < ORDINARY, "{small:?}");
        let centres = Centres::of(pos(12.0 * 32.0 + 1.0), small.level).expect("a place");
        let zone = Zone { centres, cells: 2 };
        let ask = CellAsk { cell: cell(12), within: true, have: None };
        let cells = w.cells_now().asked(&ask, &zone, &sure).expect("all of it is here");
        let known: BTreeMap<CellKey, Known> = cells.iter().copied().collect();
        assert!(known.contains_key(&small) && !known[&cell(12)].within, "{known:?}");
        let answers = |known: &BTreeMap<CellKey, Known>| {
            let mut seen = BTreeSet::new();
            w.cells_now().answers(&ask, &zone, known, &mut seen) && seen.len() == known.len()
        };
        assert!(answers(&known));
        let mut left_out = known.clone();
        left_out.remove(&small);
        assert!(!answers(&left_out));
        let mut more = known.clone();
        more.insert(cell(13), known[&cell(12)]);
        assert!(!answers(&more));
        let bare = Known { within: true, ..known[&cell(12)] };
        assert!(!answers(&[(cell(12), bare)].into()));

        let hash = w.cells_now().hash_asked(&ask, &zone);
        let mut other = w.clone();
        other.insert(pe_core::ObjectId::from_u128(3), Transform::at(pos(5.0))).expect("moved");
        assert_eq!(other.cells_now().hash_asked(&ask, &zone), hash, "something far away");
        other.insert(grain, Transform::at(pos(12.0 * 32.0 + 3.01))).expect("moved");
        assert_ne!(other.cells_now().hash_asked(&ask, &zone), hash);
        let alone = CellAsk { within: false, ..ask };
        assert_eq!(
            other.cells_now().hash_asked(&alone, &zone),
            w.cells_now().hash_asked(&alone, &zone),
            "it isn't in the cell itself"
        );
        // Somebody who lacks the small one, or isn't sure of it, gives none of it.
        let mut p = w.clone();
        let mut here = Here::only_from(ALL_FROM);
        known.iter().filter(|(c, _)| **c != small).for_each(|(c, k)| here.set(*c, *k));
        p.set_here(here);
        assert!(
            p.cells_now().asked(&ask, &zone, &sure).is_none() && p.cells_now().asked(&alone, &zone, &sure).is_some()
        );
        assert!(w.cells_now().asked(&ask, &zone, &|c, _| *c != small).is_none());
    }
}
