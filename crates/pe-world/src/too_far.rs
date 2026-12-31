//! An edit counts only where its author is in range (world-model.md 7.6, step 6; 3.5b): what it changes, all that goes along with
//! it, and the places it puts things in. Whoever stands far away can change nothing here, an admin or a changed game neither. Who
//! is in range of what is signed, so everybody comes to the same.
//!
//! **What it puts something under doesn't count.** A lamp beside its author may go into a group whose own place is far away.
//! A part of a thing lies in that thing's cell anyway.
//!
//! **Inputs go by the same rule** (8.1): what somebody grabs, pushes or publishes to, and where they put a hand by its place in the
//! world. What they hold already counts also where its cells are only too small for how fast they move
//! ([`World::held_lies_within`]). Not what only ends a hold, nor what goes along with their body, wherever that is.
//!
//! In a domain that everybody has whole nothing of this is asked.

use std::collections::BTreeSet;

use pe_core::coords::{CellKey, Pos};
use pe_core::{MemberKey, ObjectId};
use pe_seams::Reason;
use pe_sim::{Component, ComponentId};

use crate::components::{Active, Folder, RigidBody};
use crate::edit::{Op, Target, Transaction};
use crate::places::Places;
use crate::world::World;

/// The objects an edit changes, but for those it only puts something under. What it makes its footprint says.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Touches {
    /// Changed in themselves alone.
    own: BTreeSet<ObjectId>,
    /// Changed with all that hangs below them: deleted, brought back, moved, switched.
    along: BTreeSet<ObjectId>,
    /// Copied, with all that hangs below them. They aren't changed.
    copied: BTreeSet<ObjectId>,
}

impl Touches {
    /// All that it goes by, whatever became of it.
    pub(crate) fn all(&self) -> impl Iterator<Item = ObjectId> + '_ {
        self.own.iter().chain(&self.along).chain(&self.copied).copied()
    }

    pub(crate) fn of(tx: &Transaction) -> Touches {
        /// What such a row says holds for everything below its object, or decides what belongs to it. Any other row that makes a
        /// thing of its object ([`crate::together`]) finds nothing below it, or is refused where there may be more. A protection
        /// holds for what is below as well, and still counts wherever its object is in range (@engine-architect): nobody may know
        /// all that is there, and a house on which a box once stood could never be protected, nor released.
        const ALONG: [ComponentId; 4] = [ComponentId::TRANSFORM, Active::ID, Folder::ID, RigidBody::ID];
        let mut t = Touches::default();
        for op in &tx.ops {
            let (id, along) = match op {
                Op::Reparent { id, .. } | Op::Delete { id } => (id, true),
                Op::SetRow { id, row } => (id, ALONG.contains(&row.component)),
                Op::SetField { id, component, .. }
                | Op::SetFieldIn { id, component, .. }
                | Op::RemoveRow { id, component, .. } => (id, ALONG.contains(component)),
                Op::SetFieldMode { id, .. } | Op::SetLink { id, .. } | Op::SetAsset { id, .. } => (id, false),
                Op::Undelete { id } => {
                    t.along.insert(*id);
                    continue;
                }
                Op::RestoreFeed { id, .. } => {
                    t.own.insert(*id);
                    continue;
                }
                // What these make has its place afterwards, and what an admin brings back as well: where it was in between doesn't
                // count (7.8c). A script or a shader and its versions have none.
                Op::Copy { source, .. } => {
                    if let Target::Existing(id) = source {
                        t.copied.insert(*id);
                    }
                    continue;
                }
                Op::Create { .. }
                | Op::Bring { .. }
                | Op::Register { .. }
                | Op::CommitScript { .. }
                | Op::CommitShader { .. }
                | Op::RemoveScript { .. }
                | Op::AttestBuild { .. }
                | Op::BuildFailed { .. }
                | Op::SetCycleBreak { .. } => continue,
            };
            // Something new is known by the footprint.
            if let Target::Existing(id) = id {
                if along { &mut t.along } else { &mut t.own }.insert(*id);
            }
        }
        t
    }
}

/// Whether an edit stays within its author's range.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Reaches {
    Within,
    /// This lies out of it, for certain.
    Past(ObjectId),
    /// Something of it would lie out of it, but where that is, is itself a guess here ([`crate::open`]).
    Guess,
}

impl World {
    /// Whether what `t` names in this state, and what it made and moved in the one `after` it, lies where `who` may act. `after`
    /// is `None` for an edit that did nothing, or without a verdict here: then only what is known of it counts.
    pub(crate) fn reaches(&self, who: &MemberKey, t: &Touches, after: Option<(&World, &[ObjectId])>) -> Reaches {
        self.note_table(crate::putback::Read::Presence(*who));
        let may = |cell: &CellKey| self.present.at.may_act(who, cell);
        let mut guess = false;
        let mut look = |w: &World, made: &[ObjectId]| -> Option<ObjectId> {
            let places: Places = w.places();
            // Of what may have more below it, only a delete gets here: what comes by itself stays there, and only the object that is
            // named decides (7.5a).
            let s = &w.store;
            let (all, alone): (BTreeSet<_>, BTreeSet<_>) =
                s.unrecorded(|| t.along.iter().copied().filter(|x| s.exists(*x)).partition(|x| w.brings_all_below(*x)));
            let below: BTreeSet<ObjectId> = w.with_below(all).into_iter().chain(alone).collect();
            for &x in below.iter().chain(&t.own).chain(made) {
                if places.cell(x).is_none_or(|c| may(&c)) {
                    continue;
                }
                if !w.open.things.contains_key(&x) {
                    return Some(x);
                }
                guess = true;
            }
            None
        };
        let past = look(self, &[]).or_else(|| after.and_then(|(w, made)| look(w, made)));
        if let Some(x) = past {
            return Reaches::Past(x);
        }
        if guess {
            return Reaches::Guess;
        }
        Reaches::Within
    }

    /// `TooFar` if `object` lies where `who` may not act, for what an input does to it.
    pub(crate) fn acts_within(&self, who: MemberKey, object: ObjectId) -> Result<(), Reason> {
        if !self.in_parts() {
            return Ok(());
        }
        self.note_table(crate::putback::Read::Presence(who));
        if self.lies_within(who, object, &self.places()) { Ok(()) } else { Err(Reason::TooFar { object }) }
    }

    /// [`Self::acts_within`] for what `who` holds already: whether they may go on holding it.
    pub(crate) fn holds_on_within(&self, who: MemberKey, object: ObjectId) -> Result<(), Reason> {
        if !self.in_parts() {
            return Ok(());
        }
        self.note_table(crate::putback::Read::Presence(who));
        if self.held_lies_within(who, object, &self.places()) { Ok(()) } else { Err(Reason::TooFar { object }) }
    }

    /// Whether `object`, which `who` holds, lies where they may act, by the `places` of this state. What is small lies in small
    /// cells, and whoever moves takes part in none that they pass in less than a second (`pe_seams::presence::Going`). Their hand
    /// carries it along all the same, so it counts by the cell around it on their smallest level.
    pub(crate) fn held_lies_within(&self, who: MemberKey, object: ObjectId, places: &Places) -> bool {
        let Some(mut cell) = places.cell(object) else { return true };
        let floor = self.present.at.signed(&who).map_or(cell.level, |c| c.floor());
        while cell.level < floor {
            cell = cell.parent();
        }
        self.present.at.may_act(&who, &cell)
    }

    /// Whether `object` lies where `who` may act, by the `places` of this state.
    pub(crate) fn lies_within(&self, who: MemberKey, object: ObjectId, places: &Places) -> bool {
        places.cell(object).is_none_or(|c| self.present.at.may_act(&who, &c))
    }

    /// `TooFar` if any of `to` is a place where `who` may not act, for their `hand`, which goes there by itself.
    pub(crate) fn hand_within(
        &self,
        who: MemberKey,
        hand: ObjectId,
        to: impl IntoIterator<Item = Pos>,
    ) -> Result<(), Reason> {
        if !self.in_parts() {
            return Ok(());
        }
        self.note_table(crate::putback::Read::Presence(who));
        // On a body it lies in the body's cell, whose level is right for it wherever it goes.
        let Some(CellKey { level, .. }) = self.places().cell(hand) else { return Ok(()) };
        let may = |p: Pos| p.cell(level).is_none_or(|c| self.present.at.may_act(&who, &c));
        if to.into_iter().all(may) { Ok(()) } else { Err(Reason::TooFar { object: hand }) }
    }
}
