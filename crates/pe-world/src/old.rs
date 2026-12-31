//! What a machine has only as it was. Everybody holds the whole domain, but works out only what is near them, so what lies where only others are is a copy:
//! somebody may have changed it since, and nobody has said so here yet. It is there to be seen, named, moved along and saved. It is never taken for
//! certain: whatever is worked out from it is a guess until its newest state has come.
//!
//! - **What is old is asked in one place** ([`Others`], which the replica answers from what everybody signed about where they are, and from the frame that each
//!   place is right as of): by scripts, by the verdict on an edit or an input ([`World::rests_on_old`]), and by what moves.
//! - **What a guess here rests on is wanted at once** ([`World::wants_newest`]): by everybody who has such a guess, not only by whoever did it.
//! - **What comes near as a copy stays one until somebody has said how it is** ([`World::come_near`]). Who needs what is worked out from where things are here, so a crate
//!   that is long gone would else count as worked out here as soon as something of this player's gets to where it was.
//! - **Whatever is from before this machine's own start is old** ([`World::hold_all`]), until a newer state of it comes: who was where before that it can't know.
//! - **Where nobody who can be reached knows better, it runs all the same** ([`World::runs_as_guess`]): somebody's game broke down while they were alone in their
//!   house, and whoever goes there would find everything standing still for good. All of it is a guess, until that one is back or their end is known.
//! - None of it is state. In a world without ranges nothing is old.
//!
//! **The proof that nobody forgot to ask** ([`World::talk_nonsense`]): in test games what is only a copy is filled with nonsense, other nonsense on each machine.
//! Whatever comes out otherwise for that has read a copy and taken it for certain.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use pe_core::coords::{CellKey, Offset, Pos, cell_size};
use pe_core::{EntryRef, Frame, MemberKey, ObjectId};
use pe_seams::presence::Range;
use pe_sim::{Component, ComponentId, FieldDesc, FieldKind, Missed, Transform};

use crate::components::{Collider, Hand, Player, SimSize};
use crate::here::CellState;
use crate::stage_part::Others;
use crate::world::World;

/// ([Module docs](self))
#[derive(Clone, Default)]
pub(crate) struct Old {
    others: Option<Arc<dyn Others>>,
    /// Each with the frame up to which its state is to be right.
    wanted: Arc<BTreeMap<CellKey, Frame>>,
    /// The whole domain is here, and this machine began with it as of that frame.
    all_from: Option<Frame>,
    /// All of it was right as of that frame, whatever each place says by itself.
    all_right: Frame,
    /// What came near as a copy, and when.
    near: Arc<BTreeMap<ObjectId, Frame>>,
    /// What came from others in this step, and the fixed things among what they told before, for as long as this machine's player is near them.
    told: Arc<BTreeSet<ObjectId>>,
    /// The old places that the last edit went by ([`crate::far::Edit`]).
    pub(crate) went_by: Arc<BTreeSet<CellKey>>,
    /// What the last edit read and did.
    pub(crate) did: Arc<crate::far::Did>,
    /// The edits that an answer may have to be judged with ([`World::judge_again`]).
    pub(crate) edits: Arc<crate::far::Edits>,
    /// The frame of the newest edit that isn't kept any more to judge an answer with ([`World::has_let_go_since`]).
    pub(crate) let_go: Option<Frame>,
    /// What runs here, is a guess, and was named by an answer as of some frame ([`World::are_handed_on`]).
    pub(crate) handed: Arc<BTreeSet<ObjectId>>,
    /// Up to which frame each other player's word is in on what changed where they are ([`World::has_word_of`]).
    pub(crate) words: Arc<BTreeMap<MemberKey, Frame>>,
    /// Those who are gone, by the frame at which their end began, each with the step from which on it was known here, and as of when what counts of theirs was
    /// said ([`pe_seams::statement::Ends::word_said_at`]).
    pub(crate) gone: Arc<crate::far::Gones>,
    /// Things that came with an answer, each with what was said of it, until everybody's word is in up to then.
    pub(crate) rows: Arc<BTreeMap<ObjectId, crate::far::Said>>,
    /// The frame at which each thing was last put in as somebody else has it, until everybody's word is in up to then ([`World::was_put_in_since`]).
    pub(crate) put_in: Arc<BTreeMap<ObjectId, Frame>>,
    /// Things that weren't where this machine has them any more, as of that frame, and nobody has said where they are ([`World::is_astray`]).
    pub(crate) astray: Arc<BTreeMap<ObjectId, crate::far::Astray>>,
    /// What went with something that it hung on, and of which only this machine knows it: by which edit, and until when that is of use ([`World::went_along`]).
    pub(crate) along: Arc<BTreeMap<ObjectId, (EntryRef, Frame)>>,
    /// Things that came as a guess, each with a world that has the last state of it that was certain ([`World::last_certain`]).
    pub(crate) certain: Arc<BTreeMap<ObjectId, Arc<World>>>,
    /// What came for this very frame as it was then, wherever it lies ([`World::are_exact`]).
    pub(crate) exact: Arc<(Frame, BTreeSet<ObjectId>)>,
    /// What is a guess only because it went by a copy ([`crate::leans`]).
    pub(crate) leans: crate::leans::Leans,
    /// Places that somebody said were the same as here, and that were another as that went in again ([`World::not_as_said`]).
    pub(crate) not_as_said: Arc<BTreeMap<CellKey, crate::far::NotAsSaid>>,
    /// Guesses because of something done to them that came too late to be stepped again: that is missing in how they are here, though this player was there ([`World::version_of`]).
    pub(crate) late: Arc<BTreeSet<ObjectId>>,
    /// The seed of the nonsense, and what has some already.
    nonsense: Option<(u64, Arc<BTreeSet<ObjectId>>)>,
}

/// [`World::is_old`] of one state, whatever comes in later.
#[derive(Clone, Default)]
pub(crate) struct WasOld {
    others: Option<Arc<dyn Others>>,
    /// While nobody can say yet, everything of a smaller level is old.
    below: Option<i32>,
}

impl WasOld {
    pub(crate) fn place(&self, c: &CellKey) -> bool {
        match &self.others {
            Some(o) => o.place(c),
            None => self.below.is_some_and(|l| c.level < l),
        }
    }

    /// [`World::unheard_of`].
    pub(crate) fn unheard(&self, c: &CellKey) -> Vec<MemberKey> {
        self.others.as_ref().map(|o| o.unheard(c)).unwrap_or_default()
    }

    /// As of which frame `c` is right, which by itself is as of `since`.
    pub(crate) fn right(&self, c: &CellKey, since: Frame, all: Frame, words: &BTreeMap<MemberKey, Frame>) -> Frame {
        match &self.others {
            Some(o) if since < all => o.right(c, since, all, words),
            Some(o) => o.since_anew(c, since),
            None => since.max(all),
        }
    }

    /// Whether nobody hears from `who`.
    pub(crate) fn is_silent(&self, who: &MemberKey) -> bool {
        self.others.as_ref().is_some_and(|o| o.is_silent(who))
    }

    /// Whether `x` was worked out here all the while since `at`.
    pub(crate) fn followed(&self, x: ObjectId, at: Frame) -> bool {
        self.others.as_ref().is_some_and(|o| o.followed_since(x, at))
    }

    /// The same for what a thing is.
    pub(crate) fn runs_elsewhere(&self, x: ObjectId) -> bool {
        self.others.as_ref().is_some_and(|o| o.runs_elsewhere(x))
    }
}

impl std::fmt::Debug for WasOld {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WasOld").field("asks", &self.others.is_some()).field("below", &self.below).finish()
    }
}

impl std::fmt::Debug for Old {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut s = f.debug_struct("Old");
        s.field("asks", &self.others.is_some()).field("wanted", &self.wanted).field("all_from", &self.all_from).finish()
    }
}

impl World {
    /// The whole domain is here from now on, and nothing of it ever goes: what nobody here needs any more is a copy. `from`: the frame it is as of, for whoever
    /// got it from others. A place that is right only as of an earlier one was old already when it came.
    pub fn hold_all(&mut self, from: Frame) {
        self.old.all_from = Some(from);
    }

    /// Since when the whole domain is here; `None` for a machine that lets go of places.
    pub fn holds_all(&self) -> Option<Frame> {
        self.old.all_from
    }

    /// Everything is right as of `at`: all that others did up to then is in. One frame for all of the domain, or each round would cost what there is in it, and
    /// a place nobody ever goes to would be from before anybody remembers who was where.
    pub fn all_right_as_of(&mut self, at: Frame) {
        self.old.all_right = self.old.all_right.max(at);
    }

    pub fn is_all_right_as_of(&self) -> Frame {
        self.old.all_right
    }

    /// Who says what is old, from here on: whoever steps this world sets it at the start of each step, as of that one. What has come by now as of the
    /// frame it was wanted for isn't wanted any more: while somebody is there, it is old again with the next step.
    pub fn set_others(&mut self, others: Option<Arc<dyn Others>>) {
        self.old.others = others;
        if !self.old.wanted.is_empty() {
            // One on its way stays wanted until it is here. Whoever has it names it only if it changed, so no word on the rest says anything of it (@chunks-reviewer).
            // After a return that may be ten thousand. How new a place is takes a look at where everybody was, so none of them is asked for that: both lists are in the same order, and are
            // gone through together (case 40: seven steps a second, and whoever came back never got up to the present).
            let coming = self.here.coming();
            let mut next = coming.iter().peekable();
            let mut has_come = |(c, at): &(&CellKey, &Frame)| {
                while next.next_if(|k| k < c).is_some() {}
                next.peek() != Some(c) && self.right_up_to(c) >= **at
            };
            let come: Vec<CellKey> = self.old.wanted.iter().filter(&mut has_come).map(|(c, _)| *c).collect();
            if !come.is_empty() {
                let wanted = Arc::make_mut(&mut self.old.wanted);
                come.iter().for_each(|c| _ = wanted.remove(c));
            }
        }
    }

    /// Whether anybody says what is old here.
    pub(crate) fn has_others(&self) -> bool {
        self.old.others.is_some()
    }

    /// The newest frame as of which `c` was right here: that of the whole domain, or the place's own if that is later. **But if somebody was there after the last word that is in
    /// of theirs, everything is right without them, and that place isn't:** it is right as of that word. Whoever has to know as of when a place is right asks here.
    pub fn right_up_to(&self, c: &CellKey) -> Frame {
        match self.here.known(c).map(|k| k.state) {
            Some(CellState::Whole { since } | CellState::Started { since }) => self.right_from(c, since),
            _ => self.right_from(c, Frame(0)),
        }
    }

    /// The same for a place that is right by itself as of `since`.
    pub(crate) fn right_from(&self, c: &CellKey, since: Frame) -> Frame {
        let all = self.old.all_right;
        match &self.old.others {
            Some(o) if since < all => o.right(c, since, all, &self.old.words),
            Some(o) => o.since_anew(c, since),
            None => since.max(all),
        }
    }

    /// Up to which frame everything is right without any exception: [`Self::is_all_right_as_of`], or the least word that somebody still owes more than, if that is earlier. For whoever
    /// can't ask place by place ([`Self::right_up_to`]).
    pub fn everything_right_as_of(&self) -> Frame {
        self.owed_from().map_or(self.old.all_right, |f| f.min(self.old.all_right))
    }

    /// As of which frame all in `cube` is right, which by itself is as of `since`: by who was in it after their word ([`Others::owed_in`]).
    pub(crate) fn right_in(&self, cube: &CellKey, since: Frame) -> Frame {
        let all = self.old.all_right;
        let owed = self.old.others.as_ref().filter(|_| since < all);
        owed.and_then(|o| o.owed_in(cube, since, all, &self.old.words)).unwrap_or(since.max(all))
    }

    /// The least word of somebody who was anywhere after it and before [`Self::is_all_right_as_of`]. `None` if nobody owes one.
    pub(crate) fn owed_from(&self) -> Option<Frame> {
        self.old.others.as_ref()?.owed(self.old.all_right, &self.old.words)
    }

    /// These were copies until now, and by where they are here they are near something of this machine's player at `at`. If they really were, those who are there
    /// tell of them. Until then they stay copies.
    pub fn come_near(&mut self, things: impl IntoIterator<Item = ObjectId>, at: Frame) {
        let new: Vec<ObjectId> = things.into_iter().filter(|x| !self.old.near.contains_key(x)).collect();
        if !new.is_empty() {
            Arc::make_mut(&mut self.old.near).extend(new.into_iter().map(|x| (x, at)));
        }
    }

    /// The state of these has come from others, for this step.
    pub fn have_come<'a>(&mut self, things: impl IntoIterator<Item = &'a ObjectId>) {
        let things: Vec<ObjectId> = things.into_iter().copied().collect();
        if self.old.all_from.is_none() || things.is_empty() {
            return;
        }
        if things.iter().any(|x| self.old.near.contains_key(x)) {
            let near = Arc::make_mut(&mut self.old.near);
            things.iter().for_each(|x| _ = near.remove(x));
        }
        Arc::make_mut(&mut self.old.told).extend(things);
    }

    /// The step is over. Of what came, `stays` says which are fixed things that this machine's player is near; of what came near as a copy, `needed` says which still
    /// are. A place that is right as of a frame since then says how they are, too.
    pub fn after_what_came(&mut self, stays: impl Fn(ObjectId) -> bool, needed: impl Fn(ObjectId) -> bool) {
        if !self.old.told.iter().all(|x| stays(*x)) {
            Arc::make_mut(&mut self.old.told).retain(|x| stays(*x));
        }
        if self.old.near.is_empty() {
            return;
        }
        let places = self.places();
        let is = |x: &ObjectId, at: &Frame| needed(*x) && places.cell(*x).is_some_and(|c| self.right_up_to(&c) < *at);
        let still: BTreeMap<ObjectId, Frame> =
            self.old.near.iter().filter(|(x, at)| is(x, at)).map(|(x, at)| (*x, *at)).collect();
        if still.len() < self.old.near.len() {
            self.old.near = Arc::new(still);
        }
    }

    /// Things that are none of a place's as it says it is: near as a copy, or somewhere else than here by now. Whoever is given this world is to look at their places.
    pub(crate) fn not_as_their_places(&self) -> impl Iterator<Item = ObjectId> + '_ {
        self.old.near.keys().chain(self.old.astray.keys()).copied()
    }

    /// What is near as a copy, and what others have told: for whoever says what is old.
    pub fn near_and_told(&self) -> (Arc<BTreeMap<ObjectId, Frame>>, Arc<BTreeSet<ObjectId>>) {
        (Arc::clone(&self.old.near), Arc::clone(&self.old.told))
    }

    /// Whether what is here of `c` may differ from how it really is: somebody else is there and this machine's player isn't, or somebody else was after the
    /// frame it is right as of.
    pub fn is_old(&self, c: &CellKey) -> bool {
        self.was_old().place(c)
    }

    /// The same for this state from now on.
    pub(crate) fn was_old(&self) -> WasOld {
        let others = self.old.others.clone();
        // Nobody can say yet.
        let nobody = others.is_none() && self.old.all_from.is_some() && self.has_ranges();
        WasOld { others, below: self.here.all_from().filter(|_| nobody) }
    }

    /// The same for a thing. Not for what is worked out here, or what others tell this machine of right now.
    pub fn is_old_thing(&self, x: ObjectId) -> bool {
        self.old.astray.contains_key(&x) || self.old.others.as_ref().is_some_and(|o| o.thing(x))
    }

    /// Whether `x` is here only as a copy: others work out what becomes of it, or nobody does, and it isn't stepped here.
    pub fn is_copy(&self, x: ObjectId) -> bool {
        self.old.astray.contains_key(&x) || self.old.others.as_ref().is_some_and(|o| o.runs_elsewhere(x))
    }

    /// The same, but for what somebody has told in this very step: whether that is a copy the world knows only from the next one on (@chunks-reviewer).
    pub fn is_only_copy(&self, x: ObjectId) -> bool {
        self.is_copy(x) && !self.old.told.contains(&x)
    }

    /// Whether `x` runs here though it is old: nobody who can be reached can say how it is ([`Others::runs_as_guess`]).
    pub fn runs_as_guess(&self, x: ObjectId) -> bool {
        !self.old.astray.contains_key(&x) && self.old.others.as_ref().is_some_and(|o| o.runs_as_guess(x))
    }

    /// Whether things in `c` run so, near this machine's player.
    pub fn is_unheard(&self, c: &CellKey) -> bool {
        !self.unheard_of(c).is_empty()
    }

    /// Of whom nobody hears, and who could say how `c` is.
    pub(crate) fn unheard_of(&self, c: &CellKey) -> Vec<MemberKey> {
        self.old.others.as_ref().map(|o| o.unheard(c)).unwrap_or_default()
    }

    /// Whether this machine has worked out `x` without a break since `at`, or was told of it, from a state that was right. An answer as of `at` has nothing new on
    /// that, and on all else it has.
    pub fn has_followed(&self, x: ObjectId, at: Frame) -> bool {
        // What was a guess at that frame may be just what the answer puts right.
        self.open.things.get(&x).is_none_or(|since| *since > at) && self.has_worked_out(x, at)
    }

    /// The same, also if it is a guess.
    pub fn has_worked_out(&self, x: ObjectId, at: Frame) -> bool {
        match &self.old.others {
            Some(o) => o.followed_since(x, at),
            None => self.old.all_from.is_none() || !self.has_ranges(),
        }
    }

    /// The places that a guess here rests on, each with the frame up to which it is to be right.
    pub fn wants_newest(&self) -> &BTreeMap<CellKey, Frame> {
        &self.old.wanted
    }

    /// The old places that an edit went by, `old` among them things that it read there.
    pub(crate) fn note_went_by(&mut self, before: &World, old: &[ObjectId]) {
        if !old.is_empty() {
            let places = before.places();
            self.old.went_by = Arc::new(old.iter().filter_map(|&x| places.cell(x)).collect());
        }
    }

    /// The state of where these lie is wanted as it was in frame `at`, or a newer one.
    pub fn want_newest_of(&mut self, things: impl IntoIterator<Item = ObjectId>, at: Frame) {
        let places = self.places();
        self.want_newest_in(things.into_iter().filter_map(|x| places.cell(x)), at);
    }

    /// The state of these places is wanted as it was in frame `at`, or a newer one.
    pub fn want_newest_in(&mut self, cells: impl IntoIterator<Item = CellKey>, at: Frame) {
        let cells: BTreeSet<CellKey> = cells.into_iter().collect();
        let new = |c: &CellKey| self.old.wanted.get(c).is_none_or(|had| *had < at);
        let cells: Vec<(CellKey, Frame)> = cells.into_iter().filter(new).map(|c| (c, at)).collect();
        if !cells.is_empty() {
            Arc::make_mut(&mut self.old.wanted).extend(cells);
        }
    }

    /// What is on its way is wanted as it was at `at`, unless it is wanted already: the first wish stays, or it would never be met.
    pub fn want_what_comes(&mut self, at: Frame) {
        let coming = self.here.coming();
        // In the same order, as in [`Self::set_others`].
        let mut had = self.old.wanted.keys().peekable();
        let mut is_new = |c: &&CellKey| {
            while had.next_if(|k| k < c).is_some() {}
            had.peek() != Some(c)
        };
        let new: Vec<CellKey> = coming.iter().filter(&mut is_new).copied().collect();
        if !new.is_empty() {
            self.want_newest_in(new, at);
        }
    }

    /// Nobody has anything newer of these places than `newest` says of them: nothing newer is wanted.
    pub fn want_no_newer(&mut self, newest: impl Fn(&CellKey) -> Option<Frame>) {
        let too_new = |(c, at): (&CellKey, &Frame)| newest(c).filter(|f| f < at).map(|f| (*c, f));
        let cells: Vec<(CellKey, Frame)> = self.old.wanted.iter().filter_map(too_new).collect();
        if !cells.is_empty() {
            Arc::make_mut(&mut self.old.wanted).extend(cells);
        }
    }

    /// What of `missed`, asked for in this state, is old: a thing that was read, or one whose children were asked for.
    pub(crate) fn rests_on_old(&self, missed: &Missed, at: Frame) -> Vec<ObjectId> {
        if self.old.others.is_none() {
            return Vec::new();
        }
        let exact = |x: &ObjectId| self.old.exact.0 == at && self.old.exact.1.contains(x);
        missed.read.union(&missed.lists).copied().filter(|x| self.is_old_thing(*x) && !exact(x)).collect()
    }

    /// `ids` are here as they were at the start of `at`, as somebody told who worked them out ([`pe_seams::told::BEFORE`]): what an edit stamped with that frame reads
    /// of them is no copy, though they are one before and after it.
    pub fn are_exact(&mut self, ids: impl IntoIterator<Item = ObjectId>, at: Frame) {
        let all = Arc::make_mut(&mut self.old.exact);
        if all.0 != at {
            *all = (at, BTreeSet::new());
        }
        all.1.extend(ids);
    }

    /// Whether the last edit went by something old. To be asked right after it.
    pub fn went_by_old(&self) -> bool {
        !self.old.went_by.is_empty()
    }
}

/// What the nonsense leaves alone: where a thing is it says by itself, how large one is decides which place it lies in, and players and their hands others
/// tell.
const NO_NONSENSE: [ComponentId; 5] = [ComponentId::TRANSFORM, SimSize::ID, Collider::ID, Player::ID, Hand::ID];

impl World {
    /// From here on every copy ([`Self::is_copy`]) is filled with nonsense, by this seed. For tests alone.
    #[doc(hidden)]
    pub fn talk_nonsense(&mut self, seed: u64) {
        self.old.nonsense = Some((seed, Arc::default()));
    }

    /// Whether something in `cell` that is put at `to` lies beside the places of somebody who isn't there. What is beside somebody's places they are told of, so there it would count as right: also if
    /// it lay a little farther off before.
    fn comes_beside_somebody(&self, cell: &CellKey, to: Pos) -> bool {
        /// A little more than how far around their places somebody is told what there is.
        const BESIDE: f64 = 16.0;
        let there = self.presences();
        let corner = |p: Pos, by: f64| p.checked_add(Offset([by; 3])).ok();
        let near = |r: &Range, p: Pos| {
            let around = corner(p, -BESIDE).zip(corner(p, BESIDE));
            around.is_none_or(|(lo, hi)| r.in_box(cell.level.max(r.floor()), lo, hi))
        };
        let comes = |r: &Range| !r.holds(cell) && near(r, to);
        there.ranges().any(|(_, r)| comes(r))
    }

    /// Fills what has become a copy with nonsense, each thing once, and gives what was moved and what was only changed: a thing lies elsewhere in the same place,
    /// is on or off otherwise, and all its numbers are others. What is no copy any more may get new nonsense the next time.
    #[doc(hidden)]
    pub fn make_nonsense(&mut self) -> Vec<ObjectId> {
        let Some((seed, had)) = self.old.nonsense.clone().filter(|_| self.old.others.is_some()) else {
            return Vec::new();
        };
        let copies: BTreeSet<ObjectId> = {
            // In a part: only what is here can be a copy, and it is for tests alone.
            let all: Vec<ObjectId> = self.store.unrecorded(|| self.store.objects().collect());
            all.into_iter().filter(|x| self.is_copy(*x)).collect()
        };
        let new: Vec<ObjectId> = copies.difference(&had).copied().collect();
        if copies != *had {
            self.old.nonsense = Some((seed, Arc::new(copies)));
        }
        let places = self.places();
        for &x in &new {
            let mut dice = Dice::of(seed, x);
            if let Some((cell, t)) = places.cell(x).zip(self.elsewhere_in(x)) {
                let to = dice.beside(t.root_pos(), &cell);
                if let Some(to) = to.filter(|to| !self.comes_beside_somebody(&cell, *to)) {
                    let to = Transform { rot: t.rot, scale: t.scale, ..Transform::at(to) };
                    _ = self.store.insert(x, to);
                }
            }
            let rows: Vec<(ComponentId, Vec<u8>)> = self.store.unrecorded(|| {
                let rows = self.store.object_rows(x).into_iter();
                rows.filter(|(c, ..)| !NO_NONSENSE.contains(c)).map(|(c, row, _)| (c, row.to_vec())).collect()
            });
            for (c, mut row) in rows {
                let Some(fields) = self.store.registry().get(c).map(|d| d.fields().to_vec()) else { continue };
                fields.iter().for_each(|f| dice.fill(f, &mut row));
                // One that can't be so stays as it was.
                _ = self.store.insert_raw(c, x, &row);
            }
        }
        new
    }

    /// Where `x` is, if it is by itself and no player.
    fn elsewhere_in(&self, x: ObjectId) -> Option<Transform> {
        let s = &self.store;
        s.unrecorded(|| {
            let alone = s.parent(x).is_none() && !s.has::<Player>(x) && !s.has::<Hand>(x);
            s.get::<Transform>(x).copied().filter(|_| alone)
        })
    }
}

struct Dice(u64);

impl Dice {
    /// Each seed throws otherwise, also two that are next to each other.
    fn of(seed: u64, x: ObjectId) -> Dice {
        let odd = |n: u64, by: u64| n.wrapping_add(1).wrapping_mul(by);
        // The last bit is what keeps it from being nothing, so no seed may differ in that one alone.
        Dice((odd(seed, 0xd1b5_4a32_d192_ed03).rotate_left(32) ^ odd(x.to_u128() as u64, 0x9e37_79b9_7f4a_7c15)) | 1)
    }

    /// From 0 up to 1.
    fn roll(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 12) as f64 / (1u64 << 52) as f64
    }

    /// Somewhere else in the same cell: up to a third of its width away along each axis, to the side where there is room.
    fn beside(&mut self, at: Option<Pos>, cell: &CellKey) -> Option<Pos> {
        let (mut at, edge) = (at?, cell_size(cell.level)?);
        for a in 0..3 {
            let by = edge * (0.05 + 0.28 * self.roll());
            let to = |by: f64| {
                let mut o = [0.0; 3];
                o[a] = by;
                at.checked_add(Offset(o)).ok().filter(|p| p.cell(cell.level).is_some_and(|c| c == *cell))
            };
            at = to(by).or_else(|| to(-by)).unwrap_or(at);
        }
        Some(at)
    }

    /// Other numbers in place of these. Whole ones may be a kind of something, so they stay.
    fn fill(&mut self, f: &FieldDesc, row: &mut [u8]) {
        let wide = match f.kind {
            FieldKind::F32 => 4,
            FieldKind::F64 => 8,
            FieldKind::Bool => 1,
            _ => return,
        };
        for n in 0..f.count as usize {
            let at = f.offset as usize + n * wide;
            let Some(b) = row.get_mut(at..at + wide) else { return };
            let more = 0.3 + self.roll();
            match f.kind {
                FieldKind::F32 => {
                    let v = f32::from_le_bytes(b.try_into().expect("4 bytes"));
                    b.copy_from_slice(&(v * more as f32 + if v == 0.0 { 0.1 } else { 0.0 }).to_le_bytes());
                }
                FieldKind::F64 => {
                    let v = f64::from_le_bytes(b.try_into().expect("8 bytes"));
                    b.copy_from_slice(&(v * more + if v == 0.0 { 0.1 } else { 0.0 }).to_le_bytes());
                }
                _ => b[0] ^= 1,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::here::{Here, Known};
    use crate::{BlobStore, GENESIS};
    use pe_core::MemberKey;
    use pe_core::coords::MAX_LEVEL;

    fn oid(n: u128) -> ObjectId {
        ObjectId::from_u128(n)
    }

    /// Things from 10 on are old, and so is each place with one.
    struct FromTen(BTreeSet<CellKey>);

    impl Others for FromTen {
        fn thing(&self, id: ObjectId) -> bool {
            id >= oid(10)
        }
        fn runs_elsewhere(&self, id: ObjectId) -> bool {
            self.thing(id)
        }
        fn place(&self, cell: &CellKey) -> bool {
            self.0.contains(cell)
        }
        fn followed_since(&self, id: ObjectId, _: Frame) -> bool {
            !self.thing(id)
        }
        fn around(&self, _: Pos, _: f32) -> bool {
            false
        }
    }

    /// (Case 28, @chunks-reviewer) Whoever is present has everything there in range, and yet some of it only as a copy. For that they don't vouch, nor for its having gone from an old place; else whoever guesses it
    /// would never hear how it is, and nobody would ever compare the two. What they were told in that very step they have for real. Red with everything in range vouched for.
    #[test]
    fn nobody_vouches_for_what_is_only_a_copy_here() {
        use pe_seams::statement::Part;
        let me = MemberKey([1; 32]);
        let mut w = World::new(1, BlobStore::default());
        w.register_folders();
        for n in [1u128, 10, 11] {
            let at = Pos::ORIGIN.checked_add(Offset([100.0 * n as f64, 5.0, 5.0])).expect("in range");
            w.create(oid(n), None, me, GENESIS).expect("made");
            w.store.insert(oid(n), Transform::at(at)).expect("placed");
        }
        crate::test_util::stand_at(&mut w, 40, &[(me, Pos::ORIGIN)], Frame(0));
        w.set_here(Here::only_from(MAX_LEVEL + 1));
        w.hold_all(Frame(0));
        w.set_others(Some(Arc::new(FromTen(BTreeSet::new()))));
        // Each of them is either vouched for or named as a copy, if somebody asks.
        let knows = |w: &World| {
            let p = w.parts().expect("a part");
            [1, 10, 11].map(|n| {
                assert_ne!(p.knows(&me, oid(n)), p.copy_of(&me, oid(n)).is_some(), "{n}");
                p.knows(&me, oid(n))
            })
        };
        assert!([1, 10, 11].iter().all(|n| w.has_surely(&me, oid(*n))), "it tests nothing");
        assert_eq!(knows(&w), [true, false, false]);
        w.have_come(&[oid(10)]);
        assert_eq!(knows(&w), [true, true, false]);
        // A guess of theirs may end, so they name it, also where it is a copy: then it is as good as what it was last certain as. What they worked out all the while nobody has any newer, but
        // for one that something was done to too late. Red with each as of when it was last certain, and with the late one like the rest.
        let versions = |w: &World| {
            let p = w.parts().expect("a part");
            assert_eq!(p.leaning(), [oid(1), oid(11)]);
            p.guesses().into_iter().map(|(x, f)| (x, f.map(|f| f.0))).collect::<Vec<_>>()
        };
        w.mark_open([oid(1), oid(11)], Frame(5));
        assert_eq!(versions(&w), [(oid(1), None), (oid(11), Some(5))]);
        w.were_changed_late([oid(1)]);
        assert_eq!(versions(&w), [(oid(1), Some(5)), (oid(11), Some(5))]);
        w.are_certain([oid(1)]);
        w.mark_open([oid(1)], Frame(7));
        assert_eq!(versions(&w), [(oid(1), None), (oid(11), Some(5))], "it is one anew");
    }

    /// A state goes on saying what was old in it, whatever has come in since. Red with it asking the world as it is by then: what was only a copy in it would be
    /// told to the others as right.
    #[test]
    fn a_state_says_what_was_old_in_it() {
        let cell = |n| CellKey { level: 0, c: [n, 0, 0] };
        let mut w = World::new(1, BlobStore::default());
        w.set_others(Some(Arc::new(FromTen([cell(1)].into()))));
        let then = w.was_old();
        w.set_others(Some(Arc::new(FromTen([cell(2)].into()))));
        assert_eq!([1, 2].map(|n| then.place(&cell(n))), [true, false]);
        assert_eq!([1, 2].map(|n| w.is_old(&cell(n))), [false, true]);
    }

    /// (Case 40) What is on its way stays wanted, and nobody is asked how new it is: that takes a look at where everybody was, for each of what may be ten thousand places in each step.
    /// Red with all that is wanted asked for.
    #[test]
    fn what_is_on_its_way_is_not_asked_for_in_each_step() {
        struct Counts(std::sync::Mutex<Vec<CellKey>>);
        impl Others for Counts {
            fn thing(&self, _: ObjectId) -> bool {
                false
            }
            fn runs_elsewhere(&self, _: ObjectId) -> bool {
                false
            }
            fn place(&self, _: &CellKey) -> bool {
                true
            }
            fn followed_since(&self, _: ObjectId, _: Frame) -> bool {
                true
            }
            fn around(&self, _: Pos, _: f32) -> bool {
                false
            }
            fn right(&self, c: &CellKey, since: Frame, _: Frame, _: &BTreeMap<MemberKey, Frame>) -> Frame {
                self.0.lock().expect("no panic").push(*c);
                since
            }
        }
        let cell = |level, n| CellKey { level, c: [n, 0, 0] };
        let mut w = World::new(1, BlobStore::default());
        w.hold_all(Frame(0));
        w.all_right_as_of(Frame(90));
        let mut here = Here::only_from(MAX_LEVEL + 1);
        let coming = |n: i128| cell((n % 3) as i32 - 1, 2 * n);
        (0..1000).for_each(|n| here.set(coming(n), Known { state: CellState::Coming, within: false }));
        let came = [cell(-1, 1), cell(0, 5), cell(1, 9_999)];
        for (c, since) in came.into_iter().zip([50, 39, 40]) {
            here.set(c, Known { state: CellState::Whole { since: Frame(since) }, within: false });
        }
        w.set_here(here);
        w.want_newest_in(came, Frame(40));
        w.want_what_comes(Frame(40));
        w.want_what_comes(Frame(60));
        assert_eq!(w.wants_newest().len(), 1003);
        assert!(w.wants_newest().values().all(|f| *f == Frame(40)), "the first wish stays");
        let counts = Arc::new(Counts(Default::default()));
        w.set_others(Some(Arc::clone(&counts) as Arc<dyn Others>));
        assert_eq!(*counts.0.lock().expect("no panic"), came);
        assert_eq!(w.wants_newest().len(), 1001);
        assert!(
            w.wants_newest().contains_key(&came[1]) && (0..1000).all(|n| w.wants_newest().contains_key(&coming(n)))
        );
    }

    /// (@chunks-reviewer) What was read of a copy is found, and its place is wanted until it has come as of that frame, though it is old again at once, since somebody
    /// is there. Red with it wanted for as long as it is old.
    #[test]
    fn what_is_wanted_goes_once_it_has_come() {
        let mut w = World::new(1, BlobStore::default());
        w.register_folders();
        for n in [1u128, 10] {
            let at = Pos::ORIGIN.checked_add(Offset([100.0 * n as f64, 5.0, 5.0])).expect("in range");
            w.create(oid(n), None, MemberKey([1; 32]), GENESIS).expect("made");
            w.store.insert(oid(n), Transform::at(at)).expect("placed");
        }
        let mut here = Here::only_from(MAX_LEVEL + 1);
        let cell = w.places().cell(oid(10)).expect("a cell");
        here.set(cell, Known { state: CellState::Whole { since: Frame(0) }, within: true });
        w.set_here(here);
        let mut missed = Missed::default();
        missed.read = [oid(1), oid(10)].into();
        assert!(w.rests_on_old(&missed, Frame(1)).is_empty(), "nobody says that anything is old");
        w.set_others(Some(Arc::new(FromTen([cell].into()))));
        assert_eq!(w.rests_on_old(&missed, Frame(1)), [oid(10)]);
        w.want_newest_of([oid(10)], Frame(40));
        assert_eq!(*w.wants_newest(), [(cell, Frame(40))].into());
        let still = |w: &mut World, since: u64| {
            let mut here = w.here().clone();
            here.set(cell, Known { state: CellState::Whole { since: Frame(since) }, within: true });
            w.set_here(here);
            w.set_others(Some(Arc::new(FromTen([cell].into()))));
            assert!(w.is_old(&cell), "somebody is there all the while");
            !w.wants_newest().is_empty()
        };
        assert!(still(&mut w, 39));
        w.want_newest_of([oid(10)], Frame(20));
        assert_eq!(*w.wants_newest(), [(cell, Frame(40))].into(), "an older one is in that");
        assert!(!still(&mut w, 40));
        // Or with a round that brought everything.
        w.want_newest_of([oid(10)], Frame(60));
        assert!(still(&mut w, 50));
        w.all_right_as_of(Frame(60));
        assert!(!still(&mut w, 50));
    }

    /// (@chunks-reviewer) An answer has nothing new on what was worked out here all the while. But on what was a guess by then it has. Red with a guess taken for followed.
    #[test]
    fn an_answer_counts_for_what_was_a_guess() {
        let mut w = World::new(1, BlobStore::default());
        w.create(oid(1), None, MemberKey([1; 32]), GENESIS).expect("made");
        w.set_others(Some(Arc::new(FromTen(BTreeSet::new()))));
        assert!(w.has_followed(oid(1), Frame(300)) && !w.has_followed(oid(10), Frame(300)));
        w.mark_open([oid(1)], Frame(100));
        assert!(w.has_followed(oid(1), Frame(99)));
        assert!(!w.has_followed(oid(1), Frame(100)) && !w.has_followed(oid(1), Frame(300)));
    }

    /// A copy gets nonsense once, stays in its place, and gets other nonsense by another seed, also by the next one. What is no copy is left alone. Red with the seed's last bit lost.
    #[test]
    fn nonsense_stays_in_its_place_and_out_of_what_is_no_copy() {
        let mut w = World::new(1, BlobStore::default());
        w.register_folders();
        let at = |n: u128| Pos::ORIGIN.checked_add(Offset([100.0 * n as f64, 5.0, 5.0])).expect("in range");
        for n in [1u128, 10] {
            w.create(oid(n), None, MemberKey([1; 32]), GENESIS).expect("made");
            w.store.insert(oid(n), Transform::at(at(n))).expect("placed");
        }
        let cell = w.places().cell(oid(10)).expect("a cell");
        let is =
            |w: &World, n: u128| w.store().get::<Transform>(oid(n)).and_then(Transform::root_pos).expect("a place");
        let [a, b] = [2, 3].map(|seed| {
            let mut w = w.clone();
            w.talk_nonsense(seed);
            assert!(w.make_nonsense().is_empty(), "nobody says that anything is a copy");
            w.set_others(Some(Arc::new(FromTen([cell].into()))));
            assert_eq!(w.make_nonsense(), [oid(10)]);
            assert_eq!((is(&w, 1), w.places().cell(oid(10))), (at(1), Some(cell)));
            let once = is(&w, 10);
            assert!(w.make_nonsense().is_empty() && is(&w, 10) == once);
            once
        });
        assert!(a != at(10) && b != at(10) && a != b, "{a:?}, {b:?}");
    }
}
