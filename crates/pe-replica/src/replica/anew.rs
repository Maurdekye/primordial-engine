//! (`regions/101`) All begin anew together from one frame, since nothing settled any more: whose version of a place counts there ([`Anew::whose`]).
//!
//! - **Of those who are in it and have it, whoever has been there longest.** Whoever has it for certain comes before whoever only guesses it: a place that woke a moment ago may be empty there. But if it is a guess for
//!   everybody, that of whoever has been there longest counts all the same, or it would stay one. Whoever doesn't have it at all never counts. Of two who came in the same frame the lot names one ([`pe_seams::tie::whose`]). Everybody signed where they are and what they lack
//!   there, so all come to the same.
//! - **For that one it is right as of that frame,** and nothing in it is a guess any more. For everybody else it is an old copy from then on, until its state of that frame or a later one has come: they ask for
//!   it like for anything old near them ([`super::as_it_was`], [`super::walking`]), and only what is another there is sent.
//! - **Once that one is gone,** it goes by whoever is next.
//! - **Where nobody is** a copy is as old as it was, and a guess ends by the rules for guesses ([`super::leaning`]), which begin anew there. Of two that differ, each held for right, the lot names one, the same for
//!   all such places ([`ReplicaImpl::stands_back`]). Whoever has nothing there, not even the mark of something that went, never wins that: nobody names such a place, so the other one would never hear of it.
//! - **Then thing by thing.** All compare all of their places again (pe-app's `exchange`). So whoever has something in their place hears if somebody else has it in theirs: of the two whoever has been in their
//!   place longer puts it there by an edit. What each has where only somebody else could say how it is, and that one doesn't have it, is nowhere: whoever has been in the game longest puts it where they have it
//!   ([`ReplicaImpl::is_ours_to_put_right`]), whole, since others may not have it at all. An edit is the same for everybody, at the same frame, whichever version they had.
//!
//! It is worked out again by each step of that frame, and kept beside the entries like what ends as a guess: a roll-back, or a copy beside the live line, comes to the same.

use std::sync::{Mutex, RwLock};

use pe_core::coords::CellKey;
use pe_seams::presence::Presences;
use pe_world::here::lies_in;
use pe_world::perm;

use super::cells::Arrival;
use super::*;

/// The places that each of them is in and doesn't have, with everything smaller in them.
pub(super) type Lacks = BTreeMap<MemberKey, Vec<CellKey>>;

/// For how long after such a frame something may still come in as of then that is here somewhere else, in seconds. Later than that it really has got there.
const COMES_WITHIN_S: u64 = 60;

/// How many of them are kept: another one takes three minutes at least.
const KEPT: usize = 4;

/// How many seconds whoever is next in line waits for the one before, who may not have it.
const NEXT_S: u64 = 10;
/// So often at most somebody tries to put one thing right. An edit that is refused once is refused again.
const TRIES: u32 = 3;

/// What came out since such a frame.
#[derive(Debug, Default)]
struct Since {
    /// What somebody has in their place that belongs in this player's, as of which frame they said so.
    twice: BTreeMap<ObjectId, Frame>,
    /// What was put right, with the stamp of the last edit and how many there were.
    done: BTreeMap<ObjectId, (Frame, u32)>,
    /// The first frame at which everybody's word from after it was in.
    all_in: Option<Frame>,
    /// Since when it is known here that nobody has it.
    nowhere: BTreeMap<ObjectId, Frame>,
}

/// One such frame.
#[derive(Debug)]
pub(super) struct Anew {
    pub at: Frame,
    there: Arc<Presences>,
    lacks: Arc<Lacks>,
    /// Those that each has only as a guess.
    guesses: Arc<Lacks>,
    since: Mutex<Since>,
}

impl Anew {
    pub fn new(at: Frame, there: Arc<Presences>, (lacks, guesses): (Arc<Lacks>, Arc<Lacks>)) -> Anew {
        Anew { at, there, lacks, guesses, since: Mutex::default() }
    }

    fn with<T>(&self, f: impl FnOnce(&mut Since) -> T) -> T {
        f(&mut self.since.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// Whose version of `c` counts, and since when they have been there. `is`: who is still in the game. `None` where nobody was who had it.
    pub fn whose(&self, c: &CellKey, is: impl Fn(&MemberKey) -> bool) -> Option<(MemberKey, Frame)> {
        let names = |of: &Lacks, m: &MemberKey| {
            let covers = |cube: &CellKey| cube == c || cube.level > c.level && lies_in(c, cube);
            of.get(m).is_some_and(|l| l.iter().any(covers))
        };
        let have = self.there.in_cell(c).filter(|(m, _)| is(m) && !names(&self.lacks, m));
        let (guess, certain): (Vec<_>, Vec<_>) = have.partition(|(m, _)| names(&self.guesses, m));
        let there: Vec<(MemberKey, Frame)> = if certain.is_empty() { guess } else { certain };
        let first = there.iter().map(|(_, came)| *came).min()?;
        let who = there.iter().filter(|(_, came)| *came == first).map(|(m, _)| *m);
        pe_seams::tie::whose(self.at, None, who).map(|m| (m, first))
    }
}

/// By their frames. One list for the live line and all copies that step beside it.
#[derive(Clone, Debug, Default)]
pub(super) struct Anews(
    Arc<RwLock<BTreeMap<Frame, Arc<Anew>>>>,
    /// By hand.
    #[cfg(test)]
    pub(super) Arc<RwLock<BTreeMap<Frame, Arc<Lacks>>>>,
);

impl Anews {
    /// The newest up to `f`.
    pub fn upto(&self, f: Frame) -> Option<Arc<Anew>> {
        self.0.read().unwrap_or_else(|e| e.into_inner()).range(..=f).next_back().map(|(_, a)| Arc::clone(a))
    }

    pub(super) fn put(&self, a: Arc<Anew>) {
        let mut all = self.0.write().unwrap_or_else(|e| e.into_inner());
        // Stepped again: what has come out since still holds.
        if let Some(was) = all.get(&a.at) {
            let had = was.with(std::mem::take);
            a.with(|s| *s = had);
        }
        all.insert(a.at, a);
        while all.len() > KEPT {
            all.pop_first();
        }
    }

    /// These were put right by an edit stamped `at`.
    pub fn are_put_right(&self, ids: &[ObjectId], at: Frame) {
        if let Some(a) = self.upto(at) {
            a.with(|s| {
                for x in ids {
                    let tries = s.done.get(x).map_or(0, |(_, n)| *n);
                    s.done.insert(*x, (at, tries + 1));
                }
            });
        }
    }

    /// Another entry has come in since, and it is none any more.
    fn take(&self, at: Frame) {
        if self.0.read().unwrap_or_else(|e| e.into_inner()).contains_key(&at) {
            self.0.write().unwrap_or_else(|e| e.into_inner()).remove(&at);
        }
    }
}

impl<W: WorldModel> ReplicaImpl<W> {
    /// Whether all begin anew at `f`, as the state at its start has it, with what each said that they lack, and what they guess.
    fn says_anew(&self, f: Frame) -> Option<(Arc<Lacks>, Arc<Lacks>)> {
        #[cfg(test)]
        if let Some(lacks) = self.cells.arrivals.anew().1.read().unwrap_or_else(|e| e.into_inner()).get(&f) {
            return Some((Arc::clone(lacks), Arc::default()));
        }
        let a = self.world.part_world()?.anew().filter(|a| a.from == f)?;
        Some((Arc::new(a.said.clone()), Arc::new(a.guesses.clone())))
    }

    /// At the start of `f`, once what arrives there is in: if all begin anew there, what is a guess in a place where somebody is none any more. It is right where this player's version counts, and an old copy
    /// elsewhere. Whether there was any.
    pub(super) fn begins_anew(&mut self, f: Frame) -> bool {
        let anews = self.cells.arrivals.anew().clone();
        let Some(lacks) = self.says_anew(f) else {
            anews.take(f);
            return false;
        };
        let me = self.cells.arrivals.me();
        let Some((w, me)) = self.world.part_world_mut().zip(me) else { return false };
        // Whoever hangs has no say in it: their part ends here.
        let mut there = w.presences();
        let without = w.anew().filter(|a| a.from == f).map(|a| a.without.iter().map(|(m, _)| *m).collect::<Vec<_>>());
        without.into_iter().flatten().for_each(|m| there.leave(&m));
        let a = Arc::new(Anew::new(f, Arc::new(there), lacks));
        anews.put(Arc::clone(&a));
        let whose = |c: &CellKey| a.whose(c, |_| true).map(|(m, _)| m);
        let places = w.places();
        let things: Vec<(ObjectId, MemberKey)> =
            w.open().things.keys().filter_map(|x| Some((*x, whose(&places.cell(*x)?)?))).collect();
        let cells: Vec<CellKey> = w.open().cells.keys().filter(|c| whose(c).is_some()).copied().collect();
        if things.is_empty() && cells.is_empty() {
            return false;
        }
        w.are_certain(things.iter().map(|(x, _)| *x));
        let mine: Vec<ObjectId> = things.iter().filter(|(_, m)| *m == me).map(|(x, _)| *x).collect();
        if !mine.is_empty() {
            // As with any other guess that ends: from here on they are right as of this frame, and this player says so.
            let as_here = w.clone();
            w.rows_are_as_of(mine, me, f, &as_here);
        }
        cells.iter().for_each(|c| w.place_is_certain(c));
        w.follow_open();
        true
    }
}

impl<W: WorldModel> ReplicaImpl<W> {
    /// Which of `cells`, each with what somebody else has there as of `at`, stay as they are here: nobody has been there since all began anew, this machine doesn't hold its own copy for old, and the lot is for it. The
    /// lot goes by what is in the place, not by whose it is: so it doesn't matter who passes it on or in which order they come, and all end with the same (@chunks-reviewer).
    ///
    /// **Whoever has nothing there, and no mark of anything that went from there, never wins** (`1355p6`; @diverge-eng): the place got lost here, or somebody would have left a mark. Nobody names an empty place, so the
    /// other one would never hear that they lost, and each would keep their own for good. The marks aren't kept for ever. With those of a deleted thing in it a place is one like any other.
    ///
    /// **If what they have there lies in another place here, it was carried from one to the other.** That leaves no mark. The two places are drawn against each other then, for both the same two: or each could get it from the
    /// other, or keep it where it was. `brings`: what comes with these places. It goes by the first thing in the place.
    pub(super) fn stands_back(
        &self,
        anew: &Anew,
        at: Frame,
        cells: impl Iterator<Item = (CellKey, Hash)>,
        brings: Option<&Arrival>,
    ) -> BTreeSet<CellKey> {
        let (Some((w, me)), Some(near)) =
            (self.world.part_world().zip(self.cells.arrivals.me()), self.telling.near_now())
        else {
            return BTreeSet::new();
        };
        let since = |_: &MemberKey| anew.at;
        let is_quiet = |c: &CellKey| {
            anew.there.in_cell(c).next().is_none()
                && w.presences().in_cell(c).next().is_none()
                && !near.stays.was_there(&me, c, anew.at)
                && near.stays.who_were(c, &me, &since, Frame(u64::MAX), false).next().is_none()
                && !w.is_old(c)
        };
        let cells: Vec<(CellKey, Hash)> = cells.filter(|(c, _)| is_quiet(c)).collect();
        if cells.is_empty() {
            return BTreeSet::new();
        }
        let lot = |h: Hash| {
            let mut of = pe_core::commit::Hasher::new("pe.anew.place.v1");
            of.write_u64(anew.at.0).write(&h.0);
            of.finish().0
        };
        // Nothing moves there, so if that state isn't kept any more a newer one says the same.
        let mine =
            |c: &CellKey| self.asked_as_of(at, c).or_else(|| self.asked_as_of(*self.sig_heads.keys().next_back()?, c));
        let (now, nothing) = (w.cells_now(), pe_world::walk::hash_of_nothing());
        // Of each place that is empty here, where the first of the things that they have there lies here.
        let mut carried: BTreeMap<CellKey, CellKey> = BTreeMap::new();
        if let Some(b) = brings.filter(|_| cells.iter().any(|(c, _)| now.is_empty(c))) {
            let (here, theirs) = (w.places(), b.world.places());
            for x in b.ids.iter().filter(|x| b.world.store().exists(**x) && w.store().exists(**x)) {
                if let (Some(c), Some(is)) = (theirs.cell(*x), here.cell(*x)) {
                    carried.entry(c).or_insert(is);
                }
            }
        }
        let is_ours = |(c, theirs): &(CellKey, Hash)| {
            let own = match (now.is_empty(c), *theirs == nothing) {
                (true, _) => carried.get(c).filter(|is| *is != c && is_quiet(is)),
                (false, true) => return true,
                (false, false) => Some(c),
            };
            own.and_then(mine).is_some_and(|mine| lot(mine) < lot(*theirs))
        };
        cells.into_iter().filter(is_ours).map(|(c, _)| c).collect()
    }

    /// Whose version of `c` counts for the things in it: of those who have been there without a break since all began anew, and may move `x`.
    fn whose_thing(&self, anew: &Anew, w: &pe_world::World, x: ObjectId, c: &CellKey) -> Option<(MemberKey, Frame)> {
        let there = w.presences();
        let may = |m: &MemberKey| {
            let others = w.permits(*m, perm::OTHERS) || w.store().exists(x) && w.store().node(x).creator == *m;
            others && w.permits(*m, perm::EDIT)
        };
        anew.whose(c, |m| there.present(m, c).is_some_and(|since| since <= anew.at) && may(m))
    }

    /// `from` has these in their places, `names` says which, as of the frame of `b`. What of it lay in this player's place then, who has been there longer than `from` in theirs, is noted: it is to be put right.
    /// However late that comes: both have been where they are since then. But only until all that `from` has is in here for the first time since: what somebody throws over later on is in both places for a moment too.
    pub(super) fn note_twice(&self, anew: &Anew, from: &MemberKey, b: &Arrival, names: &dyn Fn(&CellKey) -> bool) {
        let Some((w, me)) = self.world.part_world().zip(self.cells.arrivals.me()) else { return };
        if w.has_word_of(from) >= Some(anew.at) {
            return;
        }
        // As of that very frame: since then it may have moved. If that state isn't kept any more, as it is now: at worst something is put where it is.
        let here = self.state_of(b.at).map_or(w, |(then, _)| then);
        let (mine, theirs, there) = (here.places(), b.world.places(), w.presences());
        let was_in = |m: &MemberKey, c: &CellKey| there.present(m, c).is_some_and(|since| since <= anew.at);
        for &x in b.ids.iter().filter(|x| b.world.store().exists(**x) && b.world.store().parent(**x).is_none()) {
            let (Some(c), Some(other)) = (mine.cell(x), theirs.cell(x).filter(|c| names(c))) else { continue };
            if c == other || names(&c) || w.is_astray(x) || !was_in(&me, &c) || !was_in(from, &other) {
                continue;
            }
            let Some((_, since)) = self.whose_thing(anew, w, x, &c).filter(|(m, _)| *m == me) else { continue };
            let is_first = self.whose_thing(anew, w, x, &other).is_none_or(|(o, theirs)| {
                since < theirs || since == theirs && pe_seams::tie::whose(anew.at, None, [me, o]) == Some(me)
            });
            if is_first {
                anew.with(|s| _ = s.twice.insert(x, b.at));
            }
        }
    }

    /// [`pe_seams::presence::walking::Walks::to_put_right`].
    pub(super) fn is_ours_to_put_right(&self) -> Vec<(ObjectId, bool)> {
        let Some(anew) = self.cells.arrivals.anew().upto(self.frame) else { return Vec::new() };
        let Some((w, me)) = self.world.part_world().zip(self.cells.arrivals.me()) else { return Vec::new() };
        // What was put right is looked at again only if somebody says something else of a frame after that.
        let mut twice: Vec<ObjectId> = anew.with(|s| {
            let Since { twice, done, .. } = s;
            let is_left = |(x, said): &(&ObjectId, &Frame)| done.get(x).is_none_or(|(at, n)| at < said && *n < TRIES);
            twice.iter().filter(is_left).map(|(x, _)| *x).collect()
        });
        if !twice.is_empty() {
            let places = w.places();
            let is_ours = |x: ObjectId| self.whose_thing(&anew, w, x, &places.cell(x)?).filter(|(m, _)| *m == me);
            twice.retain(|x| is_ours(*x).is_some());
        }
        // That is known only once everybody's word is in, however long after that frame it is. What gets lost later on isn't meant: nobody could say that its place here is the right one.
        let is_in = w.is_all_right_as_of() >= anew.at;
        let all_in = anew.with(|s| {
            s.all_in = s.all_in.or(is_in.then_some(self.frame));
            s.all_in
        });
        let mut nobody_has = all_in.map(|by| w.nobody_has((anew.at, by))).unwrap_or_default();
        nobody_has.retain(|x| w.store().parent(*x).is_none());
        let mut out: Vec<(ObjectId, bool)> = twice.into_iter().map(|x| (x, false)).collect();
        if !nobody_has.is_empty() {
            // Whoever has been in the game longest comes first, of those who may do that.
            let may = |m: &MemberKey| w.may_bring_since_anew(m);
            let all = w.presences();
            let mut all: Vec<(Frame, MemberKey)> =
                all.ranges().filter(|(m, _)| may(m)).map(|(m, r)| (r.told_since(), *m)).collect();
            all.sort_unstable();
            let turn = all.iter().position(|(_, m)| *m == me).map(|n| n as u64);
            let next = NEXT_S * u64::from(self.rate.hz());
            anew.with(|s| {
                s.nowhere.retain(|x, _| nobody_has.contains(x));
                for x in nobody_has {
                    let since = s.nowhere.entry(x).or_insert(self.frame).0;
                    let waits = s.done.get(&x).is_some_and(|(at, n)| self.frame.0 < at.0 + next || *n >= TRIES);
                    if turn.is_some_and(|n| self.frame.0 >= since + next * n) && !waits {
                        out.push((x, true));
                    }
                }
            });
        }
        if !out.is_empty() {
            let own = w.on_players();
            out.retain(|(x, _)| !own.contains(x));
        }
        out
    }

    /// Whether `c`, which is here as of `since`, still waits for another one's version since all began anew. Of all in a cube nobody can tell at once, before everybody's word from then on is in.
    pub(super) fn waits_since_anew(&self, c: &CellKey, within: bool, since: Frame) -> bool {
        let Some(a) = self.cells.arrivals.anew().upto(self.frame).filter(|a| since < a.at) else { return false };
        let Some((w, me)) = self.world.part_world().zip(self.cells.arrivals.me()) else { return false };
        let there = w.presences();
        let waits = |m: &MemberKey| *m != me && w.has_word_of(m) < Some(a.at);
        match within {
            true => there.ranges().any(|(m, _)| waits(m)),
            false => a.whose(c, |m| there.range(m).is_some()).is_some_and(|(m, _)| waits(&m)),
        }
    }

    /// What `a` brings along that lies here in another place, whose version counts here since all began anew: each player had it somewhere else. Each with whether it stays where it is here: the version of whoever
    /// has been in their place longer counts, wherever the thing lies in it. What touches each other goes by the best of its places, so that a pile comes from one of them.
    pub(super) fn twice_since_anew(&self, a: &Arrival) -> Vec<(ObjectId, bool)> {
        let Some((w, me)) = self.world.part_world().zip(self.cells.arrivals.me()) else { return Vec::new() };
        let within = |n: &Arc<Anew>| a.at.0 <= n.at.0 + COMES_WITHIN_S * u64::from(self.rate.hz());
        let Some(anew) = self.cells.arrivals.anew().upto(a.at).filter(within) else { return Vec::new() };
        let Some(&giver) = a.tellers.first().filter(|m| **m != me) else { return Vec::new() };
        let covered: BTreeMap<CellKey, bool> = a.cells.iter().map(|(c, known)| (*c, known.within)).collect();
        let (here, theirs) = (w.places(), a.world.places());
        let there = w.presences();
        let whose = |c: &CellKey| anew.whose(c, |m| there.range(m).is_some());
        // As of when somebody has been in the places of theirs in which one of these lies.
        let best = |who: MemberKey, cells: &BTreeSet<CellKey>| {
            cells.iter().filter_map(whose).filter(|(m, _)| *m == who).map(|(_, since)| since).min()
        };
        let mut out = Vec::new();
        for &x in &a.ids {
            let Some(c) = here.cell(x).filter(|c| !pe_world::here::covers(&covered, c)) else { continue };
            // An old copy stands back for whatever comes.
            if w.is_old(&c) || w.is_only_copy(x) {
                continue;
            }
            let pile = if self.physics.has_body(x) { self.physics.island_of(x) } else { Vec::new() };
            let mine: BTreeSet<CellKey> = pile.iter().filter_map(|y| here.cell(*y)).chain([c]).collect();
            let with = a.image.groups.values().find(|g| g.members.contains(&x));
            let members = with.into_iter().flat_map(|g| g.members.iter().copied());
            let come: BTreeSet<CellKey> = members.chain([x]).filter_map(|y| theirs.cell(y)).collect();
            // What was given by a third one lies in a place of theirs.
            let holder = if best(me, &mine).is_some() { Some(me) } else { whose(&c).map(|(m, _)| m) };
            let Some(holder) = holder.filter(|m| *m != giver) else { continue };
            let stays = match (best(holder, &mine), best(giver, &come)) {
                (Some(a), Some(b)) if a == b => pe_seams::tie::whose(anew.at, None, [holder, giver]) == Some(holder),
                (Some(a), Some(b)) => a < b,
                (is, _) => is.is_some(),
            };
            out.push((x, stays));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use pe_core::coords::{Offset, Pos};
    use pe_seams::Class;
    use pe_seams::presence::{Centres, ORDINARY, Reach};
    use pe_seams::test_util::{EntryBuilder, TestKeys};

    use super::super::joined::tests::{BODY, BOX, part, two_boxes};
    use super::*;

    const A: MemberKey = MemberKey([1; 32]);
    const B: MemberKey = MemberKey([2; 32]);
    const C: MemberKey = MemberKey([3; 32]);

    fn at(x: f64) -> Pos {
        Pos::ORIGIN.checked_add(Offset([x, 0.1, 0.1])).expect("in range")
    }

    /// Who stands where since when.
    fn there(all: &[(MemberKey, f64, u64)]) -> Arc<Presences> {
        let mut now = Presences::default();
        now.set_reach(Reach::Cells(2), [], Frame(0));
        for (who, x, f) in all {
            now.sign(*who, Centres::of(at(*x), ORDINARY).expect("a place"), false, Frame(*f), 60).expect("signed");
        }
        Arc::new(now)
    }

    /// Two stand at a box that is a guess for this one, and all begin anew. If this one was there first it is right here from then on. If the other one was, or this one says that they don't have the place, it is an
    /// old copy that is no guess: it waits for theirs. Stepped again it comes to the same, and if nobody begins anew after all nothing has changed. Red with nothing done to the marks, and with one's own version
    /// taken for right.
    #[test]
    fn what_is_a_guess_there_is_right_for_one_and_old_for_the_other() {
        let keys = TestKeys::new(5, 2);
        for (first, lacks) in [(0, false), (1, false), (0, true)] {
            let mut r = two_boxes((200.0, 0.25), (16.3, 0.25));
            let c = part(&r).places().cell(BOX).expect("a place");
            r.tell_others(keys.key(0), 60);
            let w = r.world.part_world_mut().expect("a part");
            (0..2).for_each(|i| w.set_member(keys.key(i), pe_world::perm::EDIT));
            w.hold_all(Frame(0));
            for i in [first, 1 - first] {
                let spot = Pos::ORIGIN.checked_add(Offset([16.0, 1.0, 16.0])).expect("in range");
                let centres = Centres::of(spot, ORDINARY).expect("a place");
                let input = pe_world::Input::Present { centres, jumps: false, angle: None };
                let e = EntryBuilder::new(&keys, i).next(Class::Input, r.frame, input.encode().into());
                r.step(&[&e], true);
                r.step(&[], true);
            }
            let since = r.frame;
            r.world.part_world_mut().expect("a part").mark_open([BOX], since);
            r.step(&[], true);
            assert!(part(&r).open().things.contains_key(&BOX), "else it tests nothing");
            let (at, vector) = (r.frame, r.vector.clone());
            let (world, image) = r.save_state().expect("a state");
            let says: Lacks = if lacks { [(keys.key(0), vec![c])].into() } else { Lacks::new() };
            r.cells.arrivals.anew().1.write().expect("by hand").insert(at, Arc::new(says));
            r.step(&[], true);
            let is_mine = first == 0 && !lacks;
            let what = format!("{first} was there first, lacks {lacks}");
            assert!(!part(&r).open().things.contains_key(&BOX), "{what}: no guess any more");
            r.step(&[], true);
            assert_eq!(part(&r).is_old(&c), !is_mine, "{what}");
            assert_eq!(part(&r).right_up_to(&c) >= at, is_mine, "{what}");
            // Another entry came in, and they don't begin anew there.
            r.cells.arrivals.anew().1.write().expect("by hand").clear();
            r.restore_state(at, &world, &image, &vector).expect("it is one of this machine's own");
            r.step(&[], true);
            assert!(part(&r).open().things.contains_key(&BOX), "{what}: a guess as before");
            assert!(r.cells.arrivals.anew().upto(r.frame).is_none(), "{what}");
            assert_eq!(r.faults, 0);
        }
    }

    /// (`1343p2`; @chunks-reviewer, @engine-architect) Two have been in one place for as long as each other, and in the large ones around it, in which nothing lies. All begin anew, and the other one's version counts. Nobody ever
    /// names an empty place, so these are right here once the other one's word from then on is in: it is of all that they have. Not by one from before that. Red without the word looked at: they were old for good, and a
    /// script that looked into one made a guess of its thing with every step.
    #[test]
    fn an_empty_place_is_right_once_the_word_of_whoever_counts_is_in() {
        let keys = TestKeys::new(5, 2);
        let mut r = two_boxes((200.0, 0.25), (16.3, 0.25));
        r.tell_others(keys.key(0), 60);
        let w = r.world.part_world_mut().expect("a part");
        (0..2).for_each(|i| w.set_member(keys.key(i), pe_world::perm::EDIT));
        w.hold_all(Frame(0));
        // The other one is there first.
        for i in [1, 0] {
            let spot = Pos::ORIGIN.checked_add(Offset([16.0, 1.0, 16.0])).expect("in range");
            let centres = Centres::of(spot, ORDINARY).expect("a place");
            let input = pe_world::Input::Present { centres, jumps: false, angle: None };
            let e = EntryBuilder::new(&keys, i).next(Class::Input, r.frame, input.encode().into());
            r.step(&[&e], true);
            r.step(&[], true);
        }
        let c = part(&r).places().cell(BOX).expect("a place");
        let from = part(&r).here().all_from().expect("a part");
        let up = |n: i32| CellKey { level: c.level + n, c: c.c.map(|x| x >> n) };
        let is_empty = |c: &CellKey| part(&r).things_in(&[(*c, false)]).is_empty();
        let empty: Vec<CellKey> = (1..from - c.level)
            .map(up)
            .filter(|c| is_empty(c) && part(&r).presences().present(&keys.key(0), c).is_some())
            .collect();
        assert!(!empty.is_empty(), "it tests nothing: {c:?} up to {from}");
        let all: Vec<CellKey> = empty.iter().copied().chain([c]).collect();
        let old = |r: &ReplicaImpl<crate::PeWorld>| all.iter().filter(|c| part(r).is_old(c)).count();
        let at = r.frame;
        r.cells.arrivals.anew().1.write().expect("by hand").insert(at, Arc::default());
        for _ in 0..3 {
            r.step(&[], true);
        }
        assert_eq!(old(&r), all.len(), "it tests nothing: the other one's counts");
        for (said, left) in [(Frame(at.0 - 1), all.len()), (at, 0)] {
            r.world.part_world_mut().expect("a part").word_is_in(keys.key(1), said, &keys.key(0));
            r.step(&[], true);
            assert_eq!(old(&r), left, "their word as of {said:?}, all began anew at {at:?}");
        }
        assert!(all.iter().all(|c| part(&r).right_up_to(c) >= at));
        assert!(all.iter().all(|c| !r.waits_since_anew(c, false, Frame(1)) && !r.waits_since_anew(c, true, Frame(1))));
        assert_eq!(r.faults, 0);
    }

    /// (Case 46, `l46-968a`) Two stand at a box that still moves, and it is a guess for nobody. All begin anew: for whoever's version counts it goes on, for the other one it is an old copy that waits for theirs, like
    /// what rests there. Red with what ran in the step before that frame taken for right: each kept their own for good, and nothing settled for three more minutes. This player's own body goes on either way. Red without that: they stood still until the place had come (@chunks-reviewer).
    #[test]
    fn what_still_moves_there_is_an_old_copy_for_the_other_one_too() {
        let keys = TestKeys::new(5, 2);
        for first in [0, 1] {
            // It still falls, and the body beside it stands.
            let mut r = two_boxes((18.3, 0.25), (16.3, 6.0));
            let c = part(&r).places().cell(BOX).expect("a place");
            r.tell_others(keys.key(0), 60);
            let w = r.world.part_world_mut().expect("a part");
            (0..2).for_each(|i| w.set_member(keys.key(i), pe_world::perm::EDIT));
            w.hold_all(Frame(0));
            for i in [first, 1 - first] {
                let spot = Pos::ORIGIN.checked_add(Offset([16.0, 1.0, 16.0])).expect("in range");
                let centres = Centres::of(spot, ORDINARY).expect("a place");
                let input = pe_world::Input::Present { centres, jumps: false, angle: None };
                let e = EntryBuilder::new(&keys, i).next(Class::Input, r.frame, input.encode().into());
                r.step(&[&e], true);
                r.step(&[], true);
            }
            r.have_just_run(&[BOX, BODY]);
            let right = |x| r.telling.near_now().and_then(|n| n.right_as_of(x));
            assert_eq!(
                [BOX, BODY].map(right),
                [Some(r.frame); 2],
                "else it tests nothing: they ran in the step before"
            );
            let at = r.frame;
            assert!(part(&r).on_player(keys.key(0)).contains(&BODY), "else it tests nothing");
            r.cells.arrivals.anew().1.write().expect("by hand").insert(at, Arc::default());
            r.step(&[], true);
            for _ in 0..3 {
                r.step(&[], true);
                assert_eq!(part(&r).is_old(&c), first == 1, "{first} was there first");
                assert!(!part(&r).is_copy(BODY), "{first} was there first: this player's own body");
                assert_eq!(part(&r).is_old_thing(BOX), first == 1, "{first} was there first: the box too");
                assert_eq!(
                    part(&r).has_followed(BOX, at),
                    first == 0,
                    "{first} was there first: what comes for it goes in"
                );
            }
            assert_eq!(r.faults, 0);
        }
    }

    /// Whoever has been there longest has it, whatever the order; of two who came at once the lot names one, not the same one at every such frame. Whoever says that they don't have the place, or a larger one
    /// around it, is passed over, and so is whoever is gone since. Where nobody is it is nobody's. Red with the lowest key, and with what they lack passed over.
    #[test]
    fn whoever_has_been_there_longest_and_has_it_counts() {
        let c = at(0.0).cell(ORDINARY).expect("a cell");
        let of = |all: &[(MemberKey, f64, u64)], lacks: Lacks, f: u64| {
            Anew::new(Frame(f), there(all), (Arc::new(lacks), Arc::default()))
        };
        let all = |_: &MemberKey| true;
        let one = [(B, 0.5, 100), (A, 0.5, 200), (C, 900.0, 50)];
        assert_eq!(of(&one, Lacks::new(), 600).whose(&c, all).map(|w| w.0), Some(B));
        let around = CellKey { level: c.level + 2, c: c.c.map(|x| x >> 2) };
        for cube in [c, around] {
            let lacks: Lacks = [(B, vec![cube])].into();
            assert_eq!(of(&one, lacks, 600).whose(&c, all).map(|w| w.0), Some(A), "B doesn't have it: {cube:?}");
        }
        let below = CellKey { level: c.level - 1, c: c.c.map(|x| x << 1) };
        let lacks: Lacks = [(B, vec![below])].into();
        assert_eq!(of(&one, lacks, 600).whose(&c, all).map(|w| w.0), Some(B), "only something smaller is missing");
        // Certain comes before guess, whoever was there first, and guess before nothing.
        for (lacks, guesses, whose) in [
            (&[][..], &[B][..], Some(A)),
            (&[], &[A, B], Some(B)),
            (&[A], &[B], Some(B)),
            (&[B], &[A], Some(A)),
            (&[A, B], &[], None),
        ] {
            let says = |of: &[MemberKey]| Arc::new(of.iter().map(|m| (*m, vec![c])).collect::<Lacks>());
            let anew = Anew::new(Frame(600), there(&one), (says(lacks), says(guesses)));
            assert_eq!(anew.whose(&c, all).map(|w| w.0), whose, "lacked by {lacks:?}, guessed by {guesses:?}");
        }
        assert_eq!(of(&one, Lacks::new(), 600).whose(&c, |m| *m != B).map(|w| w.0), Some(A), "B is gone");
        let far = at(-5_000.0).cell(ORDINARY).expect("a cell");
        assert_eq!(of(&one, Lacks::new(), 600).whose(&far, all), None);
        let both = [(A, 0.5, 100), (B, 0.5, 100)];
        let named: BTreeSet<MemberKey> =
            (1..40).filter_map(|n| of(&both, Lacks::new(), n * 60).whose(&c, all).map(|w| w.0)).collect();
        assert_eq!(named, [A, B].into());
    }
}
