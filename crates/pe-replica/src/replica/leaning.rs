//! (Regions: every player holds the whole domain) How a guess ends that is one only because it went by a copy
//! ([`pe_world::leans`]): a box that came against something of which this machine had only how it was.
//!
//! - **Somebody has it for real:** they say so as soon as they see that it is a guess here, as with any guess ([`super::telling`]). It goes in as of their frame.
//! - **Nobody has:** then the version of one of those who guess it counts, and everybody works out the same whose ([`pe_seams::Stating::is_ours_to_say`]). There
//!   it is no guess any more from a frame on, and the others are told it as something that somebody has for real.
//! - **Not before everybody who could know better has had their say** ([`World::is_all_said`]).
//!
//! **A guess that went by no copy ends in the same way** ([`World::may_end_alone`], @engine-architect, @chunks-reviewer): it touched something that had just come in, or was changed when it was too late to
//! step that again. Whoever has only a copy of it doesn't vouch for it, so without this it would wait for good. What touches each other ends together, or not at all.
//!
//! **If somebody else has a version of it too,** as a guess or an old copy, the one counts that was last known to be right latest ([`pe_seams::Stating::newest_copies`]): however the guess came about, somebody may
//! have moved the thing since this machine last had it for certain. Whoever was there all the while has the newest. If the latest is an old copy, whoever has it takes it for the right one, as if somebody had
//! told them, and tells it to the others.
//!
//! **A place can be a guess by itself,** with nothing in it that is one: what lay there may have been something else. Whoever is there says how it is. If this machine's player is the one who has been
//! there longest, and nobody else since before it became one, their version counts ([`ReplicaImpl::own_places_count`]): whoever builds something where nobody else is would never have anything settled.
//!
//! It ends in the frame that is stepped next: nothing is stepped again for it. It is kept beside the entries like what arrives ([`super::cells`]), so after a
//! roll-back it ends at the same frame again, unless it went by something else by then.

use std::sync::RwLock;

use pe_core::coords::CellKey;
use pe_seams::statement::Stays;
use pe_seams::told::Counted;
use pe_world::World;
use pe_world::leans::LeansOn;

use super::*;

/// What made something a guess, as it ended.
#[derive(Clone, Debug)]
enum Was {
    Leaning(LeansOn),
    /// It went by nothing, and was one since then. If it is one since another frame, it became that for a new reason.
    Since(Frame),
}

/// Things that end, each with that.
type Ending = Vec<(ObjectId, Was)>;

/// By the frame at whose start they are none any more: what made them one. One list for the live line and all copies that step beside it.
#[derive(Clone, Debug, Default)]
pub(super) struct Ended(
    Arc<RwLock<BTreeMap<Frame, BTreeMap<ObjectId, Was>>>>,
    /// Those that leaned on nothing, for the log: since when they were one, and when it ended.
    Arc<RwLock<Vec<(ObjectId, Frame, Frame)>>>,
    Arc<RwLock<Counts>>,
    /// The same for places, each with since when it was one.
    Arc<RwLock<BTreeMap<Frame, BTreeMap<CellKey, Frame>>>>,
);

/// Of what nobody has for real, what counts as it is here.
#[derive(Clone, Debug, Default)]
struct Counts {
    /// What others have a version of too and may end by the next [`ReplicaImpl::end_guesses`], since this machine's counts: each with the frame it goes by.
    turns: BTreeMap<ObjectId, (Frame, Counted)>,
    /// The old copies that count: each with the frame up to which that was decided, and the one at which it went in ([`ReplicaImpl::these_count`]).
    copies: BTreeMap<ObjectId, [Frame; 2]>,
    /// For the log.
    said: Vec<Counted>,
    /// Whose version of a guess went in last, and as of which frame. And where two that touch each other are from different players.
    from: BTreeMap<ObjectId, (MemberKey, Frame)>,
    split: BTreeMap<(ObjectId, ObjectId), (Split, bool)>,
}

/// Two things that touch each other, each with whose version of it counts and as of which frame: a pile that was put together from two versions may fly apart (@engine-architect).
pub(super) type Split = [(ObjectId, MemberKey, Frame); 2];

/// How many frames apart two of these are looked at together: about a round with 120 steps a second.
const TOGETHER: u64 = 600;

impl Ended {
    pub(super) fn forget_below(&self, f: Frame) {
        let mut all = self.0.write().unwrap_or_else(|e| e.into_inner());
        if all.first_key_value().is_some_and(|(at, _)| *at < f) {
            *all = all.split_off(&f);
        }
        let mut places = self.3.write().unwrap_or_else(|e| e.into_inner());
        if places.first_key_value().is_some_and(|(at, _)| *at < f) {
            *places = places.split_off(&f);
        }
    }

    /// What ends at `from` or later of what is `known` doesn't, since a return goes in there: it was decided by this side's own world. What is a guess still ends anew.
    pub(super) fn leave_out(&self, from: Frame, known: &super::cells::ByReturn<'_>) {
        let mut all = self.0.write().unwrap_or_else(|e| e.into_inner());
        all.range_mut(from..).for_each(|(_, of)| of.retain(|x, _| !known.has(*x)));
        all.retain(|_, of| !of.is_empty());
        let mut places = self.3.write().unwrap_or_else(|e| e.into_inner());
        places.range_mut(from..).for_each(|(_, of)| of.retain(|c, _| !known.has_place(c)));
        places.retain(|_, of| !of.is_empty());
    }

    fn places_at(&self, f: Frame) -> BTreeMap<CellKey, Frame> {
        self.3.read().unwrap_or_else(|e| e.into_inner()).get(&f).cloned().unwrap_or_default()
    }

    pub(super) fn news(&self) -> Vec<(ObjectId, Frame, Frame)> {
        std::mem::take(&mut *self.1.write().unwrap_or_else(|e| e.into_inner()))
    }

    pub(super) fn counted(&self) -> Vec<Counted> {
        std::mem::take(&mut self.counts().said)
    }

    pub(super) fn split(&self) -> Vec<Split> {
        let mut counts = self.counts();
        let new = counts.split.values_mut().filter(|(_, said)| !*said);
        new.map(|(of, said)| {
            *said = true;
            *of
        })
        .collect()
    }

    fn counts(&self) -> std::sync::RwLockWriteGuard<'_, Counts> {
        self.2.write().unwrap_or_else(|e| e.into_inner())
    }

    fn at(&self, f: Frame) -> BTreeMap<ObjectId, Was> {
        self.0.read().unwrap_or_else(|e| e.into_inner()).get(&f).cloned().unwrap_or_default()
    }

    fn add(&self, f: Frame, all: Ending) {
        let alone = all.iter().filter_map(|(x, was)| match was {
            Was::Since(since) => Some((*x, *since, f)),
            Was::Leaning(_) => None,
        });
        self.1.write().unwrap_or_else(|e| e.into_inner()).extend(alone);
        self.0.write().unwrap_or_else(|e| e.into_inner()).entry(f).or_default().extend(all);
    }
}

impl<W: WorldModel> ReplicaImpl<W> {
    /// [`pe_seams::Tells::ends_guesses`].
    pub fn end_guesses(&mut self, all: &[(Frame, ObjectId, Frame)]) -> Vec<ObjectId> {
        let now = self.frame;
        let turns = std::mem::take(&mut self.cells.arrivals.ended().counts().turns);
        // While frames are stepped again, what it leans on may be something else in a moment.
        if self.frame < self.reached || self.steps_again() {
            return Vec::new();
        }
        let Some((w, me)) = self.world.part_world().zip(self.cells.arrivals.me()) else { return Vec::new() };
        // From the last frame on the others look anew whose it is.
        let mine = all.iter().filter(|(_, _, before)| now < *before);
        let mut mine: BTreeMap<ObjectId, Frame> = mine.map(|(at, x, _)| (*x, *at)).collect();
        mine.extend(turns.iter().map(|(x, (at, _))| (*x, *at)));
        // Many may have one long list of places: that is gone through once for each frame.
        let mut last: Option<(&LeansOn, bool)> = None;
        let mut lean = |x: ObjectId, at: Frame| {
            let on = w.leans(x).filter(|on| on.last() < at)?;
            let is_said = match last {
                Some((l, said)) if l.last() == on.last() && l.goes_by_the_same(on) => said,
                _ => w.is_all_said(on, &me),
            };
            last = Some((on, is_said));
            is_said.then(|| on.clone())
        };
        let leaning = mine.iter().filter_map(|(x, at)| Some((*x, Was::Leaning(lean(*x, *at)?)))).collect();
        let ends = self.piles_that_end(w, &me, &mine, leaning);
        if ends.is_empty() {
            return Vec::new();
        }
        let ids = ends.iter().map(|(x, _)| *x).collect();
        let said: Vec<Counted> = ends.iter().filter_map(|(x, _)| Some(turns.get(x)?.1.clone())).collect();
        self.note_whose(&ends.iter().map(|(x, _)| *x).collect::<Vec<_>>(), me, now);
        self.cells.arrivals.ended().counts().said.extend(said);
        self.cells.arrivals.ended().add(now, ends);
        self.begin_again_at(now);
        ids
    }

    /// [`pe_seams::Tells::why_they_stay`]: by the same conditions as [`Self::end_guesses`], in the same order.
    pub(super) fn why_these_stay(&self, these: &[(Frame, ObjectId)]) -> Vec<Stays> {
        let Some((w, me)) = self.world.part_world().zip(self.cells.arrivals.me()) else { return Vec::new() };
        let mine: BTreeSet<ObjectId> = these.iter().map(|(_, x)| *x).collect();
        let steps = self.frame < self.reached || self.steps_again();
        let one = |&(at, what): &(Frame, ObjectId)| {
            let stays = |why| Stays { what, why, who: Vec::new(), places: Vec::new(), with: Vec::new() };
            let since = *w.open().things.get(&what)?;
            if steps {
                return Some(stays("frames are being stepped again"));
            }
            let mut touched = BTreeSet::from([what]);
            if self.physics.has_body(what) {
                touched.extend(self.physics.island_of(what));
            }
            let unsaid = match w.leans(what) {
                Some(on) if on.last() >= at => {
                    return Some(stays("since the frame that counts it has gone by something else that is old"));
                }
                Some(on) => w.is_unsaid(on, &me),
                None if w.open().silent.contains(&what) => return Some(stays("it waits for somebody silent")),
                None if w.may_end_alone(what).is_none() => return Some(stays("it's only a copy here")),
                None if since >= at => return Some(stays("it has been a guess only since the frame that counts")),
                None => w.is_unsaid(&self.around_since(w, &me, &touched, since, at), &me),
            };
            if !unsaid.is_empty() {
                let who: BTreeSet<MemberKey> = unsaid.iter().flat_map(|(_, who)| who).copied().collect();
                let places = unsaid.into_iter().map(|(c, _)| c).collect();
                return Some(Stays { who: who.into_iter().collect(), places, ..stays("not all have had their say") });
            }
            let fixed = self.physics.body_box(what).map(|b| self.physics.fixed_reaching(&b)).unwrap_or_default();
            let above = std::iter::successors(w.store().parent(what), |p| w.store().parent(*p));
            let all: BTreeSet<ObjectId> = touched.iter().copied().chain(fixed).chain(above).collect();
            let with = all.into_iter().filter(|y| w.open().things.contains_key(y) && !mine.contains(y)).collect();
            Some(Stays { with, ..stays("something that it touches stays a guess, or it ends in a moment") })
        };
        these.iter().filter_map(one).collect()
    }

    /// [`pe_seams::presence::walking::Walks::places_count`].
    pub(super) fn these_places_count(&mut self, cells: &[CellKey]) -> Vec<CellKey> {
        let now = self.frame;
        if cells.is_empty() || self.frame < self.reached || self.steps_again() {
            return Vec::new();
        }
        let Some((w, me)) = self.world.part_world().zip(self.cells.arrivals.me()) else { return Vec::new() };
        let ends: BTreeMap<CellKey, Frame> =
            cells.iter().filter_map(|c| Some((*c, w.place_may_end(c, &me)?))).collect();
        if ends.is_empty() {
            return Vec::new();
        }
        let all = ends.keys().copied().collect();
        self.cells.arrivals.ended().3.write().unwrap_or_else(|e| e.into_inner()).entry(now).or_default().extend(ends);
        self.begin_again_at(now);
        all
    }

    /// The places that are a guess here and of which this player's version counts: they are there, whoever else is came only after it had become one, and after them. Of two who came in the same
    /// frame the lot names one.
    pub(super) fn own_places(&self) -> Vec<CellKey> {
        let Some((w, me)) = self.world.part_world().zip(self.cells.arrivals.me()) else { return Vec::new() };
        if w.holds_all().is_none() || w.open().cells.is_empty() {
            return Vec::new();
        }
        let there = w.presences();
        let is_ours = |(c, since): &(&CellKey, &Frame)| {
            let Some(own) = there.present(&me, c) else { return false };
            let first = |m: MemberKey, came: Frame| match own.cmp(&came) {
                std::cmp::Ordering::Equal => pe_seams::tie::whose(came, None, [me, m]) == Some(me),
                order => order.is_lt(),
            };
            there.in_cell(c).filter(|(m, _)| *m != me).all(|(m, came)| came > **since && first(m, came))
        };
        w.open().cells.iter().filter(is_ours).map(|(c, _)| *c).collect()
    }

    /// What `who` has of these, which were guesses here, counts from `at` on. Whether something that touches one of them went by somebody else's version a moment ago is for the log.
    pub(super) fn note_whose(&self, these: &[ObjectId], who: MemberKey, at: Frame) {
        if these.is_empty() {
            return;
        }
        let mut counts = self.cells.arrivals.ended().counts();
        counts.from.retain(|_, (_, f)| f.0.saturating_add(TOGETHER) >= at.0);
        for &x in these {
            let island = if self.physics.has_body(x) { self.physics.island_of(x) } else { Vec::new() };
            for y in island.into_iter().filter(|y| *y != x && !these.contains(y)) {
                let Some(&(other, f)) = counts.from.get(&y).filter(|(m, _)| *m != who) else { continue };
                counts.split.entry((x.min(y), x.max(y))).or_insert(([(x, who, at), (y, other, f)], false));
            }
        }
        counts.from.extend(these.iter().map(|x| (*x, (who, at))));
        while counts.split.len() > 1_024 {
            counts.split.pop_first();
        }
    }

    /// [`pe_seams::Tells::these_count`]. An old copy counts once by what was decided for a round. If this machine's player isn't where it lies and somebody else is, it is one again with the next step,
    /// and it was put in anew at every step for as long as the round went on, each time with the whole state saved: 7 ms a step (`l45-1233c`, @chunks-reviewer).
    /// If it was taken out again since, or has become a guess once more, it does go in again.
    pub fn these_count(&mut self, all: &[pe_seams::statement::NewestCopy]) -> Vec<ObjectId> {
        let now = self.frame;
        if all.is_empty() || self.frame < self.reached || self.steps_again() {
            return Vec::new();
        }
        let Some((w, me)) = self.world.part_world().zip(self.cells.arrivals.me()) else { return Vec::new() };
        let (mut turns, mut copies) = (BTreeMap::new(), Vec::new());
        let (places, there) = (w.places(), w.presences());
        let arrivals = &self.cells.arrivals;
        let mut done = std::mem::take(&mut arrivals.ended().counts().copies);
        done.retain(|x, [until, at]| now < *until && *at <= now && arrivals.named(*at, *x).is_some());
        for c in all.iter().filter(|c| now < c.until && w.store().exists(c.what)) {
            let near = |m: &MemberKey| places.cell(c.what).is_some_and(|p| there.in_cell(&p).any(|(n, _)| n == *m));
            let guess = w.open().things.get(&c.what).copied();
            let others = c.others.iter().map(|(m, f)| (*m, *f, near(m))).collect();
            let counted = Counted { what: c.what, guess, of: c.of, others };
            if !w.is_only_copy(c.what) {
                turns.extend(guess.map(|_| (c.what, (c.at, counted))));
            } else if !w.is_astray(c.what)
                && self.cells.arrivals.named(now, c.what).is_none()
                && (guess.is_some() || done.get(&c.what).is_none_or(|[until, _]| *until != c.until))
            {
                copies.push((counted, c.until));
            }
        }
        {
            let mut counts = self.cells.arrivals.ended().counts();
            (counts.turns, counts.copies) = (turns, done);
        }
        let mut out = Vec::new();
        let ours: BTreeSet<ObjectId> = copies.iter().map(|(c, _)| c.what).collect();
        // While something that it lies against stays a guess, nothing goes in, and no state is saved for it.
        let waits = |x: ObjectId| {
            let mut touched = if self.physics.has_body(x) { self.physics.island_of(x) } else { Vec::new() }.into_iter();
            touched.any(|y| w.open().things.contains_key(&y) && !ours.contains(&y))
        };
        copies.retain(|(c, _)| !waits(c.what));
        if copies.is_empty() {
            return out;
        }
        let Some((world, image)) = self.save_state() else { return out };
        for (c, until) in copies {
            // With what lies against it: that is as old here, and all of it from one player (@engine-architect).
            let Some(mut a) = super::cells::things_of(now, W::saved_world(&world), &image, [c.what]) else { continue };
            // What is a guess in it is none any more either, if this machine's version of all of that counts.
            let guesses: Vec<ObjectId> = a.world.open().things.keys().copied().collect();
            if !guesses.iter().all(|x| ours.contains(x)) {
                continue;
            }
            if !guesses.is_empty() {
                a.world.are_certain(guesses);
                a.world.follow_open();
            }
            let what = c.what;
            if self.arrive(super::cells::Arrival { named: Some(what), tellers: vec![me], ..a }).is_ok() {
                self.note_whose(&[what], me, now);
                let mut counts = self.cells.arrivals.ended().counts();
                counts.said.push(c);
                counts.copies.insert(what, [until, now]);
                out.push(what);
            }
        }
        out
    }

    /// What ends of `mine`, by piles: what touches each other ends together. Not if something it touches stays a guess: that would make it one again with the next step, and the frame would be
    /// stepped again for nothing (@vdw-physics). `leaning`: what of it leans on something that all have had their say on. The rest leans on nothing, and doesn't end before everybody who was there since the
    /// first of the pile became a guess has said what they did there up to the frame that each goes by. It costs each pile once.
    fn piles_that_end(
        &self,
        w: &World,
        me: &MemberKey,
        mine: &BTreeMap<ObjectId, Frame>,
        leaning: BTreeMap<ObjectId, Was>,
    ) -> Ending {
        // Those of `left` in one pile with `x`, and all that they touch or hang on: what hangs below something is marked with it.
        let pile_of = |x: ObjectId, left: &mut BTreeMap<ObjectId, Was>| {
            let mut touched = BTreeSet::from([x]);
            if self.physics.has_body(x) {
                touched.extend(self.physics.island_of(x));
            }
            let pile: Ending = touched.iter().filter_map(|y| left.remove_entry(y)).collect();
            for (y, _) in &pile {
                let fixed = self.physics.body_box(*y).map(|b| self.physics.fixed_reaching(&b));
                touched.extend(fixed.unwrap_or_default());
            }
            (pile, touched)
        };
        // Each with all that it touches of what is a guess.
        let mut piles: Vec<(Ending, BTreeSet<ObjectId>)> = Vec::new();
        let guesses = |pile: &Ending, touched: BTreeSet<ObjectId>| -> BTreeSet<ObjectId> {
            let above =
                pile.iter().flat_map(|(y, _)| std::iter::successors(w.store().parent(*y), |p| w.store().parent(*p)));
            touched.into_iter().chain(above).filter(|y| w.open().things.contains_key(y)).collect()
        };
        let mut left = leaning;
        while let Some(&x) = left.keys().next() {
            let (pile, touched) = pile_of(x, &mut left);
            let guesses = guesses(&pile, touched);
            piles.push((pile, guesses));
        }
        let since = |x: &ObjectId, at: &Frame| w.may_end_alone(*x).filter(|since| since < at);
        let mut left: BTreeMap<ObjectId, Was> =
            mine.iter().filter_map(|(x, at)| Some((*x, Was::Since(since(x, at)?)))).collect();
        while let Some(&x) = left.keys().next() {
            let (pile, touched) = pile_of(x, &mut left);
            let first = pile.iter().filter_map(|(_, was)| match was {
                Was::Since(since) => Some(*since),
                Was::Leaning(_) => None,
            });
            let (from, until) = (first.min().unwrap_or_default(), pile.iter().map(|(y, _)| mine[y]).max());
            if w.is_all_said(&self.around_since(w, me, &touched, from, until.unwrap_or(from)), me) {
                let guesses = guesses(&pile, touched);
                piles.push((pile, guesses));
            }
        }
        loop {
            let ends: BTreeSet<ObjectId> = piles.iter().flat_map(|(pile, _)| pile).map(|(x, _)| *x).collect();
            let before = piles.len();
            piles.retain(|(_, guesses)| guesses.is_subset(&ends));
            if piles.len() == before {
                return piles.into_iter().flat_map(|(pile, _)| pile).collect();
            }
        }
    }

    /// The places of `touched`, each with who was there since `from`, to be right as of `until`.
    fn around_since(
        &self,
        w: &World,
        me: &MemberKey,
        touched: &BTreeSet<ObjectId>,
        from: Frame,
        until: Frame,
    ) -> LeansOn {
        let (places, there) = (w.places(), w.presences());
        let cells: BTreeSet<CellKey> = touched.iter().filter_map(|y| places.cell(*y)).collect();
        let who = |c: CellKey| {
            let mut who: BTreeSet<MemberKey> = there.in_cell(&c).map(|(m, _)| m).collect();
            if let Some(near) = self.telling.near_now() {
                who.extend(near.stays.who_were(&c, me, &|_| from, self.frame, false));
            }
            (c, who)
        };
        LeansOn::of(until, cells.into_iter().map(who).collect())
    }

    /// At the start of `f`: what ends there as a guess. Whether there was any.
    pub(super) fn guesses_end(&mut self, f: Frame) -> bool {
        let things = self.things_end(f);
        let places = self.cells.arrivals.ended().places_at(f);
        let me = self.cells.arrivals.me().filter(|_| !places.is_empty());
        let Some((w, me)) = self.world.part_world_mut().zip(me) else { return things };
        // If it is one since another frame, it became that for a new reason.
        let ends: Vec<CellKey> =
            places.iter().filter(|(c, since)| w.place_may_end(c, &me) == Some(**since)).map(|(c, _)| *c).collect();
        ends.iter().for_each(|c| w.place_is_certain(c));
        things || !ends.is_empty()
    }

    fn things_end(&mut self, f: Frame) -> bool {
        let all = self.cells.arrivals.ended().at(f);
        if all.is_empty() {
            return false;
        }
        let me = self.cells.arrivals.me();
        let Some(w) = self.world.part_world_mut() else { return false };
        let ends = |w: &World, x: &ObjectId, was: &Was| match was {
            Was::Leaning(was) => w.leans(*x).is_some_and(|on| on.is_within(was)),
            Was::Since(since) => w.may_end_alone(*x) == Some(*since),
        };
        let ids: Vec<ObjectId> = all.iter().filter(|(x, was)| ends(w, x, was)).map(|(x, _)| *x).collect();
        if ids.is_empty() {
            return false;
        }
        w.are_certain(ids.iter().copied());
        // From here on they are right as of this frame, and this player said so: what somebody still guessed of them before that is older. Noted once they are no guess any
        // more, or whoever has them just so for certain would say something new.
        if let Some(me) = me {
            let as_here = w.clone();
            w.rows_are_as_of(ids, me, f, &as_here);
        }
        w.follow_open();
        true
    }
}
