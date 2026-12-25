//! Piles in a file: what a saved home keeps of its touching things beside the things themselves, so that a pile opens as if
//! it had never been closed ([`box3d_rust::pile_rows`]).
//!
//! A saved group ([`SavedGroup`]) holds a pile, or several that lie close without touching. The rows are written from a
//! saved state, on any thread, and an untouched group is the very same image in the next one: a save writes the piles of the
//! groups two states don't share ([`GroupedImage::piles_since`]). A pile at rest that was opened and is written again gives
//! the same rows to the byte, whatever was made in which order before.
//! They are put into a world newly built from the file ([`PhysicsWorld::put_piles`]), each whole or not at all; one that
//! doesn't fit stays as built: awake, at rest, with no old contacts.

use std::collections::{BTreeMap, BTreeSet};

use box3d_rust::group::{GroupBody, save_body, save_static};
use box3d_rust::math_functions::Pos as BoxPos;
use box3d_rust::pile_rows::{self, Refusal};
use box3d_rust::solver_set::STATIC_SET;
use pe_core::ids::ObjectId;
use pe_core::{Offset, Pos};

use crate::error::PhysicsError;
use crate::grouped::{GroupedImage, SavedGroup};
use crate::world::{ANCHOR, PhysicsWorld};

const BUILT_CONTEXT: &str = "primordial-engine 2026-12-23 pe-physics what a pile's thing was built as v1";

/// One pile as a file keeps it. The bytes name each thing by its place in the two lists, the members first, so that a file
/// can hold the lists in its own numbers and needs to know nothing of the bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PileRows {
    /// The things in it, in id order.
    pub members: Vec<ObjectId>,
    /// The static things they touch, in id order.
    pub statics: Vec<ObjectId>,
    pub bytes: Vec<u8>,
}

/// What a file has to change to go from the piles of one saved state to those of another.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PilesSince {
    /// Every thing of a pile that isn't as it was, in the state before: the file's record of any of them goes. Among them
    /// can be a pile beside a changed one, whose rows then come out the same.
    pub gone: BTreeSet<ObjectId>,
    /// The piles that are new or may have changed.
    pub rows: Vec<PileRows>,
}

/// Why a pile was not put back. Its things stay as they were built.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PileRefusal {
    /// A thing has no body, or a static one is needed and it isn't, or the other way round.
    Missing(ObjectId),
    /// Named twice, in this pile or in one before it.
    Twice(ObjectId),
    /// Physics has built another thing than was saved, or a static one stands elsewhere. (A member that does is
    /// [`Refusal::Moved`].)
    Changed(ObjectId),
    /// The bytes were refused.
    Rows(Refusal),
}

/// `p` as the world holds a place. What the world's cells round is lost in it, so a static thing's place that went through a
/// file is the same as the one physics had.
fn held(p: BoxPos) -> Option<Pos> {
    Pos::ORIGIN.checked_add(Offset([p.x, p.y, p.z])).ok()
}

/// The hash of what physics built of a body. A static one's holds its place and rotation too; a member's are in the rows.
pub(crate) fn built(b: &GroupBody, place: bool) -> u64 {
    let mut h = blake3::Hasher::new_derive_key(BUILT_CONTEXT);
    if place {
        let mut bytes = Vec::new();
        if let Some(p) = held(b.sim.transform.p) {
            p.encode(&mut bytes);
        }
        let q = b.sim.transform.q;
        [q.v.x, q.v.y, q.v.z, q.s].iter().for_each(|c| bytes.extend(c.to_le_bytes()));
        h.update(&bytes);
    }
    h.update(&pile_rows::built_bytes(b));
    u64::from_le_bytes(h.finalize().as_bytes()[..8].try_into().expect("8 of 32"))
}

impl GroupedImage {
    /// The rows of the piles in one of its groups, of the things `keep` keeps: those the file holds. The others (players and
    /// their hands) are left out as if they had just left the world, so what they touched is awake. None if none is kept.
    pub fn pile_rows(&self, group: &SavedGroup, keep: impl Fn(ObjectId) -> bool) -> Vec<PileRows> {
        let g = group.group();
        let static_of = |s: usize| self.statics().get(&g.statics[s]);
        let written = pile_rows::write(
            g.image(),
            |i| keep(g.objects[i]) && !g.is_player(g.objects[i]),
            |s| Some(g.statics[s]).filter(|&id| id != ANCHOR && keep(id) && static_of(s).is_some()),
            |i| built(&g.image().bodies[i], false),
            |s| static_of(s).map_or(0, |s| s.built()),
        );
        let ids = |of: &[ObjectId], at: Vec<usize>| at.into_iter().map(|i| of[i]).collect();
        let rows = |w: pile_rows::Written| PileRows {
            members: ids(&g.objects, w.members),
            statics: ids(&g.statics, w.statics),
            bytes: w.bytes,
        };
        written.into_iter().map(rows).collect()
    }

    /// What changed between the piles of `before` and these; without `before`, all of them. Costs the piles the two states
    /// don't share.
    pub fn piles_since(&self, before: Option<&GroupedImage>, keep: impl Fn(ObjectId) -> bool) -> PilesSince {
        let none = GroupedImage::default();
        let mut out = PilesSince::default();
        self.groups.diff(&before.unwrap_or(&none).groups, |_, now, was| {
            out.gone.extend(was.into_iter().flat_map(|g| g.members.iter().copied()));
            out.rows.extend(now.into_iter().flat_map(|g| self.pile_rows(g, &keep)));
        });
        out
    }
}

impl PhysicsWorld {
    /// Puts each pile's speeds, contacts, forces and sleep on its things, which have been built anew from the file and never
    /// stepped. No step is made: the counter, the events and the hits are what they were. The answers come in `piles`'
    /// order, and don't depend on the machine. A refused pile is left as built.
    ///
    /// It comes before [`PhysicsWorld::set_couplings`]: a log that is already on wouldn't hold the things that share an
    /// island without touching.
    pub fn put_piles(&mut self, piles: &[PileRows]) -> Result<Vec<Result<(), PileRefusal>>, PhysicsError> {
        self.usable()?;
        let mut named = BTreeSet::new();
        let mut statics = BTreeMap::new();
        let out = piles.iter().map(|p| self.put_pile(p, &mut named, &mut statics)).collect();
        self.drain_couplings();
        Ok(out)
    }

    fn put_pile(
        &mut self,
        rows: &PileRows,
        named: &mut BTreeSet<ObjectId>,
        statics: &mut BTreeMap<ObjectId, u64>,
    ) -> Result<(), PileRefusal> {
        let mut bodies = Vec::with_capacity(rows.members.len() + rows.statics.len());
        for (ids, fixed) in [(&rows.members, false), (&rows.statics, true)] {
            for &id in ids {
                let body = self.body_id(id).ok_or(PileRefusal::Missing(id))?.index1 - 1;
                if (self.world.bodies[body as usize].set_index == STATIC_SET) != fixed {
                    return Err(PileRefusal::Missing(id));
                }
                bodies.push(body);
            }
        }
        // A static one may be under many piles, but in each only once.
        let mut here = BTreeSet::new();
        if let Some(&id) = rows.statics.iter().find(|id| !here.insert(**id)) {
            return Err(PileRefusal::Twice(id));
        }
        for &id in &rows.members {
            if !named.insert(id) {
                return Err(PileRefusal::Twice(id));
            }
        }
        let pile = pile_rows::read(&rows.bytes).map_err(PileRefusal::Rows)?;
        pile_rows::check(&self.world, &pile, &bodies).map_err(PileRefusal::Rows)?;
        let ids = rows.members.iter().chain(&rows.statics);
        for (at, ((&id, &body), &was)) in ids.zip(&bodies).zip(&pile.built).enumerate() {
            let changed = |_| PileRefusal::Changed(id);
            let now = if at < rows.members.len() {
                built(&save_body(&self.world, body).map_err(changed)?, false)
            } else if let Some(&now) = statics.get(&id) {
                now
            } else {
                let now = built(&save_static(&self.world, body).map_err(changed)?, true);
                statics.insert(id, now);
                now
            };
            if now != was {
                return Err(PileRefusal::Changed(id));
            }
        }
        pile_rows::put(&mut self.world, &pile, &bodies);
        for &id in &rows.members {
            self.wrote(id);
        }
        Ok(())
    }
}
