//! The world's side of a script's physical commands (world-model.md 7.9, 8.2): `copy`, `set_velocity` and
//! `place_player`. pe-logic parses a command and checks what it can see (the system's flags, the script's tag, finite
//! values in range); [`StageActs`] checks and applies what is the world's, over the stage's store. Every effect lives
//! in the store, so the runner undoes a faulting call's commands by restoring the store, as for a destroy.
//!
//! **Refused or faulted** (D3, @coordinator-opus): a target or source that no longer exists, a held target, a live
//! source and a copy past the world's limits are refused ([`ActError::Refused`]): the command does nothing and the
//! script runs on, so a disconnect or a grab never kills a game script. A target that exists but is the wrong kind
//! faults the call ([`ActError::Fault`]).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use pe_core::{ObjectId, Pos};
use pe_seams::GuestLimit;
use pe_sim::{ComponentId, SimStore, Transform};

use crate::components::Name;
use crate::components::{Collider, Folder, Player, RigidBody, body_kind, ids};
use crate::guests::Place;
pub use crate::guests::{Giver, MadeSoFar as Guests, Making};
use crate::templates::{inert_in, is_folder_name_ref, is_template_folder_in, playback_at};

/// The most objects one copy may make: host work fuel doesn't meter, so a copy past it faults.
pub const MAX_COPY: usize = 4096;

/// How far a copy's rotation may be from unit length (`| |q| - 1 |`) before it faults: nothing is normalized.
pub const ROT_TOLERANCE: f32 = 1e-3;

/// Why a physical command did nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActError {
    /// Not a fault: the command does nothing and the script runs on.
    Refused(String),
    /// The call faults (logic.md 3.6).
    Fault(String),
}

/// A velocity a logic stage gave a body (a `set_velocity`, or a copy's launch): `linear` in m/s at the centre of
/// mass and `angular` in rad/s about it, world frame. Equal when every float has the same bits, so a report compares
/// as the replay compares it.
#[derive(Clone, Copy, Debug)]
pub struct Launch {
    pub object: ObjectId,
    pub linear: [f32; 3],
    pub angular: [f32; 3],
}

impl PartialEq for Launch {
    fn eq(&self, o: &Launch) -> bool {
        let bits = |v: &[f32; 3]| v.map(f32::to_bits);
        self.object == o.object && bits(&self.linear) == bits(&o.linear) && bits(&self.angular) == bits(&o.angular)
    }
}

impl Eq for Launch {}

/// What the world's side of a stage's physical commands needs from the world besides the store, taken when the stage
/// starts (`World::logic_stage`), so it borrows nothing of the world.
#[derive(Clone, Debug, Default)]
pub struct StageActs {
    /// Held objects (the world's claims).
    pub held: BTreeSet<ObjectId>,
    /// The world's shape limit (`World::shape_limit`).
    pub shape_limit: usize,
    /// The world's tombstones: a copy's new id may not have one, as for the edit `Copy`.
    pub tombstones: Arc<crate::stones::Stones>,
    /// What guests had made as the stage began, and the limits (7.8a).
    pub guests: Arc<crate::guests::Guests>,
    pub guest_limits: crate::guests::Limits,
    /// Where things lay as the stage began, if the limits go by cell.
    pub cells: Option<crate::shapes::StageCells>,
    /// What isn't here of the world. None: all of it is.
    pub part: Option<crate::stage_part::StagePart>,
    /// In a world of parts, what the counts of this step need.
    pub counts: Option<crate::guests::StageCounts>,
    /// The scripts guests committed, each with the guest: such a script places nobody else.
    pub guest_scripts: BTreeMap<crate::script::AssetId, pe_core::MemberKey>,
    /// The steps of the sessions before this one ([`crate::World::steps_before`]).
    pub steps_before: u64,
}

fn refused<T>(why: &str) -> Result<T, ActError> {
    Err(ActError::Refused(why.into()))
}

fn fault<T>(why: impl Into<String>) -> Result<T, ActError> {
    Err(ActError::Fault(why.into()))
}

impl StageActs {
    /// Copy `source` and its subtree as a new root at `at`, turned by `rot` (world-model.md 7.9). The new ids come from
    /// `next_id`, one per object in subtree order (the runner's per-spawner count, as for a create). Returns them, in
    /// that order. `fits` says whether so many more shapes do ([`Self::shapes_fit`]).
    ///
    /// The copy carries the source whole: every row the edit `Copy` copies (other scripts' tags and components
    /// included; a link to another object of the source points at that one's copy, any other stays (3.2); not its per-player field-mode rows, which live outside the store, as for
    /// the edit `Copy`), less `Node` (rebuilt) and `BodyState` (a new body has none). Its root's `Transform` is the
    /// new pose, with the source's world scale; every other object keeps its local `Transform`. The caller adds the
    /// copying script's tag.
    ///
    /// Refused: a source that is gone or live (v0.1.2 copies inert objects only), past the world's shape limit, or an
    /// id already taken or tombstoned (a refused copy has still drawn its ids). Faults: a source that is or would make
    /// a marker (a template folder's root, a source named as a template folder, whose copy would be a root of that
    /// name, or a `Folder` row anywhere in it: a copy never makes a marker, world-model.md 7.9), one that holds a Hand,
    /// Player, Protection or Limits row (stricter than 7.8's owner copy, deliberately: a script has no owner identity,
    /// and the world's limits are ADMIN's), more than [`MAX_COPY`] objects, or a rotation that is not a unit
    /// quaternion.
    pub fn copy(
        &self,
        store: &mut SimStore,
        source: ObjectId,
        at: Pos,
        rot: [f32; 4],
        fits: impl FnOnce(&SimStore, usize) -> bool,
        next_id: &mut dyn FnMut() -> ObjectId,
    ) -> Result<Vec<ObjectId>, ActError> {
        let len = rot.iter().map(|c| c * c).sum::<f32>().sqrt();
        if !rot.iter().all(|c| c.is_finite()) || (len - 1.0).abs() > ROT_TOLERANCE {
            return fault("copy: the rotation is not a unit quaternion");
        }
        if !store.exists(source) {
            return refused("copy: the source is gone");
        }
        if !inert_in(store, source) {
            return refused("copy: the source is live (for now a copy's source is inert, under a template folder)");
        }
        let subtree = store.subtree(source);
        if subtree.len() > MAX_COPY {
            return fault(format!("copy: {} objects, past {MAX_COPY}", subtree.len()));
        }
        // Only the copy's root becomes a root, so only the source's own `Name` could make a template folder.
        if store.get::<Name>(source).is_some_and(|n| is_folder_name_ref(&n.text)) {
            return fault("copy: the source is named as a template folder (a copy never makes a marker)");
        }
        let has_folder = store.registry().get(ids::FOLDER).is_some();
        for &x in &subtree {
            if x == source && is_template_folder_in(store, x) {
                return fault("copy: the source is a template folder (a copy never makes a marker)");
            }
            if has_folder && store.has::<Folder>(x) {
                return fault("copy: the source holds a Folder row (a copy never makes a marker)");
            }
            for (c, what) in
                [(ids::HAND, "Hand"), (ids::PLAYER, "Player"), (ids::PROTECTION, "Protection"), (ids::LIMITS, "Limits")]
            {
                if store.registry().get(c).is_some() && store.get_raw(c, x).is_some() {
                    return fault(format!("copy: the source holds a {what} row"));
                }
            }
        }
        let shapes = subtree.iter().filter(|&&x| store.get_raw(ids::COLLIDER, x).is_some()).count();
        if shapes > 0 && !fits(store, shapes) {
            return refused("copy: past the world's shape limit");
        }
        let scale = store.world_transform(source).map_or([1.0; 3], |t| t.scale);
        let root = Transform::at(at).with_rot(rot).with_scale(scale);
        // Every id first, so a taken one refuses the copy before anything is made.
        let new: Vec<ObjectId> = subtree.iter().map(|_| next_id()).collect();
        if new.iter().any(|&id| id.is_none() || store.exists(id) || self.tombstones.contains_key(&id)) {
            return refused("copy: a new id is already taken");
        }
        let new_of: BTreeMap<ObjectId, ObjectId> = subtree.iter().copied().zip(new.iter().copied()).collect();
        let registry = store.registry().clone();
        // A script's marks (logic.md 3.7) say what its links saw on the source.
        let marks = |d: &pe_sim::ComponentDesc| crate::script::is_kept_for_it(d.name());
        let skip = |d: &pe_sim::ComponentDesc| {
            d.id() == ComponentId::NODE || [ids::BODY_STATE, ids::MADE].contains(&d.id()) || marks(d)
        };
        let other = |e: pe_core::Error| ActError::Fault(format!("copy: {e}"));
        // As an edit's copy: a part weighs what it did in its body (3.2b). The copy's root is under none.
        let weighed = RigidBody::weighed_from_above(store, source);
        for (j, &x) in subtree.iter().enumerate() {
            let id = new[j];
            store.create(id).map_err(other)?;
            if j > 0 {
                let p = store.parent(x).expect("below the source");
                store.set_parent(id, Some(new_of[&p]), None).map_err(other)?;
            }
            for desc in registry.iter().filter(|d| !skip(d)) {
                let c = desc.id();
                let Some(mut row) = store.get_raw(c, x).map(<[u8]>::to_vec) else { continue };
                crate::links::relink(desc, &mut row, |to| new_of.get(&to).copied().unwrap_or(to));
                if let Some(&d) = weighed.get(&x).filter(|_| c == ids::COLLIDER) {
                    row = Collider::weighing(&row, d);
                }
                if j == 0 && c == ComponentId::TRANSFORM {
                    store.insert(id, root).map_err(other)?;
                } else if c == ids::PLAYBACK {
                    // The source is inert, so its song hasn't moved: the copy's starts from there, now (3.2). The rate
                    // doesn't matter to an inert one.
                    let now = playback_at(store, x, store.frame().0, 1).expect("it has the row");
                    store.insert(id, now).map_err(other)?;
                } else {
                    store.insert_raw(c, id, &row).map_err(other)?;
                }
            }
            if j == 0 && store.get_raw(ComponentId::TRANSFORM, id).is_none() {
                store.insert(id, root).map_err(other)?;
            }
        }
        Ok(new)
    }

    /// Whether the world, which is `store` now, takes `n` more shapes: all of it together, or a cell that had `there` as the
    /// frame began, with what was made for it since. That is asked for only if all together are too many for one.
    pub fn shapes_fit(&self, store: &SimStore, n: usize, there: impl FnOnce() -> Option<usize>) -> bool {
        let fits = |had: usize| had.saturating_add(n) <= self.shape_limit;
        // In a part: fewer than there are, unless the limit goes by cell. Then this only says that no cell here has too many.
        fits(store.count(ids::COLLIDER)) || there().is_some_and(fits)
    }

    /// Whose the things are that a script makes for `object`, one its call ran on, in the store before the call: the call
    /// may destroy the object first.
    pub fn giver(&self, before: &SimStore, object: ObjectId) -> Giver {
        let at = self.counts.as_ref().map(|c| match before.exists(object) {
            true => c.places.cell(object).map_or(Place::Nowhere, Place::In),
            false => Place::NotHere,
        });
        Giver::of(before, object, at)
    }

    /// Whose a copy of the objects `source` is that a script makes for a thing of `by`'s (7.8a): theirs, but a guest's if one
    /// made any part of it, the first in the order of the subtree. It carries what that part does, other scripts with their
    /// data, and as somebody else's it would reach what the guest can't.
    pub fn giver_of_copy(&self, by: Giver, store: &SimStore, source: &[ObjectId]) -> Giver {
        let mut guests = source.iter().map(|&o| Giver::of(store, o, by.at)).filter(|g| g.is_guest());
        if by.is_guest() { by } else { guests.next().unwrap_or(by) }
    }

    /// Why a script can't make `what` for `by` now, if it is past a guest's limits, `made` being what scripts made for
    /// guests in this stage so far. And whether that comes near a limit, so that what others make may decide the next.
    pub fn room(&self, made: &Guests, by: Giver, what: Making) -> (Option<String>, bool) {
        let counted = self.counts.as_ref().map_or(&[][..], |c| &c.counted);
        let (full, near) = self.guests.room(self.guest_limits, made, counted, by, what);
        let why = |l: GuestLimit| match l {
            GuestLimit::Things | GuestLimit::Parts => "it has made as much for this guest as a guest may have here",
            // (A script adds no scripts.)
            GuestLimit::AllThings | GuestLimit::AllParts | GuestLimit::Scripts => "guests can't bring more here now",
        };
        (full.map(|l| why(l).to_string()), near)
    }

    /// Gives `new`, which a script just made for `by`, to them, counted in `made`. They were made now (3.3).
    pub fn give(&self, store: &mut SimStore, by: Giver, new: &[ObjectId], made: &mut Guests) {
        let now = pe_sim::Node::made_at(self.steps_before.saturating_add(store.frame().0));
        for &id in new {
            let n = store.node(id);
            store.set_node_record(id, &pe_sim::Node { made: now, ..n });
        }
        crate::guests::give(store, by, new, made);
        if let Some((counts, at)) = self.counts.as_ref().zip(by.at) {
            counts.made_in.lock().expect("script stage runs on one thread").extend(new.iter().map(|x| (*x, at)));
        }
    }

    /// The world's checks for a `set_velocity` on `object` (the runner has checked the tag and the values): refused
    /// if it is gone, off or held, or only its `Body` is off; faults unless it has a dynamic `Body` and is live (not inert).
    pub fn velocity(&self, store: &SimStore, object: ObjectId) -> Result<(), ActError> {
        if !store.exists(object) {
            return refused("set_velocity: the object is gone");
        }
        if self.held.contains(&object) {
            return refused("set_velocity: held");
        }
        // Off, it has no body to give a velocity to (world-model.md 3.2c).
        if crate::switch::off_in(store, object) {
            return refused("set_velocity: the object is switched off");
        }
        if store.has::<RigidBody>(object) && RigidBody::on(store, object).is_none() {
            return refused("set_velocity: its Body is switched off");
        }
        match RigidBody::on(store, object) {
            Some(b) if b.kind == body_kind::DYNAMIC && !inert_in(store, object) => Ok(()),
            Some(_) => fault("set_velocity: not a live dynamic body"),
            None => fault("set_velocity: the object has no Body"),
        }
    }

    /// Put player body `body`'s feet at `feet` (world-model.md 8.2): its root `Transform`'s position, rotation and
    /// scale kept, written as world logic, and `Player.prev_feet` with it, so the jump adds nothing to a grab's reach
    /// slack (`Player.moved`). pe-replica then puts the player there at rest. Refused if the body is gone, and if it isn't
    /// theirs (7.8a) if a guest committed `script`, or made the thing its call ran on (`by`); faults if it is not a player
    /// body.
    pub fn place(
        &self,
        store: &mut SimStore,
        script: &crate::script::AssetId,
        by: Giver,
        body: ObjectId,
        feet: Pos,
    ) -> Result<(), ActError> {
        if !store.exists(body) {
            return refused("place_player: the body is gone");
        }
        let player =
            (store.registry().get(ids::PLAYER).is_some()).then(|| store.get::<Player>(body).copied()).flatten();
        let Some(player) = player else { return fault("place_player: not a player body") };
        if self.guest_scripts.get(script).is_some_and(|guest| *guest != player.owner) {
            return refused("place_player: a guest's script moves only the guest who added it");
        }
        if !by.may_move(player.owner) {
            return refused("place_player: on a guest's thing a script moves only that guest");
        }
        // A player body is a root (8.2), so its local `Transform` is its world pose.
        debug_assert!(store.parent(body).is_none(), "a player body is a root");
        let old = store.get::<Transform>(body).copied().unwrap_or_default();
        let at = Transform::at(feet);
        let other = |e: pe_core::Error| ActError::Fault(format!("place_player: {e}"));
        store.insert(body, Transform { chunk: at.chunk, pos: at.pos, ..old }).map_err(other)?;
        store.insert(body, Player { prev_feet: (feet - Pos::ORIGIN).0, ..player }).map_err(other)?;
        Ok(())
    }
}

/// A `Pos`'s row (48 bytes: chunk `[i64; 3]` then local `[f64; 3]`, little-endian), as a script's command carries
/// it, validated as the store validates a `Pos` field; `None` if out of range.
pub fn pos_from_row(b: &[u8]) -> Option<Pos> {
    let row: pe_core::coords::PosRow = bytemuck::try_pod_read_unaligned(b.get(..48)?).ok()?;
    Pos::from_row(row).ok()
}

#[cfg(test)]
mod tests {
    //! Each rule of the world's side, refused or faulted as 7.9 says; each test goes red if its guard is removed.

    use pe_core::{MemberKey, Offset};

    use super::*;
    use crate::BlobStore;
    use crate::components::{Collider, Hand, Name, Protection, shape_kind};
    use crate::world::{GENESIS, World};

    fn oid(n: u128) -> ObjectId {
        ObjectId::from_u128(n)
    }

    fn pos(x: f64, y: f64, z: f64) -> Pos {
        Pos::ORIGIN.checked_add(Offset([x, y, z])).expect("in range")
    }

    const FOLDER_ROOT: u128 = 10;
    const BALL: u128 = 11;
    const PART: u128 = 12;
    const LIVE: u128 = 20;
    const BODY: u128 = 30;

    /// A template folder (10) holding a dynamic ball (11) with a child shape (12), a live dynamic ball (20), and a
    /// player body (30).
    fn world() -> World {
        let mut w = World::new(1, BlobStore::default());
        crate::components::register_player(&mut w.store);
        crate::components::register_folder(&mut w.store);
        let logic = MemberKey::LOGIC;
        let text = w.blobs().put(crate::templates::FOLDER.as_bytes());
        w.create(oid(FOLDER_ROOT), None, logic, GENESIS).unwrap();
        w.insert(oid(FOLDER_ROOT), Transform::at(pos(0.0, -50.0, 0.0))).unwrap();
        w.insert(oid(FOLDER_ROOT), Name { text }).unwrap();
        let dynamic = RigidBody { density: 800.0, ..RigidBody::DYNAMIC_DEFAULT };
        let sphere = Collider { kind: shape_kind::SPHERE, size: [0.1, 0.0, 0.0], ..Collider::default() };
        w.create(oid(BALL), Some(oid(FOLDER_ROOT)), logic, GENESIS).unwrap();
        w.insert(oid(BALL), Transform::local([1.0, 0.0, 0.0])).unwrap();
        w.insert(oid(BALL), dynamic).unwrap();
        w.insert(oid(BALL), sphere).unwrap();
        w.create(oid(PART), Some(oid(BALL)), logic, GENESIS).unwrap();
        w.insert(oid(PART), Transform::local([0.0, 0.2, 0.0])).unwrap();
        w.insert(oid(PART), sphere).unwrap();
        w.create(oid(LIVE), None, logic, GENESIS).unwrap();
        w.insert(oid(LIVE), Transform::at(pos(0.0, 1.0, 0.0))).unwrap();
        w.insert(oid(LIVE), dynamic).unwrap();
        w.insert(oid(LIVE), sphere).unwrap();
        w.create(oid(BODY), None, logic, GENESIS).unwrap();
        w.insert(oid(BODY), Transform::at(pos(0.0, 0.0, 0.0))).unwrap();
        w.insert(oid(BODY), Player { owner: MemberKey([5; 32]), ..Player::default() }).unwrap();
        w
    }

    fn acts() -> StageActs {
        StageActs { shape_limit: 1000, ..StageActs::default() }
    }

    fn ids(from: u128) -> impl FnMut() -> ObjectId {
        let mut n = from;
        move || {
            n += 1;
            oid(n)
        }
    }

    const UNIT: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

    fn copy(w: &mut World, a: &StageActs, source: u128) -> Result<Vec<ObjectId>, ActError> {
        let fits = |s: &SimStore, n: usize| a.shapes_fit(s, n, || None);
        a.copy(&mut w.store, oid(source), pos(3.0, 2.0, 1.0), UNIT, fits, &mut ids(100))
    }

    fn is_fault<T>(r: Result<T, ActError>) -> bool {
        matches!(r, Err(ActError::Fault(_)))
    }

    fn is_refused<T>(r: Result<T, ActError>) -> bool {
        matches!(r, Err(ActError::Refused(_)))
    }

    #[test]
    fn a_copy_is_the_subtree_whole_as_a_live_root_at_the_new_pose() {
        let mut w = world();
        let made = copy(&mut w, &acts(), BALL).expect("copied");
        assert_eq!(made, vec![oid(101), oid(102)]);
        let s = &w.store;
        assert_eq!(s.parent(oid(101)), None, "a root");
        assert_eq!(s.parent(oid(102)), Some(oid(101)));
        assert!(!inert_in(s, oid(101)), "live");
        let t = s.world_transform(oid(101)).unwrap();
        assert_eq!((t.pos - pos(3.0, 2.0, 1.0)).0, [0.0; 3]);
        assert_eq!(s.get::<Transform>(oid(102)).unwrap().pos, [0.0, 0.2, 0.0], "a child keeps its local pose");
        assert_eq!(s.get::<RigidBody>(oid(101)), s.get::<RigidBody>(oid(BALL)));
        assert_eq!(s.get::<Collider>(oid(102)), s.get::<Collider>(oid(PART)));
        assert!(s.exists(oid(BALL)), "the source stays");
    }

    /// What a script makes or copies says when, as what an edit makes does, for a player and for world logic alike.
    #[test]
    fn what_a_script_makes_was_made_now() {
        let mut w = world();
        let player = MemberKey([5; 32]);
        w.create(oid(40), None, player, GENESIS).unwrap();
        w.set_steps_before(6_390);
        w.set_frame(pe_core::Frame(10));
        let made = w.logic_stage(|store, _, _, _, acts| {
            let mut all = Vec::new();
            for (spawner, new) in [(40, 200), (LIVE, 300)] {
                let by = acts.giver(store, oid(spawner));
                store.create(oid(new)).unwrap();
                let copy =
                    acts.copy(store, oid(BALL), pos(3.0, 2.0, 1.0), UNIT, |_, _| true, &mut ids(new)).expect("copied");
                for new in [vec![oid(new)], copy] {
                    acts.give(store, by, &new, &mut Guests::default());
                    all.extend(new.iter().map(|&x| (store.node(x).creator, store.node(x).made)));
                }
            }
            all
        });
        assert_eq!(made, [[(player, 100); 3], [(MemberKey::LOGIC, 100); 3]].concat());
    }

    /// A template that is off is copied as any other (logic.md 3.2a). The copy has the source's own switch, so it is on if only
    /// what is above the source is off.
    #[test]
    fn what_is_off_is_copied_with_its_own_switch() {
        use crate::components::Active;
        use crate::switch::off_in;
        let off = Active { on: 0, ..Active::default() };
        for (itself, what) in [(false, "its folder is off"), (true, "it is off itself")] {
            let mut w = world();
            let folder = w.store.parent(oid(BALL)).expect("a template lies in a folder");
            w.store.insert(if itself { oid(BALL) } else { folder }, off).unwrap();
            assert!(off_in(&w.store, oid(BALL)), "{what}");
            let made = copy(&mut w, &acts(), BALL).expect("copied");
            assert!(made.iter().all(|&o| off_in(&w.store, o) == itself), "{what}");
        }
    }

    /// A machine's own parts are the copy's in the copy; what it shares with the world stays shared (3.2).
    #[test]
    fn a_copy_s_links_point_at_its_own_parts() {
        let mut w = world();
        let desc = crate::test_util::link_desc();
        let c = desc.id();
        w.store.register(desc).unwrap();
        let row = |to: [u128; 3]| bytemuck::bytes_of(&to.map(oid)).to_vec();
        w.store.insert_raw(c, oid(BALL), &row([PART, LIVE, 0])).unwrap();
        w.store.insert_raw(c, oid(PART), &row([BALL, PART, 999])).unwrap();
        copy(&mut w, &acts(), BALL).expect("copied");
        assert_eq!(w.store.get_raw(c, oid(101)), Some(&row([102, LIVE, 0])[..]));
        assert_eq!(w.store.get_raw(c, oid(102)), Some(&row([101, 102, 999])[..]));
        assert_eq!(w.store.get_raw(c, oid(BALL)), Some(&row([PART, LIVE, 0])[..]), "the source is as it was");
    }

    /// What a script's links last saw on the source says nothing of its copy (logic.md 3.7).
    #[test]
    fn a_copy_has_no_marks() {
        use pe_sim::{ComponentDesc, FieldDesc, FieldKind};
        let mut w = world();
        let desc = |id: u128, name: &str| {
            ComponentDesc::new(ComponentId(id), name, vec![FieldDesc::new("glow", FieldKind::U32, 0, 4)]).unwrap()
        };
        let own = [desc(1 << 40, crate::script::MARKS_NAME), desc((1 << 40) + 1, "Glow")];
        for d in &own {
            w.store.register(d.clone()).unwrap();
            w.store.insert_raw(d.id(), oid(BALL), &[1; 16]).unwrap();
        }
        let made = copy(&mut w, &acts(), BALL).expect("copied");
        assert_eq!(own.each_ref().map(|d| w.store.get_raw(d.id(), made[0]).is_some()), [false, true]);
    }

    /// A chime made from a playing template an hour on starts where the template was left (@world-model).
    #[test]
    fn a_copy_of_a_template_s_song_starts_now() {
        use crate::components::Playback;
        let mut w = world();
        let song = Playback { position: 7, anchor: 0, duration: 1_000_000, period: 0, playing: 1, _pad: 0 };
        w.insert(oid(BALL), song).unwrap();
        w.set_frame(pe_core::Frame(216_000));
        copy(&mut w, &acts(), BALL).expect("copied");
        assert_eq!(w.store.get::<Playback>(oid(101)), Some(&Playback { anchor: 216_000, ..song }));
    }

    #[test]
    fn a_copy_of_a_gone_or_live_source_is_refused() {
        let mut w = world();
        assert!(is_refused(copy(&mut w, &acts(), 999)), "gone");
        assert!(is_refused(copy(&mut w, &acts(), LIVE)), "live: v0.1.2 copies inert objects only");
    }

    /// (The user, 2026-12-24) A script that names a template copies it though it is switched off. The copy is off if the
    /// template itself was, and on if only its folder was.
    #[test]
    fn a_copy_of_what_is_switched_off_is_made() {
        use crate::components::Active;
        for (at, copied_off) in [(BALL, true), (FOLDER_ROOT, false)] {
            let mut w = world();
            w.insert(oid(at), Active { on: 0, ..Active::default() }).unwrap();
            let made = copy(&mut w, &acts(), BALL).expect("copied");
            assert_eq!(w.off(made[0]), copied_off, "{at}");
        }
    }

    #[test]
    fn a_copy_never_makes_a_marker() {
        let mut w = world();
        assert!(is_fault(copy(&mut w, &acts(), FOLDER_ROOT)), "the template folder itself");
        let text = w.blobs().put(crate::templates::FOLDER.as_bytes());
        w.insert(oid(BALL), Name { text }).unwrap();
        assert!(is_fault(copy(&mut w, &acts(), BALL)), "a source named as a template folder: its copy would be one");
        let mut w = world();
        w.insert(oid(PART), Name { text }).unwrap();
        assert!(copy(&mut w, &acts(), BALL).is_ok(), "the name below the root makes no root");
        let mut w = world();
        w.insert(oid(PART), crate::components::Folder::default()).unwrap();
        assert!(is_fault(copy(&mut w, &acts(), BALL)), "a Folder row below");
    }

    #[test]
    fn a_copy_of_a_hand_player_protection_or_limits_faults() {
        let hand = |w: &mut World| w.store.insert(oid(PART), <Hand as bytemuck::Zeroable>::zeroed()).unwrap();
        let player = |w: &mut World| w.store.insert(oid(PART), Player::default()).unwrap();
        let protection = |w: &mut World| w.store.insert(oid(PART), Protection { owner: MemberKey([9; 32]) }).unwrap();
        let limits = |w: &mut World| {
            crate::components::register_limits(&mut w.store);
            w.store.insert(oid(PART), crate::components::Limits { max_shapes: 9 }).unwrap();
        };
        type Setup = dyn Fn(&mut World);
        let cases: [(&str, &Setup); 4] =
            [("hand", &hand), ("player", &player), ("protection", &protection), ("limits", &limits)];
        for (what, f) in cases {
            let mut w = world();
            f(&mut w);
            assert!(is_fault(copy(&mut w, &acts(), BALL)), "{what}");
        }
    }

    #[test]
    fn a_copy_past_the_shape_limit_is_refused_and_a_bad_rotation_faults() {
        let mut w = world();
        let full = StageActs { shape_limit: w.store.count(ids::COLLIDER) + 1, ..acts() };
        assert!(is_refused(copy(&mut w, &full, BALL)), "two shapes over a room for one");
        // Where the limit goes by cell, what the cell has decides.
        assert!(full.shapes_fit(&w.store, 2, || Some(full.shape_limit - 2)));
        assert!(!full.shapes_fit(&w.store, 2, || Some(full.shape_limit - 1)));
        let bad =
            acts().copy(&mut w.store, oid(BALL), pos(0.0, 0.0, 0.0), [0.0, 0.0, 0.0, 2.0], |_, _| true, &mut ids(100));
        assert!(is_fault(bad), "not a unit quaternion");
        let taken = acts().copy(&mut w.store, oid(BALL), pos(0.0, 0.0, 0.0), UNIT, |_, _| true, &mut ids(LIVE - 1));
        assert!(is_refused(taken), "an id already taken");
        assert!(!w.store.exists(oid(LIVE + 1)), "nothing made");
        let gone = crate::world::Tombstone {
            by: pe_core::EntryRef::default(),
            frame: pe_core::Frame(0),
            expires: pe_core::Frame(9),
            cell: None,
            elsewhere: Vec::new(),
            parent: None,
            owner: None,
            world: None,
            node: pe_sim::Node::default(),
            rows: vec![],
            modes: vec![],
        };
        let tombstoned = StageActs { tombstones: Arc::new([(oid(102), gone)].into_iter().collect()), ..acts() };
        assert!(is_refused(copy(&mut w, &tombstoned, BALL)), "an id with a tombstone, as the edit Copy refuses");
        assert!(!w.store.exists(oid(101)), "nothing made");
    }

    #[test]
    fn a_velocity_needs_a_live_dynamic_body_and_a_held_one_is_refused() {
        let w = world();
        assert_eq!(acts().velocity(&w.store, oid(LIVE)), Ok(()));
        assert!(is_refused(acts().velocity(&w.store, oid(999))), "gone");
        let held = StageActs { held: BTreeSet::from([oid(LIVE)]), ..acts() };
        assert!(is_refused(held.velocity(&w.store, oid(LIVE))), "held");
        assert!(is_fault(acts().velocity(&w.store, oid(BODY))), "no Body");
        assert!(is_fault(acts().velocity(&w.store, oid(BALL))), "inert");
        let mut w = world();
        w.store.insert(oid(LIVE), RigidBody::STATIC_DEFAULT).unwrap();
        assert!(is_fault(acts().velocity(&w.store, oid(LIVE))), "static");
    }

    #[test]
    fn a_place_moves_only_a_player_body_and_its_prev_feet_with_it() {
        let mut w = world();
        let feet = pos(4.0, 1.0, -2.0);
        let by = Giver::of(&w.store, oid(BODY), None);
        assert_eq!(acts().place(&mut w.store, &[1; 32], by, oid(BODY), feet), Ok(()));
        assert_eq!((w.store.world_transform(oid(BODY)).unwrap().pos - feet).0, [0.0; 3]);
        assert_eq!(w.store.get::<Player>(oid(BODY)).unwrap().prev_feet, (feet - Pos::ORIGIN).0, "no reach slack");
        assert!(is_refused(acts().place(&mut w.store, &[1; 32], by, oid(999), feet)), "gone");
        assert!(is_fault(acts().place(&mut w.store, &[1; 32], by, oid(LIVE), feet)), "not a player body");
    }

    #[test]
    fn a_pos_row_out_of_range_is_none() {
        let row = bytemuck::bytes_of(&pos(1.0, 2.0, 3.0).to_row()).to_vec();
        assert_eq!(pos_from_row(&row), Some(pos(1.0, 2.0, 3.0)));
        let mut bad = row.clone();
        bad[24..32].copy_from_slice(&(-1.0f64).to_le_bytes());
        assert_eq!(pos_from_row(&bad), None);
        assert_eq!(pos_from_row(&row[..40]), None);
    }
}
