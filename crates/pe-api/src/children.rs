//! Which children of an object a caller knows of (api.md 4.2). A delete takes everything under the object along, so it is
//! refused if somebody has put something there since the caller read it, or taken something out. No version of the object
//! says so: what hangs under it isn't part of it. The mark of its children does ([`WorldSnapshot::children_mark`]), and
//! [`crate::versions::VersionTable`] keeps the one the caller saw.
//!
//! **The caller's own changes don't count,** or an agent that puts a cup on a table couldn't clear the table away. The mark
//! is a sum over the children, so [`marks_of`] says what a change has added and taken away. It is worked out right after the
//! change's step ([`crate::changes::ChangeLog::place`]) and kept: a minute later no world says any more where a deleted object
//! hung, and somebody may have moved one that was brought back.

use std::collections::BTreeMap;

use pe_core::{Frame, ObjectId};
use pe_seams::Outcome;
use pe_sim::child_mark;
use pe_world::WorldSnapshot;
use pe_world::edit::{Op, Target, Transaction};

/// What the caller has seen of an object's children: their mark, and the frame of the snapshot it was read from.
pub type Seen = (u128, Frame);

/// What a change has added to the mark of each object's children. Taking away adds the negative.
pub type Marks = BTreeMap<ObjectId, u128>;

/// The marks of `tx`, which came out as `outcome`, with the world `after` its step.
pub fn marks_of(tx: &Transaction, outcome: &Outcome, after: &WorldSnapshot) -> Marks {
    let mut marks = Marks::new();
    let Outcome::Applied { created, inverse, .. } = outcome else { return marks };
    let at = |t: &Target| match t {
        Target::Existing(id) => Some(*id),
        Target::New(k) => created.get(*k as usize).copied(),
        Target::Root => None,
    };
    let mut add = |parent: Option<ObjectId>, by: u128| {
        if let Some(p) = parent {
            let m = marks.entry(p).or_default();
            *m = m.wrapping_add(by);
        }
    };
    let gone = |id: ObjectId| 0u128.wrapping_sub(child_mark(id));

    // What it made hangs where it says; the parts of a copy hang in the copy, as the world has them.
    let mut made = BTreeMap::new();
    for op in &tx.ops {
        if let Op::Create { new, parent, .. } | Op::Copy { new, parent, .. } = op {
            made.insert(*new, at(parent));
        }
    }
    for (k, id) in (0..).zip(created) {
        add(made.get(&k).copied().unwrap_or_else(|| after.parent(*id)), child_mark(*id));
    }
    for op in &tx.ops {
        match op {
            Op::Reparent { id, parent, .. } => add(at(parent), at(id).map_or(0, child_mark)),
            Op::Undelete { id } => add(after.parent(*id), child_mark(*id)),
            Op::Delete { id } => {
                if let Some(id) = at(id) {
                    add(after.deleted_from(id), gone(id));
                }
            }
            _ => {}
        }
    }
    // What a script's removal took with it.
    for id in crate::watch::took(outcome).into_iter().flat_map(|t| &t.gone) {
        add(after.deleted_from(*id), gone(*id));
    }
    // Where a moved object came from only the inverse says.
    let inverse = inverse.as_ref().and_then(|i| Transaction::decode(i));
    for op in inverse.iter().flat_map(|i| &i.ops) {
        if let Op::Reparent { id: Target::Existing(id), parent: Target::Existing(parent), .. } = op {
            add(Some(*parent), gone(*id));
        }
    }
    marks.retain(|_, m| *m != 0);
    marks
}
