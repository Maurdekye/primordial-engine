//! A member's graceful leave (world-model.md 2.4, 8; @coordinator-opus, after
//! @fable-reviewer): the world side of a final `Leave` entry, applied at its stamp on every replica, as
//! [`World::admit`] applies a join.

use std::sync::Arc;

use pe_core::{EntryRef, MemberKey, ObjectId};
use pe_seams::Version;
use pe_sim::Place;

use crate::components::{Hand, Player, ids};
use crate::world::{Tombstone, World, WorldError};

/// What [`World::leave`] did, each list in id (or asset) order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LeaveReport {
    /// The leaver's hands, removed outright: no tombstone, so no edit can undelete one.
    pub hands: Vec<ObjectId>,
    /// Objects whose claim by the leaver ended. Nothing else about them changes: an object keeps its velocity.
    pub released: Vec<ObjectId>,
    /// Children of a hand, moved to the hand's parent (a root, for M1's root hands), keeping their world pose and
    /// the hand's child order; and what edits put under the leaver's body's drawn shape, moved to the roots keeping
    /// their world pose.
    pub moved: Vec<ObjectId>,
    /// The leaver's player bodies (8.2), removed outright after its hands, with their Move packs: each body and then
    /// the rest of its subtree (its drawn shape, once what edits put under it has moved out), as `SimStore::subtree`
    /// lists them.
    pub bodies: Vec<ObjectId>,
    /// Objects still live whose `Node` record the leave wrote (L4 (b)), in id order: the moved children, as
    /// pe-sim's node log lists them.
    pub touched: Vec<ObjectId>,
}

impl World {
    /// `member`'s graceful leave, from its final `Leave` entry `entry`, applied at the entry's stamp (every replica
    /// at the same frame, in agreed order). All or nothing. Its only error is `NotAMember`, for a key that holds no
    /// permission bits; every step below is infallible, so pe-replica treats any other `Err` as a bug. In order:
    /// 1. each hand the member owns: its children move to the hand's parent, keeping world pose and order, then the
    ///    hand is removed outright, with its hand pack; a deleted hand of the member's leaves no tombstone behind;
    ///    then its player body, if the preset gave it one (8.2): what edits put under its drawn shape becomes roots
    ///    keeping their world pose, and the body is removed outright with its drawn shape and its Move pack;
    /// 2. every claim by the member ends, as a release does (7.2: no cooldown);
    /// 3. the member's input rows go: its cooldowns, its push window and its published per-player values (7.4), so a
    ///    later readmission starts clean;
    /// 4. its permission bits are dropped;
    /// 5. pending script commits are left to 6.2a: the voters stay those at `c` (an attestation the leaver gave
    ///    still counts), and one whose quorum the leave makes unreachable is voided at this frame's end by the shared
    ///    void rule (`QuorumUnreachable`); the leaver's own voids as `AuthorRevokedAtActivation` if it reaches its
    ///    quorum, else as `QuorumUnreachable` or, at `D`, `Unattested` (world-model.md 2.4).
    ///
    /// Everything else the member made or set stays: its objects, and the protections it set (nobody can lift those
    /// until agent powers lets an admin clear a lock, world-model.md 2.4).
    pub fn leave(&mut self, member: MemberKey, entry: EntryRef) -> Result<LeaveReport, WorldError> {
        if !self.members.contains_key(&member) {
            return Err(WorldError::NotAMember(member));
        }
        let v = Version { entry, op: 0 };
        let mut w = self.clone();
        w.store.begin_node_log();
        let mut report = LeaveReport::default();
        let hands: Vec<ObjectId> =
            // In a part: those here go, the others where they are.
            w.store.iter::<Hand>().filter(|(_, h)| h.owner == member).map(|(id, _)| id).collect();
        let bodies: Vec<ObjectId> = if w.store.registry().get(ids::PLAYER).is_some() {
            // In a part: those here go, the others where they are.
            w.store.iter::<Player>().filter(|(_, p)| p.owner == member).map(|(b, _)| b).collect()
        } else {
            Vec::new()
        };
        // In a part: what they held here. The rest is let go of where it is.
        report.released = w.claims.iter().filter(|(_, c)| c.member == member).map(|(&o, _)| o).collect();
        w.take_hands_and_bodies(member, hands, bodies, v, &mut report);
        // A hand of the member's that an edit deleted lies in a tombstone: drop it, so no `Undelete` brings back a
        // hand owned by a non-member (@chunks-reviewer's L2).
        let ghost = |t: &Tombstone| {
            t.rows.iter().any(|(c, bytes, _)| {
                *c == ids::HAND
                    && bytes.len() == size_of::<Hand>()
                    && bytemuck::pod_read_unaligned::<Hand>(bytes).owner == member
            })
        };
        let ghosts: Vec<ObjectId> =
            // In a part: each row by itself, and those of what is here are.
            w.tombstones.with(&[ids::HAND]).filter(|(_, t)| ghost(t)).map(|(id, _)| id).collect();
        if !ghosts.is_empty() {
            let t = Arc::make_mut(&mut w.tombstones);
            for id in &ghosts {
                t.remove(id);
            }
        }
        report.moved.sort();
        // In a part: as above.
        if w.claims.values().any(|c| c.member == member) {
            Arc::make_mut(&mut w.claims).retain(|_, c| c.member != member);
        }
        if w.arrivals.contains_key(&member) {
            Arc::make_mut(&mut w.arrivals).remove(&member);
        }
        let t = Arc::make_mut(&mut w.inputs);
        t.cooldowns.retain(|(m, _), _| *m != member);
        t.pushes.remove(&member);
        // Its published values stay (logic.md 7.4, Q-A2): gathers count only members, so they stop counting it, but
        // `Latest` may still read it. They go with their object, or when the field stops being decoupled.
        let others = self.members.keys().copied().filter(|m| *m != member && *m != MemberKey::LOGIC).collect();
        let came = self.came(&member);
        w.present.leave(member, came, w.frame(), w.rate.hz(), others);
        w.present.taken_out_by(member, w.frame(), entry);
        w.members_changed_from(Arc::clone(&self.members));
        w.set_member(member, 0);
        w.settle_apart(&self.store);
        report.touched = w.store.take_node_log();
        *self = w;
        Ok(report)
    }

    /// Takes `member`'s `hands` and player `bodies` out, as [`Self::leave`] says at 1: the claims made with those hands end, and on
    /// them. The caller notes what it writes.
    pub(crate) fn take_hands_and_bodies(
        &mut self,
        member: MemberKey,
        hands: Vec<ObjectId>,
        bodies: Vec<ObjectId>,
        v: Version,
        report: &mut LeaveReport,
    ) {
        let step = self.steps();
        let mut n = 0;
        for &h in &hands {
            // A body's hand's children go past the body, which goes below: they become roots (8.2).
            let parent = self.store.parent(h).filter(|&p| self.store.get_raw(ids::PLAYER, p).is_none());
            let kids: Vec<ObjectId> = self.store.children(h).collect();
            for &c in &kids {
                // A final Leave must apply on every replica, so the move can't fail: if keeping the world pose under
                // the hand's parent is refused (a rewritten transform past the limits), the child becomes a root
                // keeping its world pose, and failing that a root keeping its local transform, which needs no
                // rewrite (@chunks-reviewer's L1).
                let last = Place::last(step, member.0[0], 0, n);
                n += 1;
                let up = self.store.set_parent_keep_world(c, parent, Some(last));
                let moved = up
                    .or_else(|_| self.store.set_parent_keep_world(c, None, None))
                    .or_else(|_| self.store.set_parent(c, None, None));
                debug_assert!(moved.is_ok(), "a hand's child always moves up: {moved:?}");
                self.touch(c, v);
                report.moved.push(c);
            }
            let gone = self.store.destroy(h);
            debug_assert!(gone.is_ok(), "the hand is live: {gone:?}");
            let t = Arc::make_mut(&mut self.inputs);
            t.packs.remove(&h);
            t.body_packs.remove(&h);
            t.fingers.remove(&h);
        }
        // Then its player body (8.2) with its drawn shape: a body's children are all logic's, since no edit puts
        // anything directly under a body, and its hands went above. What an edit put under one of those children
        // (under the drawn shape, one level below the body) is its editor's, not logic's: it becomes a root keeping
        // its world pose, as a hand's child does, with its subtree, its claims and its rows (pe-review-astra's area 02
        // §1; @coordinator-opus's ruling (a)). The body goes with its Move pack.
        let mut gone_with: Vec<ObjectId> = Vec::new();
        for &b in &bodies {
            let logic: Vec<ObjectId> = self.store.children(b).collect();
            for d in logic {
                let kids: Vec<ObjectId> = self.store.children(d).collect();
                for c in kids {
                    // Infallible as a hand's child's move is: keeping the world pose, else the local transform.
                    let moved = self
                        .store
                        .set_parent_keep_world(c, None, None)
                        .or_else(|_| self.store.set_parent(c, None, None));
                    debug_assert!(moved.is_ok(), "a drawn shape's child always becomes a root: {moved:?}");
                    self.touch(c, v);
                    report.moved.push(c);
                }
            }
            gone_with.extend(self.store.subtree(b));
            let gone = self.store.destroy(b);
            debug_assert!(gone.is_ok(), "the body is live: {gone:?}");
            let t = Arc::make_mut(&mut self.inputs);
            t.moves.remove(&b);
            t.grounds.remove(&b);
        }
        // The removed objects' per-player rows go with them: these objects leave no tombstone, so nothing else would
        // drop them (logic.md 7.4; @world-model's M1). A body's subtree can hold script components with per-player
        // fields.
        if hands.iter().chain(&gone_with).any(|o| self.per_player.names(*o)) {
            let t = Arc::make_mut(&mut self.per_player);
            for o in hands.iter().chain(&gone_with) {
                t.drop_object(*o);
            }
        }
        self.forget_happened(&hands);
        self.forget_happened(&gone_with);
        self.forget_stops(hands.iter().chain(&gone_with));
        let ends = |o: &ObjectId, hand: &ObjectId| hands.contains(hand) || hands.contains(o);
        // In a part: each row by itself, and those of what is here are.
        if self.claims.iter().any(|(o, c)| ends(o, &c.hand)) {
            Arc::make_mut(&mut self.claims).retain(|o, c| !ends(o, &c.hand));
        }
        // That they are gone is no guess, whatever was one about them: everybody takes them out by the same entry, or for the same newest arrival. Nobody could ever say how something is that is
        // nowhere, so their marks would stay for good, and with them those of the places they were in, and nothing would settle any more (case 45, @engine-architect, @chunks-reviewer). What they
        // touched or held keeps its own.
        self.are_certain(hands.iter().chain(&gone_with).copied());
        report.hands.extend(hands);
        report.bodies.extend(gone_with);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use pe_core::{EntryRef, Frame, Hash, MemberKey, ObjectId, Pos};
    use pe_sim::ComponentId;

    use crate::per_player::{FeedKey, FeedValue, Mode, ModeKey, ModeRow, Selector};
    use crate::preset::{m1_line, plane_on};
    use crate::{BlobStore, perm};

    /// The scripts' member list (logic.md 7.5): a frame's joins and leaves from the agreed log, until its end. A key
    /// that leaves and comes back within the frame is no change, and setting a world up is none either.
    #[test]
    fn the_member_list_holds_this_frame_s_joins_and_leaves() {
        let [a, b, c] = [1, 2, 3].map(|k| MemberKey([k; 32]));
        let line = m1_line();
        let mut w = plane_on(line, 1, BlobStore::default(), Pos::ORIGIN);
        w.admit(line, a, perm::ADMIN | perm::EDITOR, Frame(0), Pos::ORIGIN).unwrap();
        w.admit(line, b, perm::EDITOR, Frame(0), Pos::ORIGIN).unwrap();
        let entry = |n| EntryRef(Hash([n; 32]));
        let list = |present: &[MemberKey], joined: &[MemberKey], left: &[MemberKey]| crate::MemberList {
            present: present.to_vec(),
            joined: joined.to_vec(),
            left: left.to_vec(),
        };
        assert_eq!(w.member_list(), list(&[a, b], &[], &[]), "genesis is no join");
        w.admission(line, c, perm::EDITOR, Frame(1), Pos::ORIGIN).unwrap();
        w.leave(b, entry(1)).unwrap();
        assert_eq!(w.member_list(), list(&[a, c], &[c], &[b]));
        w.admission(line, b, perm::EDITOR, Frame(1), Pos::ORIGIN).unwrap();
        assert_eq!(w.member_list(), list(&[a, b, c], &[c], &[]), "b is back within the frame");
        w.admission(line, a, perm::EDITOR, Frame(1), Pos::ORIGIN).unwrap();
        assert!(w.leave(MemberKey([9; 32]), entry(2)).is_err());
        assert_eq!(w.member_list(), list(&[a, b, c], &[c], &[]), "neither changed who is here");
        w.end_frame(Frame(1));
        assert_eq!(w.member_list(), list(&[a, b, c], &[], &[]), "only for the frame it happened in");
    }

    /// A leave removes its hands and its body's subtree without tombstones, so their per-player rows go with them,
    /// in both tables, other members' published values included; rows on other objects stay (@world-model's M1).
    #[test]
    fn a_leave_drops_the_per_player_rows_of_the_objects_it_removes() {
        let (ka, kb) = (MemberKey([1; 32]), MemberKey([2; 32]));
        let line = m1_line();
        let mut w = plane_on(line, 1, BlobStore::default(), Pos::ORIGIN);
        w.admit(line, ka, perm::ADMIN | perm::EDITOR, Frame(0), Pos::ORIGIN).unwrap();
        let hands_b = w.admit(line, kb, perm::EDITOR, Frame(0), Pos::ORIGIN).unwrap();
        // B's body's drawn shape, a child of its body, and one of B's hands; and A's body, which stays.
        let shape_b = ObjectId::body(line, kb, 1, Frame(0));
        let body_a = ObjectId::body(line, ka, 0, Frame(0));
        assert!(w.store.exists(shape_b) && w.store.exists(body_a));
        let c = ComponentId(2000);
        let row = ModeRow { mode: Mode::Decoupled, selector: Selector::Latest };
        let t = Arc::make_mut(&mut w.per_player);
        for o in [shape_b, hands_b[0], body_a] {
            t.modes.insert(ModeKey { component: c, field: 0, object: Some(o) }, row);
            t.feed.insert(
                FeedKey { object: o, component: c, field: 0, member: ka },
                FeedValue { value: vec![7; 4], frame: Frame(1), index: 0 },
            );
        }
        t.modes.insert(ModeKey { component: c, field: 0, object: None }, row);
        let r = w.leave(kb, EntryRef(Hash([0x1e; 32]))).unwrap();
        assert!(r.bodies.contains(&shape_b), "{r:?}");
        let objects: Vec<_> = w.per_player.modes.keys().map(|k| k.object).collect();
        assert_eq!(objects, vec![None, Some(body_a)]);
        let fed: Vec<_> = w.per_player.feed.keys().map(|k| k.object).collect();
        assert_eq!(fed, vec![body_a]);
    }

    /// A leaver's published values stay (logic.md 7.4, Q-A2: "leavers drop out of gathers; latest may still be
    /// theirs"): gathers count members only, so they no longer count it, but `Latest` may still read it.
    #[test]
    fn a_leavers_published_value_stays_so_the_latest_may_still_be_theirs() {
        let (ka, kb) = (MemberKey([1; 32]), MemberKey([2; 32]));
        let line = m1_line();
        let mut w = plane_on(line, 1, BlobStore::default(), Pos::ORIGIN);
        w.admit(line, ka, perm::ADMIN | perm::EDITOR, Frame(0), Pos::ORIGIN).unwrap();
        w.admit(line, kb, perm::EDITOR, Frame(0), Pos::ORIGIN).unwrap();
        let body_a = ObjectId::body(line, ka, 0, Frame(0));
        let c = ComponentId(2000);
        let t = Arc::make_mut(&mut w.per_player);
        t.modes.insert(
            ModeKey { component: c, field: 0, object: Some(body_a) },
            ModeRow { mode: Mode::Decoupled, selector: Selector::Latest },
        );
        for (member, frame) in [(ka, 1), (kb, 2)] {
            t.feed.insert(
                FeedKey { object: body_a, component: c, field: 0, member },
                FeedValue { value: vec![frame as u8; 4], frame: Frame(frame), index: 0 },
            );
        }
        w.leave(kb, EntryRef(Hash([0x1e; 32]))).unwrap();
        let fed: Vec<_> = w.per_player.feed.keys().map(|k| k.member).collect();
        assert_eq!(fed, vec![ka, kb], "B's value is still the latest");
        assert!(!w.members.contains_key(&kb), "but B is no member, so no gather counts it");
    }
}
