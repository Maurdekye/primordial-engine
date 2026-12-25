//! (Regions: every player holds the whole domain) What is a guess only because it went by a copy: a box that came against
//! something of which this machine only has how it was. Others may know better, so it is a guess. But nothing may be missing for good: once everybody who was
//! where the copy lies has said how it was then, nobody can add anything, and the guess ends.
//!
//! - **It ends when** each of those places is right by now ([`World::is_old`]) or was as of the last time it was gone by, or everybody who was there has given their word up to then
//!   ([`World::is_all_said`]). Whoever has the box for certain says so before that ([`pe_seams::Tells::tell_guessed`]).
//! - **How it ends** is for whoever steps the world: with several who have it as a guess one's counts, and everybody works out the same whose
//!   ([`pe_seams::tie::whose`]).
//! - **It is passed on** like any guess, to whatever touches it, and to what an edit makes that reads it. Something that is a guess for another reason too stays one.
//!
//! - **What scripts do** is one for that too, if they read nothing that is a guess for another reason ([`Since`]).
//! - **One that goes by a copy in every step** never ends as of now, for what is said of the others is always a few steps old. It ends as of an earlier frame
//!   ([`World::are_settled_up_to`]), and is one from there on by what it went by since.
//!
//! None of it is state, as little as [`crate::open`] is.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use pe_core::coords::CellKey;
use pe_core::{Frame, MemberKey, ObjectId};

use crate::open::Open;
use crate::world::World;

/// The copies that a guess went by.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LeansOn {
    /// Where they lie.
    places: BTreeMap<CellKey, Leant>,
}

/// One of these places.
#[derive(Clone, Debug, Default, PartialEq)]
struct Leant {
    /// The last frame at which something went by it.
    last: Frame,
    /// Who was there at any of those frames.
    who: BTreeSet<MemberKey>,
}

impl LeansOn {
    pub fn join(&mut self, other: &LeansOn) {
        for (c, theirs) in &other.places {
            let ours = self.places.entry(*c).or_default();
            ours.last = ours.last.max(theirs.last);
            ours.who.extend(&theirs.who);
        }
    }

    /// The last frame at which it went by one.
    pub fn last(&self) -> Frame {
        self.places.values().map(|p| p.last).max().unwrap_or_default()
    }

    pub fn is_nothing(&self) -> bool {
        self.places.is_empty()
    }

    /// Whether whatever ends `other` ends this one too.
    pub fn is_within(&self, other: &LeansOn) -> bool {
        self.last() <= other.last()
            && self.places.iter().all(|(c, p)| other.places.get(c).is_some_and(|o| p.who.is_subset(&o.who)))
    }

    /// Without the places that nothing went by in a step of `at` or later, if `said` has them, and `but` hasn't.
    fn since(&self, at: Frame, said: &LeansOn, but: &LeansOn) -> LeansOn {
        let is_over = |c: &CellKey, p: &Leant| {
            p.last < at
                && !but.places.contains_key(c)
                && said.places.get(c).is_some_and(|s| p.last <= s.last && p.who.is_subset(&s.who))
        };
        let left = self.places.iter().filter(|(c, p)| !is_over(c, p));
        LeansOn { places: left.map(|(c, p)| (*c, p.clone())).collect() }
    }
}

/// Why a script's results are a guess, if it is for nothing else than these.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Since {
    /// Things that are old, or a guess themselves, by now or since the stage.
    pub things: BTreeSet<ObjectId>,
    /// Places that are old, where it looked.
    pub places: BTreeSet<CellKey>,
}

/// By thing. All of them are in [`Open::things`].
pub(crate) type Leans = Arc<BTreeMap<ObjectId, LeansOn>>;

impl World {
    /// What goes by these copies in the step of `at` leans on.
    pub fn goes_by(&self, copies: impl IntoIterator<Item = ObjectId>, at: Frame) -> LeansOn {
        let places = self.places();
        self.goes_by_places(copies.into_iter().filter_map(|x| places.cell(x)).collect(), at)
    }

    /// The same for whatever goes by these places as they are here.
    pub(crate) fn goes_by_places(&self, cells: BTreeSet<CellKey>, at: Frame) -> LeansOn {
        let there = self.presences();
        // Also whoever isn't there any more and still owes a word on it, if nobody hears from them: else it would seem that all have had their say.
        let who = |c: &CellKey| there.in_cell(c).map(|(m, _)| m).chain(self.unheard_of(c)).collect();
        LeansOn { places: cells.into_iter().map(|c| (c, Leant { last: at, who: who(&c) })).collect() }
    }

    /// The things that are a guess for that alone.
    pub fn leaning(&self) -> impl Iterator<Item = ObjectId> + '_ {
        self.old.leans.keys().copied()
    }

    /// All of them as they are now.
    pub(crate) fn leaning_by(&self) -> Leans {
        Arc::clone(&self.old.leans)
    }

    pub fn leans(&self, x: ObjectId) -> Option<&LeansOn> {
        self.old.leans.get(&x)
    }

    /// [`Self::mark_open`], for things that are a guess because they went by copies. One that is a guess for another reason stays that.
    pub fn mark_leaning(&mut self, ids: BTreeSet<ObjectId>, since: Frame, on: &LeansOn) {
        let was = (Arc::clone(&self.open), Arc::clone(&self.old.leans));
        self.mark_open(ids.iter().copied(), since);
        self.lean((&was.0, &was.1), ids, on);
    }

    /// Those of `ids` that are a guess by now, and before that were none, or one that leaned, lean on this too. `was`: how it was before they were marked.
    pub(crate) fn lean(
        &mut self,
        (open, leans): (&Open, &BTreeMap<ObjectId, LeansOn>),
        ids: BTreeSet<ObjectId>,
        on: &LeansOn,
    ) {
        if on.is_nothing() {
            return;
        }
        let may =
            |x: &ObjectId| self.open.things.contains_key(x) && (leans.contains_key(x) || !open.things.contains_key(x));
        let ids: Vec<ObjectId> = ids.into_iter().filter(may).collect();
        if ids.is_empty() {
            return;
        }
        let all = Arc::make_mut(&mut self.old.leans);
        for x in ids {
            let mut now = leans.get(&x).cloned().unwrap_or_default();
            now.join(on);
            all.insert(x, now);
        }
    }

    /// What the results of a stage lean on that are a guess since then, by what each of them is one for. Not in it is what is one for another reason, or goes by
    /// something that is. `new`: all that is a guess since the stage. This is the world before they are marked.
    pub(crate) fn scripts_lean(
        &self,
        new: &BTreeSet<ObjectId>,
        by: &BTreeMap<ObjectId, Since>,
        at: Frame,
    ) -> BTreeMap<ObjectId, LeansOn> {
        let mut out: BTreeMap<ObjectId, LeansOn> = BTreeMap::new();
        // Of one that is old, what it goes by; of one that is a guess, what that leans on.
        let of = |x: &ObjectId| -> Option<LeansOn> {
            let mut on = match self.open.things.contains_key(x) {
                true => self.old.leans.get(x)?.clone(),
                false => LeansOn::default(),
            };
            if self.is_old_thing(*x) {
                on.join(&self.goes_by([*x], at));
            }
            Some(on)
        };
        for (x, since) in by {
            let mut on = self.goes_by_places(since.places.clone(), at);
            let known = since.things.iter().all(|t| match of(t) {
                Some(o) if !o.is_nothing() => {
                    on.join(&o);
                    true
                }
                // Itself a guess only since this stage: that is looked at below.
                Some(_) => new.contains(t),
                None => false,
            });
            if known {
                out.insert(*x, on);
            }
        }
        // One that goes by another of the same stage leans on what that one does, or is a guess for another reason too.
        loop {
            let of_stage = |x: &ObjectId| by.get(x).into_iter().flat_map(|s| &s.things).filter(|t| new.contains(t));
            let bad: Vec<ObjectId> =
                out.keys().filter(|x| of_stage(x).any(|t| !out.contains_key(t))).copied().collect();
            if !bad.is_empty() {
                bad.iter().for_each(|x| _ = out.remove(x));
                continue;
            }
            let mut more: Vec<(ObjectId, LeansOn)> = Vec::new();
            for (x, on) in &out {
                let mut all = on.clone();
                of_stage(x).for_each(|t| all.join(&out[t]));
                if all != *on {
                    more.push((*x, all));
                }
            }
            if more.is_empty() {
                out.retain(|_, on| !on.is_nothing());
                return out;
            }
            out.extend(more);
        }
    }

    /// These are a guess for another reason too, or none any more.
    pub(crate) fn forget_leans(&mut self, ids: &[ObjectId]) {
        if ids.iter().any(|x| self.old.leans.contains_key(x)) {
            let all = Arc::make_mut(&mut self.old.leans);
            ids.iter().for_each(|x| _ = all.remove(x));
        }
    }

    /// As of `at` it is agreed whose version counts of these, each of which leaned on that then, and everybody who could know better had their say up to there. So
    /// they are a guess only by what they went by since, and none if there is nothing of that. The same goes for whatever became one since then by touching or
    /// reading them. `others`: what else was a guess at the start of `at`, each with what it leaned on, if that was all. What went by the same as one of these is no surer
    /// for it.
    pub fn are_settled_up_to(
        &mut self,
        at: Frame,
        these: &BTreeMap<ObjectId, LeansOn>,
        others: &BTreeMap<ObjectId, LeansOn>,
    ) {
        let (mut said, mut but) = (LeansOn::default(), LeansOn::default());
        these.values().for_each(|on| said.join(on));
        others.values().for_each(|on| but.join(on));
        let nothing = LeansOn::default();
        let left = |(x, on): (&ObjectId, &LeansOn)| {
            let now = match (these.get(x), others.contains_key(x)) {
                // Also if it went by all of that again: it was right up to there.
                (Some(was), _) => return Some((*x, on.since(at, was, &nothing))),
                (None, true) => return None,
                (None, false) => on.since(at, &said, &but),
            };
            (now != *on).then_some((*x, now))
        };
        let left: Vec<(ObjectId, LeansOn)> = self.old.leans.iter().filter_map(left).collect();
        if left.is_empty() {
            return;
        }
        let (over, on): (Vec<_>, Vec<_>) = left.into_iter().partition(|(_, on)| on.is_nothing());
        self.are_certain(over.into_iter().map(|(x, _)| x));
        if !on.is_empty() {
            let open = Arc::make_mut(&mut self.open);
            for (x, _) in &on {
                open.things.entry(*x).and_modify(|since| *since = at.max(*since));
            }
            Arc::make_mut(&mut self.old.leans).extend(on);
        }
        self.follow_open();
    }

    /// What of `ids` is a guess in this state and leans on nothing else than copies, with that; and all the other guesses.
    pub fn leans_of(&self, ids: &BTreeSet<ObjectId>) -> (BTreeMap<ObjectId, LeansOn>, BTreeMap<ObjectId, LeansOn>) {
        self.old.leans.iter().map(|(x, on)| (*x, on.clone())).partition(|(x, _)| ids.contains(x))
    }

    /// What all these guesses lean on, if none of them is one for another reason.
    pub(crate) fn all_lean_on<'a>(&self, guesses: impl IntoIterator<Item = &'a ObjectId>) -> Option<LeansOn> {
        let mut out = LeansOn::default();
        for x in guesses {
            out.join(self.old.leans.get(x)?);
        }
        Some(out)
    }

    /// Whether everybody who could know better has had their say, by what this world has of them. `me`: its own player. With nobody else in the domain there is
    /// nobody to wait for.
    pub fn is_all_said(&self, on: &LeansOn, me: &MemberKey) -> bool {
        let there = self.presences();
        if there.ranges().all(|(m, _)| m == me) {
            return true;
        }
        let at = on.last();
        let said = |m: &&MemberKey| self.has_word_of(m) >= Some(at);
        on.places.iter().all(|(c, p)| {
            let mut others = p.who.iter().filter(|m| *m != me).peekable();
            // One that isn't old any more has come as it was when the last of the others left.
            !self.is_old(c) || self.right_up_to(c) >= at || others.peek().is_some() && others.all(|m| said(&m))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::here::{CellState, Here, Known};
    use crate::stage_part::Others;
    use crate::{BlobStore, GENESIS, perm};
    use pe_core::coords::{Offset, Pos};
    use pe_seams::presence::{Centres, ORDINARY, Reach};

    fn k(n: u8) -> MemberKey {
        MemberKey([n; 32])
    }

    fn cell(x: i128) -> CellKey {
        CellKey { level: 0, c: [x, 0, 0] }
    }

    fn on(at: u64, x: i128, who: &[u8]) -> LeansOn {
        let who = who.iter().map(|n| k(*n)).collect();
        LeansOn { places: [(cell(x), Leant { last: Frame(at), who })].into() }
    }

    fn all(of: &[&LeansOn]) -> LeansOn {
        let mut out = LeansOn::default();
        of.iter().for_each(|on| out.join(on));
        out
    }

    /// Everything is old.
    struct AllOld;

    impl Others for AllOld {
        fn thing(&self, _: ObjectId) -> bool {
            true
        }
        fn runs_elsewhere(&self, _: ObjectId) -> bool {
            true
        }
        fn followed_since(&self, _: ObjectId, _: Frame) -> bool {
            false
        }
        fn place(&self, _: &CellKey) -> bool {
            true
        }
        fn around(&self, _: Pos, _: f32) -> bool {
            true
        }
    }

    fn world() -> (World, [ObjectId; 3]) {
        let mut w = World::new(1, BlobStore::default());
        let ids = [1u128, 2, 3].map(ObjectId::from_u128);
        ids.iter().for_each(|x| w.create(*x, None, k(1), GENESIS).expect("made"));
        (w, ids)
    }

    /// One that is a guess for another reason stays one, whichever came first; one that leans twice leans on both. Red with the other reason forgotten.
    #[test]
    fn only_what_leans_and_nothing_else_leans() {
        let (mut w, [leans, before, after]) = world();
        w.mark_open([before], Frame(3));
        w.mark_leaning([leans, before, after].into(), Frame(5), &on(5, 1, &[2]));
        assert_eq!(w.leaning().collect::<Vec<_>>(), [leans, after]);
        w.mark_open([after], Frame(7));
        w.mark_leaning([leans, after].into(), Frame(9), &on(9, 2, &[3]));
        assert_eq!(w.leaning().collect::<Vec<_>>(), [leans]);
        assert_eq!(w.open().things[&leans], Frame(5), "it is a guess since the first");
        let both = w.leans(leans).expect("it leans").clone();
        assert!(on(5, 1, &[2]).is_within(&both) && on(9, 2, &[]).is_within(&both));
        assert!(
            !both.is_within(&on(9, 2, &[3])) && !on(10, 1, &[2]).is_within(&both) && !on(5, 1, &[4]).is_within(&both)
        );
        w.are_certain([leans]);
        assert!(w.leaning().next().is_none());
        // What reads both a leaning one and another guess is no better than that one.
        w.mark_leaning([leans].into(), Frame(9), &on(9, 2, &[3]));
        assert!(w.all_lean_on(&[leans]).is_some() && w.all_lean_on(&[leans, before]).is_none());
    }

    /// (Piece 4g; @engine-architect, @pushout-eng) At frame 10 it is agreed how `looks` was, a door whose script looks at a place in every step. From there on it leans only on what
    /// it saw since. `stopped` saw nothing since, and `touched` only came against `looks` as it was: both are certain. `with_other` came against `other` as well, which is a
    /// guess that nothing was agreed of. Red with all that leaned ended, with none of what touched it, and with `other`'s forgotten.
    #[test]
    fn from_an_earlier_frame_on_it_leans_only_on_what_it_went_by_since() {
        let mut w = World::new(1, BlobStore::default());
        let ids = [1u128, 2, 3, 4, 5].map(ObjectId::from_u128);
        ids.iter().for_each(|x| w.create(*x, None, k(1), GENESIS).expect("made"));
        let [looks, stopped, touched, with_other, other] = ids;
        let (by_look, by_other) = (on(9, 1, &[2]), on(8, 2, &[3]));
        w.mark_leaning([looks, stopped].into(), Frame(5), &by_look);
        w.mark_leaning([other].into(), Frame(5), &by_other);
        let (these, others) = w.leans_of(&[looks, stopped].into());
        assert_eq!((these.len(), others.keys().copied().collect::<Vec<_>>()), (2, vec![other]));
        // Two steps later.
        let later = on(12, 3, &[2]);
        w.mark_leaning([looks].into(), Frame(12), &later);
        w.mark_leaning([touched].into(), Frame(12), &by_look);
        w.mark_leaning([with_other].into(), Frame(12), &all(&[&by_look, &by_other]));
        w.are_settled_up_to(Frame(10), &these, &others);
        assert_eq!(w.leaning().collect::<Vec<_>>(), [looks, with_other, other]);
        assert!([stopped, touched].iter().all(|x| !w.open().things.contains_key(x)));
        assert_eq!((w.leans(looks), w.leans(with_other)), (Some(&later), Some(&by_other)));
        assert_eq!((w.open().things[&looks], w.open().things[&other]), (Frame(10), Frame(5)), "right up to there");
        // The same place again, since then: that is still to come.
        let again = on(11, 1, &[2]);
        w.mark_leaning([looks].into(), Frame(11), &again);
        w.are_settled_up_to(Frame(10), &these, &others);
        assert_eq!(w.leans(looks), Some(&all(&[&later, &again])));
        assert_eq!(w.open().things[&looks], Frame(10));
    }

    /// (@pushout-eng, @chunks-reviewer) What a script did for something old, or for a guess that leans, leans on the same, also through another one of the same stage. Not what
    /// it did for a guess that is one for another reason, nor what goes by that in turn. What is old is wanted, and nobody looks for it as for something missing.
    /// Red with every guess of a stage taken for one that nothing ends, with the chain cut off, and with what is old looked for.
    #[test]
    fn what_scripts_did_for_something_old_leans_on_it() {
        let mut w = World::new(1, BlobStore::default());
        w.register_folders();
        let ids: Vec<ObjectId> = (1..=10).map(ObjectId::from_u128).collect();
        for (n, x) in ids.iter().enumerate() {
            w.create(*x, None, k(1), GENESIS).expect("made");
            let at = Pos::ORIGIN.checked_add(Offset([100.0 * n as f64, 5.0, 5.0])).expect("in range");
            w.insert(*x, pe_sim::Transform::at(at)).expect("placed");
        }
        let [old, leaning, other, by_old, by_leaning, by_chain, by_other, by_both, looked, goes] = ids[..] else {
            panic!()
        };
        w.set_others(Some(Arc::new(OneOld(old))));
        w.mark_open([other], Frame(3));
        w.mark_leaning([leaning].into(), Frame(5), &on(5, 1, &[2]));
        w.logic_stage(|s, _, _, _, _| s.destroy(goes).expect("it was there"));
        let since = |x: &[ObjectId]| Since { things: x.iter().copied().collect(), ..Since::default() };
        let open_by = [
            (by_old, since(&[old])),
            (by_leaning, since(&[leaning])),
            (by_chain, since(&[by_old])),
            (by_other, since(&[old, other])),
            (by_both, since(&[by_chain, by_other])),
            // It was deleted, as a guess.
            (goes, since(&[by_old])),
            (looked, Since { places: [cell(7)].into(), ..Since::default() }),
        ];
        let report = crate::script::LogicReport {
            open: open_by.iter().map(|(x, _)| *x).collect(),
            open_by: open_by.into(),
            removed: vec![goes],
            wants: [(by_old, old)].into(),
            ..Default::default()
        };
        w.after_logic(Frame(9), &report);
        assert_eq!(w.leaning().collect::<Vec<_>>(), [leaning, by_old, by_leaning, by_chain, looked, goes]);
        assert!([by_other, by_both].iter().all(|x| w.open().things.contains_key(x)));
        assert_eq!(w.leans(by_chain), w.leans(by_old));
        let lies = w.places().cell(old).expect("a cell");
        assert!(w.wants_newest().contains_key(&lies) && w.wants_newest().contains_key(&cell(7)));
        assert!(w.open().wants.is_empty(), "{:?}", w.open().wants);
    }

    struct OneOld(ObjectId);

    impl Others for OneOld {
        fn thing(&self, x: ObjectId) -> bool {
            x == self.0
        }
        fn runs_elsewhere(&self, x: ObjectId) -> bool {
            self.thing(x)
        }
        fn followed_since(&self, x: ObjectId, _: Frame) -> bool {
            !self.thing(x)
        }
        fn place(&self, _: &CellKey) -> bool {
            false
        }
        fn around(&self, _: Pos, _: f32) -> bool {
            false
        }
    }

    /// Everybody who was there has to have said how it was at the last touch, or the place has come as of then. Red with only one of them asked, and with an
    /// earlier word taken.
    #[test]
    fn it_ends_once_all_who_were_there_have_said_how_it_was() {
        let (mut w, _) = world();
        let on = on(40, 1, &[1, 2, 3]);
        assert!(w.is_all_said(&on, &k(1)), "there is nobody else");
        w.set_others(Some(Arc::new(AllOld)));
        w.present.at.set_reach(Reach::NEAR, [], Frame(0));
        for n in [1, 2, 3] {
            w.set_member(k(n), perm::EDIT);
            let at = Pos::ORIGIN.checked_add(Offset([100.0 * f64::from(n), 0.0, 0.0])).expect("in range");
            w.present_input(Frame(0), k(n), Centres::of(at, ORDINARY).expect("cells"), true).expect("there");
        }
        assert!(!w.is_all_said(&on, &k(1)));
        w.word_is_in(k(2), Frame(60), &k(1));
        assert!(!w.is_all_said(&on, &k(1)), "one has yet to");
        w.word_is_in(k(3), Frame(39), &k(1));
        assert!(!w.is_all_said(&on, &k(1)), "from before it");
        let mut came = w.clone();
        w.word_is_in(k(3), Frame(40), &k(1));
        assert!(w.is_all_said(&on, &k(1)));
        // Or that place alone.
        let mut here = Here::only_from(pe_core::coords::MAX_LEVEL + 1);
        here.set(cell(1), Known { state: CellState::Whole { since: Frame(40) }, within: false });
        came.set_here(here);
        assert!(came.is_all_said(&on, &k(1)));
        let mut right = came.clone();
        right.set_others(None);
        assert!(right.is_all_said(&self::on(41, 1, &[2, 3]), &k(1)), "it isn't old any more");
        assert!(!came.is_all_said(&self::on(41, 1, &[2, 3]), &k(1)));
    }
}
