//! (Regions: every player holds the whole domain) What is a guess only because it went by a copy: a box that came against
//! something of which this machine only has how it was. Others may know better, so it is a guess. But nothing may be missing for good: once everybody who was
//! where the copy lies has said how it was then, nobody can add anything, and the guess ends.
//!
//! - **It ends when** each of those places is right by now ([`World::is_old`]) or was as of the last time it was gone by, or everybody who was there has given their word up to then
//!   ([`World::is_all_said`]). Whoever has the box for certain says so before that ([`pe_seams::Tells::tell_guessed`]).
//! - **How it ends** is for whoever steps the world: with several who have it as a guess one's counts, and everybody works out the same whose
//!   ([`pe_seams::tie::whose`]).
//! - **A place on its way** ([`CellState::Coming`]) is empty until it is here, whatever anybody has said of the rest: what goes by it leans until then
//!   ([`World::lean_on_what_comes`]). A guess for a missing place ([`Open::away`]) ends with that place alone, and where everything is here none is missing.
//! - **It is passed on** like any guess, to whatever touches it, and to what an edit makes that reads it. Something that is a guess for another reason too stays one.
//!
//! - **What leans on nothing and is a guess all the same** may end too, once nobody can say anything better ([`World::may_end_alone`]): it touched something that had just come in, or an edit changed it
//!   when it was too late to step that again. Nobody else has it for real, and whoever has only a copy of it says nothing.
//! - **What scripts do** is one for that too, if they read nothing that is a guess for another reason ([`Since`]).
//!
//! None of it is state, as little as [`crate::open`] is.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use pe_core::coords::CellKey;
use pe_core::{Frame, MemberKey, ObjectId};

use crate::here::CellState;
use crate::open::Open;
use crate::world::World;

/// The copies that a guess went by.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LeansOn {
    /// The last frame at which it went by one.
    at: Frame,
    /// Where they lie, each with who was there at any of those frames. After a return that may be ten thousand for each of the things that moved, and every one of those is marked
    /// anew with each step: they share one list ([`Self::join`]).
    places: Arc<LeanedOn>,
}

type LeanedOn = BTreeMap<CellKey, BTreeSet<MemberKey>>;

impl LeansOn {
    /// What has to be known of these places up to `at`, each with who was there.
    pub fn of(at: Frame, places: BTreeMap<CellKey, BTreeSet<MemberKey>>) -> LeansOn {
        LeansOn { at, places: Arc::new(places) }
    }

    /// If one of the two lists has all that is in the other one, both have that one from here on, so what touches ends up with the same one.
    pub fn join(&mut self, other: &LeansOn) {
        self.at = self.at.max(other.at);
        if self.goes_by_the_same(other) || other.is_nothing() {
            return;
        }
        let has_all = |a: &LeanedOn, of: &LeanedOn| {
            of.len() <= a.len() && of.iter().all(|(c, who)| a.get(c).is_some_and(|w| who.is_subset(w)))
        };
        if has_all(&other.places, &self.places) {
            self.places = Arc::clone(&other.places);
        } else if !has_all(&self.places, &other.places) {
            let places = Arc::make_mut(&mut self.places);
            for (c, who) in &*other.places {
                places.entry(*c).or_default().extend(who);
            }
        }
    }

    /// Whether both have one list of places. Two that say the same in lists of their own don't.
    pub fn goes_by_the_same(&self, other: &LeansOn) -> bool {
        Arc::ptr_eq(&self.places, &other.places)
    }

    /// The same, each with who was there.
    pub(crate) fn who(&self) -> impl Iterator<Item = (&CellKey, &BTreeSet<MemberKey>)> {
        self.places.iter()
    }

    pub fn last(&self) -> Frame {
        self.at
    }

    pub fn is_nothing(&self) -> bool {
        self.places.is_empty()
    }

    /// Where those copies lie.
    pub(crate) fn places(&self) -> impl Iterator<Item = &CellKey> {
        self.places.keys()
    }

    /// Whether whatever ends `other` ends this one too.
    pub fn is_within(&self, other: &LeansOn) -> bool {
        let has = |(c, who): (&CellKey, &BTreeSet<MemberKey>)| other.places.get(c).is_some_and(|w| who.is_subset(w));
        self.at <= other.at && (self.goes_by_the_same(other) || self.places.iter().all(has))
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
    pub fn goes_by_places(&self, cells: BTreeSet<CellKey>, at: Frame) -> LeansOn {
        let there = self.presences();
        // Also whoever isn't there any more and still owes a word on it, if nobody hears from them: else it would seem that all have had their say.
        let who = |c: CellKey| (c, there.in_cell(&c).map(|(m, _)| m).chain(self.unheard_of(&c)).collect());
        LeansOn::of(at, cells.into_iter().map(who).collect())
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

    /// Since when `x` is a guess, if it is one that went by no copy and that may end where it is here: where everybody holds the whole domain, and this machine works it out. Not (@chunks-reviewer)
    /// - what waits for somebody silent, or is only still kept: they or their end say how it is;
    /// - what is only a copy here: whoever is near it says so.
    ///
    /// Whether somebody else's version of it counts is another question ([`pe_seams::Stating::newest_copies`]).
    pub fn may_end_alone(&self, x: ObjectId) -> Option<Frame> {
        let since = *self.open.things.get(&x)?;
        let waits = self.old.leans.contains_key(&x) || self.open.silent.contains(&x);
        let here = self.holds_all().is_some() && self.store.exists(x);
        (here && !waits && !self.is_only_copy(x)).then_some(since)
    }

    /// Something was done to these that came too late to be stepped again. They are a guess for that.
    pub fn were_changed_late(&mut self, ids: impl IntoIterator<Item = ObjectId>) {
        let ids: Vec<ObjectId> = ids.into_iter().filter(|x| self.open.things.contains_key(x)).collect();
        if !ids.is_empty() {
            Arc::make_mut(&mut self.old.late).extend(ids);
        }
    }

    /// [`Self::mark_open`], for things that are a guess because they went by copies. One that is a guess for another reason stays that.
    pub fn mark_leaning(&mut self, ids: BTreeSet<ObjectId>, since: Frame, on: &LeansOn) {
        let was = (Arc::clone(&self.open), Arc::clone(&self.old.leans));
        self.mark_open(ids.iter().copied(), since);
        self.lean((&was.0, &was.1), ids, on);
    }

    /// These are a guess since `since` for what may still come here: where they lie, and what is on its way.
    pub(crate) fn lean_on_what_comes(&mut self, ids: BTreeSet<ObjectId>, since: Frame) {
        if ids.is_empty() {
            return;
        }
        let places = self.places();
        let mut on: BTreeSet<CellKey> = ids.iter().filter_map(|x| places.cell(*x)).collect();
        let old: Vec<CellKey> = on.iter().filter(|c| self.is_old(c)).copied().collect();
        self.want_newest_in(old, since);
        self.want_what_comes(since);
        on.extend(self.here().coming().iter());
        let on = self.goes_by_places(on, since);
        // One that leans on nothing would be a guess for good.
        if on.is_nothing() {
            return;
        }
        // Those that came as a guess for a missing place alone.
        let away: Vec<ObjectId> = ids.iter().filter(|x| self.open.away.contains(x)).copied().collect();
        self.mark_leaning(ids, since, &on);
        if !away.is_empty() {
            Arc::make_mut(&mut self.old.leans).extend(away.into_iter().map(|x| (x, on.clone())));
        }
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
        // Most of them had one list, and have one again.
        let mut last: Option<(LeansOn, LeansOn)> = None;
        for x in ids {
            let had = leans.get(&x).cloned().unwrap_or_default();
            let mut now = match last.take() {
                Some((was, now)) if was.goes_by_the_same(&had) => LeansOn { at: had.at.max(on.at), ..now },
                _ => had.clone(),
            };
            now.join(on);
            last = Some((had, now.clone()));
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
            // Whoever looks around itself finds itself, and is a guess for that in every step for as long as it is one. That is no news: it would lean on the newest step for good, and never end.
            let mut on = match since.places.is_empty() {
                true => LeansOn::default(),
                false => self.goes_by_places(since.places.clone(), at),
            };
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
        there.ranges().all(|(m, _)| m == me) || on.places.iter().all(|(c, who)| self.is_said_in(on, me, c, who))
    }

    fn is_said_in(&self, on: &LeansOn, me: &MemberKey, c: &CellKey, who: &BTreeSet<MemberKey>) -> bool {
        let said = |m: &&MemberKey| self.has_word_of(m) >= Some(on.at);
        let as_of = self.as_of(c).unwrap_or(self.is_all_right_as_of());
        let mut others = who.iter().filter(|m| *m != me).peekable();
        let comes = self.here().known(c).is_some_and(|k| k.state == CellState::Coming);
        // One that isn't old any more has come as it was when the last of the others left.
        !comes && (!self.is_old(c) || as_of >= on.at || others.peek().is_some() && others.all(|m| said(&m)))
    }

    /// Why not all is said ([`Self::is_all_said`]): the places of which something is still to be said, each with those whose word is missing. Without anybody it's the place itself that is on its way
    /// or old. For the log.
    pub fn is_unsaid(&self, on: &LeansOn, me: &MemberKey) -> Vec<(CellKey, Vec<MemberKey>)> {
        if self.is_all_said(on, me) {
            return Vec::new();
        }
        let missing = |m: &&MemberKey| *m != me && self.has_word_of(m) < Some(on.at);
        let left = on.places.iter().filter(|(c, who)| !self.is_said_in(on, me, c, who));
        left.map(|(c, who)| (*c, who.iter().filter(missing).copied().collect())).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::here::{Here, Known};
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
        LeansOn::of(Frame(at), [(cell(x), who.iter().map(|n| k(*n)).collect())].into())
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

    /// What somebody tells for certain is read into an empty part of the world of whoever hears it, which still has their reasons. Once it has come in, the mark is gone and
    /// the reason with it (@chunks-reviewer). Red with every reason taken over: then the next step made it a guess again for the old one, however often it was told.
    #[test]
    fn what_is_told_for_certain_brings_no_reason_of_whoever_hears_it() {
        let (theirs, [x, ..]) = world();
        let mut w = theirs.clone();
        w.mark_leaning([x].into(), Frame(5), &on(5, 1, &[2]));
        let (records, blobs) = theirs.records_of([x]);
        let records: Vec<&[u8]> = records.iter().map(|r| &r[..]).collect();
        let blobs: Vec<&[u8]> = blobs.iter().map(|b| &b[..]).collect();
        let told = w.from_records(Frame(0), &records, &blobs).expect("sound");
        assert!(told.open().is_empty(), "it is told for certain");
        w.put_in(&told, &[x].into()).expect("the same registry");
        assert!(w.open().things.is_empty() && w.leaning().next().is_none(), "{:?}", w.leans(x));
    }

    /// A world that takes over the marks of another one takes over what they lean on as well: a place that woke had things in it that leaned and were no guess any
    /// more, and the next step made one of them again, with all that they touched. Red with the marks alone.
    #[test]
    fn whoever_takes_over_the_marks_takes_over_what_they_lean_on() {
        let (mut w, [here, there, _]) = world();
        let mut other = w.clone();
        w.mark_leaning([here].into(), Frame(5), &on(5, 1, &[2]));
        other.mark_leaning([there].into(), Frame(7), &on(7, 2, &[3]));
        w.guesses_of(&other);
        assert_eq!(w.leaning().collect::<Vec<_>>(), [there]);
        assert!(w.leaning().eq(w.open().things.keys().copied()) && w.leans(there) == other.leans(there));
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

    /// A door that looks around itself in every step finds itself. Once it was a guess for something old nearby, that is all it goes on being one for: up to the step in which it last went by it.
    /// So too two of them that find each other. Red with what goes by no place leaning on the step it was looked at in: then it never ends (the games at a door).
    #[test]
    fn what_finds_only_itself_leans_on_nothing_new() {
        let (mut w, [door, other, _]) = world();
        w.register_folders();
        let mut steps = |f: u64, places: &[i128]| {
            w.logic_stage(|_, _, _, _, _| ());
            let places: BTreeSet<CellKey> = places.iter().map(|x| cell(*x)).collect();
            let since = |places| Since { things: [door, other].into(), places };
            let report = crate::script::LogicReport {
                open: [door, other].into(),
                open_by: [(door, since(places)), (other, since(BTreeSet::new()))].into(),
                ..Default::default()
            };
            w.after_logic(Frame(f), &report);
            [door, other].map(|x| w.leans(x).map(LeansOn::last))
        };
        assert_eq!(steps(5, &[7]), [Some(Frame(5)); 2]);
        assert_eq!(steps(6, &[7]), [Some(Frame(6)); 2], "it went by it again");
        for f in 7..20 {
            assert_eq!(steps(f, &[]), [Some(Frame(6)); 2], "step {f}");
        }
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

    /// Where the whole domain is here, what is a guess for a place that isn't here ends with that place. No word on the rest is enough: nobody names what didn't change, and here it
    /// is empty (@chunks-reviewer). Without the whole domain it waits for the place, as before. What was a guess before stays that. Red with today's `mark_away`, for which
    /// nothing is ever missing there and so nothing ever comes, and with a place on its way taken for right.
    #[test]
    fn a_guess_for_a_missing_place_ends_where_everything_is_here() {
        let near = |w: &mut World, n: u8| {
            w.set_member(k(n), perm::EDIT);
            let at = Pos::ORIGIN.checked_add(Offset([100.0 * f64::from(n), 0.0, 0.0])).expect("in range");
            w.present_input(Frame(0), k(n), Centres::of(at, ORDINARY).expect("cells"), true).expect("there");
        };
        let (mut w, [x, before, other]) = world();
        for (n, x) in [x, before, other].into_iter().enumerate() {
            let at = Pos::ORIGIN.checked_add(Offset([5.0 + n as f64, 5.0, 5.0])).expect("in range");
            w.insert(x, pe_sim::Transform::at(at)).expect("placed");
        }
        let mut here = Here::only_from(pe_core::coords::MAX_LEVEL + 1);
        here.set(cell(1), Known { state: CellState::Coming, within: false });
        w.set_here(here);
        w.present.at.set_reach(Reach::NEAR, [], Frame(0));
        [1, 2].into_iter().for_each(|n| near(&mut w, n));
        w.mark_open([before], Frame(3));
        let mut part = w.clone();
        part.mark_away([x, before], Frame(40));
        assert!(part.open().away.contains(&x) && part.leans(x).is_none(), "it lacks places");

        w.hold_all(Frame(0));
        w.mark_away([x, before], Frame(40));
        assert!(w.open().away.is_empty() && w.open().things.len() == 2);
        assert!(w.leans(before).is_none(), "a guess for another reason");
        let on = w.leans(x).expect("it leans").clone();
        assert_eq!(on.last(), Frame(40));
        assert_eq!(w.wants_newest().get(&cell(1)), Some(&Frame(40)));
        // Nothing is old but what is on its way.
        w.set_others(Some(Arc::new(OneOld(ObjectId::from_u128(99)))));
        assert!(!w.is_old(&cell(1)) && !w.is_all_said(&on, &k(1)), "it hasn't come");
        w.want_what_comes(Frame(50));
        assert_eq!(w.wants_newest().get(&cell(1)), Some(&Frame(40)), "the first wish stays");

        let mut came = w.clone();
        let mut here = came.here().clone();
        here.set(cell(1), Known { state: CellState::Whole { since: Frame(40) }, within: false });
        came.set_here(here);
        assert!(came.is_all_said(&on, &k(1)));

        // Everybody has had their say up to later than that. It hasn't come for that, and stays wanted.
        w.all_right_as_of(Frame(60));
        [1, 2].into_iter().for_each(|n| w.word_is_in(k(n), Frame(60), &k(1)));
        w.set_others(Some(Arc::new(OneOld(ObjectId::from_u128(99)))));
        assert!(!w.is_all_said(&on, &k(1)) && w.wants_newest().contains_key(&cell(1)));
        assert_eq!(*w.here().coming(), [cell(1)]);

        // One that came as such a guess leans from then on too.
        part.hold_all(Frame(0));
        part.mark_away([x], Frame(41));
        assert!(part.open().away.is_empty() && part.leans(x).is_some());
    }

    /// (Case 40) After a return with ten thousand places on their way all that moved leans on all of them, and is marked anew with each step. They have one list then, also once one of them
    /// has come against something else. Red with a list for each: the steps took 140 ms, and whoever came back never got up to the present.
    #[test]
    fn what_leans_on_all_that_comes_has_one_list() {
        let (mut w, things) = world();
        for (n, x) in things.into_iter().enumerate() {
            let at = Pos::ORIGIN.checked_add(Offset([5.0 + n as f64, 5.0, 5.0])).expect("in range");
            w.insert(x, pe_sim::Transform::at(at)).expect("placed");
        }
        let mut here = Here::only_from(pe_core::coords::MAX_LEVEL + 1);
        (0..10_000).for_each(|n| here.set(cell(n), Known { state: CellState::Coming, within: false }));
        w.set_here(here);
        w.hold_all(Frame(0));
        w.mark_away(things, Frame(40));
        let is_one = |w: &World| {
            let of = things.map(|x| w.leans(x).expect("it leans").clone());
            assert!(of.iter().all(|on| on.places().count() >= 10_000));
            of.iter().all(|on| on.goes_by_the_same(&of[0]))
        };
        assert!(is_one(&w));
        let first = w.leans(things[0]).expect("it leans").clone();
        // As each step does it.
        let step = |w: &mut World, f: u64, against: Option<LeansOn>| {
            let mut on = LeansOn::default();
            things.iter().for_each(|x| on.join(w.leans(*x).expect("it leans")));
            against.iter().for_each(|a| on.join(a));
            on.at = Frame(f);
            w.mark_leaning(things.into(), Frame(f), &on);
        };
        step(&mut w, 41, None);
        step(&mut w, 42, Some(on(42, 7, &[])));
        assert!(is_one(&w) && w.leans(things[0]).expect("it leans").goes_by_the_same(&first), "nothing new");
        step(&mut w, 43, Some(on(43, 7, &[2])));
        assert!(is_one(&w) && !w.leans(things[0]).expect("it leans").goes_by_the_same(&first));
        assert!(
            things.iter().all(|x| w.leans(*x).is_some_and(|l| on(43, 7, &[2]).is_within(l) && l.last() == Frame(43)))
        );
        // What leans on less keeps its own.
        let mut one = on(5, 1, &[2]);
        one.join(&on(4, 2, &[]));
        assert_eq!(one, LeansOn::of(Frame(5), [(cell(1), [k(2)].into()), (cell(2), BTreeSet::new())].into()));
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

    /// (@chunks-reviewer, @engine-architect) A guess that leans on a copy waits for somebody silent if they owe their word on it, and nobody else does who hasn't said that they don't know
    /// it. If nobody owes any, or something is still on its way there, it waits for nobody silent. The same for a place where only they are. Red with every such guess waited for.
    #[test]
    fn a_guess_waits_for_somebody_silent_if_only_they_owe_a_word() {
        use pe_seams::statement::{Guessed, Lack, Part};
        let (mut w, [x, gone, _]) = world();
        w.set_others(Some(Arc::new(AllOld)));
        w.present.at.set_reach(Reach::NEAR, [], Frame(0));
        w.hold_all(Frame(0));
        let at = |n: u8| Pos::ORIGIN.checked_add(Offset([1_000.0 * f64::from(n), 0.0, 0.0])).expect("in range");
        for n in [1, 2, 3] {
            w.set_member(k(n), perm::EDIT);
            w.present_input(Frame(0), k(n), Centres::of(at(n), ORDINARY).expect("cells"), true).expect("there");
        }
        w.mark_leaning([x].into(), Frame(40), &on(40, 1, &[1, 2, 3]));
        let waits = |w: &World, what: Guessed, unsure: &[u8], silent: &[u8]| {
            let of = |all: &[u8]| -> BTreeSet<MemberKey> { all.iter().map(|n| k(*n)).collect() };
            w.parts().expect("a part").waits_for_silent(what, &of(unsure), &of(silent))
        };
        let thing = Guessed::Thing(x);
        assert!(waits(&w, thing, &[1], &[2, 3]));
        assert!(!waits(&w, thing, &[1], &[2]), "the third one is heard, and may know it");
        assert!(waits(&w, thing, &[1, 3], &[2]), "they have said that they don't");
        assert!(!waits(&w, thing, &[1], &[]), "nobody is silent");
        w.word_is_in(k(3), Frame(60), &k(1));
        assert!(waits(&w, thing, &[1], &[2]), "that one has had their say");
        let mut said = w.clone();
        said.word_is_in(k(2), Frame(60), &k(1));
        assert!(!waits(&said, thing, &[1], &[2]), "it ends by itself");
        let mut comes = w.clone();
        let mut here = Here::only_from(pe_core::coords::MAX_LEVEL + 1);
        here.set(cell(1), Known { state: CellState::Coming, within: false });
        comes.set_here(here);
        assert!(!waits(&comes, thing, &[1], &[2]), "the place is on its way");
        w.mark_away([gone], Frame(40));
        assert!(!waits(&w, Guessed::Thing(gone), &[1], &[2]), "it isn't here at all");
        // A place, by who is there.
        let there = |n: u8, within| Guessed::Place(Lack { cell: at(n).cell(ORDINARY).expect("a place"), within });
        assert!(waits(&w, there(2, false), &[1], &[2]) && !waits(&w, there(3, false), &[1], &[2]));
        assert!(!waits(&w, there(1, false), &[1], &[2]), "nobody silent is there");
        assert!(!waits(&w, there(2, true), &[1], &[2]), "nothing in that cube is a guess");
    }
}
