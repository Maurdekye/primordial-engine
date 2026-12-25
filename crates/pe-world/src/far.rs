//! (Regions: every player holds the whole domain) What others say of the places they are in goes in here, and the edits
//! since then are judged again on it.
//!
//! **A copy is what follows from all answers and all signed edits, in the order of their frames.** An answer is the state at the start of its frame and
//! comes some seconds later. So whatever edits did since then is worked out again, one after the other: also to things that no answer names. Somebody
//! takes a box off a cart that rolls elsewhere: where the box lies follows from where the cart was, and nobody else would ever put it right.
//!
//! - **[`Edit`]:** what is kept of an edit for that, with the worlds before and after it, which share all that is the same. It is part of the world's state.
//! - **An admin's `Clear` counts as one** ([`is_judged_again`]): it takes what its maker made, wherever that is, and leaves what somebody holds.
//! - **[`World::judge_again`]** works out what becomes of an answer and the edits since, beside the running world and without any physics.
//! - **[`World::edited_apart`]** does both sides' edits again where nobody of either was while they were apart.
//! - **What runs here isn't touched.** If an edit comes out differently for something that does, the running world has to go back to that edit's frame, and
//!   that is what is said.
//! - **Every thing's row has the frame of the answer it came with,** or its place's. An edit never gives one a frame.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use pe_core::coords::CellKey;
use pe_core::{Frame, MemberKey, ObjectId};
use pe_seams::presence::ALL_FROM;
use pe_seams::statement::Gap;
use pe_seams::{Class, GovTable, ImportError, SignedEntry};
use pe_sim::Missed;

use crate::apply::Footprint;
use crate::here::CellState;
use crate::world::World;

/// By the frame they are stamped with, in the order they were applied.
pub type Edits = BTreeMap<Frame, Vec<Edit>>;

/// Those who are gone, by the frame at which their end began, each with the step from which on it was known here, and as of when what counts of theirs was
/// said ([`pe_seams::statement::Ends::word_said_at`]).
pub type Gones = BTreeMap<(MemberKey, Frame), (Frame, Frame)>;

/// Whether `e` is kept and judged again on answers from before it: every edit, and an admin's `Clear` ([`crate::cleared`]).
pub fn is_judged_again(e: &SignedEntry) -> bool {
    e.entry.class == Class::Edit || crate::input::clears(e).is_some()
}

/// What an edit read and what it did, as whoever applied it noted ([`World::note_edit`]).
#[derive(Debug, Default)]
pub(crate) struct Did {
    /// What it asked for, also what wasn't there, and all that what it names hangs on: where that is decides whether its author is near enough.
    read: BTreeSet<ObjectId>,
    /// What it named, made, changed or deleted, with all that went along.
    wrote: BTreeSet<ObjectId>,
}

/// An edit that was applied, kept in the world's own state until no answer from before it can come any more. So whoever steps again from an older state, or goes on
/// with that of a copy that stepped beside the game, has the right ones by themselves.
#[derive(Clone, Debug)]
pub struct Edit {
    pub at: Frame,
    entry: Arc<SignedEntry>,
    did: Arc<Did>,
    /// The old places it went by, each with the others who were there then.
    places: Arc<BTreeMap<CellKey, Vec<MemberKey>>>,
    /// The worlds before and after it, with all that has come in since from before it: they are made anew each time it is judged again, or the next answer would
    /// undo what this one put right. `None` once no answer from before it counts any more.
    worlds: Option<Arc<(World, World)>>,
    /// Answers, with what the edits before this one made of them, that this one had nothing to do with: it wasn't judged again. If it is one day, they come first.
    since: Vec<Arc<(World, BTreeSet<ObjectId>)>>,
}

impl Edit {
    /// `entry`, stamped `at`, which made the second world of the first. `places`: old ones that it went by when it was judged before.
    fn made(
        at: Frame,
        entry: Arc<SignedEntry>,
        (mut before, mut after): (World, World),
        places: &BTreeMap<CellKey, Vec<MemberKey>>,
    ) -> Edit {
        let (did, there) = (Arc::clone(&after.old.did), before.presences());
        let mut places = places.clone();
        for c in after.old.went_by.iter() {
            places.entry(*c).or_insert_with(|| there.in_cell(c).map(|(m, _)| m).collect());
        }
        // A state that keeps all the states before it would keep them for good.
        for w in [&mut before, &mut after] {
            (w.old.edits, w.old.certain) = (Arc::default(), Arc::default());
        }
        Edit { at, entry, did, places: Arc::new(places), worlds: Some(Arc::new((before, after))), since: Vec::new() }
    }

    /// The same from the log, for a machine that never applied it, on the state `before` it as that machine has it.
    fn from_log(at: Frame, entry: &SignedEntry, before: &World) -> Edit {
        let after = before.with_edit(at, entry);
        Edit::made(at, Arc::new(entry.clone()), (before.clone(), after), &BTreeMap::new())
    }

    /// The world that it made, as long as that is kept.
    pub fn after(&self) -> Option<&World> {
        self.worlds.as_ref().map(|w| &w.1)
    }

    /// Whether it brings back something that was here before.
    pub fn brings_back(&self) -> bool {
        if self.entry.entry.class != Class::Edit {
            return false;
        }
        let is = |op: &crate::edit::Op| matches!(op, crate::edit::Op::Undelete { .. } | crate::edit::Op::Bring { .. });
        crate::branch::decode_edit(&self.entry).is_some_and(|(tx, _)| tx.ops.iter().any(is))
    }

    /// Whether it went by something old, and so has a result that may turn out to be another.
    pub fn went_by_old(&self) -> bool {
        !self.places.is_empty()
    }

    /// Whether everybody who knew better has had their say, by what is in `now`: whoever gives an answer names whatever an edit made of something
    /// that they had moved meanwhile. So what nobody named is right.
    pub fn is_settled(&self, now: &World) -> bool {
        let said = |m: &MemberKey| now.has_word_of(m) >= Some(self.at);
        let is_right = |(c, who): (&CellKey, &Vec<MemberKey>)| {
            now.as_of(c) >= Some(self.at) || !who.is_empty() && who.iter().all(said)
        };
        self.places.iter().all(is_right)
    }

    /// What it named, made, changed or deleted.
    pub fn wrote(&self) -> &BTreeSet<ObjectId> {
        &self.did.wrote
    }

    fn has_to_do_with(&self, ids: &BTreeSet<ObjectId>) -> bool {
        let any = |of: &BTreeSet<ObjectId>| match of.len() < ids.len() {
            true => of.iter().any(|x| ids.contains(x)),
            false => ids.iter().any(|x| of.contains(x)),
        };
        any(&self.did.wrote) || any(&self.did.read)
    }

    /// Whether it is a `Clear` of somebody who made one of `ids`, which `w` has: that needn't have been here when it was judged.
    fn takes_one_of(&self, w: &World, ids: &BTreeSet<ObjectId>) -> bool {
        let s = &w.store;
        let made = |maker: MemberKey| s.unrecorded(|| ids.iter().any(|x| s.exists(*x) && s.node(*x).creator == maker));
        crate::input::clears(&self.entry).is_some_and(made)
    }

    /// Whether something is still a guess since it.
    fn has_marks(&self, now: &World) -> bool {
        self.went_by_old() && self.did.wrote.iter().any(|x| now.open.things.get(x) == Some(&self.at))
    }
}

/// What becomes of an answer with the edits since on top.
#[derive(Clone, Debug)]
pub struct Again {
    /// A world that has `ids` as they are to be: there, or gone, or neither.
    pub world: World,
    pub ids: BTreeSet<ObjectId>,
    /// Those of `ids` that an edit since then made or changed: their bodies are where their rows say, and not as the answer has them.
    pub edited: BTreeSet<ObjectId>,
    /// Those of `ids` that only came along since something hangs on them: nobody vouches for how they are here.
    pub along: BTreeSet<ObjectId>,
    /// How many edits were judged again, and how many of them came out differently.
    pub judged: usize,
    pub differed: usize,
    /// The frame of the first edit that came out differently for something that runs here, and all such things.
    pub back_to: Option<Frame>,
    pub ours: BTreeSet<ObjectId>,
    /// The running world's edits with those that were judged again as they are now ([`World::has_edits`]).
    pub edits: Arc<Edits>,
}

/// What both sides' edits made of places that neither of them was in while they were apart ([`World::edited_apart`]).
#[derive(Clone, Debug, Default)]
pub struct EditedApart {
    /// A world that has `ids` as those edits left them: there, or gone. `None`: there were none.
    pub world: Option<World>,
    pub ids: BTreeSet<ObjectId>,
    /// Those edits, each with the worlds before and after it, for later answers.
    pub edits: Edits,
}

impl World {
    /// Two sides of a session were apart, and hear each other again. `log` has those edits of both that only did something where nobody of either was meanwhile, in the order in which they
    /// count. They are done again on what this machine has, one after the other. Whoever has the same of it comes to the same, and whoever has an older copy still has every edit on it.
    ///
    /// `own`: this machine's states since the parting, the first from before it, each at the start of its frame. What came into one from others meanwhile counts for the edits after it, but
    /// for what one of these edits touched before: that goes on from there. `common`: what belongs to no place, as both sides' actions have made it: who may do what goes by that.
    /// `busy`: where somebody was. By an old copy something may lie in one of these here, though not for whoever edited it: how it is there others say, so it isn't touched. The edit is
    /// kept all the same. `at`: as of which frames it is wanted. It costs the edits.
    pub fn edited_apart<'a>(
        own: &BTreeMap<Frame, &World>,
        common: &BTreeMap<Frame, &World>,
        log: impl IntoIterator<Item = (Frame, &'a SignedEntry)>,
        busy: &BTreeSet<CellKey>,
        at: &BTreeSet<Frame>,
    ) -> Result<BTreeMap<Frame, EditedApart>, ImportError> {
        let mut out: BTreeMap<Frame, EditedApart> = BTreeMap::new();
        let mut left = at.iter().copied().peekable();
        let mut now = EditedApart::default();
        let mut stands: Option<(Option<Frame>, Option<Frame>)> = None;
        for (f, e) in log {
            while let Some(done) = left.next_if(|t| *t <= f) {
                out.insert(done, now.clone());
            }
            let newest = |of: &BTreeMap<Frame, &World>| of.range(..=f).next_back().map(|(g, _)| *g);
            let of = (newest(own), newest(common));
            let Some(k) = of.0 else { continue };
            if stands != Some(of) {
                let mut w = own[&k].clone();
                if let Some(c) = of.1 {
                    w = w.with_common_of(common[&c])?;
                }
                if let Some(so_far) = &now.world {
                    w.put_in(so_far, &now.ids)?;
                }
                (now.world, stands) = (Some(w), Some(of));
            }
            let before = now.world.as_ref().expect("just made");
            let e = Edit::from_log(f, e, before);
            let after = e.after().expect("just made").clone();
            let cells = |x: ObjectId| [before, &after].map(|w| w.places().cell(x).or_else(|| w.went_from(x)));
            let is_free = |c: &CellKey| c.level < ALL_FROM && !busy.contains(c);
            let is_its = |x: &ObjectId| {
                let cells = cells(*x);
                cells.iter().any(Option::is_some) && cells.iter().flatten().all(is_free)
            };
            let there: Vec<ObjectId> = e.wrote().iter().copied().filter(is_its).collect();
            if !there.is_empty() {
                now.ids.extend(there);
                now.world = Some(after);
            }
            now.edits.entry(f).or_default().push(e);
        }
        out.extend(left.map(|t| (t, now.clone())));
        Ok(out)
    }

    /// What `done` has goes in here, at `at`. A place of those in `right` is as good as if somebody had been there all the while: right as of now. What is a guess is what is one after any
    /// edit from far away: it went by something old, and doesn't just lie in an old place. An answer from before the edits has them on top ([`Self::judge_again`]).
    pub fn put_edited(&mut self, done: &EditedApart, right: &BTreeSet<CellKey>, at: Frame) -> Result<(), ImportError> {
        if let Some(from) = &done.world {
            // A place that was a guess in one of the states on the way for another reason may be known by now, and nothing would say so again.
            let mut from = from.clone();
            from.only_cells_open_since(|f| done.edits.contains_key(&f));
            self.put_in(&from, &done.ids)?;
            self.follow_open();
        }
        let mut here = self.here().clone();
        for c in right {
            here.set(*c, crate::here::Known { state: CellState::Whole { since: at }, within: false });
        }
        self.set_here(here);
        // This machine's own ones among them are the same, only on another state.
        let new: BTreeSet<pe_seams::EntryRef> = done.edits.values().flatten().map(|e| e.entry.id()).collect();
        if !new.is_empty() {
            let edits = Arc::make_mut(&mut self.old.edits);
            for (f, all) in &done.edits {
                let had = edits.entry(*f).or_default();
                had.retain(|e| !new.contains(&e.entry.id()));
                had.extend(all.iter().cloned());
            }
        }
        Ok(())
    }

    /// What is here and wasn't in `before`. It costs what differs.
    pub fn made_since(&self, before: &World) -> Vec<ObjectId> {
        let (homes, _) = self.places().differ(&before.places());
        let new = |x: &ObjectId| self.store.exists(*x) && !before.store.exists(*x);
        homes.into_iter().filter(new).collect()
    }

    /// This with `entry` applied.
    fn with_edit(&self, at: Frame, entry: &SignedEntry) -> World {
        let mut w = self.clone();
        w.begin_edit();
        let _ = match entry.entry.class {
            Class::Edit => w.apply_edit(at, entry),
            _ => w.apply_input(at, entry),
        };
        w
    }

    /// What is kept of the edits among `entries`, all that were stamped `at`, on this world, which is in the state before them and then in the one after. For a machine
    /// that never applied them: only the edits, and what decides whether their authors were allowed to and near enough. So one that was refused then stays refused
    /// (@chunks-reviewer). `roles`: the table that each was judged by; what this world has stands where that isn't known.
    pub fn log_goes_by<'a>(
        &mut self,
        at: Frame,
        entries: &[SignedEntry],
        roles: &dyn Fn(&SignedEntry) -> Option<Cow<'a, GovTable>>,
    ) -> Vec<Edit> {
        let mut out = Vec::new();
        for e in entries {
            let is_edit = is_judged_again(e);
            if !is_edit && !crate::input::says_who_is_there(e) {
                continue;
            }
            if let Some(then) = roles(e).filter(|then| **then != *self.gov) {
                self.set_gov(then.into_owned());
            }
            if is_edit {
                let e = Edit::from_log(at, e, self);
                *self = e.after().expect("just made").clone();
                out.push(e);
            } else {
                let _ = self.apply_input(at, e);
            }
        }
        out
    }

    /// The last edit is forgotten: to be called before each one that is to be kept ([`Self::keep_edit`]).
    pub fn begin_edit(&mut self) {
        (self.old.went_by, self.old.did) = (Arc::default(), Arc::default());
    }

    /// An edit that asked for `missed` in `before` and named these made this of it.
    pub(crate) fn note_edit(&mut self, before: &World, missed: &Missed, named: &BTreeSet<ObjectId>, did: &Footprint) {
        let s = &before.store;
        let above = move |x: &ObjectId| std::iter::successors(s.parent(*x), move |a| s.parent(*a));
        let mut read: BTreeSet<ObjectId> =
            s.unrecorded(|| named.iter().filter(|x| s.exists(**x)).flat_map(above).collect());
        read.extend(missed.read.iter().chain(&missed.lists).chain(&missed.objects));
        let mut wrote = did.changed();
        wrote.extend(named);
        self.old.did = Arc::new(Did { read, wrote });
    }

    /// The same for a `Clear`: it named nothing, looked at `read`, and `wrote` is what went, or may have gone.
    pub(crate) fn note_did(&mut self, read: BTreeSet<ObjectId>, wrote: BTreeSet<ObjectId>) {
        self.old.did = Arc::new(Did { read, wrote });
    }

    /// `entry`, stamped `at`, has just made this of `before`, in which [`Self::begin_edit`] was called: it is kept, to be judged again. Whether nothing in it is
    /// from before: it went by nothing old, and brought nothing back.
    pub fn keep_edit(&mut self, at: Frame, entry: &SignedEntry, before: World) -> bool {
        let e = Edit::made(at, Arc::new(entry.clone()), (before, self.clone()), &BTreeMap::new());
        let is_new = !e.went_by_old() && !e.brings_back();
        Arc::make_mut(&mut self.old.edits).entry(at).or_default().push(e);
        is_new
    }

    /// The edits that are kept, stamped from `at` on.
    pub fn edits_from(&self, at: Frame) -> impl Iterator<Item = &Edit> {
        self.old.edits.range(at..).flat_map(|(_, all)| all)
    }

    /// These are the edits that are kept from here on, as [`Self::judge_again`] gave them.
    pub fn has_edits(&mut self, edits: Arc<Edits>) {
        self.old.edits = edits;
    }

    /// From which frame on answers may still come and count: as of the word of whoever has had the least of it, but no older ones than `oldest`. `me`: this
    /// machine's player. Whoever has let go of their part and may come back with it is waited for all the while.
    fn answers_from(&self, oldest: Frame, me: &MemberKey) -> Frame {
        let there: BTreeSet<MemberKey> = self.presences().ranges().map(|(m, _)| *m).filter(|m| m != me).collect();
        let of_them = there.iter().map(|m| self.has_word_of(m).unwrap_or_default());
        let gone = self.old.words.iter().filter(|(m, _)| *m != me && !there.contains(m));
        let gone = gone.map(|(m, f)| (*f, self.may_come_back(m))).filter(|(f, back)| *back || *f >= oldest);
        let least = of_them.chain(gone.map(|(f, back)| if back { oldest } else { f })).min();
        least.map_or(Frame(u64::MAX), |f| f.max(oldest))
    }

    /// Lets go of what was kept for answers that can't come any more: edits, but for those of which something is still a guess, and the frames of
    /// single things. `oldest`: no answer from before that is taken.
    pub fn trim_edits(&mut self, oldest: Frame, me: &MemberKey) {
        let from = self.answers_from(oldest, me);
        let goes = |e: &Edit| e.worlds.is_some() || !e.has_marks(self);
        if self.old.edits.range(..from).any(|(_, all)| all.iter().any(goes)) {
            let mut edits = Edits::clone(&self.old.edits);
            for (_, all) in edits.range_mut(..from) {
                all.iter_mut().for_each(|e| (e.worlds, e.since) = (None, Vec::new()));
                all.retain(|e| e.has_marks(self));
            }
            edits.retain(|_, all| !all.is_empty());
            self.old.edits = Arc::new(edits);
        }
        // A row in a place that somebody still owes their word on keeps its frame, or an older answer would replace a newer one there.
        let all = self.is_all_right_as_of().min(from);
        if self.old.rows.values().any(|r| r.0 <= all) {
            Arc::make_mut(&mut self.old.rows).retain(|_, r| r.0 > all);
        }
        if self.old.handed.iter().any(|x| !self.open.things.contains_key(x)) {
            let open = Arc::clone(&self.open);
            Arc::make_mut(&mut self.old.handed).retain(|x| open.things.contains_key(x));
        }
    }

    /// These run here and are a guess, and somebody has said how they were at some frame: only from there on can they be put right, so no word on any place makes
    /// them certain.
    pub fn are_handed_on(&mut self, ids: &[ObjectId]) {
        if ids.iter().any(|x| !self.old.handed.contains(x)) {
            Arc::make_mut(&mut self.old.handed).extend(ids);
        }
    }

    /// What edits made of something old is right once everybody who knew better has had their say.
    pub fn end_settled(&mut self) {
        let mut sure: BTreeSet<ObjectId> = BTreeSet::new();
        for e in self.edits_from(Frame(0)).filter(|e| e.has_marks(self) && e.is_settled(self)) {
            let since_then = |x: &&ObjectId| self.open.things.get(x) == Some(&e.at) && !self.old.handed.contains(x);
            sure.extend(e.wrote().iter().filter(since_then));
        }
        if !sure.is_empty() {
            self.are_certain(sure);
        }
    }

    /// `ids` of `came`, an answer's things as of `at`, and then all edits that were stamped from that frame on, in their order: those of `log`, which are from before this
    /// world began, and those it keeps. This is the running world, and `runs` says what is worked out here.
    ///
    /// Each is judged on the state before it, with what this answer and the edits since made of that, and that is what is kept of it from then on. **What is here as of a later
    /// frame than the edit's stays as it is.** It costs applying those edits that have to do with something that is another now.
    pub fn judge_again(
        &self,
        came: &World,
        ids: BTreeSet<ObjectId>,
        at: Frame,
        log: &Edits,
        runs: &dyn Fn(ObjectId) -> bool,
    ) -> Result<Again, ImportError> {
        let mut out = Again {
            world: came.clone(),
            ids,
            edited: BTreeSet::new(),
            along: BTreeSet::new(),
            judged: 0,
            differed: 0,
            back_to: None,
            ours: BTreeSet::new(),
            edits: Arc::clone(&self.old.edits),
        };
        let mut anew: Vec<((Frame, usize), Edit)> = Vec::new();
        let mut so_far: Option<Arc<(World, BTreeSet<ObjectId>)>> = None;
        let of_log = log.range(at..).flat_map(|(_, all)| all).map(|e| (None, e));
        let kept = self.old.edits.range(at..);
        let kept = kept.flat_map(|(f, all)| all.iter().enumerate().map(move |(n, e)| (Some((*f, n)), e)));
        for (nr, e) in of_log.chain(kept) {
            let Some(worlds) = e.worlds.as_deref().filter(|_| !out.ids.is_empty()) else { continue };
            if !e.has_to_do_with(&out.ids) && !e.takes_one_of(&out.world, &out.ids) {
                if let Some(nr) = nr {
                    let came = so_far.get_or_insert_with(|| Arc::new((out.world.clone(), out.ids.clone())));
                    let mut e = e.clone();
                    e.since.push(Arc::clone(came));
                    anew.push((nr, e));
                }
                continue;
            }
            so_far = None;
            let (mut before, after) = (worlds.0.clone(), &worlds.1);
            e.since.iter().try_for_each(|c| before.put_in(&c.0, &c.1))?;
            before.put_in(&out.world, &out.ids)?;
            let w = before.with_edit(e.at, &e.entry);
            let is_newer = |x: ObjectId| !self.is_astray(x) && self.row_as_of(x) > Some(e.at);
            let touched: BTreeSet<ObjectId> = e.did.wrote.union(&w.old.did.wrote).copied().collect();
            let mut other = false;
            for x in touched.into_iter().filter(|x| !is_newer(*x)) {
                let same = w.same_object(after, x);
                if same && !out.ids.contains(&x) {
                    continue;
                }
                other |= !same;
                if !runs(x) {
                    out.ids.insert(x);
                    out.edited.insert(x);
                } else {
                    // What runs here has gone on since: its rows are the running world's.
                    out.ids.remove(&x);
                    out.edited.remove(&x);
                    if !same {
                        out.back_to.get_or_insert(e.at);
                        out.ours.insert(x);
                    }
                }
            }
            out.judged += 1;
            out.differed += usize::from(other);
            if let Some(nr) = nr {
                anew.push((nr, Edit::made(e.at, Arc::clone(&e.entry), (before, w.clone()), &e.places)));
            }
            out.world = w;
        }
        if !anew.is_empty() {
            let edits = Arc::make_mut(&mut out.edits);
            for ((f, n), e) in anew {
                edits.get_mut(&f).expect("it was there")[n] = e;
            }
        }
        Ok(out)
    }

    /// Whether `x` was deleted at `at` or later, as far as anything is left that says so ([`crate::stones`]).
    pub fn deleted_since(&self, x: ObjectId, at: Frame) -> bool {
        let stone = self.tombstones.get(&x).map(|t| t.frame);
        let left = stone.or_else(|| self.tombstones.trace(&x).map(|t| t.frame));
        !self.store.exists(x) && left.is_some_and(|f| f >= at)
    }

    /// The frame that what is here of `c` is right as of ([`Self::right_up_to`]), unless somebody else has been there since. `None` for a place that isn't here.
    pub fn as_of(&self, c: &CellKey) -> Option<Frame> {
        match self.here().known(c)?.state {
            CellState::Whole { .. } | CellState::Started { .. } => Some(self.right_up_to(c)),
            CellState::Coming => None,
        }
    }

    /// The world before the edit that made `x` a guess: how `x` was then may be certain, or be put right by an answer from before that edit. `None` if it is no guess, or one for another
    /// reason, or if no such answer comes any more.
    fn before_guess(&self, x: ObjectId) -> Option<&World> {
        let since = self.open.things.get(&x)?;
        let first = self.old.edits.get(since)?.iter().find(|e| e.wrote().contains(&x))?;
        first.worlds.as_deref().map(|w| &w.0)
    }

    /// The same for what is here of `x`, or for its tombstone. What an edit made a guess is as right as it was before that edit.
    pub fn row_as_of(&self, x: ObjectId) -> Option<Frame> {
        let row = self.old.rows.get(&x).map(|r| r.0);
        if let Some(before) = self.before_guess(x) {
            return row.max(before.row_as_of(x));
        }
        match self.places().cell(x).or_else(|| self.went_from(x)) {
            // That everything in a place is right doesn't make a guess right that somebody put there.
            Some(c) => row.max(self.as_of(&c).map(|f| self.open.things.get(&x).map_or(f, |since| f.min(*since)))),
            // It is nowhere here, and nothing says any more where it was: it went before everything was right. But somebody who still owes their word may have made it.
            None => row.or_else(|| Some(self.everything_right_as_of()).filter(|f| *f > Frame(0))),
        }
    }

    /// Whether what `who` says of `x` as of `at` counts instead of what is here: the later one does; as of the same frame what is certain before a `guess`; and
    /// else a lot decides ([`pe_seams::tie::whose`]), so that it doesn't matter which one came first.
    pub fn counts_instead(&self, x: ObjectId, who: &MemberKey, at: Frame, guess: bool) -> bool {
        let had = self.row_as_of(x);
        if had != Some(at) {
            return had < Some(at);
        }
        // Somebody corrects themselves: something late came to them from before that frame.
        if self.old.rows.get(&x) == Some(&(at, *who)) {
            return true;
        }
        // An answer is held against how it was before the edit that made it a guess, or of two as of one frame the one that came last would count.
        let had_guess = self.before_guess(x).unwrap_or(self).open.things.contains_key(&x);
        match (had_guess, guess) {
            (true, false) => true,
            (false, true) => false,
            // One that didn't come with an answer was right already.
            _ => {
                let theirs = |m: &MemberKey| pe_seams::tie::whose(at, Some(x), [*who, *m]) == Some(*who);
                self.old.rows.get(&x).is_some_and(|(f, m)| *f == at && theirs(m))
            }
        }
    }

    /// `ids` came with an answer of `who` as of `at`: their rows are as of then, and it is known again where they are.
    pub fn rows_are_as_of(&mut self, ids: impl IntoIterator<Item = ObjectId>, who: MemberKey, at: Frame) {
        let ids: Vec<ObjectId> = ids.into_iter().collect();
        if ids.iter().any(|x| self.old.astray.contains_key(x)) {
            let astray = Arc::make_mut(&mut self.old.astray);
            ids.iter().for_each(|x| _ = astray.remove(x));
        }
        if !ids.is_empty() {
            Arc::make_mut(&mut self.old.rows).extend(ids.into_iter().map(|x| (x, (at, who))));
        }
    }

    /// Up to which frame `who` has said all that changed where they are.
    pub fn has_word_of(&self, who: &MemberKey) -> Option<Frame> {
        self.old.words.get(who).copied()
    }

    /// The same for each of the others.
    pub fn all_words(&self) -> Arc<BTreeMap<MemberKey, Frame>> {
        Arc::clone(&self.old.words)
    }

    /// Whose end is known here, and what of it counts: another one as soon as [`Self::note_the_gone`] notes something.
    pub fn all_gone(&self) -> Arc<Gones> {
        Arc::clone(&self.old.gone)
    }

    /// The step of `f` begins. Of whoever is gone, and whose end is known only now, that is noted: whoever has all that counts of their places tells of it with what they
    /// say as of a later frame. Gives those that are new, and those of whom something else counts by now ([`Ends::word_said_at`]).
    pub fn note_the_gone(&mut self, f: Frame) -> Vec<(MemberKey, Frame)> {
        if self.holds_all().is_none() {
            return Vec::new();
        }
        let ends = self.ends();
        let new = |(m, g): (MemberKey, Gap)| {
            let of = (m, g.begun);
            let said = ends.word_said_at(&m, g.begun)?;
            self.old.gone.get(&of).is_none_or(|(_, had)| *had != said).then_some((of, (f, said)))
        };
        let new: Vec<((MemberKey, Frame), (Frame, Frame))> = ends.iter().filter_map(new).collect();
        let named = new.iter().map(|(of, _)| *of).collect();
        if !new.is_empty() {
            Arc::make_mut(&mut self.old.gone).extend(new);
        }
        named
    }

    /// The same of everybody.
    pub fn words(&self) -> &BTreeMap<MemberKey, Frame> {
        &self.old.words
    }

    /// This world was given to its machine with everybody's words up to these frames in it. That makes no place right.
    pub fn begins_with_words(&mut self, words: BTreeMap<MemberKey, Frame>) {
        self.old.words = Arc::new(words);
    }

    /// All that changed where `who` was, up to `at`, is in. Once that is so of everybody but `me` who is anywhere, everything is right as of then
    /// ([`Self::all_right_as_of`]), and nobody says anything more of rows from up to then.
    pub fn word_is_in(&mut self, who: MemberKey, at: Frame, me: &MemberKey) {
        if self.has_word_of(&who) >= Some(at) {
            return;
        }
        Arc::make_mut(&mut self.old.words).insert(who, at);
        // They had all of what somebody left behind who is gone, and by that frame they knew that nobody has more. So it came along.
        let ends = self.ends();
        let had = |m: &MemberKey| self.has_word_of(m).unwrap_or_default();
        let has = |((m, begun), (f, _)): &(&(MemberKey, Frame), &(Frame, Frame))| {
            *f < at && ends.has_word(&who, m, (*begun, had(m)))
        };
        let of: Vec<(MemberKey, Frame)> = self.old.gone.iter().filter(has).map(|(of, _)| *of).collect();
        for (m, begun) in of {
            let all = ends.word(&m, begun).map_or(Frame(0), |w| w.all);
            if self.has_word_of(&m) < Some(all) {
                Arc::make_mut(&mut self.old.words).insert(m, all);
            }
        }
        let others: Vec<MemberKey> = self.presences().ranges().map(|(m, _)| *m).filter(|m| m != me).collect();
        if let Some(all) = others.iter().map(|m| self.has_word_of(m)).min().unwrap_or(Some(at)) {
            self.all_right_as_of(all);
        }
    }

    /// As of `at` these aren't where they are here, by whoever is there, and nobody has said yet where they are.
    pub fn are_astray(&mut self, ids: impl IntoIterator<Item = ObjectId>, at: Frame) {
        let ids: Vec<ObjectId> = ids.into_iter().filter(|x| self.old.astray.get(x) < Some(&at)).collect();
        if !ids.is_empty() {
            Arc::make_mut(&mut self.old.astray).extend(ids.into_iter().map(|x| (x, at)));
        }
    }

    /// `ids` are about to come as somebody's guess: how they were last for certain is kept, for whoever checks what others say. A guess is nothing to
    /// check by.
    pub fn keep_certain(&mut self, ids: impl IntoIterator<Item = ObjectId>) {
        let is_new = |x: &ObjectId| !self.old.certain.contains_key(x) && !self.open.things.contains_key(x);
        let ids: Vec<ObjectId> = ids.into_iter().filter(is_new).collect();
        if !ids.is_empty() {
            let mut was = self.clone();
            (was.old.certain, was.old.edits) = (Arc::default(), Arc::default());
            let was = Arc::new(was);
            Arc::make_mut(&mut self.old.certain).extend(ids.into_iter().map(|x| (x, Arc::clone(&was))));
        }
    }

    /// `ids` are certain now.
    pub fn came_certain(&mut self, ids: &BTreeSet<ObjectId>) {
        if ids.iter().any(|x| self.old.certain.contains_key(x)) {
            Arc::make_mut(&mut self.old.certain).retain(|x, _| !ids.contains(x));
        }
    }

    /// A world that has `x` as it was last for certain here, which may be not at all: this one, unless it came as a guess since. `None` if it is a guess for another
    /// reason, and nothing was kept of it.
    pub fn last_certain(&self, x: ObjectId) -> Option<&World> {
        let kept = self.old.certain.get(&x).map(|w| &**w);
        kept.or_else(|| (!self.open.things.contains_key(&x)).then_some(self))
    }

    /// Whether `x` isn't where it is here, and nobody has said yet where it is.
    pub fn is_astray(&self, x: ObjectId) -> bool {
        self.old.astray.contains_key(&x)
    }
}
