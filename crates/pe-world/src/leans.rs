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
    /// The last frame at which it went by one.
    at: Frame,
    /// Where they lie, each with who was there at any of those frames.
    places: BTreeMap<CellKey, BTreeSet<MemberKey>>,
}

impl LeansOn {
    pub fn join(&mut self, other: &LeansOn) {
        self.at = self.at.max(other.at);
        for (c, who) in &other.places {
            self.places.entry(*c).or_default().extend(who);
        }
    }

    pub fn last(&self) -> Frame {
        self.at
    }

    pub fn is_nothing(&self) -> bool {
        self.places.is_empty()
    }

    /// Whether whatever ends `other` ends this one too.
    pub fn is_within(&self, other: &LeansOn) -> bool {
        self.at <= other.at && self.places.iter().all(|(c, who)| other.places.get(c).is_some_and(|w| who.is_subset(w)))
    }
}

/// By thing. All of them are in [`Open::things`].
pub(crate) type Leans = Arc<BTreeMap<ObjectId, LeansOn>>;

impl World {
    /// What goes by these copies in the step of `at` leans on.
    pub fn goes_by(&self, copies: impl IntoIterator<Item = ObjectId>, at: Frame) -> LeansOn {
        let (places, there) = (self.places(), self.presences());
        let cells: BTreeSet<CellKey> = copies.into_iter().filter_map(|x| places.cell(x)).collect();
        let who = |c: CellKey| (c, there.in_cell(&c).map(|(m, _)| m).collect());
        LeansOn { at, places: cells.into_iter().map(who).collect() }
    }

    /// The things that are a guess for that alone.
    pub fn leaning(&self) -> impl Iterator<Item = ObjectId> + '_ {
        self.old.leans.keys().copied()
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
        if there.ranges().all(|(m, _)| m == me) {
            return true;
        }
        let said = |m: &&MemberKey| self.has_word_of(m) >= Some(on.at);
        on.places.iter().all(|(c, who)| {
            let as_of = self.as_of(c).unwrap_or(self.is_all_right_as_of());
            let mut others = who.iter().filter(|m| *m != me).peekable();
            // One that isn't old any more has come as it was when the last of the others left.
            !self.is_old(c) || as_of >= on.at || others.peek().is_some() && others.all(|m| said(&m))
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
        LeansOn { at: Frame(at), places: [(cell(x), who.iter().map(|n| k(*n)).collect())].into() }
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
