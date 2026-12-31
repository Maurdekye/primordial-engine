//! (Regions, step 3c; replica.md 6.5) What a replica does for a player who walks: it says which cells are missing or may be old,
//! gives others theirs, and takes in what they give, checked ([`Walks`]). Which cells are wanted and whom to ask is the
//! driver's.
//!
//! - **Cells are given as of a frame this machine stated** ([`Replica::part_at`]), with the hash that statement has for them.
//!   Every action from before it is here, so two who are right have the same.
//! - **What comes is hashed anew by whoever gets it,** its bodies' rows from its physics. So a giver can't send one thing and say
//!   another, nor leave anything out of a cell: each one asked for has to be there.
//! - **What comes in as of a stated frame leaves its state as it was stated:** all of it can still be given and asked for but the cells in which
//!   the newcomer changed anything ([`ForOthers::anew`]). Those are given as of the next one.
//! - **A place with nothing in it, or that is as it was, costs no step:** it is written into the maps of the states that are kept.
//!   Only while something here is a guess are the frames stepped again, for that guess may have been this place's.

use pe_core::coords::{CellKey, MIN_LEVEL};
use pe_seams::presence::Presences;
use pe_seams::presence::walking::{
    Came, CellAsk, ForTheDisk, Gave, LinkCounts, Making, MayBeOld, Newly, NotTaken, Says, Sees, Walks, Wanted, Zone,
};
use pe_seams::told::state_hash;
use pe_world::World;
use pe_world::here::{CellState, Known, Sets, covers, lies_in};
use pe_world::walk::{CellsKept, CellsNow};

use super::by_group::groups_of;
use super::cells::{Arrival, ArriveError};
use super::*;
use crate::peworld::PeWorld;

/// `known`, right as of `at`.
pub(super) fn as_of(known: Known, at: Frame) -> Known {
    let state = match known.state {
        CellState::Started { .. } => CellState::Started { since: at },
        _ => CellState::Whole { since: at },
    };
    Known { state, ..known }
}

/// `a`'s world with its bodies' rows and hashes as its physics has them, as a statement hashes them. `None` where they can't be had.
pub(super) fn hashed(a: &Arrival) -> Option<World> {
    let mut w = PeWorld::new(a.world.clone(), DomainId(0));
    let hands = w.hands();
    let (rows, part) = saved_rows(&Keyframe::Grouped(a.image.clone()), &hands)?;
    w.write_physics(&rows, &part);
    Some(w.world().clone())
}

/// Whether `a` is what its giver says and what was asked for.
pub(super) fn check(a: &Arrival, c: &Came<'_>) -> Result<(), &'static str> {
    if a.at != c.at {
        return Err("of another frame");
    }
    let cells: BTreeMap<CellKey, Known> = a.cells.iter().copied().collect();
    if cells.len() != a.cells.len() {
        return Err("a cell twice");
    }
    let w = hashed(a).ok_or("physics that can't be read")?;
    let (now, mut seen) = (w.cells_now(), BTreeSet::new());
    for (ask, says) in c.cells {
        let (Says::Here(hash) | Says::Guess(hash)) = says else { continue };
        if !now.answers(ask, c.zone, &cells, &mut seen) {
            return Err("a cell is left out");
        }
        if now.hash_asked(ask, c.zone) != *hash {
            return Err("another hash");
        }
    }
    if seen.len() != cells.len() {
        return Err("a cell nobody asked for");
    }
    // What lies in none of them came along, and has a hash of its own.
    let named = all_in(&now, a.cells.iter().copied());
    let of = |ids: &mut dyn Iterator<Item = ObjectId>| {
        super::cells::things_of(a.at, Some(&a.world), &Keyframe::Grouped(a.image.clone()), ids)
    };
    let with = of(&mut named.into_iter()).ok_or("a group that isn't whole")?;
    let beside: Vec<ObjectId> = a.ids.iter().copied().filter(|x| !with.ids.contains(x)).collect();
    let rest = match beside.is_empty() {
        true => Hash::ZERO,
        false => {
            let all = of(&mut beside.into_iter()).ok_or("a group that isn't whole")?;
            state_hash(&all.to_bytes().ok_or("physics that can't be read")?)
        }
    };
    if rest == c.rest { Ok(()) } else { Err("something else came along") }
}

/// What a cell's hash covers: the things in `cells`, and the marks of what went from there and since when time stands.
fn all_in(now: &CellsNow<'_>, cells: impl IntoIterator<Item = (CellKey, Known)>) -> BTreeSet<ObjectId> {
    let of: Vec<_> = cells.into_iter().map(|(c, k)| (c, k.within)).collect();
    now.things_in(&of).into_iter().chain(now.gone_in(&of)).collect()
}

/// Whether `cell`, with `within` also all in it that `zone` holds, is among what came. An answer names each cell by itself, and one of them stands
/// for all in it only where that is nothing.
fn has_come(came: &dyn Fn(&CellKey) -> Option<bool>, cell: &CellKey, within: bool, zone: &Zone) -> bool {
    let Some(all) = came(cell) else { return false };
    let smaller = |n: i128| CellKey {
        level: cell.level - 1,
        c: [2 * cell.c[0] + (n & 1), 2 * cell.c[1] + (n >> 1 & 1), 2 * cell.c[2] + (n >> 2)],
    };
    let wanted = || (0..8).map(smaller).filter(|c| zone.holds(c));
    all || !within || cell.level == MIN_LEVEL || wanted().all(|c| has_come(came, &c, true, zone))
}

/// How many stated frames' states are kept for others: a few seconds' worth, so that a question on a slow line still finds the
/// one it names.
pub(crate) const GIVEN: usize = 12;

/// The state of a frame this machine stated its part of, for the cells it gives and asks for.
pub(super) struct ForOthers<S> {
    pub(super) key: Key<S>,
    /// The sum over what else counted up to its frame, that one included ([`super::cells`]).
    came: u64,
    /// The cells in which something is another since then, for it came in only later as of this very frame. The rest is as it was stated: nothing of
    /// it is stepped before the next frame. Whoever walks gets places as of their newest stated frame all the time, and else nobody could be given
    /// anything of it any more, nor could they ask by it (@provenance-eng's trace; @engine-architect, @chunks-reviewer).
    anew: BTreeMap<CellKey, bool>,
    /// Where everything lies in it, and up to when all of it is right ([`World::everything_right_as_of`]), from the first question on: the state itself never changes.
    cells: std::sync::OnceLock<(CellsKept, Frame)>,
}

impl<S> ForOthers<S> {
    pub(super) fn new(key: Key<S>, came: u64) -> ForOthers<S> {
        ForOthers { key, came, anew: BTreeMap::new(), cells: std::sync::OnceLock::new() }
    }

    /// The cells in which something is another since.
    pub(super) fn anew(&self) -> &BTreeMap<CellKey, bool> {
        &self.anew
    }

    /// Whether anything of what `ask` names in `zone` is another since.
    fn is_anew(&self, ask: &CellAsk, zone: &Zone) -> bool {
        let of_zone = |c: &CellKey, all: bool| if all { zone.meets(c) } else { zone.holds(c) };
        let smaller =
            |(c, all): (&CellKey, &bool)| c.level < ask.cell.level && lies_in(c, &ask.cell) && of_zone(c, *all);
        covers(&self.anew, &ask.cell) || ask.within && self.anew.iter().any(smaller)
    }
}

/// What an arrival changes in the state kept for others at its frame: the sum over all from before that frame, and the cells.
type InGiven = (u64, BTreeMap<CellKey, bool>);

/// Fewer bytes than any thing with a body takes in an answer.
const LEAST_BYTES: usize = 200;

/// How much some things add to an answer ([`ReplicaImpl::size_of`]).
enum Size {
    /// Without the largest group of them it is still more than may come.
    TooMuch,
    /// They come with all that touches them. `rest`: about how many of the bytes aren't the largest group's.
    Is { ids: BTreeSet<ObjectId>, bytes: usize, rest: usize },
}

impl<W: WorldModel> ReplicaImpl<W> {
    /// From when on states are kept for what is on its way here ([`Walks::keep_since`]).
    pub(super) fn on_its_way_since(&self) -> Option<Frame> {
        let oldest = self.frame.0.saturating_sub(GIVEN as u64 * self.sig_interval());
        self.cells.on_its_way.iter().copied().filter(|f| f.0 >= oldest).min()
    }

    /// Which cells came in and aren't in the running world yet, since the frames from theirs on are still to be stepped again: also where an older
    /// copy is. For any of those `true` if it came with all in it.
    fn not_in_yet(&self) -> impl Fn(&CellKey) -> Option<bool> + '_ {
        let all_in = self.vector.came() == self.cells.arrivals.came_before(self.frame);
        let here = self.world.part_world().map(World::here);
        move |c| {
            if all_in {
                return None;
            }
            let since = here.and_then(|h| h.known(c)).and_then(|k| match k.state {
                CellState::Whole { since } | CellState::Started { since } => Some(since),
                CellState::Coming => None,
            });
            self.cells.arrivals.came_in(c, |came| since.is_none_or(|since| since < came))
        }
    }

    /// How much `ids` add to an answer as of `at`, whole groups as they go. With `most`, whether all but the largest group is more than that. It costs
    /// what they are, or little if that is far too much. `None` for what can't be given.
    fn size_of(&self, at: Frame, ids: BTreeSet<ObjectId>, most: Option<usize>) -> Option<Size> {
        let (world, image) = self.state_of(at)?;
        let groups = groups_of(image)?;
        // A part counts with its body, and everything that lies in no group by itself.
        let largest = |ids: &BTreeSet<ObjectId>| {
            let mut by: BTreeMap<*const _, usize> = BTreeMap::new();
            let of = ids.iter().filter_map(|x| groups.group_of(super::notes::body_of(world, *x)?));
            of.for_each(|g| *by.entry(Arc::as_ptr(g)).or_default() += 1);
            by.into_values().max().unwrap_or(0)
        };
        let too_much = |rest: usize| most.is_some_and(|most| rest > most);
        if too_much((ids.len() - largest(&ids)).saturating_mul(LEAST_BYTES)) {
            return Some(Size::TooMuch);
        }
        let all = self.things_then(at, ids)?;
        let bytes = all.to_bytes()?.len();
        let rest = bytes * (all.ids.len() - largest(&all.ids)) / all.ids.len().max(1);
        Some(if too_much(rest) { Size::TooMuch } else { Size::Is { ids: all.ids, bytes, rest } })
    }

    /// [`Walks::give`], or, for whoever only stores it, [`Walks::give_to_store`]. `own`: as in [`Walks::give_guesses`].
    fn give_for(
        &self,
        w: &Wanted<'_>,
        sure: &dyn Fn(&CellKey, Frame) -> bool,
        own: &dyn Fn(&CellKey) -> bool,
        to_store: bool,
    ) -> Gave {
        if super::starting::is_common(w) {
            return self.give_common(w);
        }
        let none = |word| Gave { at: w.at, ..Gave::none(w.cells.len(), word) };
        let newest = self.given_frames().next();
        if !self.given_frames().any(|f| f == w.at) {
            return none(if newest.is_none_or(|f| f < w.at) { Says::NotYet } else { Says::NotKept });
        }
        let (Some(state), Some((world, _))) = (self.sig_heads.get(&w.at), self.state_of(w.at)) else {
            return none(Says::NotKept);
        };
        let Some(part) = &state.part else { return none(Says::NotKept) };
        let (mut cells, mut says) = (BTreeMap::new(), Vec::with_capacity(w.cells.len()));
        let guessed = if to_store { world.guessed_cells() } else { BTreeSet::new() };
        // Of a place that both are in, and of which only somebody silent could say more, this is as good as the other one's, or better ([`super::far`]).
        let me = self.cells.arrivals.me().filter(|_| to_store && world.holds_all().is_some());
        let there = world.presences();
        let shared =
            |c: &CellKey| me.is_some_and(|me| [me, w.asker].iter().all(|m| there.has(m, c)) && world.is_unheard(c));
        let (Some(now), Some(least)) = (self.cells_then(w.at), self.right_then(w.at)) else {
            return none(Says::NotKept);
        };
        // What others did in a place before everything here was right is in it ([`World::lacks`]).
        // Of the whole domain the state says it itself, by each player's own word, and by that this machine names what has changed. The least word of anybody would let one who says nothing
        // more hold up what all others did (@chunks-reviewer).
        let by_itself = to_store && world.holds_all().is_some();
        // Whatever a script did that isn't built here is missing in all of it.
        let without = self.without_a_script_from().filter(|from| *from < w.at);
        let sure = &|c: &CellKey, since: Frame| match by_itself {
            true => sure(c, world.right_up_to(c)) && !part.is_old(c) || shared(c) || own(c),
            false => sure(c, since.max(least)) || shared(c) || own(c),
        };
        // What is in the answer already, how much more goes into it, and whether a group is in it that is more than that by itself.
        let limited = !w.only_hashes && w.most > 0;
        let (mut sent, mut room, mut large) = (BTreeSet::new(), w.most, false);
        for ask in w.cells {
            if self.is_anew(w.at, ask, w.zone) {
                // As of the next stated frame.
                says.push(Says::NotYet);
                continue;
            }
            let asked = if to_store { now.asked_to_store(ask, w.zone, sure) } else { now.asked(ask, w.zone, sure) };
            let Some(all) = asked else {
                // It is waking here ([`super::wakes`]).
                let wakes = world.here().known(&ask.cell).is_some_and(|k| !k.state.is_here());
                says.push(if wakes { Says::NotYet } else { Says::NotWhole });
                continue;
            };
            let hash = part.asked(ask, w.zone);
            if ask.have == Some(hash) {
                // Theirs isn't right as of now because it is as it is here.
                says.push(if without.is_some() { Says::NotWhole } else { Says::Same });
                continue;
            }
            // What touches goes together, wherever it lies: a pile over several cells is in the answer once, and counts once.
            let new: BTreeSet<ObjectId> = match limited {
                true => all_in(&now, all.iter().copied()).difference(&sent).copied().collect(),
                false => BTreeSet::new(),
            };
            if !new.is_empty() {
                if room == 0 {
                    says.push(Says::NoRoom);
                    continue;
                }
                // One cell alone can't be asked for in parts: it comes, however much it is.
                let most = ask.within.then_some(if ask.have.is_some() { w.most / 8 } else { w.most });
                let Some(size) = self.size_of(w.at, new, most) else {
                    says.push(Says::NotWhole);
                    continue;
                };
                let Size::Is { ids, bytes, rest } = size else {
                    says.push(Says::TooMuch);
                    continue;
                };
                // A group that is too much by itself comes all the same, one in each answer, and then all of the cells it lies in find room beside it.
                let is_large = bytes - rest > w.most;
                let counts = if is_large { rest } else { bytes };
                if !sent.is_empty() && (counts > room || is_large && large) {
                    room = 0;
                    says.push(Says::NoRoom);
                    continue;
                }
                large |= is_large;
                room = room.saturating_sub(counts);
                sent.extend(ids);
            }
            let is_shared = shared(&ask.cell);
            // As of when it is right says whose counts. What lies in a place with a guess in it this player has only as a copy if they aren't there, so it's as right as that (@chunks-reviewer).
            let is_there = |c: &CellKey| me.is_none_or(|me| there.present(&me, c).is_some());
            let is_copy = |c: &CellKey| is_shared || own(c) || guessed.contains(&ask.cell) && !is_there(c);
            let up_to = without.unwrap_or(w.at);
            let right = |c: &CellKey| if is_copy(c) { world.right_up_to(c).min(up_to) } else { up_to };
            cells.extend(all.into_iter().map(|(c, k)| (c, as_of(k, right(&c)))));
            says.push(match is_shared || guessed.contains(&ask.cell) || without.is_some() {
                true => Says::Guess(hash),
                false => Says::Here(hash),
            });
        }
        let refuse = |mut says: Vec<Says>, word: Says| {
            says.iter_mut().filter(|s| matches!(s, Says::Here(_) | Says::Guess(_))).for_each(|s| *s = word);
            Gave { at: w.at, says, ..Gave::none(0, Says::NotWhole) }
        };
        let refused = |says: Vec<Says>| refuse(says, Says::NotWhole);
        let cells: Vec<(CellKey, Known)> = cells.into_iter().collect();
        let named = all_in(&now, cells.iter().copied());
        let Some(with) = self.things_then(w.at, named.iter().copied()) else { return refused(says) };
        // What else they need from there on, and what they only guess. What lies near them comes with its cell, or has.
        let places = world.places();
        let near = |x: &ObjectId| places.cell(*x).is_some_and(|c| w.zone.holds(&c));
        let range = world.presences().range(&w.asker).cloned().filter(|_| !w.alone);
        let links: Vec<CellKey> = world.presences().links(&w.asker).map(|(c, _)| c).collect();
        let needed = range.and_then(|r| self.needed_beside(&r, &links, w.at)).unwrap_or_default();
        // Where somebody else is by now this machine has only a copy, and that is no better than their guess: it would take the place of what they did there since.
        let is_known = |x: &ObjectId| {
            world.holds_all().is_none()
                || !world.is_astray(*x) && places.cell(*x).is_none_or(|c| !part.is_old(&c) || shared(&c))
        };
        let guessed = w.guessed.iter().copied().filter(|x| world.store().exists(*x) && is_known(x));
        let beside: BTreeSet<ObjectId> =
            needed.into_iter().filter(|x| !near(x)).chain(guessed).filter(|x| !with.ids.contains(x)).collect();
        let mut rest = Hash::ZERO;
        let mut all = with;
        if !beside.is_empty() {
            let along = self.things_then(w.at, beside.iter().copied()).and_then(|a| a.to_bytes());
            let Some(along) = along else { return refused(says) };
            rest = state_hash(&along);
            let Some(both) = self.things_then(w.at, named.into_iter().chain(beside)) else { return refused(says) };
            all = both;
        }
        // A pile may reach into a cell in which something is another by now.
        let anew = self.given.get(&w.at).map(|g| &g.anew).filter(|anew| !anew.is_empty());
        if anew.is_some_and(|anew| all.ids.iter().any(|x| places.cell(*x).is_some_and(|c| covers(anew, &c)))) {
            return refuse(says, Says::NotYet);
        }
        let bytes = match w.only_hashes || cells.is_empty() && all.ids.is_empty() {
            true => Some(Vec::new()),
            false => Arrival { cells, ..all }.to_bytes(),
        };
        let Some(bytes) = bytes else { return refused(says) };
        Gave { at: w.at, says, set: state.digest, rest, bytes }
    }

    /// The frames of which cells can be given, or asked for, the newest first: this machine stated them as they are now, and nothing is lost
    /// before them. None at all while an action from before this world began is missing: every state here is from after that.
    ///
    /// Nor one that the floor hasn't passed yet, though a copy that stepped it all again may have brought its state along ([`Self::keep_for_others`]): the others
    /// give and ask only by what is behind theirs. Whoever asked by a newer one would hear "not yet" from everybody and lose that time.
    pub(super) fn given_frames(&self) -> impl Iterator<Item = Frame> + '_ {
        let lost = if self.lacks_an_action() { Frame(0) } else { self.open_loss().unwrap_or(Frame(u64::MAX)) };
        let same = |(f, ForOthers { key: k, came, .. }): &(&Frame, &ForOthers<W::Saved>)| {
            // What came in at the frame itself is in the state, but not in its own sum. What did so later is in neither.
            if *came != self.cells.arrivals.came_before(f.next()) {
                return false;
            }
            let stated = self.sig_heads.get(*f).filter(|s| s.part.is_some());
            stated.is_some_and(|s| s.vector.as_ref().is_some_and(|v| v.same_history(&k.vector)))
                && self.telling.near(**f).is_some()
        };
        self.given.range(..=lost.min(self.floor_frame())).rev().filter(same).map(|(f, _)| *f)
    }

    pub(super) fn state_of(&self, at: Frame) -> Option<(&World, &Keyframe)> {
        let key = &self.given.get(&at)?.key;
        Some((W::saved_world(&key.world)?, &key.image))
    }

    /// Whether something else came for `cell` as of `at` itself, so that the state kept of that frame doesn't have it; also for a thing that is nowhere, if anything came.
    pub(super) fn came_as_of(&self, at: Frame, cell: Option<CellKey>) -> bool {
        let anew = self.given.get(&at).map(|g| &g.anew).filter(|anew| !anew.is_empty());
        anew.is_some_and(|anew| cell.is_none_or(|c| covers(anew, &c)))
    }

    /// The cells of [`Self::state_of`], looked up once for as long as it is kept.
    fn cells_then(&self, at: Frame) -> Option<CellsNow<'_>> {
        let (world, (cells, _)) = self.looked_up(at)?;
        Some(world.cells_kept(cells))
    }

    /// Up to when everything in that state is right.
    fn right_then(&self, at: Frame) -> Option<Frame> {
        self.looked_up(at).map(|(_, (_, least))| *least)
    }

    fn looked_up(&self, at: Frame) -> Option<(&World, &(CellsKept, Frame))> {
        let g = self.given.get(&at)?;
        let world = W::saved_world(&g.key.world)?;
        Some((world, g.cells.get_or_init(|| (world.cells_to_keep(), world.everything_right_as_of()))))
    }

    /// Whether anything of what `ask` names is another than in the state kept for others of `at`, since it came in as of that frame.
    pub(super) fn is_anew(&self, at: Frame, ask: &CellAsk, zone: &Zone) -> bool {
        self.given.get(&at).is_some_and(|g| g.is_anew(ask, zone))
    }

    /// In which cells of the state kept for others at its frame `a` changes anything. `None` where that state doesn't count any more, or there is none.
    ///
    /// These are its own cells, and all others that something lies in that `a` brings anew or as another, that it takes out, or that
    /// is in a pile with any of it. What is here already and no guess stays as it is, unless `a` takes the place of something or was told.
    pub(super) fn changes_in_given(&self, a: &Arrival) -> Option<InGiven> {
        let sum = |f: Frame| self.cells.arrivals.came_before(f);
        self.given.get(&a.at).filter(|g| g.came == sum(a.at.next()))?;
        let (world, image) = self.state_of(a.at)?;
        let groups = groups_of(image)?;
        let of: Vec<(CellKey, bool)> = a.cells.iter().map(|(c, known)| (*c, known.within)).collect();
        let (here, there) = (world.places(), a.world.places());
        let takes_out = a.replaces || a.woke || a.named.is_some() || a.older.as_ref().is_some_and(|o| !o.is_empty());
        let stays = |x: ObjectId| {
            let moves = a.image.holds(x) && !a.image.has_static(x);
            let is_certain = world.store().exists(x) && !world.open().things.contains_key(&x);
            is_certain && (!takes_out || !moves && world.same_object(&a.world, x))
        };
        let comes: BTreeSet<ObjectId> = a.ids.iter().copied().filter(|x| !stays(*x)).collect();
        let was = comes.iter().copied().filter(|x| world.store().exists(*x));
        let mut goes: BTreeSet<ObjectId> = was.collect();
        if takes_out {
            // By what is looked up of that state already: a place at a time goes in, and as somebody leaves there are dozens.
            let named = goes.iter().copied().chain(self.cells_then(a.at)?.things_in(&of));
            // The ground under them is as it was.
            let with = self.things_then(a.at, named)?.ids.into_iter().filter(|x| groups.group_of(*x).is_some());
            goes.extend(with);
        }
        let was_in = goes.iter().filter_map(|x| here.cell(*x));
        let is_in = comes.iter().filter_map(|x| there.cell(*x));
        let mut cells: BTreeMap<CellKey, bool> = of.iter().copied().collect();
        for c in was_in.chain(is_in) {
            if !covers(&cells, &c) {
                cells.insert(c, false);
            }
        }
        Some((sum(a.at), cells))
    }

    /// Something came in as of `at`: all else in the state kept for others goes on being given ([`ForOthers::anew`]).
    pub(super) fn go_on_giving(&mut self, at: Frame, changes: Option<InGiven>) {
        let Some((before, cells)) = changes else { return };
        // From before it something else counts as well now, so the state is another.
        if self.cells.arrivals.came_before(at) != before {
            return;
        }
        let came = self.cells.arrivals.came_before(at.next());
        let Some(g) = self.given.get_mut(&at) else { return };
        g.came = came;
        for (c, all) in cells {
            *g.anew.entry(c).or_default() |= all;
        }
    }

    /// A copy that stepped it all again takes the live line's place up to `t`: its states of the frames it stated are what others are given. Not those that
    /// something still waits for that it didn't have.
    pub(super) fn keep_for_others(&mut self, t: Frame, stated: Vec<(Frame, W::Saved, Arc<Keyframe>, Vector)>) {
        let waits = [self.rerun_followup, self.steps_again_from()].into_iter().flatten().min();
        let states = stated
            .into_iter()
            .map(|(f, world, image, vector)| (f, Key { world, vector, image, stale: None, set: false }));
        let own = self.ring.get(t).filter(|_| self.sig_heads.get(&t).is_some_and(|s| s.part.is_some()));
        let states: Vec<(Frame, Key<W::Saved>)> = states.chain(own.cloned().map(|key| (t, key))).collect();
        let lost = self.open_loss();
        let whole = |f: Frame| waits.is_none_or(|w| f < w) && lost.is_none_or(|l| f <= l);
        for (f, key) in states.into_iter().filter(|(f, _)| whole(*f)) {
            if key.vector.came() == self.cells.arrivals.came_before(f) {
                self.given.insert(f, ForOthers::new(key, self.cells.arrivals.came_before(f.next())));
            }
        }
        self.trim_given();
    }

    /// The newest frame up to `last` whose state is kept for others.
    pub(super) fn newest_given(&self, last: Frame) -> Option<Frame> {
        self.given.range(..=last).next_back().map(|(f, _)| *f)
    }

    pub(super) fn things_then(&self, at: Frame, named: impl IntoIterator<Item = ObjectId>) -> Option<Arrival> {
        let (world, image) = self.state_of(at)?;
        super::cells::things_of(at, Some(world), image, named)
    }

    /// Whether nothing in `a` is new here: each thing in it is here, is no guess, and as of the same frame is what came, to the bit. What a player needs
    /// from elsewhere comes along with every answer, as with "the same", so mostly it is here already. Taken for new, all frames since would be
    /// stepped again for each such answer. By thing and by each group's bodies, not by the bytes: a body's digest is written into its row only where a root is taken, so two
    /// states of the same frame can differ in it.
    fn is_as_here(&self, a: &Arrival) -> bool {
        if a.replaces {
            return false;
        }
        if a.ids.is_empty() {
            return true;
        }
        // The state kept of that frame never has what came in as of the frame itself, so by that one the same would be new each time. With every answer the same few things came
        // along that are a guess there, and all since was stepped again for each: 150 times in half a minute (case 31).
        if a.cells.is_empty() && self.cells.arrivals.has_just(a) {
            return true;
        }
        let (Some((then, _)), Some(now)) = (self.state_of(a.at), self.world.part_world()) else { return false };
        let is_certain = |w: &World, x: &ObjectId| {
            // Of what went the mark is left.
            (w.store().exists(*x) || w.went_from(*x).is_some())
                && !w.open().things.contains_key(x)
                && !w.open().away.contains(x)
        };
        if !a.ids.iter().all(|x| is_certain(then, x) && is_certain(now, x)) {
            return false;
        }
        // Something else came as of that very frame, and the state kept for it doesn't have that.
        let anew = self.given.get(&a.at).map(|g| &g.anew).filter(|anew| !anew.is_empty());
        let places = now.places();
        if anew.is_some_and(|anew| {
            a.ids.iter().any(|x| places.cell(*x).or(now.went_from(*x)).is_none_or(|c| covers(anew, &c)))
        }) {
            return false;
        }
        self.things_then(a.at, a.ids.iter().copied()).is_some_and(|own| super::wakes::is_same(a, &own))
    }

    /// Why [`Self::is_as_here`] doesn't hold of `a`, which came along with cells that are all the same: some of its things, each with what makes it new. For the log.
    fn why_new(&self, a: &Arrival) -> Vec<(ObjectId, &'static str)> {
        const NAMED: usize = 5;
        let some = |why: &'static str| a.ids.iter().take(NAMED).map(|x| (*x, why)).collect::<Vec<_>>();
        let (Some((then, _)), Some(now)) = (self.state_of(a.at), self.world.part_world()) else {
            return some("no state of that frame is here");
        };
        let is_guess = |w: &World, x: &ObjectId| w.open().things.contains_key(x) || w.open().away.contains(x);
        let is_here = |w: &World, x: &ObjectId| w.store().exists(*x) || w.went_from(*x).is_some();
        let anew = self.given.get(&a.at).map(|g| &g.anew).filter(|anew| !anew.is_empty());
        let places = now.places();
        let came_anew = |x: &ObjectId| {
            let cell = places.cell(*x).or(now.went_from(*x));
            anew.is_some_and(|anew| cell.is_none_or(|c| covers(anew, &c)))
        };
        let why = |x: &ObjectId| {
            Some(match () {
                _ if is_guess(then, x) => "a guess at that frame",
                _ if !is_here(then, x) => "not here at that frame",
                _ if is_guess(now, x) => "a guess only now",
                _ if !is_here(now, x) => "not here now",
                _ if came_anew(x) => "something else came as of that frame",
                _ if !a.world.same_but_digest(then, *x) => "it is otherwise here",
                _ => return None,
            })
        };
        let all: Vec<_> = a.ids.iter().filter_map(|x| Some((*x, why(x)?))).take(NAMED).collect();
        if all.is_empty() { some("their bodies are otherwise here") } else { all }
    }

    /// `a` comes in, at no step if nothing in it is new and no guess here has to do with it ([`World::guesses_about`]). That something here should lie in one of its cells
    /// and isn't in it is new: it has another size by now ([`World::sizes_were_wrong`]).
    ///
    /// With any guess counted, wherever it was, whoever came back stepped the same frames again for each answer, and two that everybody guessed for minutes did that to everybody (case 31).
    pub(super) fn let_come(&mut self, a: Arrival, new: bool) -> Result<(), NotTaken> {
        let other = |w: &World| {
            let came: BTreeMap<CellKey, bool> = a.cells.iter().map(|&(c, known)| (c, known.within)).collect();
            let open = w.open();
            // Of a house whose size is a guess, cells elsewhere are open for long.
            let cells = || open.cells.keys().any(|c| pe_world::here::covers(&came, c));
            w.guesses_about(&came, &a.ids) || open.arrivals.is_some() || cells() || !w.partly_in(&came).is_empty()
        };
        if new || self.world.part_world().is_some_and(other) {
            return self.arrive(a).map_err(|e| match e {
                ArriveError::Whole => NotTaken::Whole,
                ArriveError::Ahead => NotTaken::Ahead,
                ArriveError::TooOld { .. } => NotTaken::TooOld,
            });
        }
        self.write_known(a.at, &a.cells);
        self.wanted_again(&a);
        // A roll-back to before it puts it in as any other. A re-run that is past it already doesn't have it: then it is asked
        // for again.
        self.cells.arrivals.add(a);
        Ok(())
    }

    /// This is known of these cells from `at` on, in every state that is kept and in the present. No step is made for it.
    fn write_known(&mut self, at: Frame, cells: &[(CellKey, Known)]) {
        let mut sets = Sets::new(cells);
        let mut write = |w: &mut World| {
            let mut here = w.here().clone();
            sets.set(&mut here);
            w.set_here(here);
        };
        for k in self.ring.from_mut(at) {
            W::saved_world_mut(&mut k.world).into_iter().for_each(&mut write);
        }
        self.world.part_world_mut().into_iter().for_each(&mut write);
    }

    /// Actions from before `at`, with which this world began, aren't in it, and `cells` are where they acted ([`acted_in`]). Whatever of those hasn't come anew since is old, in every state that is
    /// kept and in the present.
    pub(super) fn are_old(&mut self, cells: BTreeSet<CellKey>, at: Frame) {
        let Some(w) = self.world.part_world() else { return };
        let here = w.here();
        let before = Frame(at.0.saturating_sub(1));
        let is =
            |c: &CellKey| here.known(c).filter(|k| pe_world::walk::since(k).is_some_and(|s| s <= at && s > before));
        let small = cells.into_iter().filter(|c| here.all_from().is_some_and(|from| c.level < from));
        let old = Known { state: CellState::Whole { since: before }, within: false };
        let old: Vec<(CellKey, Known)> = small.filter(|c| is(c).is_some()).map(|c| (c, old)).collect();
        if !old.is_empty() {
            self.write_known(at, &old);
        }
    }

    /// The cells of `asks` as this machine has them at `at`, now known to be right there; those that changed since they were asked
    /// for are left out.
    fn own_again(&self, at: Frame, zone: &Zone, asks: &[CellAsk]) -> Option<Arrival> {
        let part = self.sig_heads.get(&at)?.part.as_ref()?;
        let mut cells: BTreeMap<CellKey, Known> = BTreeMap::new();
        let now = self.cells_then(at)?;
        // One in which something is another since came right as of this frame by itself.
        let same = |a: &&CellAsk| !self.is_anew(at, a, zone) && a.have == Some(part.asked(a, zone));
        for ask in asks.iter().filter(same) {
            cells.extend(now.asked(ask, zone, &|_, _| true)?.into_iter().map(|(c, k)| (c, as_of(k, at))));
        }
        let cells: Vec<(CellKey, Known)> = cells.into_iter().collect();
        let named = all_in(&now, cells.iter().copied());
        Some(Arrival { cells, ..self.things_then(at, named)? })
    }
}

impl<W: WorldModel> Walks for ReplicaImpl<W> {
    fn is_whole(&self) -> bool {
        self.world.part_world().is_none()
    }

    fn become_part(&mut self) {
        self.hold_everything();
    }

    fn stated_every(&self) -> u64 {
        self.sig_interval()
    }

    fn asks_as_of(&self) -> Option<Frame> {
        self.given_frames().next()
    }

    fn goes_in_at(&self, at: Frame) -> bool {
        self.given.contains_key(&at) && self.may_begin_at(at).is_ok()
    }

    fn again_from(&self) -> Option<Frame> {
        let job = (!self.rerun_idle()).then(|| self.job_low());
        // What came in since the last step, if the live history doesn't reach back there: else it is done with the next one.
        let due = self.steps_again_from().filter(|f| *f < self.rollback_floor());
        [job, self.rerun_pending, self.rerun_followup, due].into_iter().flatten().min()
    }

    fn rounds(&self) -> u64 {
        self.reruns.started
    }

    fn steps_left(&self) -> u64 {
        let at = self.rerun_frame().or_else(|| self.again_from());
        at.map_or(0, |at| self.frame.0.saturating_sub(at.0))
    }

    fn keep_since(&mut self, at: Vec<Frame>) {
        self.cells.on_its_way = at;
    }

    fn lacks(&self, sees: &dyn Sees, most: usize) -> Vec<CellAsk> {
        let sees = &Waking { sees, wakes: &|c| self.wakes_itself(c) };
        self.world.part_world().map_or_else(Vec::new, |w| w.lacks(sees, most))
    }

    fn with_own(&self, at: Frame, zone: &Zone, mut asks: Vec<CellAsk>) -> Vec<CellAsk> {
        let came = self.not_in_yet();
        asks.retain(|a| !has_come(&came, &a.cell, a.within, zone));
        // What came as of this very frame can only be had newer as of the next one.
        if let Some(g) = self.given.get(&at) {
            asks.retain(|a| !has_come(&|c| g.anew.get(c).copied(), &a.cell, a.within, zone));
        }
        if asks.is_empty() {
            return asks;
        }
        let part = self.sig_heads.get(&at).and_then(|s| s.part.as_ref());
        let (Some(part), Some(now)) = (part, self.cells_then(at)) else { return asks };
        let own = |a: CellAsk| {
            // One that is a guess, or partly missing, comes whole.
            let has = !self.is_anew(at, &a, zone) && now.asked(&a, zone, &|_, _| true).is_some();
            CellAsk { have: has.then(|| part.asked(&a, zone)), ..a }
        };
        asks.into_iter().map(own).collect()
    }

    fn looked_out(&self) -> Vec<(Pos, Pos)> {
        self.cells.looked_out.clone()
    }

    fn alone(&self) -> Vec<(CellKey, bool)> {
        self.cells_alone()
    }

    fn to_link(&self) -> Vec<CellKey> {
        self.linking.links().to_vec()
    }

    fn link_counts(&self) -> LinkCounts {
        let (l, g) = (self.linking.counts, self.finding.counts);
        LinkCounts { nowhere: g.nowhere, late: g.late, ..l }
    }

    fn guesses(&self, at: Frame, zone: &Zone, asks: &[CellAsk]) -> Vec<ObjectId> {
        let (Some((world, image)), Some(now)) = (self.state_of(at), self.cells_then(at)) else { return Vec::new() };
        let mut out: BTreeSet<ObjectId> = world.open().asked().collect();
        if asks.iter().all(|a| a.have.is_none()) {
            return out.into_iter().collect();
        }
        let mine = |a: &CellAsk| now.asked(a, zone, &|_, _| true).unwrap_or_default();
        let had: BTreeMap<CellKey, Known> = asks.iter().filter(|a| a.have.is_some()).flat_map(mine).collect();
        let named = now.things_in(&had.iter().map(|(c, k)| (*c, k.within)).collect::<Vec<_>>());
        if !named.is_empty() {
            let places = world.places();
            let others = self.things_then(at, named.iter().copied()).map(|a| a.ids).unwrap_or_default();
            let elsewhere = |x: &ObjectId| places.cell(*x).is_some_and(|c| !had.contains_key(&c));
            // No push moves what is fixed: its own cell's hash says whether it is right. Else the floor under a place would come
            // each time that place is asked for again, and be stepped with, though all was the same.
            let fixed = |x: &ObjectId| groups_of(image).is_some_and(|i| i.has_static(*x));
            out.extend(others.into_iter().filter(|x| !named.contains(x) && elsewhere(x) && !fixed(x)));
        }
        out.into_iter().collect()
    }

    fn give(&self, w: &Wanted<'_>, sure: &dyn Fn(&CellKey, Frame) -> bool) -> Gave {
        self.give_for(w, sure, &|_| false, false)
    }

    fn give_all(
        &self,
        w: &Wanted<'_>,
        old: MayBeOld<'_>,
        own: (MemberKey, Frame),
        news: BTreeSet<CellKey>,
        lacks: bool,
    ) -> Result<Making, Gave> {
        self.begin_all(w, old, own, news, lacks)
    }

    fn snapshot_at(&self, at: Frame) -> Option<Arc<dyn std::any::Any + Send + Sync>> {
        Some(self.state_of(at)?.0.snapshot(at))
    }

    fn gone_from(&self, last: Frame) -> BTreeSet<CellKey> {
        let Some(at) = self.given_frames().find(|f| *f <= last) else { return BTreeSet::new() };
        // That state may be from before it was found, or from before it was heard that it's gone.
        let states = self.state_of(at).map(|(w, _)| w).into_iter().chain(self.world.part_world());
        states.flat_map(|w| w.places_of_astray(at)).collect()
    }

    fn says_what_is_old(&self, last: Frame) -> bool {
        let at = self.given_frames().find(|f| *f <= last);
        at.and_then(|at| self.state_of(at)).is_some_and(|(w, _)| w.holds_all().is_some())
    }

    fn large_guesses(&self) -> Vec<CellKey> {
        let Some(w) = self.world.part_world() else { return Vec::new() };
        let large = |c: &&CellKey| w.here().all_from().is_some_and(|from| c.level >= from);
        w.open().cells.keys().filter(large).copied().collect()
    }

    fn guessed_places(&self) -> Vec<(CellKey, Frame)> {
        let Some(w) = self.world.part_world() else { return Vec::new() };
        let small = |c: &CellKey| w.here().all_from().is_none_or(|from| c.level < from) && w.here().has(c);
        w.open().cells.iter().filter(|(c, _)| small(c)).map(|(c, since)| (*c, *since)).collect()
    }

    fn why_not_common(&self, at: Frame) -> Option<String> {
        let at = if at == Frame(0) { self.given_frames().next()? } else { at };
        self.state_of(at)?.0.common_is_open()
    }

    fn give_to_store(
        &self,
        (asker, horizon, most): (MemberKey, Frame, usize),
        cells: &[CellAsk],
        zone: &Zone,
        sure: &dyn Fn(&CellKey, Frame) -> bool,
    ) -> Gave {
        // The state of a frame is that at its start.
        let Some(at) = self.given_frames().find(|f| *f <= horizon) else {
            return Gave::none(cells.len(), Says::NotYet);
        };
        self.give_for(
            &Wanted { asker, at, cells, zone, guessed: &[], only_hashes: false, alone: true, most },
            sure,
            &|_| false,
            true,
        )
    }

    fn give_guesses(&self, w: &Wanted<'_>, own: &dyn Fn(&CellKey) -> bool) -> Gave {
        self.give_for(w, &|_, _| false, own, true)
    }

    fn for_the_disk(&self, c: &Came<'_>) -> Result<ForTheDisk, NotTaken> {
        let world = self.world.part_world().ok_or(NotTaken::Whole)?.clone();
        let image = self.ring.frames().filter_map(|f| super::by_group::groups_of(&self.ring.get(f)?.image)).last();
        let image = image.ok_or(NotTaken::Whole)?.clone();
        let (at, rest, zone) = (c.at, c.rest, c.zone.clone());
        let (cells, bytes) = (c.cells.to_vec(), c.bytes.to_vec());
        Ok(Box::new(move || {
            let a = Arrival::from_bytes(&bytes, &world, &image).map_err(|_| "bytes that can't be read")?;
            check(&a, &Came { at, cells: &cells, zone: &zone, rest, bytes: &bytes })?;
            let world = hashed(&a).ok_or("physics that can't be read")?;
            let rows = a.image.piles_since(None, |_| true).rows.into_iter();
            let piles = rows.map(|r| pe_world::piles::Rows { members: r.members, on: r.statics, bytes: r.bytes });
            Ok(Box::new(pe_world::savelog::FromFar { world, piles: piles.collect() }) as pe_seams::Sealed)
        }))
    }

    fn is_same(&self, at: Frame, zone: &Zone, ask: &CellAsk, sure: &dyn Fn(&CellKey, Frame) -> bool) -> bool {
        let part = self.sig_heads.get(&at).and_then(|s| s.part.as_ref());
        let (Some(have), Some(part), true) = (ask.have, part, self.given_frames().any(|f| f == at)) else {
            return false;
        };
        if self.without_a_script_from().is_some_and(|from| from < at) {
            return false;
        }
        // The hash first: it is cheaper, and mostly they aren't.
        part.asked(ask, zone) == have
            && !self.is_anew(at, ask, zone)
            && self
                .cells_then(at)
                .zip(self.right_then(at))
                .is_some_and(|(now, least)| now.asked(ask, zone, &|c, since| sure(c, since.max(least))).is_some())
    }

    fn places_count(&mut self, cells: &[CellKey]) -> Vec<CellKey> {
        self.these_places_count(cells)
    }

    fn own_places_count(&mut self) -> Vec<CellKey> {
        let own = self.own_places();
        self.these_places_count(&own)
    }

    fn stands_empty(&mut self, cells: &[CellKey], at: Frame) -> bool {
        let known = Known { state: CellState::Started { since: at }, within: false };
        let Some(a) = self.things_then(at, []) else { return false };
        let cells: Vec<_> = cells.iter().map(|c| (*c, known)).collect();
        let older = Some(Arc::new(self.lay_of(&cells, true)));
        let is_in = self.let_come(Arrival { cells: cells.clone(), older, ..a }, false).is_ok();
        if is_in {
            self.cells.older.extend(cells.into_iter().map(|(c, _)| (c, BTreeSet::new())));
        }
        is_in
    }

    fn renew(
        &mut self,
        at: Frame,
        zone: &Zone,
        newly: &Newly<'_>,
        right: &dyn Fn(&CellKey, Frame, bool) -> bool,
    ) -> (usize, bool) {
        let (Some((world, _)), Some(present)) = (self.state_of(at), self.world.part_world()) else { return (0, false) };
        let Some(from) = present.here().all_from() else { return (0, true) };
        let Some(now) = self.cells_then(at) else { return (0, false) };
        // What that state had of everybody's words by then, not what this machine has by now ([`World::lacks`]).
        let least = world.everything_right_as_of();
        let right = |c: &CellKey, since: Frame, within: bool| right(c, since.max(least), within);
        let since = pe_world::walk::since;
        // By what is known by now: the states kept for others don't hear of it. Empty ones too: whoever says that nothing lies there has to
        // be as sure of it.
        let mut look: Vec<(CellKey, Known)> = Vec::new();
        present.here().each_level(
            zone.floor(),
            |level| zone.span(level),
            |cells| match newly {
                Newly::Ring(range) => {
                    let came = |a: usize, x: i128| range.along_ring(cells.level(), a, x).filter(|f| *f <= at);
                    look.extend(
                        cells.each_since(&std::array::from_fn(|a| cells.along(a).map(|x| came(a, x)).collect())),
                    );
                }
                Newly::Any(is) => look.extend(cells.each().filter(|(c, k)| since(k).is_some_and(|s| is(c, s)))),
            },
        );
        // A mark counts the steps of every session, a copy the frames of this one.
        let stopped = present.cells_that_stand(zone).into_iter().filter(|(c, _)| c.level < from);
        look.extend(stopped.filter_map(|(c, step)| {
            let f = Frame(step.saturating_sub(present.steps_before()));
            let known = present.here().known(&c)?;
            (f <= at && since(&known).is_some_and(|s| s < f)).then_some((c, known))
        }));
        // The largest first.
        look.sort_unstable_by_key(|(c, _)| (std::cmp::Reverse(c.level), c.c));
        look.dedup_by_key(|(c, _)| *c);
        let (mut cells, mut all) = (BTreeMap::<CellKey, Known>::new(), true);
        let mut cubes: BTreeMap<CellKey, bool> = BTreeMap::new();
        for (cell, known) in look {
            // What came in as of this very frame says so itself, and until it is stepped in the older one is still here.
            let is_anew = |within: bool| self.is_anew(at, &CellAsk { cell, within, have: None }, zone);
            let since = since(&known).filter(|s| *s < at && right(&cell, *s, false) && !is_anew(false));
            // What another one's version counts for isn't right here before that has come, however little has happened there.
            let since = since.filter(|s| !self.waits_since_anew(&cell, known.within, *s));
            let Some(since) = since.filter(|_| !covers(&cubes, &cell)) else { continue };
            let Some(then) = now.asked(&CellAsk { cell, within: false, have: None }, zone, &|_, _| true) else {
                // A guess.
                all = false;
                continue;
            };
            // One entry for all in it says so of every smaller cell, those outside the zone too, and may be another by now.
            let within =
                known.within && then.iter().all(|(_, k)| k.within) && right(&cell, since, true) && !is_anew(true);
            if within {
                cubes.insert(cell, true);
            }
            cells.insert(cell, Known { within, ..as_of(known, at) });
        }
        let cells: Vec<(CellKey, Known)> = cells.into_iter().rev().collect();
        if !cells.is_empty() {
            self.write_known(at, &cells);
        }
        (cells.len(), all)
    }

    fn take(&mut self, c: &Came<'_>) -> Result<usize, NotTaken> {
        if self.world.part_world().is_none() {
            return Err(NotTaken::Whole);
        }
        if c.at > self.frame {
            return Err(NotTaken::Ahead);
        }
        let guess = c.cells.iter().any(|(_, s)| matches!(s, Says::Guess(_)));
        if guess && c.cells.iter().any(|(_, s)| matches!(s, Says::Here(_) | Says::Same)) {
            return Err(NotTaken::Wrong("a guess beside what is certain"));
        }
        let mut came = 0;
        if !c.bytes.is_empty() {
            let mut a = self.read_arrival(c.bytes).map_err(|_| NotTaken::Wrong("bytes that can't be read"))?;
            check(&a, c).map_err(NotTaken::Wrong)?;
            if guess {
                // What is a guess here already stays: another one is no better, and what this player did there since would be stepped again each time.
                let is = |w: &World, c: &CellKey| w.here().has(c) && w.open().cells.contains_key(c);
                let of = |w: &World| a.cells.iter().map(|(c, _)| *c).filter(|c| is(w, c)).collect::<BTreeSet<_>>();
                let already = self.world.part_world().map(of).unwrap_or_default();
                if !already.is_empty() {
                    let Some(rest) = a.but(&already) else { return Ok(0) };
                    a = rest;
                }
                a.guess = true;
            }
            let has = |c: &CellKey| self.world.part_world().is_some_and(|w| w.here().has(c));
            a.replaces = a.cells.iter().any(|(c, _)| has(c));
            a.cells.iter_mut().for_each(|(_, known)| *known = as_of(*known, c.at));
            // An older copy stood in here: whoever gives this couldn't know what came there since.
            a.older = Some(self.lay_of(&a.cells, false)).filter(|lay| !lay.is_empty()).map(Arc::new);
            let same = self.is_as_here(&a);
            if !same && a.cells.is_empty() && c.cells.iter().all(|(_, s)| *s == Says::Same) {
                self.cells.new_along = Some((a.ids.len(), self.why_new(&a)));
            }
            // With "the same" for every cell, what comes along with them is all there is in it.
            if !same || !a.cells.is_empty() {
                came = if same { 0 } else { a.ids.len() };
                // As a guess it goes in also where all is the same.
                self.let_come(a, !same || guess)?;
            }
        } else if c.rest != Hash::ZERO || c.cells.iter().any(|(_, s)| matches!(s, Says::Here(_))) {
            return Err(NotTaken::Wrong("said to be here, and not sent"));
        }
        let same: Vec<CellAsk> = c.cells.iter().filter(|(_, s)| *s == Says::Same).map(|(a, _)| *a).collect();
        if !same.is_empty() {
            // One that nobody can be the same as wasn't said to be here either.
            if same.iter().any(|a| a.have.is_none()) {
                return Err(NotTaken::Wrong("the same as nothing"));
            }
            let own = self.own_again(c.at, c.zone, &same).ok_or(NotTaken::TooOld)?;
            if !own.cells.is_empty() {
                self.let_come(own, false)?;
            }
        }
        Ok(came)
    }

    fn take_from(&mut self, who: &MemberKey, c: &Came<'_>) -> Result<usize, NotTaken> {
        self.cells.giver = Some(*who);
        let took = self.take(c);
        self.cells.giver = None;
        took
    }

    fn take_answer(&mut self, a: &pe_seams::far::Answer) -> Result<pe_seams::far::WentIn, NotTaken> {
        self.take_far(a)
    }

    fn as_stated(&self, cells: &BTreeSet<CellKey>) -> BTreeMap<CellKey, Hash> {
        let stated = || {
            let f = self.given_frames().next()?;
            Some((self.sig_heads.get(&f)?.part.as_ref()?, self.state_of(f)?.0, self.world.part_world()?))
        };
        let Some((part, then, now)) = stated().filter(|_| !cells.is_empty()) else { return BTreeMap::new() };
        let (was, is) = (then.hash_of_each(cells), now.hash_of_each(cells));
        let all = part.cells_as_they_are(cells).into_iter().map(|c| (c.cell, c.hash));
        all.filter(|(c, _)| was.get(c) == is.get(c)).collect()
    }

    fn new_along(&mut self) -> Option<(usize, Vec<(ObjectId, &'static str)>)> {
        self.cells.new_along.take()
    }

    fn guess_went_in(&mut self) -> Option<BTreeMap<CellKey, bool>> {
        self.cells.guess_went_in.take()
    }

    fn guesses_left_out(&self) -> (u64, u64) {
        (self.cell_counts.guesses_right, self.cell_counts.guesses_beside)
    }

    fn left_out(&self) -> u64 {
        self.cell_counts.left_out
    }

    fn loses_what_came(&mut self, really: bool) -> usize {
        self.lose_what_came(really)
    }

    fn stay_as_they_are(&mut self, cells: &BTreeSet<CellKey>) {
        if let Some(w) = self.world.part_world_mut() {
            w.are_as_said(|c, _| cells.contains(c));
        }
    }

    fn take_ties(&mut self) -> Vec<pe_seams::far::Tie> {
        std::mem::take(&mut self.cells.ties)
    }

    fn to_put_right(&self) -> Vec<(ObjectId, bool)> {
        self.is_ours_to_put_right()
    }

    fn are_put_right(&mut self, ids: &[ObjectId], at: Frame) {
        self.cells.arrivals.anew().are_put_right(ids, at);
    }

    fn take_own(
        &mut self,
        a: &pe_seams::far::Answer,
        alone: &dyn Fn(&CellKey) -> bool,
        source: &dyn EntrySource,
    ) -> Result<pe_seams::far::WentIn, NotTaken> {
        self.own_goes_in(a, alone, source)
    }

    fn drop_unkept(
        &mut self,
        keeps: &dyn Fn(&CellKey) -> bool,
        meets: &dyn Fn(&CellKey) -> bool,
        most: usize,
    ) -> Vec<(CellKey, bool)> {
        let Some(world) = self.world.part_world() else { return Vec::new() };
        let mut going = Going { now: world.cells_now(), keeps, meets, most, held: 0, cells: Vec::new() };
        for (c, k) in world.known_cells(false) {
            going.look(&c, k.within);
        }
        let cells = going.cells;
        self.let_go(cells.iter().copied());
        cells
    }
}

/// What somebody wants, but for the places that wake here by themselves ([`super::wakes`]): those aren't asked for.
struct Waking<'a> {
    sees: &'a dyn Sees,
    wakes: &'a dyn Fn(&CellKey) -> bool,
}

impl Sees for Waking<'_> {
    fn wants(&self, cell: &CellKey) -> bool {
        self.sees.wants(cell)
    }

    fn zone(&self) -> &Zone {
        self.sees.zone()
    }

    fn doubts(&self, cell: &CellKey, since: Frame) -> bool {
        self.sees.doubts(cell, since)
    }

    fn doubts_in(&self, cube: &CellKey, since: Frame) -> bool {
        self.sees.doubts_in(cube, since)
    }

    fn apart(&self, cube: &CellKey) -> bool {
        self.sees.apart(cube)
    }

    fn comes_by_itself(&self, ask: &CellAsk) -> bool {
        self.sees.comes_by_itself(ask) || (self.wakes)(&ask.cell) && !self.sees.apart(&ask.cell)
    }

    fn alone(&self) -> &[(CellKey, bool)] {
        self.sees.alone()
    }

    fn too_many(&self, cube: &CellKey) {
        self.sees.too_many(cube);
    }
}

/// What isn't kept any more ([`Walks::drop_unkept`]).
struct Going<'a> {
    now: CellsNow<'a>,
    keeps: &'a dyn Fn(&CellKey) -> bool,
    meets: &'a dyn Fn(&CellKey) -> bool,
    most: usize,
    /// How many of the cells that go hold anything: those cost.
    held: usize,
    cells: Vec<(CellKey, bool)>,
}

impl Going<'_> {
    fn look(&mut self, c: &CellKey, within: bool) {
        if self.held >= self.most {
            return;
        }
        let held = self.now.cells_held_in(c, self.most + 1);
        if !(self.meets)(c) {
            // Nothing in it is kept. A full one goes piece by piece.
            if held <= self.most || c.level == MIN_LEVEL {
                self.held += held;
                self.cells.push((*c, true));
                return;
            }
        } else if !(self.keeps)(c) {
            self.held += 1;
            self.cells.push((*c, false));
        }
        if within && held > 0 && c.level > MIN_LEVEL && !self.now.nothing_smaller(c) {
            let (level, at) = (c.level - 1, c.c);
            for n in 0..8i128 {
                let c = CellKey { level, c: [2 * at[0] + (n & 1), 2 * at[1] + (n >> 1 & 1), 2 * at[2] + (n >> 2)] };
                self.look(&c, true);
            }
        }
    }
}

/// The cells in which `e` acts, which names some. `with`: who was where in the state this world began with, which doesn't have it. `None` if they can't be told.
///
/// Its numbers go by its author's last place before it ([`pe_seams::Before::place`]). That is the one in `with`: whatever of the same chain comes after what that state has is missing like this one,
/// and a place somebody signs goes to everybody and is waited for. Time may have ended because of them by then: where they were last is known all the same.
///
/// `back`: this player, if that state is one that their return put together. A start is old in all that was right only up to before it, whoever was there. After a return a place is asked for again only if
/// somebody else had it since, while this player didn't ([`pe_seams::presence::Trail::is_old`]). So if its author's time had ended by then, or this player had it themselves, it would stay as it is without
/// the action for good: then that one is missing all the same (@chunks-reviewer).
pub(super) fn acted_in(e: &pe_seams::Entry, with: &Presences, back: Option<&MemberKey>) -> Option<BTreeSet<CellKey>> {
    let range = if back.is_some() { with.range(&e.author) } else { with.last_range(&e.author) };
    let centres = range?.centres()?;
    let cells: BTreeSet<CellKey> = e.places.iter().map(|b| centres.numbered(b.place)).collect::<Option<_>>()?;
    let is_asked_for = |me: &MemberKey| !cells.iter().any(|c| with.has(me, c));
    back.is_none_or(is_asked_for).then_some(cells)
}

#[cfg(test)]
mod tests {
    use pe_core::coords::{Offset, Pos};
    use pe_seams::presence::{Centres, ORDINARY, Reach};
    use pe_seams::test_util::TestKeys;

    use super::super::joined::tests::{BODY, BOX, given, part, two_boxes};
    use super::*;
    use crate::PeWorld;

    /// Two boxes, far from each other, and where each lies.
    fn apart() -> (ReplicaImpl<PeWorld>, CellKey, CellKey) {
        let r = two_boxes((-12.3, 0.25), (16.3, 0.25));
        let [body, other] = [BODY, BOX].map(|x| part(&r).places().cell(x).expect("a place"));
        assert_ne!(body, other, "it tests nothing");
        (r, body, other)
    }

    fn guess(r: &mut ReplicaImpl<PeWorld>, x: ObjectId) {
        let f = r.frame;
        r.world.part_world_mut().expect("a part").mark_open([x], f);
    }

    /// (@physics-2, @engine-architect) Somebody says that a place is as it is here. All since is stepped again for that only if a guess has to do with the place, not for one elsewhere. Red with
    /// any guess counted, and with none.
    #[test]
    fn a_place_that_is_as_it_was_steps_nothing_again_for_a_guess_elsewhere() {
        type Marks = fn(&mut ReplicaImpl<PeWorld>);
        let cases: [(&str, u64, Marks); 4] = [
            ("no guess", 0, |_| {}),
            ("a guess elsewhere", 0, |r| guess(r, BODY)),
            ("a guess there", 1, |r| guess(r, BOX)),
            ("a guess elsewhere that reached for something there", 1, |r| {
                guess(r, BODY);
                let at = |x: f64| Pos::ORIGIN.checked_add(Offset([x, 0.25, 16.3])).expect("in range");
                r.world.part_world_mut().expect("a part").reached_out(BODY, (at(-12.3), at(16.3)));
            }),
        ];
        for (what, times, marks) in cases {
            let (mut r, _, there) = apart();
            let a = given(&mut r, [BOX], &[there].into());
            marks(&mut r);
            let before = r.cell_counts().arrived;
            r.let_come(a, false).unwrap_or_else(|e| panic!("{what}: {e:?}"));
            assert_eq!(r.cell_counts().arrived - before, times, "{what}");
        }
    }

    /// (@physics-2, @chunks-reviewer; case 31) What comes along and is a guess here is new. It goes in once, however often it comes as of that frame. But if somebody else brought it otherwise meanwhile,
    /// it goes in again. Red where it isn't asked what came already, and with whatever came before taken for nothing new.
    #[test]
    fn what_comes_along_for_a_guess_is_new_once() {
        let (mut r, ..) = apart();
        let none = BTreeSet::new();
        let a = given(&mut r, [BOX], &none);
        let otherwise = given(&mut two_boxes((-12.3, 0.25), (16.4, 0.25)), [BOX], &none);
        guess(&mut r, BOX);
        assert!(!r.is_as_here(&a), "nobody has said yet how it is");
        for (what, came) in [("first", &a), ("otherwise", &otherwise), ("as before", &a)] {
            assert!(!r.is_as_here(came), "{what}");
            r.let_come(came.clone(), true).unwrap_or_else(|e| panic!("{what}: {e:?}"));
            assert!((0..3).all(|_| r.is_as_here(came)), "{what}, and the same again");
        }
    }

    /// Somebody has joined, and an old action of a player comes whose time had ended by then. Its place is known all the same, or the newcomer would take for right what it was like before. If one
    /// can't be told, none of them is. Red with only those asked because of whom time runs, and with a place that isn't there passed over.
    ///
    /// (@chunks-reviewer) After a return it is left out only if the place is asked for again. Red with its author's end, or this player's being there, not looked at.
    #[test]
    fn where_somebody_acted_is_known_after_their_end() {
        let keys = TestKeys::new(5, 3);
        let who = keys.key(0);
        let stand = |x: f64| {
            let at = Pos::ORIGIN.checked_add(Offset([x, 1.0, 1.0])).expect("in range");
            Centres::of(at, ORDINARY).expect("a place")
        };
        let mut all = Presences::default();
        all.set_reach(Reach::Cells(2), [], Frame(0));
        let cell = stand(40.0).at(ORDINARY).expect("a level there is");
        let place = stand(0.0).number(&cell).expect("near");
        let mut b = pe_seams::test_util::EntryBuilder::new(&keys, 0);
        let mut acts = |places: &[u32]| {
            let mut e = b.next_unsigned(pe_seams::Class::Edit, Frame(11), bytes::Bytes::new());
            e.places = places.iter().map(|p| pe_seams::Before { place: *p, last: 0 }).collect();
            e
        };
        assert_eq!(acted_in(&acts(&[place]), &all, None), None, "nobody knows where they were");
        all.sign(who, stand(0.0), false, Frame(10), 60).expect("the first");
        all.sign(keys.key(1), stand(4_000.0), false, Frame(10), 60).expect("far away");
        all.sign(keys.key(2), stand(40.0), false, Frame(10), 60).expect("right there");
        for ended in [false, true] {
            if ended {
                all.end(who);
            }
            assert_eq!(acted_in(&acts(&[place]), &all, None), Some([cell].into()), "ended: {ended}");
            // After a return nobody would ask for the place again then. Nor if this player had it themselves.
            let (far, near) = (keys.key(1), keys.key(2));
            let mut back = |me| acted_in(&acts(&[place]), &all, Some(me));
            assert_eq!([back(&far), back(&near)], [(!ended).then(|| [cell].into()), None], "ended: {ended}");
            assert_eq!(acted_in(&acts(&[place, u32::MAX]), &all, None), None, "ended: {ended}");
        }
    }
}
