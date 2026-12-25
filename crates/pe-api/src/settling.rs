//! When a change of this machine's settles in a world of cells (api.md 5.3.2b; regions, step 4a). Everybody has a part of such
//! a world, and each cell settles for itself: somebody silent holds up the places they may have changed, and no others. So a
//! change is settled once every cell it acted in is settled past it.
//!
//! The game's own settled frame goes on meaning that everybody's actions up to there are here, and a silent player stops that
//! one. It isn't asked for here. In a world that everybody has whole it decides alone, as it always did.
//!
//! pe-app keeps a [`Where`] for each change that waits ([`crate::changes::ChangeLog::waiting`]) and says what has settled
//! ([`crate::changes::ChangeLog::settled_in_cells`]).

use std::collections::BTreeSet;

use pe_core::coords::CellKey;
use pe_core::{Frame, ObjectId};
use pe_seams::{Class, SettledParts};
use pe_world::WorldSnapshot;
use pe_world::here::{CellState, Here, about};

/// Where a change acted.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Where {
    pub cells: BTreeSet<CellKey>,
    /// It wrote something that lies in no cell: a member's rights, a setting, a script, a template.
    pub common: bool,
}

impl Where {
    /// By what a change names and what it `created`: where that lay `before` its step and lies `after` it. A change that moves
    /// something acts in both places.
    pub fn of(
        (class, payload): (Class, &[u8]),
        created: &[ObjectId],
        before: Option<&WorldSnapshot>,
        after: &WorldSnapshot,
    ) -> Where {
        let Some(about) = about(class, payload) else { return Where { common: true, ..Where::default() } };
        let places = [before.map(WorldSnapshot::places), Some(after.places())];
        let mut to = Where::default();
        for x in about.named.iter().chain(created) {
            let at: Vec<CellKey> = places.iter().flatten().filter_map(|p| p.cell(*x)).collect();
            to.common |= at.is_empty();
            to.cells.extend(at);
        }
        // Something new at the top of the world names nothing, and has a cell of its own.
        to.common |= to.cells.is_empty();
        to
    }

    /// Up to which frame all of it is settled, for a change stepped at `at`; `None` if it hasn't settled past it, and as long as
    /// this machine can't say: a cell isn't here, or came in a state from after the change.
    pub fn settled(&self, parts: &SettledParts, here: &Here, at: Frame) -> Option<Frame> {
        let was_here = |c: &CellKey| match here.cell(c) {
            Some(CellState::Whole { since } | CellState::Started { since }) => since <= at,
            Some(CellState::Coming) => false,
            // Of the largest cells every machine has everything, always.
            None => here.has(c),
        };
        if !self.cells.iter().all(was_here) {
            return None;
        }
        let common = self.common.then(|| parts.common());
        // The state at a frame is the one at its start: a change of that very frame isn't in it.
        self.cells.iter().map(|c| parts.of(c)).chain(common).min().filter(|to| at < *to)
    }

    /// A cell of it whose settling this machine won't see: the player has left it, or came back after and has it only as it was
    /// after `at`. One on its way may still come as it was before that.
    pub fn left(&self, here: &Here, at: Frame) -> Option<CellKey> {
        let gone = |c: &&CellKey| match here.cell(c) {
            Some(CellState::Whole { since } | CellState::Started { since }) => since > at,
            Some(CellState::Coming) => false,
            None => !here.has(c),
        };
        self.cells.iter().find(gone).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::part::tests::{id, town, without};
    use pe_core::MemberKey;
    use pe_core::coords::Offset;
    use pe_seams::presence::{Centres, ORDINARY, Presences, Reach};
    use pe_seams::statement::{OpenParts, Silent, SilentPart};
    use pe_world::edit::{Actor, Op, Target, Transaction};

    fn cell(x: i128) -> CellKey {
        CellKey { level: ORDINARY, c: [x, 0, 0] }
    }

    /// Settled up to 100, but for what Bob may have changed since 40: he is silent, `x` metres along.
    fn bob_silent(x: f64) -> SettledParts {
        let bob = MemberKey([2; 32]);
        let mut at = Presences::of_everything([bob]);
        at.set_reach(Reach::Cells(2), [], Frame(1));
        let pos = pe_core::Pos::ORIGIN.checked_add(Offset([x, 1.0, 1.0])).unwrap();
        at.sign(bob, Centres::of(pos, ORDINARY).unwrap(), false, Frame(1), 60).unwrap();
        let silent = Silent { who: bob, acts: Frame(40), fits: Frame(60) };
        let range = at.range(&bob).unwrap().clone();
        let silent = vec![SilentPart { silent, range, links: vec![], parts: vec![] }];
        SettledParts { all: Frame(100), open: Some(OpenParts { silent, cells: Default::default() }) }
    }

    /// With Bob silent 1 km away a change beside Alice settles, and one beside him doesn't; the horizon isn't asked. What lies in
    /// no cell he may have changed from wherever he is. Red with the cells left out of it.
    #[test]
    fn somebody_silent_holds_up_only_what_they_may_have_changed() {
        let here = without(&[], &[]);
        let at = |cells: &[i128], common: bool| Where { cells: cells.iter().map(|x| cell(*x)).collect(), common };
        let parts = bob_silent(1_000.0);
        let to = |w: &Where, f: u64| w.settled(&parts, &here, Frame(f)).map(|f| f.0);
        assert_eq!(to(&at(&[0], false), 50), Some(100));
        assert_eq!(to(&at(&[0], false), 100), None, "the state at 100 is the one before what is done there");
        assert_eq!((to(&at(&[31], false), 50), to(&at(&[31], false), 38)), (None, Some(39)), "he is in cell 31");
        assert_eq!(to(&at(&[0, 31], false), 50), None, "moved from her to him");
        assert_eq!(to(&at(&[0], true), 50), None);
    }

    /// Of a cell that isn't here, or came as it was after the change, nobody here can say that it is settled. Red with `of` alone,
    /// which gives the frame of all the rest.
    #[test]
    fn a_cell_that_isnt_here_settles_nothing() {
        let parts = SettledParts { all: Frame(100), open: None };
        let w = Where { cells: [cell(1)].into(), common: false };
        let to = |here: &Here, f: u64| w.settled(&parts, here, Frame(f)).map(|f| f.0);
        assert_eq!(to(&without(&[], &[]), 50), Some(100));
        assert_eq!(to(&without(&[], &[]), 0), None, "it is here since 1");
        assert_eq!((to(&without(&[1], &[]), 50), to(&without(&[], &[1]), 50)), (None, None));
        let left = |here: &Here, f: u64| w.left(here, Frame(f)).is_some();
        assert_eq!(
            [without(&[1], &[]), without(&[], &[1]), without(&[], &[])].map(|h| left(&h, 50)),
            [true, false, false]
        );
        assert!(left(&without(&[], &[]), 0), "it came back as it was after the change");
    }

    /// A change acts where its objects were and where they are now, and in no cell if they have none.
    #[test]
    fn a_change_acts_where_its_objects_were_and_are() {
        let mut w = town();
        let before = w.snapshot(Frame(4));
        let far = pe_sim::Transform::at(pe_core::Pos::ORIGIN.checked_add(Offset([70.0, 1.0, 1.0])).unwrap());
        w.insert(id(10), far).unwrap();
        let after = w.snapshot(Frame(4));
        let acts = |ops: Vec<Op>, created: &[ObjectId]| {
            let tx = Transaction {
                actor: Actor::Person,
                label: None,
                preconditions: vec![],
                ops,
                blobs: vec![],
                inline: vec![],
            };
            Where::of((Class::Edit, &tx.encode()), created, Some(&before), &after)
        };
        let moved = acts(
            vec![Op::Reparent { id: Target::Existing(id(10)), parent: Target::Root, index: None, keep_world: true }],
            &[],
        );
        assert_eq!(moved, Where { cells: [cell(0), cell(2)].into(), common: false });
        let nowhere = acts(vec![Op::Delete { id: Target::Existing(id(99)) }], &[]);
        assert_eq!(nowhere, Where { cells: BTreeSet::new(), common: true });
    }
}
