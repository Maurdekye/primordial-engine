//! (Regions: every player holds the whole domain) What others say of the places they are in goes in here, and the edits
//! since then are judged again on it.
//!
//! **A copy is what follows from all answers and all signed edits, in the order of their frames.** An answer is the state at the start of its frame and
//! comes some seconds later. So whatever edits did since then is worked out again, one after the other: also to things that no answer names. Somebody
//! takes a box off a cart that rolls elsewhere: where the box lies follows from where the cart was, and nobody else would ever put it right.
//!
//! - **[`Edit`]:** what is kept of an edit for that, with the worlds before and after it, which share all that is the same. It is part of the world's state.
//! - **[`World::judge_again`]** works out what becomes of an answer and the edits since, beside the running world and without any physics.
//! - **What runs here isn't touched.** If an edit comes out differently for something that does, the running world has to go back to that edit's frame, and
//!   that is what is said.
//! - **Every thing's row has the frame of the answer it came with,** or its place's. An edit never gives one a frame.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use pe_core::coords::CellKey;
use pe_core::{Frame, Hash, MemberKey, ObjectId};
use pe_seams::statement::Gap;
use pe_seams::{ImportError, SignedEntry};
use pe_sim::Missed;

use crate::apply::Footprint;
use crate::here::CellState;
use crate::places::Places;
use crate::world::World;

/// By the frame they are stamped with, in the order they were applied.
pub type Edits = BTreeMap<Frame, Vec<Edit>>;

/// Those who are gone, by the frame at which their end began, each with the step from which on it was known here, and as of when what counts of theirs was
/// said ([`pe_seams::statement::Ends::word_said_at`]).
pub type Gones = BTreeMap<(MemberKey, Frame), (Frame, Frame)>;

/// What somebody said of a thing in an answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Said {
    at: Frame,
    who: MemberKey,
    /// How it was ([`World::hash_as_said`]), and whether it was a guess of theirs.
    is: Hash,
    guess: bool,
}

impl Said {
    fn of(came: &World, x: ObjectId, who: MemberKey, at: Frame) -> Said {
        Said { at, who, is: came.hash_as_said(x), guess: came.open.things.contains_key(&x) }
    }
}

/// What an edit read and what it did, as whoever applied it noted ([`World::note_edit`]).
#[derive(Debug, Default)]
pub(crate) struct Did {
    /// What it asked for, also what wasn't there, and all that what it names hangs on: where that is decides whether its author is near enough.
    read: BTreeSet<ObjectId>,
    /// What it named, made, changed or deleted, with all that went along.
    wrote: BTreeSet<ObjectId>,
}

/// Something that isn't where it is here any more, and of which nobody has said yet where it is ([`World::is_astray`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Astray {
    /// As of which frame it was gone, by whoever said so last.
    gone: Frame,
    /// And who said so first.
    first: Frame,
    /// As of which frame it was right here until the first one said so.
    had: Option<Frame>,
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
        Edit { at, entry, did, places: Arc::new(places), worlds: Some(Arc::new((before, after))) }
    }

    /// The same from the log, for a machine that never applied it, on the state `before` it as that machine has it.
    pub fn from_log(at: Frame, entry: &SignedEntry, before: &World) -> Edit {
        let after = before.with_edit(at, entry);
        Edit::made(at, Arc::new(entry.clone()), (before.clone(), after), &BTreeMap::new())
    }

    /// The world that it made, as long as that is kept.
    pub fn after(&self) -> Option<&World> {
        self.worlds.as_ref().map(|w| &w.1)
    }

    /// Whether it brings back something that was here before.
    pub fn brings_back(&self) -> bool {
        let is = |op: &crate::edit::Op| matches!(op, crate::edit::Op::Undelete { .. } | crate::edit::Op::Bring { .. });
        crate::branch::decode_edit(&self.entry).is_some_and(|(tx, _)| tx.ops.iter().any(is))
    }

    /// What it brings whole ([`crate::edit::Op::Bring`]).
    fn brings(&self) -> Vec<ObjectId> {
        let id = |op: &crate::edit::Op| match op {
            crate::edit::Op::Bring { id, .. } => Some(*id),
            _ => None,
        };
        crate::branch::decode_edit(&self.entry)
            .map(|(tx, _)| tx.ops.iter().filter_map(id).collect())
            .unwrap_or_default()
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

    /// Whose it is.
    pub fn author(&self) -> MemberKey {
        self.entry.entry.author
    }

    /// What it named, made, changed or deleted.
    pub fn wrote(&self) -> &BTreeSet<ObjectId> {
        &self.did.wrote
    }

    /// What wasn't there before it and is after it: made, brought or undeleted. Nothing once its worlds are let go, since no copy from before it is taken any more then.
    pub fn made_new(&self) -> impl Iterator<Item = &ObjectId> {
        let is_new =
            |(before, after): &(World, World), x: &ObjectId| !before.store().exists(*x) && after.store().exists(*x);
        self.worlds.iter().flat_map(move |w| self.did.wrote.iter().filter(move |x| is_new(w, x)))
    }

    /// What it deleted: it was there right before it, and isn't right after it. Nothing once no answer from before it counts any more.
    pub fn deleted(&self) -> impl Iterator<Item = ObjectId> + '_ {
        let worlds = self.worlds.as_deref();
        let went = move |x: &ObjectId| {
            worlds.is_some_and(|(before, after)| before.store.exists(*x) && !after.store.exists(*x))
        };
        self.did.wrote.iter().copied().filter(went)
    }

    /// Where `x` lay as it was made; `None` also once nobody needs to know that any more.
    fn lay(&self, x: ObjectId) -> Option<CellKey> {
        self.worlds.as_ref().and_then(|w| w.0.places().cell(x))
    }

    fn has_to_do_with(&self, ids: &BTreeSet<ObjectId>) -> bool {
        let any = |of: &BTreeSet<ObjectId>| match of.len() < ids.len() {
            true => of.iter().any(|x| ids.contains(x)),
            false => ids.iter().any(|x| of.contains(x)),
        };
        any(&self.did.wrote) || any(&self.did.read)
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

impl World {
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
        let _ = w.apply_edit(at, entry);
        w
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

    /// `entry`, stamped `at`, has just made this of `before`, in which [`Self::begin_edit`] was called: it is kept, to be judged again. Whether nothing in it is
    /// from before: it went by nothing old, and brought nothing back.
    pub fn keep_edit(&mut self, at: Frame, entry: &SignedEntry, before: World) -> bool {
        let e = Edit::made(at, Arc::new(entry.clone()), (before, self.clone()), &BTreeMap::new());
        let is_new = !e.went_by_old() && !e.brings_back();
        let brought = e.brings();
        Arc::make_mut(&mut self.old.edits).entry(at).or_default().push(e);
        if !brought.is_empty() {
            // All of it is in the edit, and everybody has that: so it is known where it is and how, whatever was here before.
            let now = self.clone();
            // Not if it was refused: then what is here is as before (@chunks-reviewer).
            let is_its = |x: &ObjectId| now.store.exists(*x) && now.store.node(*x).version_entry == entry.id().0.0;
            self.rows_are_as_of(brought.into_iter().filter(is_its), entry.entry.author, at, &now);
        }
        is_new
    }

    /// The edits that are kept, stamped from `at` on.
    pub fn edits_from(&self, at: Frame) -> impl Iterator<Item = &Edit> {
        self.old.edits.range(at..).flat_map(|(_, all)| all)
    }

    /// How many of them, stamped from `from` on, had to do with something in `cell`: it lies there, or it was deleted there, moved there or taken out.
    pub fn edits_in(&self, cell: &CellKey, from: Frame) -> usize {
        let places = self.places();
        let is_in = |e: &Edit, x: ObjectId| {
            let now = places.cell(x).or_else(|| self.went_from(x));
            now == Some(*cell) || e.lay(x) == Some(*cell)
        };
        self.edits_from(from).filter(|e| e.wrote().iter().any(|x| is_in(e, *x))).count()
    }

    /// Whether an edit was let go that an answer as of `at` doesn't have, since that is the state at the start of its frame. It would be undone by it: what it made would lie elsewhere,
    /// and what it deleted would be back.
    pub fn has_let_go_since(&self, at: Frame) -> bool {
        self.old.let_go >= Some(at)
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
        // Somebody may come whose first word is from before that: while this player is alone each edit goes at once ([`Self::has_let_go_since`]).
        let is_kept = |all: &Vec<Edit>| all.iter().any(|e| e.worlds.is_some());
        let last = self.old.edits.range(..from).rev().find(|(_, all)| is_kept(all)).map(|(f, _)| *f);
        self.old.let_go = self.old.let_go.max(last);
        let goes = |e: &Edit| e.worlds.is_some() || !e.has_marks(self);
        if self.old.edits.range(..from).any(|(_, all)| all.iter().any(goes)) {
            let mut edits = Edits::clone(&self.old.edits);
            for (_, all) in edits.range_mut(..from) {
                all.iter_mut().for_each(|e| e.worlds = None);
                all.retain(|e| e.has_marks(self));
            }
            edits.retain(|_, all| !all.is_empty());
            self.old.edits = Arc::new(edits);
        }
        // A row in a place that somebody still owes their word on keeps its frame, or an older answer would replace a newer one there.
        let all = self.is_all_right_as_of().min(from);
        if self.old.rows.values().any(|r| r.at <= all) {
            Arc::make_mut(&mut self.old.rows).retain(|_, r| r.at > all);
        }
        if self.old.put_in.values().any(|f| *f <= all) {
            Arc::make_mut(&mut self.old.put_in).retain(|_, f| *f > all);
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
        // The worlds of the edits are from when they were made, and the running one is asked in between: each has its own table of places, or one for all would go back and forth over
        // everything that is another since, with each edit. What is kept of them has the shared one again.
        let (places, own) = (self.places(), self.followed.apart(self.store.frame()));
        let mut anew: Vec<((Frame, usize), Edit)> = Vec::new();
        let of_log = log.range(at..).flat_map(|(_, all)| all).map(|e| (None, e));
        let kept = self.old.edits.range(at..);
        let kept = kept.flat_map(|(f, all)| all.iter().enumerate().map(move |(n, e)| (Some((*f, n)), e)));
        for (nr, e) in of_log.chain(kept) {
            let Some(worlds) = e.worlds.as_deref().filter(|_| e.has_to_do_with(&out.ids)) else { continue };
            let (mut before, after) = (worlds.0.clone(), &worlds.1);
            before.followed = own.clone();
            before.put_in(&out.world, &out.ids)?;
            let w = before.with_edit(e.at, &e.entry);
            let is_newer = |x: ObjectId| !self.is_astray(x) && self.row_as_of_in(&places, x) > Some(e.at);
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
                let (mut before, mut after) = (before, w.clone());
                (before.followed, after.followed) = (self.followed.clone(), self.followed.clone());
                anew.push((nr, Edit::made(e.at, Arc::clone(&e.entry), (before, after), &e.places)));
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
        // The mark of a place is kept as a trace too, never as a tombstone. It counts the steps of all sessions, not only of this one.
        let before = if self.is_mark(x) { self.steps_before() } else { 0 };
        let trace = || self.tombstones.trace(&x).map(|t| Frame(t.frame.0.saturating_sub(before)));
        !self.store.exists(x) && stone.or_else(trace).is_some_and(|f| f >= at)
    }

    /// Whether `x` is no object, but what says since when time stands still in some place here ([`crate::still`]).
    pub fn is_mark(&self, x: ObjectId) -> bool {
        self.tombstones.trace(&x).and_then(|t| t.cell).is_some_and(|c| crate::still::mark_of(&c) == x)
    }

    /// The frame that what is here of `c` is right as of ([`Self::right_up_to`]), unless somebody else has been there since. `None` for a place that isn't here.
    /// Where everything is here, one of which nothing is known by itself is as right as all the rest: else an older answer that comes late would take the place of something newer there.
    pub fn as_of(&self, c: &CellKey) -> Option<Frame> {
        match self.here().known(c).map(|k| k.state) {
            Some(CellState::Whole { .. } | CellState::Started { .. }) => Some(self.right_up_to(c)),
            None if self.holds_all().is_some() => Some(self.right_up_to(c)).filter(|f| *f > Frame(0)),
            _ => None,
        }
    }

    /// The same for what is here of `x`, or for its tombstone.
    pub fn row_as_of(&self, x: ObjectId) -> Option<Frame> {
        self.row_as_of_in(&self.places(), x)
    }

    /// The same for whoever asks for many: `places` are this world's, looked up once. Looking them up brings the table that all copies share back here from wherever the last one that asked had it,
    /// and that cost seconds with hundreds of deleted things and an answer from before ([`Self::judge_again`]).
    pub fn row_as_of_in(&self, places: &Places, x: ObjectId) -> Option<Frame> {
        let row = self.old.rows.get(&x).map(|r| r.at);
        match places.cell(x).or_else(|| self.went_from(x)) {
            Some(c) => row.max(self.as_of(&c)),
            // It is nowhere here, and nothing says any more where it was: it went before everything was right.
            None => row.or_else(|| Some(self.is_all_right_as_of()).filter(|f| *f > Frame(0))),
        }
    }

    /// Whether what `who` says of `x` as of `at` counts instead of what is here: the later one does; as of the same frame what is certain before a `guess`; and
    /// else a lot decides ([`pe_seams::tie::whose`]), so that it doesn't matter which one came first. `came`: the world with what they say.
    ///
    /// What isn't where it is here any more ([`Self::is_astray`]) is no more right than it was before that was known, however right that place is by now: whoever says where else it was later than
    /// that counts, also if somebody else says of a later frame that it was gone. Unless it is known here how that other place was later still.
    pub fn counts_instead(&self, x: ObjectId, who: &MemberKey, at: Frame, came: &World) -> bool {
        self.counts_instead_in(&self.places(), x, who, at, (came, &came.places()))
    }

    /// The same for whoever asks for many: `places` are this world's, and `came` has its own with it ([`Self::row_as_of_in`]).
    pub fn counts_instead_in(
        &self,
        places: &Places,
        x: ObjectId,
        who: &MemberKey,
        at: Frame,
        (came, came_places): (&World, &Places),
    ) -> bool {
        if self.is_astray(x) && self.old.astray.get(&x).is_some_and(|a| a.had < Some(at)) {
            let theirs = came_places.cell(x).or_else(|| came.went_from(x));
            if theirs.is_some_and(|c| places.cell(x) != Some(c) && self.right_up_to(&c) <= at) {
                return true;
            }
        }
        let had = self.row_as_of_in(places, x);
        if had != Some(at) {
            return had < Some(at);
        }
        // What was said of that frame already is no news, whoever says it again, and what became of it here since stays: a place that is wanted is asked for again until there is
        // something newer, of one after the other (@chunks-reviewer). That somebody else only guesses the same isn't either.
        if let Some(said) = self.old.rows.get(&x).filter(|s| s.at == at) {
            let now = Said::of(came, x, *who, at);
            if said.is == now.is && (said.guess == now.guess || now.guess && said.who != *who) {
                return false;
            }
            // Somebody corrects themselves: something late came to them from before that frame.
            if said.who == *who {
                return true;
            }
        }
        let had_guess = self.open.things.contains_key(&x);
        let guess = came.open.things.contains_key(&x);
        match (had_guess, guess) {
            (true, false) => true,
            (false, true) => false,
            // One that didn't come with an answer was right already.
            _ => {
                let theirs = |m: &MemberKey| pe_seams::tie::whose(at, Some(x), [*who, *m]) == Some(*who);
                self.old.rows.get(&x).is_some_and(|s| s.at == at && theirs(&s.who))
            }
        }
    }

    /// Whether `x` is another in `came`, right as of `at`, than here, where it is right as of the same frame, and neither [`Self::counts_instead`] nor anything else says which of the two counts: nobody told this
    /// machine of it, and neither is a guess where the other isn't. For the log.
    /// `places`: this world's.
    pub fn is_undecided(&self, places: &Places, x: ObjectId, at: Frame, came: &World) -> bool {
        let told = self.old.rows.get(&x).is_some_and(|s| s.at == at);
        let guess = |w: &World| w.open.things.contains_key(&x);
        !told
            && self.row_as_of_in(places, x) == Some(at)
            && guess(self) == guess(came)
            && !self.same_but_digest(came, x)
    }

    /// Whether `x`, which lies in `c` for whoever says so, isn't here only since that place is still on its way. What was there was taken out, and its row says nothing: whatever comes for
    /// that place counts, however old or new all the rest is (@chunks-reviewer).
    pub fn waits_for(&self, x: ObjectId, c: &CellKey) -> bool {
        !self.store.exists(x) && self.here().known(c).is_some_and(|k| k.state == CellState::Coming)
    }

    pub(crate) fn were_put_in(&mut self, ids: &[ObjectId]) {
        if ids.iter().any(|x| self.old.along.contains_key(x)) {
            let along = Arc::make_mut(&mut self.old.along);
            ids.iter().for_each(|x| _ = along.remove(x));
        }
        if self.holds_all().is_some() && !ids.is_empty() {
            let f = self.frame();
            Arc::make_mut(&mut self.old.put_in).extend(ids.iter().map(|x| (*x, f)));
        }
    }

    /// Whether `x` was put in at the start of `at` or later as somebody else has it, and that was another than here. If not, all that became of it since then was worked out here.
    pub fn was_put_in_since(&self, x: ObjectId, at: Frame) -> bool {
        self.old.put_in.get(&x).is_some_and(|f| *f >= at)
    }

    /// `ids` came with an answer of `who` as of `at`, as they are in `came`: their rows are as of then, and it is known again where they are.
    pub fn rows_are_as_of(&mut self, ids: impl IntoIterator<Item = ObjectId>, who: MemberKey, at: Frame, came: &World) {
        let ids: Vec<ObjectId> = ids.into_iter().collect();
        if ids.iter().any(|x| self.old.astray.contains_key(x)) {
            let astray = Arc::make_mut(&mut self.old.astray);
            ids.iter().for_each(|x| _ = astray.remove(x));
        }
        if !ids.is_empty() {
            Arc::make_mut(&mut self.old.rows).extend(ids.into_iter().map(|x| (x, Said::of(came, x, who, at))));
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

    /// As of `at` these aren't where they are here, by whoever is there, and nobody has said yet where they are. Each with the frame as of which it was right here until this was heard
    /// ([`Self::row_as_of`]). Of what is gone already the first one stays: since then its place alone got any newer.
    pub fn are_astray(&mut self, ids: impl IntoIterator<Item = (ObjectId, Option<Frame>)>, at: Frame) {
        let was = |x: &ObjectId| self.old.astray.get(x);
        let ids = ids.into_iter().filter(|(x, _)| was(x).is_none_or(|a| a.gone < at));
        let ids: Vec<(ObjectId, Astray)> = ids
            .map(|(x, had)| (x, was(&x).map_or(Astray { gone: at, first: at, had }, |a| Astray { gone: at, ..*a })))
            .collect();
        if !ids.is_empty() {
            Arc::make_mut(&mut self.old.astray).extend(ids);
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

    /// `ids` have come as they are as of `at`, in whatever way: it is known again where they are.
    pub fn are_found<'a>(&mut self, ids: impl IntoIterator<Item = &'a ObjectId>, at: Frame) {
        if self.old.astray.is_empty() {
            return;
        }
        let ids: Vec<ObjectId> =
            ids.into_iter().copied().filter(|x| self.old.astray.get(x).is_some_and(|a| a.gone <= at)).collect();
        if !ids.is_empty() {
            let astray = Arc::make_mut(&mut self.old.astray);
            ids.iter().for_each(|x| _ = astray.remove(x));
        }
    }

    /// Whether `x` isn't where it is here, and nobody has said yet where it is. What isn't here any more was deleted, and that is known.
    pub fn is_astray(&self, x: ObjectId) -> bool {
        self.old.astray.contains_key(&x) && self.store.unrecorded(|| self.store.exists(x))
    }

    /// What isn't where it is here ([`Self::is_astray`]), as was said first of a frame from `from` on and up to `to`, though everybody's word from after that is in: so nobody has it.
    pub fn nobody_has(&self, (from, to): (Frame, Frame)) -> Vec<ObjectId> {
        if self.old.astray.is_empty() {
            return Vec::new();
        }
        let is = |a: &Astray| (from..=to).contains(&a.first) && self.is_all_right_as_of() >= a.first;
        let all = self.old.astray.iter().filter(|(x, a)| is(a) && self.store.unrecorded(|| self.store.exists(**x)));
        all.map(|(x, _)| *x).collect()
    }

    /// The places in which something lies here that wasn't there any more by `upto` ([`Self::is_astray`]), as long as somebody may still say where it is. Whoever got such a
    /// place from here as it is now would have it back in there, and as certain (@chunks-reviewer).
    ///
    /// It ends in any case. Once everybody's word is in from the frame as of which it was gone, the place that it got to is in too. If it still wasn't found, whoever knew has gone
    /// without a word: then it lies where all have it. Whoever is gone gives none, and the others name what they have of theirs from the next word on.
    pub fn places_of_astray(&self, upto: Frame) -> BTreeSet<CellKey> {
        if self.old.astray.is_empty() {
            return BTreeSet::new();
        }
        let places = self.places();
        let of_the_gone = self.old.gone.values().map(|(known, _)| known.next()).max().unwrap_or_default();
        let is_sought = |at: Frame| at <= upto && self.is_all_right_as_of() < of_the_gone.max(at);
        self.old.astray.iter().filter(|(_, a)| is_sought(a.gone)).filter_map(|(x, _)| places.cell(*x)).collect()
    }
}
