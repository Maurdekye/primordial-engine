//! The calls pe-replica's `WorldModel` adapter makes on a [`World`] (replica.md 8.1; agreed with @vdw-physics): what the physics reads, what the replica writes back, the settings, and a stand-in root until the
//! BLAKE3 tree (6) replaces it behind the same call.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use pe_core::commit::Hasher;
use pe_core::{Hash, ObjectId, Pos};
use pe_seams::{Frame, SimRate, Trie};
use pe_sim::transform::quat_normalize;
use pe_sim::{Component, Transform, WorldTransform};

use crate::components::{Active, BodyState, Collider, Name, RigidBody};
use crate::world::{Claim, RowsOf, World, depth};

/// The world settings the physics takes (replica.md 8.1).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    pub rate: SimRate,
    /// Metres per second squared, in the world frame.
    pub gravity: [f32; 3],
    /// The domain's physics origin (4.2): bodies are simulated at `pos - origin`.
    pub origin: Pos,
    /// Whether meshes and hulls, the shapes built from simulation blobs (3.2), are built (6.6, config item 8). Off,
    /// a mesh or hull shape is unbuildable.
    pub blob_shapes: bool,
    /// Which kind of body players have (6.6, config item 9).
    pub player_kind: crate::player::PlayerKind,
}

/// The default gravity: 9.81 m/s² down the world's y axis.
pub const GRAVITY: [f32; 3] = [0.0, -9.81, 0.0];

impl World {
    /// The claims (7.2), in the held objects' id order.
    pub fn claims(&self) -> impl Iterator<Item = (ObjectId, Claim)> + '_ {
        // In a part: of what is here.
        self.claims.iter().map(|(&o, &c)| (o, c))
    }

    /// Every physical object, in id order: one with a `Body` that is there and at least one `Collider` that is
    /// ([`crate::switch`]), its own or a compound child's (a descendant reached without passing another such `Body`), that
    /// is not inert (under a template folder, [`crate::templates`]).
    pub fn physical(&self) -> Vec<ObjectId> {
        // In a part: what is here is what is stepped here.
        self.store.iter::<RigidBody>().map(|(id, _)| id).filter(|&id| self.is_physical(id)).collect()
    }

    /// Whether `id` is one of [`World::physical`]'s.
    pub fn is_physical(&self, id: ObjectId) -> bool {
        RigidBody::on(&self.store, id).is_some() && self.has_shape(id) && !self.inert(id)
    }

    /// A key for [`World::physical`]'s result: equal keys, from any two states of any worlds in this process, mean
    /// equal results (pe-sim's [`SimStore::column_gens`](pe_sim::SimStore::column_gens)). It covers everything
    /// `physical` reads: the `Body`, `Collider` and `Active` rows, whose switches count, the hierarchy (`Node` rows, which
    /// also come and go with the objects), and `Folder` and `Name` rows (a folder makes its subtree inert, by its row or as
    /// the template folder by its name). A key that differs says
    /// only that the result may have changed. For pe-replica's stale-body pass (E4); never hashed or sent.
    pub fn physical_key(&self) -> [u64; 6] {
        let s = &self.store;
        [
            s.column_gens(RigidBody::ID).1,
            s.column_gens(Collider::ID).1,
            s.column_gens(pe_sim::ComponentId::NODE).1,
            s.column_gens(Name::ID).1,
            s.column_gens(Active::ID).1,
            s.column_gens(crate::components::ids::FOLDER).0,
        ]
    }

    /// `id`'s collider, if it has one and both are switched on: one that is off counts as absent.
    pub fn solid(&self, id: ObjectId) -> Option<&Collider> {
        crate::switch::get_on(&self.store, id)
    }

    fn has_shape(&self, body: ObjectId) -> bool {
        let mut stack = vec![body];
        while let Some(x) = stack.pop() {
            if self.solid(x).is_some() {
                return true;
            }
            stack.extend(self.store.children(x).filter(|&c| RigidBody::on(&self.store, c).is_none()));
        }
        false
    }

    /// Repairs out-of-limit transforms that trusted code wrote (3.3), and returns how many: nonzero is a fault.
    pub fn maintain_transforms(&mut self) -> usize {
        self.store.maintain_transforms()
    }

    /// After the frame's player moves (8.2): each player body with the dynamic body its move stood on, `None` for none
    /// (pe-physics `player_ground`). A ground counts until [`crate::player::GROUND_MS`] after the frame it was last
    /// stood on, so `grab_check` refuses a claim of it ([`pe_seams::Reason::Supports`], 8.1) through a jump or a wobble;
    /// one on a newer ground replaces it. A body without a `Player` row is skipped. A trusted write, in the hand-packs
    /// table only while some ground counts.
    /// The ground row of player body `body` (8.1's `Supports`): the dynamic body it last stood on and the last frame
    /// that still counts, if one counts. What [`World::write_grounds`] wrote; for tests and diagnostics.
    pub fn ground_of(&self, body: ObjectId) -> Option<(ObjectId, pe_core::Frame)> {
        self.inputs.grounds.get(&body).copied()
    }

    pub fn write_grounds(&mut self, grounds: &[(ObjectId, Option<ObjectId>)]) {
        let set: Vec<(ObjectId, ObjectId)> = grounds
            .iter()
            .filter_map(|&(body, ground)| Some((body, ground?)))
            .filter(|&(body, _)| self.store.has::<crate::components::Player>(body))
            .collect();
        if set.is_empty() {
            return;
        }
        let now = self.frame();
        let until =
            pe_core::Frame(now.0.saturating_add(crate::input::frames(crate::player::GROUND_MS, self.rate.hz())));
        let t = std::sync::Arc::make_mut(&mut self.inputs);
        for (body, ground) in set {
            t.grounds.insert(body, (ground, until));
        }
    }

    /// The replica's write-back (replica.md 3, step 7): each body's new world pose. Each is converted to a local
    /// transform against its frame's final world pose, parents first, so the result does not depend on the order
    /// of `poses`; local scale is kept exactly. A trusted write: row versions do not move (7.3). Returns, in id
    /// order, the objects nothing was written for: no such object or `Transform`, or a pose its frame cannot hold
    /// in range (4.3).
    pub fn write_poses(&mut self, poses: &[(ObjectId, Pos, [f32; 4])]) -> Vec<ObjectId> {
        let mut poses = poses.to_vec();
        poses.sort_by_key(|&(id, ..)| id);
        // An id given twice is refused, both times, so the result never depends on the order of `poses`
        // (@chunks-reviewer's Low 1).
        let mut refused: Vec<ObjectId> = poses.windows(2).filter(|w| w[0].0 == w[1].0).map(|w| w[0].0).collect();
        refused.dedup();
        if !refused.is_empty() {
            poses.retain(|(id, ..)| refused.binary_search(id).is_err());
        }
        // The roots in one pass: they have no frame, and may be the others'.
        let ids: Vec<ObjectId> = poses.iter().map(|&(id, ..)| id).collect();
        let (others, not) = self.store.place_roots(&ids, |k, old| {
            let (_, pos, rot) = poses[k];
            Some(placed(pos, rot, old.scale, None))
        });
        refused.extend(not.into_iter().map(|k| ids[k]));
        // What stands in a frame that nothing here moves, as whatever lies in a folder does, in a second one: the frame's world
        // pose is worked out once for all of them.
        let above = self.store.parents(&others.iter().map(|&k| ids[k]).collect::<Vec<_>>());
        let mut frames: BTreeMap<ObjectId, Option<Option<WorldTransform>>> = BTreeMap::new();
        let (mut resting, mut rest) = (Vec::new(), Vec::new());
        for (k, parent) in others.into_iter().zip(above) {
            let frame = parent.and_then(|p| *frames.entry(p).or_insert_with(|| self.frame_at_rest(p, &ids)));
            match frame {
                Some(frame) => resting.push((k, frame)),
                None => rest.push(k),
            }
        }
        let at: Vec<ObjectId> = resting.iter().map(|&(k, _)| ids[k]).collect();
        let not = self.store.place_many(
            &at,
            |n| resting[n].1.is_some(),
            |n, old| {
                let (k, frame) = &resting[n];
                let (_, pos, rot) = poses[*k];
                Some(placed(pos, rot, old.scale, frame.as_ref()))
            },
        );
        refused.extend(not.into_iter().map(|n| at[n]));
        // What hangs on something that moves too, one by one.
        let mut order: Vec<(u32, usize)> = rest.into_iter().map(|k| (depth(&self.store, ids[k]), k)).collect();
        order.sort_unstable();
        for (_, k) in order {
            let (id, pos, rot) = poses[k];
            if !self.place(id, pos, rot) {
                refused.push(id);
            }
        }
        refused.sort_unstable();
        refused
    }

    /// The frame of what lies right under `parent`, by its world pose: `Some(None)` if it has none, and `None` if one of `moved`
    /// (in id order) is `parent` or above it, or if the frame's own pose is out of range.
    fn frame_at_rest(&self, parent: ObjectId, moved: &[ObjectId]) -> Option<Option<WorldTransform>> {
        let (mut at, mut frame) = (Some(parent), None);
        while let Some(a) = at {
            if moved.binary_search(&a).is_ok() {
                return None;
            }
            if frame.is_none() && self.store.has::<Transform>(a) {
                frame = Some(a);
            }
            at = self.store.parent(a);
        }
        match frame {
            Some(f) => self.store.world_transform(f).map(Some),
            None => Some(None),
        }
    }

    /// Writes `id`'s world pose: converted to a local transform against its frame's world pose, keeping its local
    /// scale exactly. A trusted write: row versions do not move. False, writing nothing, if it has no `Transform` or
    /// its frame cannot hold the pose in range (4.3).
    pub(crate) fn place(&mut self, id: ObjectId, pos: Pos, rot: [f32; 4]) -> bool {
        let Some(old) = self.store.get::<Transform>(id).copied() else {
            return false;
        };
        let frame = self.store.frame_of(id);
        let frame_world = match frame {
            Some(f) => match self.store.world_transform(f) {
                Some(w) => Some(w),
                None => return false,
            },
            None => None,
        };
        let local = placed(pos, rot, old.scale, frame_world.as_ref());
        local.validate(frame.is_some()).is_ok() && self.store.insert(id, local).is_ok()
    }

    /// At a cut frame, before the root (replica.md 3.4): every bound body's `BodyState`, and the domain's
    /// `physics_global`. It replaces every `BodyState` row: an object missing from `rows` has none afterwards. A
    /// trusted write. Rows for objects that do not exist are skipped; of repeated ids, the last row stands; a row the
    /// store refuses (a value out of its field's range) is absent afterwards.
    ///
    /// Only the rows that changed are written (L3a, @coordinator-opus): each is compared with the held one and written
    /// only where its bytes differ, and only the bodies that left lose theirs. So an object whose body sleeps keeps its
    /// cached hash, and its row stays shared with the states saved before, also when another body joins or leaves. The result is the full rewrite's: the same ids and bytes in id
    /// order, and the same row versions, since no edit can version a `BodyState` row (apply refuses the component), so
    /// an overwrite keeps the version a fresh row has. A refused row is removed, as the full rewrite leaves it absent.
    pub fn write_physics(&mut self, rows: &[(ObjectId, BodyState)], global: Hash) {
        self.put_body_states(rows);
        self.rows_written(true);
        self.physics_global = global;
    }

    /// The hashes of the domain's static bodies and groups, as pe-physics keeps them, for the root by cell. They go with
    /// each [`World::write_physics`], and what differs from the last ones is all that is looked at.
    pub fn set_bodies(&mut self, statics: Option<Arc<Trie>>, groups: Option<Arc<Trie>>) {
        self.bodies = crate::tree::Bodies { statics, groups };
    }

    /// [`World::write_physics`] from the rows of `last`, a state it was written into: `rows` are the bodies whose row may be
    /// another since, `None` for one that has none now. Every other body's row is shared with `last`, so the next root,
    /// if the last one made was `last`'s, looks at nothing that rests.
    ///
    /// A few of all the rows are then compared with the bodies' own, going round: `after` lists the first few bodies after an
    /// id, and `held` gives a body's row. `false` if one was wrong, now or in an earlier check: [`World::write_physics`] has
    /// to write them all.
    #[must_use]
    pub fn write_physics_since(
        &mut self,
        last: &World,
        rows: &[(ObjectId, Option<BodyState>)],
        global: Hash,
        after: &dyn Fn(Option<ObjectId>, usize) -> Vec<ObjectId>,
        held: &dyn Fn(ObjectId) -> Option<BodyState>,
    ) -> bool {
        if !self.may_keep() {
            return false;
        }
        self.rows_written(true);
        self.store.share_column(&last.store, BodyState::ID);
        for &(id, row) in rows {
            let row = row.filter(|_| self.store.exists(id));
            if !row.is_some_and(|row| self.store.insert(id, row).is_ok()) {
                let _ = self.store.remove_raw(BodyState::ID, id);
            }
        }
        self.physics_global = global;
        self.check_body_rows(after, held)
    }

    /// [`World::write_physics`] at cut `at` for a world with scripts whose root nobody takes there: the same rows, the
    /// same bodies with and without one, but each row's `digest` stays what it was (zero in a new row), and so does
    /// `physics_global`. A script may read a body's speed, sleep timer and awake flag at any frame, so those are every
    /// machine's at every cut, whether it roots that cut or not. It may not read the digest, which only a root needs: the
    /// next [`World::write_physics`] writes every row whole.
    pub fn write_motion(&mut self, rows: &[(ObjectId, BodyState)], at: Frame) {
        let held = |id| self.store.get::<BodyState>(id).map_or([0; 32], |old| old.digest);
        let rows: Vec<(ObjectId, BodyState)> =
            rows.iter().map(|&(id, row)| (id, BodyState { digest: held(id), ..row })).collect();
        self.put_body_states(&rows);
        self.motion_at = Some(at);
        self.rows_written(false);
    }

    /// [`World::write_motion`] where only `rows`' objects may have another row than they hold: each gets its row, or loses
    /// it (`None`). Every other object keeps its own, looked at by nobody.
    pub fn write_motion_of(&mut self, rows: &[(ObjectId, Option<BodyState>)], at: Frame) {
        for &(id, row) in rows {
            let held = self.store.get::<BodyState>(id).copied();
            let row = row.filter(|_| self.store.exists(id));
            let row = row.map(|row| BodyState { digest: held.map_or([0; 32], |h| h.digest), ..row });
            let same = |a: &BodyState, b: &BodyState| bytemuck::bytes_of(a) == bytemuck::bytes_of(b);
            let written = match (held, row) {
                (Some(held), Some(row)) if same(&held, &row) => true,
                (_, Some(row)) => self.store.insert(id, row).is_ok(),
                (_, None) => false,
            };
            if !written && held.is_some() {
                let _ = self.store.remove_raw(crate::components::ids::BODY_STATE, id);
            }
        }
        self.motion_at = Some(at);
        self.rows_written(false);
    }

    /// Whether the `BodyState` rows are those [`World::write_motion`] would write from `rows`, whatever their digests.
    pub fn motion_is(&self, rows: &[(ObjectId, BodyState)]) -> bool {
        let bare = |b: &BodyState| BodyState { digest: [0; 32], ..*b };
        let mut want: Vec<(ObjectId, BodyState)> =
            rows.iter().filter(|(id, _)| self.store.exists(*id)).map(|(id, b)| (*id, bare(b))).collect();
        want.sort_by_key(|&(id, _)| id);
        // In a part: a check of the rows here.
        let held = self.store.iter::<BodyState>().map(|(id, b)| (id, bare(b)));
        let same = |((a, x), (b, y)): ((ObjectId, BodyState), &(ObjectId, BodyState))| {
            a == *b && bytemuck::bytes_of(&x) == bytemuck::bytes_of(y)
        };
        // In a part: a check of the rows here.
        self.store.iter::<BodyState>().count() == want.len() && held.zip(&want).all(same)
    }

    /// Whether `id`'s `BodyState` row is the one [`World::write_motion_of`] would write from `row`, whatever its digest: none
    /// for an object that is gone, or for a state the store refuses.
    pub fn motion_row_is(&self, id: ObjectId, row: Option<BodyState>) -> bool {
        let bare = |b: BodyState| BodyState { digest: [0; 32], ..b };
        let want = row.filter(|row| self.store.exists(id) && row.is_finite()).map(bare);
        match (self.store.get::<BodyState>(id).copied().map(bare), want) {
            (Some(held), Some(want)) => bytemuck::bytes_of(&held) == bytemuck::bytes_of(&want),
            (held, want) => held.is_none() && want.is_none(),
        }
    }

    /// The cut of the last [`World::write_motion`] or [`World::write_motion_of`] on this world's history.
    pub fn motion_at(&self) -> Option<Frame> {
        self.motion_at
    }

    /// What the `BodyState` rows were written from, as noted after the last write of them.
    pub fn rows_of(&self) -> Option<&RowsOf> {
        self.rows_of.as_ref()
    }

    /// Notes what the `BodyState` rows were written from, until the next write of them.
    pub fn note_rows(&mut self, of: Option<RowsOf>) {
        self.rows_of = of;
    }

    /// The objects an undelete brought back since the last write of the `BodyState` rows. They have no row until the next cut,
    /// as new ones, though the physics may never have noticed: one edit can delete an object and bring it back
    /// (@world-chunks). So whoever writes only what changed has to write theirs too.
    ///
    /// - With pe-replica's `masked_jobs` on, a cut in a world without scripts writes no rows and so doesn't empty the list: it
    ///   can hold objects that came back before that cut.
    /// - Whoever wires `World::put_back` into a live world has to note here what it brings back. Only tests call it now.
    pub fn brought_back(&self) -> &Arc<BTreeSet<ObjectId>> {
        &self.brought_back
    }

    /// Puts [`World::brought_back`] as it was, after a write of the rows as they were at a cut before those came back.
    pub fn note_brought_back(&mut self, ids: Arc<BTreeSet<ObjectId>>) {
        self.brought_back = ids;
    }

    fn rows_written(&mut self, digests: bool) {
        self.digests = digests;
        self.rows_of = None;
        if !self.brought_back.is_empty() {
            self.brought_back = Arc::default();
        }
    }

    /// Makes `rows` the `BodyState` rows ([`World::write_physics`]).
    fn put_body_states(&mut self, rows: &[(ObjectId, BodyState)]) {
        let mut want: Vec<(ObjectId, BodyState)> = rows.to_vec();
        want.sort_by_key(|&(id, _)| id);
        want.reverse();
        want.dedup_by_key(|&mut (id, _)| id); // keeps the last row given for an id
        want.reverse();
        want.retain(|&(id, _)| self.store.exists(id));
        // In a part: of what is here.
        let held = self.store.rows(BodyState::ID).map(|(id, _)| id);
        let gone: Vec<ObjectId> = held.filter(|id| want.binary_search_by_key(id, |&(id, _)| id).is_err()).collect();
        for id in gone {
            let _ = self.store.remove_raw(crate::components::ids::BODY_STATE, id);
        }
        for (id, row) in want {
            let old = self.store.get::<BodyState>(id);
            if old.is_some_and(|old| bytemuck::bytes_of(old) == bytemuck::bytes_of(&row)) {
                continue;
            }
            if self.store.insert(id, row).is_err() {
                let _ = self.store.remove_raw(crate::components::ids::BODY_STATE, id);
            }
        }
    }

    /// The domain's `physics_global` record, as the last [`World::write_physics`] set it.
    pub fn physics_global(&self) -> Hash {
        self.physics_global
    }

    pub fn settings(&self) -> Settings {
        Settings {
            rate: self.rate,
            gravity: self.gravity,
            origin: self.origin,
            blob_shapes: self.blob_shapes,
            player_kind: self.player_kind,
        }
    }

    /// Turns the building of meshes and hulls on or off (6.6, config item 8). A trusted call for genesis, like
    /// gravity's: no edit, input or governance op writes it. It stays off in every preset until the ruled criteria
    /// hold (6.6, config item 8): a two-machine run with a mesh body, a join and a repair included; an absent blob
    /// handled as its own local reason; and the join transfer within the join limits.
    pub fn set_blob_shapes(&mut self, on: bool) {
        self.blob_shapes = on;
    }

    /// Which kind of body players have (6.6, config item 9). A trusted call for genesis, like `set_blob_shapes`: no
    /// edit, input or governance op writes it. Called before the world's first member: a hand takes its strength from
    /// the kind when it is made, and keeps it.
    pub fn set_player_kind(&mut self, kind: crate::player::PlayerKind) {
        self.player_kind = kind;
    }

    pub fn set_gravity(&mut self, gravity: [f32; 3]) {
        self.gravity = gravity;
    }

    pub fn set_origin(&mut self, origin: Pos) {
        self.origin = origin;
    }

    /// The root of the current state. A STAND-IN until the BLAKE3 tree (6.2) replaces it behind this call:
    /// `BLAKE3("pe.root.v0" ‖ …)` over the store's state hash (frame, seed, objects, every column and row version)
    /// and every world table pe-world keeps (claims, members, tombstones, the rate, the depth limit, the settings,
    /// `physics_global`, the input tables and settings of 8.1, the per-player tables), so equal roots mean equal
    /// outcomes from here (12.11). Deterministic on every machine.
    /// Its strength for the store is that of the 64-bit `state_hash` inside it: enough against accidents, not
    /// against an adversary, until the tree lands (@chunks-reviewer's Low 3).
    pub fn root(&self) -> Hash {
        let mut h = Hasher::new("pe.root.v0");
        h.write_u64(self.store.state_hash());
        h.write_u64(self.claims.len() as u64);
        // In a part: a hash of what this machine has, to look for faults.
        for (o, c) in self.claims.iter() {
            h.write_u128(o.to_u128()).write_u128(c.hand.to_u128()).write(&c.member.0).write_u64(c.since.0);
            h.write_u64(c.until.0);
        }
        h.write_u64(self.members.len() as u64);
        for (k, p) in self.members.iter() {
            h.write(&k.0).write_u32(*p);
        }
        h.write_len_prefixed(&crate::tree::table_record(&self.gov.rows()));
        h.write_u64(self.tombstones.len() as u64);
        // In a part: as above.
        for (id, t) in self.tombstones.iter() {
            h.write_u128(id.to_u128()).write_hash(&t.by.0).write_u64(t.frame.0).write_u64(t.expires.0);
            h.write_u128(t.parent.map_or(0, |p| p.to_u128())).write_u128(t.node.place.to_u128());
            match &t.world {
                None => {
                    h.write_u8(0);
                }
                Some(w) => {
                    let mut b = Vec::new();
                    w.pos.encode(&mut b);
                    h.write_u8(1).write(&b).write(bytemuck::cast_slice(&w.rot)).write(bytemuck::cast_slice(&w.scale));
                }
            }
            h.write(bytemuck::bytes_of(&t.node));
            h.write_u64(t.rows.len() as u64);
            for (c, bytes, v) in &t.rows {
                h.write_u128(c.0).write_len_prefixed(bytes).write(bytemuck::bytes_of(v));
            }
            // Its per-player field modes (logic.md 7.4), only when it has some, as in its record.
            if !t.modes.is_empty() {
                let mut b = Vec::new();
                crate::per_player::tombstone_modes_bytes(&mut b, &t.modes);
                h.write_len_prefixed(&b);
            }
        }
        // In a part: as above.
        for (id, t) in self.tombstones.traces() {
            h.write_u8(2).write_u128(id.to_u128()).write_hash(&t.by.0).write_u64(t.frame.0).write_u64(t.ends.0);
        }
        let mut origin = Vec::new();
        self.origin.encode(&mut origin);
        h.write_u32(self.rate.hz()).write_u32(self.depth_limit);
        h.write(bytemuck::cast_slice(&self.gravity)).write(&origin);
        h.write_hash(&self.physics_global);
        self.hash_inputs(&mut h);
        match &self.m1_marker {
            None => h.write_u8(0),
            Some(line) => h.write_u8(1).write_hash(&line.0),
        };
        h.write_u8(u8::from(self.blob_shapes));
        h.write_u8(self.player_kind as u8);
        // Slice D's tables (7.9): which assets registered which components, and the modules rows. Appended only when
        // a script exists, so a world without scripts keeps the root it had.
        if !self.modules.is_empty() || !self.pending.is_empty() || !self.script_ids.is_empty() {
            for t in [crate::tree::table::REGISTRY, crate::tree::table::MODULES] {
                h.write_len_prefixed(&crate::tree::table_record(&self.table_entries(t)));
            }
        }
        // The per-player tables (logic.md 7.4). Appended only when either has a row, so a world without per-player
        // fields keeps the root it had.
        if !self.per_player.modes.is_empty() || !self.per_player.feed.is_empty() {
            for t in [crate::tree::table::FIELD_MODES, crate::tree::table::FEED] {
                h.write_len_prefixed(&crate::tree::table_record(&self.table_entries(t)));
            }
        }
        // The pinned cycle breaks (logic.md 3.5), appended only when there is one.
        if !self.cycle_pins.is_empty() {
            h.write_len_prefixed(&crate::tree::table_record(&self.table_entries(crate::tree::table::CYCLE_PINS)));
        }
        // What guests made, appended only when there is some.
        if !self.guests.is_empty() {
            h.write_len_prefixed(&crate::tree::table_record(&self.table_entries(crate::tree::table::GUESTS)));
        }
        // Whose things went, appended only when somebody's did.
        if !self.cleared.is_empty() {
            h.write_len_prefixed(&crate::tree::table_record(&self.table_entries(crate::tree::table::CLEARED)));
        }
        // Who is in range of what, what began without its real state, what happened to things, what wasn't found, who came in when, since when groups stand still, what admins agreed to, what was called back and what was deleted, appended only when there is
        // any.
        use crate::tree::table::{AGREED, ARRIVED, CALLED, FREED, HAPPENED, PRESENCE, SOUGHT, STARTED, STOPS};
        for t in [PRESENCE, STARTED, HAPPENED, SOUGHT, ARRIVED, STOPS, AGREED, CALLED, FREED] {
            let rows = self.table_entries(t);
            if !rows.is_empty() {
                h.write_u8(t).write_len_prefixed(&crate::tree::table_record(&rows));
            }
        }
        h.finish()
    }

    /// The input tables and settings (8.1), for the root.
    fn hash_inputs(&self, h: &mut Hasher) {
        let s = self.input_settings;
        h.write_u32(s.claim_ms).write_u32(s.cooldown_ms).write_u32(s.push_budget).write_u32(s.reach_mm);
        h.write_u32(s.slack_mm);
        let t = &self.inputs;
        h.write_u64(t.cooldowns.len() as u64);
        // In a part: as above.
        for ((m, o), u) in t.cooldowns.iter() {
            h.write(&m.0).write_u128(o.to_u128()).write_u64(u.0);
        }
        h.write_u64(t.packs.len() as u64);
        for (hand, p) in t.packs.iter() {
            h.write_u128(hand.to_u128()).write_u64(p.stamp.0).write_u8(p.hold).write_u64(p.poses.len() as u64);
            for q in &p.poses {
                let mut b = Vec::new();
                q.pos.encode(&mut b);
                h.write(&b);
                for v in q.rot.iter().chain([&q.grip]) {
                    h.write(&v.to_le_bytes());
                }
                h.write_u8(u8::from(q.engaged));
            }
            // Its finger section, only when a pose carries a set (recorded fingers).
            let mut f = Vec::new();
            crate::fingers::write_section(&mut f, &p.poses.iter().map(|q| q.fingers).collect::<Vec<_>>());
            h.write(&f);
        }
        h.write_u64(t.pushes.len() as u64);
        for (m, q) in t.pushes.iter() {
            h.write(&m.0).write_u64(q.len() as u64);
            for (f, n) in q {
                h.write_u64(f.0).write_u64(n.to_bits());
            }
        }
        // Player bodies' packs (8.2): only when there are any, so a world without bodies keeps its hash.
        if !t.body_packs.is_empty() || !t.moves.is_empty() {
            h.write_u64(t.body_packs.len() as u64);
            for (hand, p) in t.body_packs.iter() {
                h.write_u128(hand.to_u128()).write(&crate::player::encode_body_pack(p));
            }
            h.write_u64(t.moves.len() as u64);
            for (body, p) in t.moves.iter() {
                h.write_u128(body.to_u128()).write(&crate::player::encode_move_pack(p));
            }
        }
        // Hands' finger sets (recorded fingers), in a block of their own and only when there are any, so every world
        // without fingers keeps its hash.
        if !t.fingers.is_empty() {
            h.write_u64(t.fingers.len() as u64);
            for (hand, s) in t.fingers.iter() {
                h.write_u128(hand.to_u128()).write(s);
            }
        }
        // Player bodies' grounds (8.1's `Supports`), in a block of their own and only when there are any, so every
        // world without one keeps its hash (@world-model's M1).
        if !t.grounds.is_empty() {
            h.write_u64(t.grounds.len() as u64);
            // In a part: as above.
            for (body, &(ground, until)) in t.grounds.iter() {
                h.write_u128(body.to_u128()).write(&crate::player::encode_ground(ground, until));
            }
        }
    }
}

/// The local transform that puts an object at a world pose in the frame `frame`, with the local scale `scale` as it is.
fn placed(pos: Pos, rot: [f32; 4], scale: [f32; 3], frame: Option<&WorldTransform>) -> Transform {
    let world = WorldTransform { pos, rot: quat_normalize(rot), scale };
    Transform { scale, ..world.local_in(frame) }
}
