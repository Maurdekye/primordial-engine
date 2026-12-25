//! (Regions: every player holds the whole domain) What others say of the places they are in goes in here, and the edits
//! since then are judged again on it.
//!
//! **A copy is what follows from all answers and all signed edits, in the order of their frames.** An answer is the state at the start of its frame and
//! comes some seconds later. So whatever edits did since then is worked out again, one after the other: also to things that no answer names. Somebody
//! takes a box off a cart that rolls elsewhere: where the box lies follows from where the cart was, and nobody else would ever put it right.
//!
//! - **[`Edit`]:** what is kept of an edit for that. Of one that went by something old also the worlds before and after it, which share all that is the same.
//! - **[`World::judge_again`]** works out what becomes of an answer and the edits since, beside the running world and without any physics.
//! - **What runs here isn't touched.** If an edit comes out differently for something that does, the running world has to go back to that edit's frame, and
//!   that is what is said.
//! - **Every thing's row has the frame of the answer it came with,** or its place's. An edit never gives one a frame.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use pe_core::coords::CellKey;
use pe_core::{Frame, MemberKey, ObjectId};
use pe_seams::statement::Gap;
use pe_seams::{ImportError, SignedEntry};

use crate::here::CellState;
use crate::world::World;

/// An edit that was applied, kept until no answer from before it can come any more.
#[derive(Clone, Debug)]
pub struct Edit {
    pub at: Frame,
    entry: Arc<SignedEntry>,
    /// What it named, made or changed.
    wrote: BTreeSet<ObjectId>,
    /// If it went by something old.
    old: Option<Arc<WentByOld>>,
}

#[derive(Debug)]
struct WentByOld {
    before: World,
    after: World,
    /// The old places it went by, each with the others who were there then.
    places: Vec<(CellKey, Vec<MemberKey>)>,
}

impl Edit {
    /// `entry`, stamped `at`, on the state `before` it. It costs applying it once more if it went by something old, which `after`, the state that it made,
    /// says.
    pub fn new(at: Frame, entry: &SignedEntry, before: World, after: &World) -> Edit {
        let places = Arc::clone(&after.old.went_by);
        let (entry, mut named) = (Arc::new(entry.clone()), crate::here::named_by(entry));
        if places.is_empty() {
            // All that went with something deleted, or an answer from before that would bring it back.
            let gone = |x: &ObjectId| before.store.exists(*x) && !after.store.exists(*x);
            if named.iter().any(gone) {
                let below = before.with_all_below(named.iter().copied().filter(gone));
                named.extend(below.into_iter().filter(gone));
            }
            return Edit { at, entry, wrote: named, old: None };
        }
        let (after, wrote) = before.with_edit(at, &entry);
        let wrote = wrote.union(&named).copied().collect();
        let there = before.presences();
        let others = |c: &CellKey| there.in_cell(c).map(|(m, _)| m).collect::<Vec<_>>();
        let places = places.iter().map(|c| (*c, others(c))).collect();
        Edit { at, entry, wrote, old: Some(Arc::new(WentByOld { before, after, places })) }
    }

    /// The same from the log, for a machine that never applied it: it is in the state that this one began with. Whether it went by something old there nobody
    /// says here, so what it made of that isn't looked at again.
    pub fn from_log(at: Frame, entry: &SignedEntry) -> Edit {
        Edit { at, entry: Arc::new(entry.clone()), wrote: crate::here::named_by(entry), old: None }
    }

    /// What it deletes by name.
    pub fn deletes(&self) -> BTreeSet<ObjectId> {
        let Some((tx, _)) = crate::branch::decode_edit(&self.entry) else { return BTreeSet::new() };
        let named = |op: &crate::edit::Op| match op {
            crate::edit::Op::Delete { id: crate::edit::Target::Existing(x) } => Some(*x),
            _ => None,
        };
        tx.ops.iter().filter_map(named).collect()
    }

    /// Whether it went by something old, and so has a result that may turn out to be another.
    pub fn went_by_old(&self) -> bool {
        self.old.is_some()
    }

    /// Whether everybody who knew better has had their say, by what is in `now`: whoever gives an answer names whatever an edit made of something
    /// that they had moved meanwhile. So what nobody named is right.
    pub fn is_settled(&self, now: &World) -> bool {
        let said = |m: &MemberKey| now.has_word_of(m) >= Some(self.at);
        let is_right = |(c, who): &(CellKey, Vec<MemberKey>)| {
            now.as_of(c) >= Some(self.at) || !who.is_empty() && who.iter().all(said)
        };
        self.old.as_ref().is_none_or(|o| o.places.iter().all(is_right))
    }

    /// What it named, made or changed.
    pub fn wrote(&self) -> &BTreeSet<ObjectId> {
        &self.wrote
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
    /// How many edits were judged again, and how many of them came out differently.
    pub judged: usize,
    pub differed: usize,
    /// The frame of the first edit that came out differently for something that runs here.
    pub back_to: Option<Frame>,
}

impl World {
    /// This with `entry` applied, and all that it made or changed.
    fn with_edit(&self, at: Frame, entry: &SignedEntry) -> (World, BTreeSet<ObjectId>) {
        let mut w = self.clone();
        w.old.went_by = Arc::default();
        let (_, did) = w.apply_edit(at, entry);
        (w, did.changed())
    }

    /// The last edit's old places are forgotten: to be called before each edit that is to become an [`Edit`].
    pub fn begin_edit(&mut self) {
        if !self.old.went_by.is_empty() {
            self.old.went_by = Arc::default();
        }
    }

    /// `ids` of `came`, an answer's things as of its frame, and then `edits`, all that were stamped from that frame on, in their order. This is the running
    /// world, and `runs` says what is worked out here.
    ///
    /// It costs applying those of them that went by something old or have to do with `ids`, and copies the rows of what they and `ids` name.
    pub fn judge_again<'a>(
        &self,
        came: &World,
        ids: BTreeSet<ObjectId>,
        edits: impl IntoIterator<Item = &'a Edit>,
        runs: &dyn Fn(ObjectId) -> bool,
    ) -> Result<Again, ImportError> {
        let mut out =
            Again { world: came.clone(), ids, edited: BTreeSet::new(), judged: 0, differed: 0, back_to: None };
        for e in edits {
            if e.old.is_none() && e.wrote.is_disjoint(&out.ids) {
                continue;
            }
            // One that went by nothing old is right as it is, but for what the answer says of what it wrote: all else that it read is as it was.
            let (before, after) = e.old.as_ref().map_or((self, self), |o| (&o.before, &o.after));
            let mut w = before.clone();
            w.put_in(&out.world, &out.ids)?;
            let (w, did) = w.with_edit(e.at, &e.entry);
            let touched: BTreeSet<ObjectId> = match e.old {
                Some(_) => e.wrote.union(&did).copied().collect(),
                None => did.union(&e.wrote).filter(|x| out.ids.contains(x)).copied().collect(),
            };
            let mut other = false;
            for x in touched {
                let same = w.same_object(after, x);
                other |= !same;
                if !runs(x) {
                    out.ids.insert(x);
                    out.edited.insert(x);
                } else {
                    // What runs here has gone on since: its rows are the running world's.
                    out.ids.remove(&x);
                    out.edited.remove(&x);
                    if !same && e.old.is_some() {
                        out.back_to.get_or_insert(e.at);
                    }
                }
            }
            out.judged += 1;
            out.differed += usize::from(other);
            out.world = w;
        }
        Ok(out)
    }

    /// Whether `x` was deleted at `at` or later, as far as anything is left that says so ([`crate::stones`]).
    pub fn deleted_since(&self, x: ObjectId, at: Frame) -> bool {
        let stone = self.tombstones.get(&x).map(|t| t.frame);
        let left = stone.or_else(|| self.tombstones.trace(&x).map(|t| t.frame));
        !self.store.exists(x) && left.is_some_and(|f| f >= at)
    }

    /// The frame that what is here of `c` is right as of, unless somebody else has been there since.
    pub fn as_of(&self, c: &CellKey) -> Option<Frame> {
        let all = self.is_all_right_as_of();
        match self.here().known(c)?.state {
            CellState::Whole { since } | CellState::Started { since } => Some(since.max(all)),
            CellState::Coming => None,
        }
    }

    /// The same for what is here of `x`, or for its tombstone.
    pub fn row_as_of(&self, x: ObjectId) -> Option<Frame> {
        let cell = self.places().cell(x).or_else(|| self.went_from(x));
        self.old.rows.get(&x).map(|r| r.0).max(cell.and_then(|c| self.as_of(&c)))
    }

    /// Whether what `who` says of `x` as of `at` counts instead of what is here: the later one does; as of the same frame what is certain before a `guess`; and
    /// else a lot decides ([`pe_seams::far::lot`]), so that it doesn't matter which one came first.
    pub fn counts_instead(&self, x: ObjectId, who: &MemberKey, at: Frame, guess: bool) -> bool {
        let had = self.row_as_of(x);
        if had != Some(at) {
            return had < Some(at);
        }
        // Somebody corrects themselves: something late came to them from before that frame.
        if self.old.rows.get(&x) == Some(&(at, *who)) {
            return true;
        }
        let had_guess = self.open.things.contains_key(&x);
        let lot = |m: &MemberKey| pe_seams::far::lot(m, x, at);
        match (had_guess, guess) {
            (true, false) => true,
            (false, true) => false,
            // One that didn't come with an answer was right already.
            _ => self.old.rows.get(&x).is_some_and(|(f, m)| *f == at && lot(who) < lot(m)),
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

    /// The step of `f` begins. Of whoever is gone, and whose end is known only now, that is noted: whoever has all that counts of their places tells of it with what they
    /// say as of a later frame. Gives those that are new.
    pub fn note_the_gone(&mut self, f: Frame) -> Vec<(MemberKey, Frame)> {
        if self.holds_all().is_none() {
            return Vec::new();
        }
        let ends = self.ends();
        let new =
            |(m, g): &(MemberKey, Gap)| ends.word(m, g.begun).is_some() && !self.old.gone.contains_key(&(*m, g.begun));
        let new: Vec<((MemberKey, Frame), Frame)> = ends.iter().filter(new).map(|(m, g)| ((m, g.begun), f)).collect();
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
        let has =
            |((m, begun), f): &(&(MemberKey, Frame), &Frame)| **f < at && ends.has_word(&who, m, (*begun, had(m)));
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
        let all = self.is_all_right_as_of();
        if self.old.rows.values().any(|r| r.0 <= all) {
            Arc::make_mut(&mut self.old.rows).retain(|_, r| r.0 > all);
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
            was.old.certain = Arc::default();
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
