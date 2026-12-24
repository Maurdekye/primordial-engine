//! Put-back (the single-pass merge, divergence.md 9.3; @ticket:primordial-engine/single-pass-merge-put-back-entry-read-sets-and-c):
//! the records an entry read, made in one world what they are in another. The merge steps two copies of a world side by
//! side: O, the line as it happened, and W, the same line with a returning member's actions woven in. Where one of the
//! others' final entries comes out differently in W, the records it read, in O (`R`) and in W's discarded attempt
//! (`R_W`), are put back from O as it was just before the entry, and the entry is applied again in W.
//!
//! **Exactly the records read, nothing else of the object** (9.3; @design-reviewer's H1): a row with its version, an
//! object's existence or tombstone, its parent link and place (its `Node` row), and a world table's row by its key
//! (@coordinator-opus): a claim, a cooldown, a module row, a member's role, a push window, a hand or
//! body pack, a field mode by (object, field), a feed value by (object, field, player), a registered component. Some
//! travel together: a mode row with that field's feed values, a hand pack with the claims its hand holds, a body or
//! move pack with the object's `Transform` row. A table row is never put back by copying its whole table. A put-back
//! returns what it changed as an entry's [`Footprint`], so pe-replica's physics effects (`Created`, `Removed`,
//! `Rebuilt`, `Teleported`) follow as for any entry; the body's motion is pe-replica's `copy_motion`, after them. The
//! rules, per object `x` (r8, @diverge-eng; @coordinator-opus's ruling A):
//! - **Both copies have `x`:** each record read becomes O's. A row read is O's row and version, or none. A `Node` read
//!   is the parent link and place: O's parent, if W has it (else W's stays), after the nearest of `x`'s earlier
//!   siblings in O that is under it in W, else first; the record's other fields (creator, versions, `born_on`) are O's.
//!   The child list is never copied: a child only W has stays under `x`. An edit that gives a place by its number reads
//!   the list, not the children before it: one of those that B moved away stays away, and the edit's object can then lie
//!   further along than in O. A place decides no verdict, and every member gets the same one. Existence and a child-list read change
//!   nothing here. A body's pose follows the `Transform` rows read, the ancestors' included.
//! - **O has `x` and W lacks it** (B deleted it): it comes back whole, with every row, its record, its parent (O's,
//!   if W has it), O's world pose, claim, input-table entries and per-player rows, since it needs a body (9.3).
//! - **O lacks `x` and `R` read it** (B created it, and a final create of the same id came out `Exists`; or O's
//!   tombstone, wherever O removed an object W still has, 9.3): it is removed from W, alone. Its W children that
//!   aren't removed too become roots at their world poses and keep B's hold ([`PutBack::detached`], after the
//!   detaches below), and its tombstone becomes O's, or none.
//! - **Detach** (ruling A): a W-only object that `R` or `R_W` reached as a descendant of an object O has (its
//!   parent's child list was walked) has its topmost W-only ancestor made a root at its world pose, after the records
//!   above and before the re-apply ([`PutBack::detached`]). One read only as an ancestor is not detached: the
//!   both-copies `Node` row put back first takes it off the path. (While recording, a grab's held-subtree check walks
//!   the subtree down, so it reaches descendants this way and reads no other held object's chain.)
//! - **Depth** (the depth variant, for the put-back itself; @harness-eng): a parent link put back, or an object brought
//!   back, can carry what sits under it in W past the depth limit, though nothing read it. Each object it takes past
//!   the limit has the topmost object on its path whose W parent isn't its O parent (W-only, or moved there by B)
//!   made a root at its world pose, after ruling A's detaches. Objects already deeper (a lowered limit) stay.
//! - **O lacks `x` and only `R_W` read it:** if the re-apply still reaches it (it is still under an object O has,
//!   after the detach), its claim and cooldown rows become O's (none): a hold ends and its holder is told
//!   ([`PutBack::released`]). A detached one keeps B's hold. Every other record stays W's, B's work.
//! - **A table row not of an object one copy alone has** (a module row, a role, a push window, a registered
//!   component, a whole component's field mode, or a pack, mode or feed value of an object neither store has): it
//!   becomes O's, from `R` and `R_W` alike. A registered component O has and W lacks is registered; one only W has
//!   stays, since the registry only grows [I]; two different descriptions under one id are an error.
//! - **Order:** the objects O has first, ancestors before descendants (by depth in O, then by id), then the removals,
//!   the other table rows in record order, the detaches, and the W-only claims and cooldowns, each by id. Every
//!   member given the same two worlds and sets
//!   builds the same W. The caller puts back the others' entries in the order they apply.
//!
//! A put-back is all or nothing: on an error W is left as it was.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use pe_core::{MemberKey, ObjectId};
use pe_sim::{Component, ComponentId, StoreRead};

use crate::apply::Footprint;
use crate::components::{Active, Folder, Name};
use crate::per_player::{FeedKey, ModeKey};
use crate::script::AssetId;
use crate::tree::table;
use crate::world::{World, WorldError, depth};

/// One record an entry's apply consulted (9.3's read set), in a fixed order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Read {
    /// Whether the object exists (a tombstone is looked up only for one the store lacks).
    Exists(ObjectId),
    /// One row and its version. `ComponentId::NODE` is the parent link and place.
    Row(ObjectId, ComponentId),
    /// The object's child list, walked: its children were reached as descendants.
    Children(ObjectId),
    /// The object's claim row.
    Claim(ObjectId),
    /// A member's cooldown on the object.
    Cooldown(MemberKey, ObjectId),
    /// A script asset's module row and pending commit (the modules table's row for the asset).
    Module(AssetId),
    /// What the agreed table has of a player: their role and permission bits if they are a member, and what is kept about
    /// them.
    Member(MemberKey),
    /// The roles and the matrix of the agreed table (pe-seams table.rs).
    Roles,
    /// A member's push window (8.1's budget).
    Push(MemberKey),
    /// A hand's pack (tag 0), a player body's hand pack (`KEY_BODY_HAND`), a body's move pack (`KEY_MOVE`) or a player
    /// body's ground (`KEY_GROUND`, 8.1's `Supports`).
    Pack(ObjectId, u8),
    /// A field mode row: an object's (`object: Some`) or a whole component's.
    Mode(ModeKey),
    /// One member's published value of one field.
    Feed(FeedKey),
    /// A registered component's description and registering asset.
    Registry(ComponentId),
}

impl Read {
    /// The object the record belongs to, if an object keys it.
    pub fn object(&self) -> Option<ObjectId> {
        match *self {
            Read::Exists(o)
            | Read::Row(o, _)
            | Read::Children(o)
            | Read::Claim(o)
            | Read::Cooldown(_, o)
            | Read::Pack(o, _)
            | Read::Feed(FeedKey { object: o, .. }) => Some(o),
            Read::Mode(k) => k.object,
            Read::Module(_) | Read::Member(_) | Read::Roles | Read::Push(_) | Read::Registry(_) => None,
        }
    }

    /// A table row of an object (not its existence, a row of its own, or its child list).
    fn is_table_row(&self) -> bool {
        !matches!(self, Read::Exists(_) | Read::Row(..) | Read::Children(_))
    }

    fn of(r: StoreRead) -> Option<Read> {
        Some(match r {
            StoreRead::Exists(o) => Read::Exists(o),
            StoreRead::Row(c, o) => Read::Row(o, c),
            StoreRead::Children(o) => Read::Children(o),
            StoreRead::Table(table::CLAIMS, o, _) => Read::Claim(o),
            StoreRead::Table(table::COOLDOWNS, o, m) => Read::Cooldown(MemberKey(m), o),
            StoreRead::Table(table::MODULES, _, a) => Read::Module(a),
            StoreRead::Table(table::GOVERNANCE, _, m) => Read::Member(MemberKey(m)),
            StoreRead::Table(table::ROLES, ..) => Read::Roles,
            StoreRead::Table(table::PUSH_WINDOWS, _, m) => Read::Push(MemberKey(m)),
            StoreRead::Table(table::HAND_PACKS, o, k) => Read::Pack(o, k[0]),
            StoreRead::Table(table::FIELD_MODES, o, k) => Read::Mode(ModeKey {
                component: ComponentId(u128::from_be_bytes(k[..16].try_into().expect("16 bytes"))),
                field: u16::from_be_bytes([k[16], k[17]]),
                object: o.some(),
            }),
            StoreRead::Table(..) => return None,
        })
    }

    /// The pe-sim note for a table row pe-world records (`World::note_table`): table index, object, 32-byte key.
    pub(crate) fn note(&self) -> Option<StoreRead> {
        let z = [0u8; 32];
        Some(match *self {
            Read::Module(a) => StoreRead::Table(table::MODULES, ObjectId::NONE, a),
            Read::Member(m) => StoreRead::Table(table::GOVERNANCE, ObjectId::NONE, m.0),
            Read::Roles => StoreRead::Table(table::ROLES, ObjectId::NONE, z),
            Read::Push(m) => StoreRead::Table(table::PUSH_WINDOWS, ObjectId::NONE, m.0),
            Read::Pack(o, tag) => {
                let mut k = z;
                k[0] = tag;
                StoreRead::Table(table::HAND_PACKS, o, k)
            }
            Read::Mode(m) => {
                let mut k = z;
                k[..16].copy_from_slice(&m.component.0.to_be_bytes());
                k[16..18].copy_from_slice(&m.field.to_be_bytes());
                StoreRead::Table(table::FIELD_MODES, m.object.unwrap_or(ObjectId::NONE), k)
            }
            _ => return None,
        })
    }
}

/// What a put-back did: the entry-like footprint for pe-replica's effects, and what the merge report tells B.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PutBack {
    pub footprint: Footprint,
    /// Holds that ended because O has no such claim, with the holder, in object order.
    pub released: Vec<(ObjectId, MemberKey)>,
    /// Objects made roots, each kind in id order: ruling A's W-only ones, then those the depth check detached, then
    /// the W children of a removal copied from O (9.3), so B is told.
    pub detached: Vec<ObjectId>,
    /// The table rows other than claims and cooldowns that changed, in record order: a changed module row means the
    /// asset's code may differ (the caller reloads it), and the merge report lists them.
    pub tables: Vec<Read>,
}

impl World {
    /// Starts recording what entries read (a fresh, empty set), or stops. While on, every row lookup and existence
    /// check of the store, every child list walked, and every claim and cooldown an apply consults is noted; a scan
    /// that may stop at its first hit notes its whole range. Not state: no root, save or import sees it, and a plain
    /// clone of the world doesn't record (an apply's own working copy does).
    pub fn record_reads(&mut self, on: bool) {
        self.store.record_reads(on);
    }

    /// The records read since recording started or since the last call, in order; recording stays on.
    pub fn take_reads(&mut self) -> Vec<Read> {
        self.store.take_reads().into_iter().filter_map(Read::of).collect()
    }

    /// Puts back into `self` (W) from `from` (O just before the entry) the records `reads` (`R`, read in O) and
    /// `w_reads` (`R_W`, read by W's discarded attempt) name, by the module's rules, and returns what changed.
    /// Duplicates count once. Neither world may be recording. On an error nothing changes.
    pub fn put_back(&mut self, from: &World, reads: &[Read], w_reads: &[Read]) -> Result<PutBack, WorldError> {
        debug_assert!(!from.store.recording() && !self.store.recording(), "a put-back's own reads aren't an entry's");
        let (reads, w_reads) = (self.travel(from, reads), self.travel(from, w_reads));
        let mut by: BTreeMap<ObjectId, BTreeSet<Read>> = BTreeMap::new();
        let mut removals: BTreeSet<ObjectId> = BTreeSet::new();
        let mut walked: BTreeSet<ObjectId> = BTreeSet::new();
        let mut rows: BTreeSet<Read> = BTreeSet::new();
        for r in reads.iter().chain(&w_reads) {
            if let Read::Children(p) = r {
                walked.insert(*p);
            }
        }
        // A table row with no object, or of an object neither store has (a hand that is no object, or one gone from
        // both), becomes O's whoever read it. Claims and cooldowns keep their own rules.
        let loose = |r: &Read| match r.object() {
            None => true,
            Some(x) => {
                r.is_table_row()
                    && !matches!(r, Read::Claim(_) | Read::Cooldown(..))
                    && !from.store.exists(x)
                    && !self.store.exists(x)
            }
        };
        for r in &reads {
            if loose(r) {
                rows.insert(*r);
                continue;
            }
            let Some(x) = r.object().filter(|x| !x.is_none()) else { continue };
            if !from.store.exists(x) && !r.is_table_row() {
                removals.insert(x);
            }
            by.entry(x).or_default().insert(*r);
        }
        for r in &w_reads {
            if loose(r) {
                rows.insert(*r);
                continue;
            }
            let Some(x) = r.object().filter(|x| !x.is_none()) else { continue };
            if from.store.exists(x) || matches!(r, Read::Claim(_) | Read::Cooldown(..)) {
                by.entry(x).or_default().insert(*r);
            }
        }
        let mut live: Vec<(u32, ObjectId)> =
            by.keys().filter(|&&o| from.store.exists(o)).map(|&o| (depth(&from.store, o), o)).collect();
        live.sort_unstable();
        let saved = self.clone();
        let mut out = PutBack::default();
        let done = (|| -> Result<(), WorldError> {
            for &(_, x) in &live {
                if self.store.exists(x) {
                    self.put_records(from, x, &by[&x], &mut out)?;
                } else {
                    self.put_whole(from, x, &mut out.footprint)?;
                }
            }
            let mut orphans = Vec::new();
            for &x in &removals {
                self.put_gone(from, x, &removals, &mut out.footprint, &mut orphans)?;
            }
            for r in &rows {
                self.copy_table_row(from, r, &mut out)?;
            }
            self.copy_gov(from, &rows);
            let moved: Vec<ObjectId> =
                out.footprint.reparented.iter().map(|&(o, _)| o).chain(out.footprint.created.iter().copied()).collect();
            self.detach_w_only(from, &walked, &mut out)?;
            self.detach_too_deep(from, &saved, &moved, &mut out)?;
            orphans.sort_unstable();
            out.detached.extend(orphans);
            // A W-only object's claim and cooldowns go only if the re-apply still reaches it: it is still under an
            // object O has. A detached one keeps B's hold.
            for (&x, rs) in by.iter().filter(|(x, _)| !from.store.exists(**x) && !removals.contains(x)) {
                if !self.under_o_object(from, x) {
                    continue;
                }
                for r in rs {
                    match *r {
                        Read::Claim(_) => self.copy_claim(from, x, &mut out),
                        Read::Cooldown(m, _) => crate::input::copy_cooldown(&mut self.inputs, &from.inputs, m, x),
                        _ => {}
                    }
                }
            }
            Ok(())
        })();
        if let Err(e) = done {
            *self = saved;
            return Err(e);
        }
        out.footprint.regrouped.sort_unstable();
        out.footprint.regrouped.dedup();
        self.settle_made(&saved.store, &out.footprint);
        Ok(out)
    }

    /// The records of `x`, which both copies have.
    fn put_records(
        &mut self,
        from: &World,
        x: ObjectId,
        rs: &BTreeSet<Read>,
        out: &mut PutBack,
    ) -> Result<(), WorldError> {
        for r in rs {
            match *r {
                Read::Row(_, ComponentId::NODE) => {
                    self.put_parent(from, x, true, &mut out.footprint)?;
                    self.store.set_node_record(x, &from.store.node(x));
                }
                Read::Row(_, c) => self.copy_row(from, x, c, &mut out.footprint)?,
                Read::Exists(_) | Read::Children(_) => {}
                ref r => self.copy_table_row(from, r, out)?,
            }
        }
        Ok(())
    }

    /// The records that travel with each read (9.3): a mode row's field's feed values, the claims a hand pack's hand
    /// holds (in either copy), a body or move pack's object's `Transform` row. Then each record once, in order.
    fn travel(&self, from: &World, rs: &[Read]) -> Vec<Read> {
        let mut out: BTreeSet<Read> = rs.iter().copied().collect();
        for r in rs {
            match *r {
                Read::Mode(k) => {
                    for w in [from, self] {
                        let of_field = |f: &FeedKey| f.component == k.component && f.field == k.field;
                        let feed = &w.per_player.feed;
                        match k.object {
                            Some(o) => out.extend(feed.of(o).map(|(f, _)| f).filter(of_field).map(Read::Feed)),
                            None => out.extend(feed.keys().filter(of_field).map(Read::Feed)),
                        }
                    }
                }
                Read::Pack(h, 0) => {
                    for w in [from, self] {
                        out.extend(w.claims.iter().filter(|(_, c)| c.hand == h).map(|(o, _)| Read::Claim(*o)));
                    }
                }
                Read::Pack(_, crate::player::KEY_GROUND | crate::player::KEY_FINGERS) => {}
                Read::Pack(b, _) => {
                    out.insert(Read::Row(b, ComponentId::TRANSFORM));
                }
                _ => {}
            }
        }
        out.into_iter().collect()
    }

    /// The agreed table's rows among `rows` become O's, all at once: what a player's role gives depends on the roles.
    fn copy_gov(&mut self, from: &World, rows: &BTreeSet<Read>) {
        let rules = rows.contains(&Read::Roles);
        let keys: BTreeSet<MemberKey> =
            rows.iter().filter_map(|r| if let Read::Member(m) = r { Some(*m) } else { None }).collect();
        if rules || !keys.is_empty() {
            let mut gov = (*self.gov).clone();
            gov.take(&from.gov, &keys, rules);
            if *self.gov != gov {
                self.gov = Arc::new(gov);
            }
            self.members_follow();
        }
    }

    /// A table row becomes O's, by its key (a claim and a cooldown by their own rules; the agreed table's in
    /// [`World::copy_gov`]), noting a changed one in
    /// [`PutBack::tables`] (and a pack's hand or body in the footprint, for pe-replica).
    fn copy_table_row(&mut self, from: &World, r: &Read, out: &mut PutBack) -> Result<(), WorldError> {
        fn same<K: Ord, V: PartialEq>(a: &BTreeMap<K, V>, b: &BTreeMap<K, V>, k: &K) -> bool {
            a.get(k) == b.get(k)
        }
        fn set<K: Ord + Clone, V: Clone>(a: &mut BTreeMap<K, V>, b: &BTreeMap<K, V>, k: &K) {
            match b.get(k) {
                Some(v) => {
                    a.insert(k.clone(), v.clone());
                }
                None => {
                    a.remove(k);
                }
            }
        }
        let changed = match *r {
            Read::Claim(x) => {
                self.copy_claim(from, x, out);
                false
            }
            Read::Cooldown(m, x) => {
                crate::input::copy_cooldown(&mut self.inputs, &from.inputs, m, x);
                false
            }
            Read::Module(a) => {
                let differs = !same(&*self.modules, &*from.modules, &a)
                    || !same(&*self.pending, &*from.pending, &a)
                    || !same(&*self.idle, &*from.idle, &a);
                if differs {
                    set(Arc::make_mut(&mut self.modules), &*from.modules, &a);
                    set(Arc::make_mut(&mut self.pending), &*from.pending, &a);
                    set(Arc::make_mut(&mut self.idle), &*from.idle, &a);
                }
                differs
            }
            Read::Member(m) => {
                !same(&*self.members, &*from.members, &m) || !pe_seams::GovTable::same_row(&self.gov, &from.gov, &m)
            }
            Read::Roles => !pe_seams::GovTable::same_rules(&self.gov, &from.gov),
            Read::Push(m) => {
                let differs = !same(&self.inputs.pushes, &from.inputs.pushes, &m);
                if differs {
                    set(&mut Arc::make_mut(&mut self.inputs).pushes, &from.inputs.pushes, &m);
                }
                differs
            }
            Read::Pack(x, tag) => {
                let (mine, theirs) = (&self.inputs, &from.inputs);
                let differs = match tag {
                    crate::player::KEY_BODY_HAND => !same(&mine.body_packs, &theirs.body_packs, &x),
                    crate::player::KEY_MOVE => !same(&mine.moves, &theirs.moves, &x),
                    crate::player::KEY_GROUND => !same(&mine.grounds, &theirs.grounds, &x),
                    crate::player::KEY_FINGERS => !same(&mine.fingers, &theirs.fingers, &x),
                    _ => !same(&mine.packs, &theirs.packs, &x),
                };
                if differs {
                    let t = Arc::make_mut(&mut self.inputs);
                    match tag {
                        crate::player::KEY_BODY_HAND => set(&mut t.body_packs, &from.inputs.body_packs, &x),
                        crate::player::KEY_MOVE => set(&mut t.moves, &from.inputs.moves, &x),
                        crate::player::KEY_GROUND => set(&mut t.grounds, &from.inputs.grounds, &x),
                        crate::player::KEY_FINGERS => set(&mut t.fingers, &from.inputs.fingers, &x),
                        _ => set(&mut t.packs, &from.inputs.packs, &x),
                    }
                    let fp = &mut out.footprint;
                    match tag {
                        crate::player::KEY_MOVE => fp.players.push(x),
                        // A ground is a grab's guard only: nothing for pe-replica to rebuild.
                        crate::player::KEY_GROUND => {}
                        _ => fp.hands.push(x),
                    }
                }
                differs
            }
            Read::Mode(k) => {
                let theirs = from.per_player.modes.get(&k);
                let differs = self.per_player.modes.get(&k) != theirs;
                if differs {
                    let modes = &mut Arc::make_mut(&mut self.per_player).modes;
                    match theirs {
                        Some(r) => modes.insert(k, *r),
                        None => modes.remove(&k),
                    };
                }
                differs
            }
            Read::Feed(k) => {
                let theirs = from.per_player.feed.get(&k);
                let differs = self.per_player.feed.get(&k) != theirs;
                if differs {
                    let feed = &mut Arc::make_mut(&mut self.per_player).feed;
                    match theirs {
                        Some(v) => feed.insert(k, v.clone()),
                        None => feed.remove(&k),
                    };
                }
                differs
            }
            Read::Registry(c) => {
                let mut differs = false;
                if let Some(d) = from.store.registry().get(c).cloned()
                    && self.store.registry().get(c) != Some(&d)
                {
                    if c.0 < ComponentId::FIRST_USER {
                        self.store.register_engine(d)?;
                    } else {
                        self.store.register(d)?;
                    }
                    differs = true;
                }
                if from.store.registry().get(c).is_some() && !same(&*self.script_ids, &*from.script_ids, &c) {
                    set(Arc::make_mut(&mut self.script_ids), &*from.script_ids, &c);
                    differs = true;
                }
                differs
            }
            Read::Exists(_) | Read::Row(..) | Read::Children(_) => false,
        };
        if changed {
            out.tables.push(*r);
        }
        Ok(())
    }

    /// Row `c` of `x` becomes O's, with its version, or goes if O has none.
    fn copy_row(&mut self, from: &World, x: ObjectId, c: ComponentId, fp: &mut Footprint) -> Result<(), WorldError> {
        let theirs = from.store.get_raw(c, x).map(|b| (b.to_vec(), from.store.row_version(c, x)));
        let mine = self.store.get_raw(c, x).map(|b| (b.to_vec(), self.store.row_version(c, x)));
        if theirs == mine {
            return Ok(());
        }
        let bytes_changed = theirs.as_ref().map(|t| &t.0) != mine.as_ref().map(|m| &m.0);
        match theirs {
            Some((b, v)) => {
                self.store.insert_raw(c, x, &b)?;
                self.store.set_row_version(c, x, v.unwrap_or_default());
            }
            None => {
                self.store.remove_raw(c, x)?;
            }
        }
        if bytes_changed {
            fp.rows.push((x, c));
            if c == Folder::ID || c == Name::ID || c == Active::ID {
                fp.regrouped.push(x);
            }
        }
        Ok(())
    }

    /// `x`'s claim becomes O's: a new one is a grab for the physics, a removed one a hold that ends.
    fn copy_claim(&mut self, from: &World, x: ObjectId, out: &mut PutBack) {
        let theirs = from.claims.get(&x).copied();
        let mine = self.claims.get(&x).copied();
        if mine == theirs {
            return;
        }
        let claims = Arc::make_mut(&mut self.claims);
        match theirs {
            Some(c) => {
                claims.insert(x, c);
                out.footprint.grabs.push(x);
            }
            None => {
                claims.remove(&x);
            }
        }
        if let Some(m) = mine
            && theirs.is_none_or(|t| t.member != m.member)
        {
            out.released.push((x, m.member));
        }
    }

    /// `x`, which O has and W lacks, brought back whole (9.3: it needs a body).
    fn put_whole(&mut self, from: &World, x: ObjectId, fp: &mut Footprint) -> Result<(), WorldError> {
        self.store.create(x)?;
        fp.created.push(x);
        if self.tombstones.contains_key(&x) {
            Arc::make_mut(&mut self.tombstones).remove(&x);
        }
        let rows = from.store.object_rows(x);
        let node = self.store.node(x);
        self.store.import_object(x, &node, &rows)?;
        self.store.set_node_record(x, &from.store.node(x));
        for &(c, _, _) in &rows {
            fp.rows.push((x, c));
            if c == Folder::ID || c == Name::ID || c == Active::ID {
                fp.regrouped.push(x);
            }
        }
        self.put_parent(from, x, false, fp)?;
        self.copy_pose(from, x, fp)?;
        let theirs = from.claims.get(&x).copied();
        if let Some(c) = theirs {
            Arc::make_mut(&mut self.claims).insert(x, c);
            fp.grabs.push(x);
        }
        crate::input::copy_object(&mut self.inputs, &from.inputs, x);
        crate::per_player::copy_object(&mut self.per_player, &from.per_player, x);
        Ok(())
    }

    /// `x`'s parent and place among its siblings: O's parent if W has it; otherwise W's parent stays, or, for an
    /// object new to W, it is a root.
    fn put_parent(&mut self, from: &World, x: ObjectId, existed: bool, fp: &mut Footprint) -> Result<(), WorldError> {
        let was = self.store.parent(x);
        let target = match from.store.parent(x) {
            None => None,
            Some(p) if self.store.exists(p) => Some(p),
            Some(_) if existed => return Ok(()),
            Some(_) => None,
        };
        // After the nearest earlier sibling in O that W has under the same parent; else first.
        // Found from `x` backwards, so only the siblings W lacks are passed, not the folder.
        let index = target.map(|p| {
            let before = |c: ObjectId| from.store.node(c).prev_sibling.some();
            let earlier = std::iter::successors(before(x), |&c| before(c))
                .filter(|&c| self.store.parent(c) == Some(p))
                .find_map(|c| self.store.index_in(p, c));
            // Its place once `x` itself is taken out.
            let gone = self.store.index_in(p, x).is_some_and(|k| earlier.is_some_and(|e| k < e));
            earlier.map_or(0, |e| e + 1 - usize::from(gone))
        });
        let at = |w: &World| target.map(|p| w.store.index_in(p, x));
        if was == target && at(self) == index.map(Some) {
            return Ok(());
        }
        if self.store.set_parent_keep_world(x, target, index).is_err() {
            // A cycle through objects not put back: `x` is left a root.
            self.store.set_parent_keep_world(x, None, None)?;
        }
        if self.store.parent(x) != was {
            fp.reparented.push((x, true));
        }
        Ok(())
    }

    /// `x`'s world pose becomes O's, with O's `Transform` version, if its frame in W puts it elsewhere (a whole
    /// object brought back only).
    fn copy_pose(&mut self, from: &World, x: ObjectId, fp: &mut Footprint) -> Result<(), WorldError> {
        let Some(want) = from.store.world_transform(x) else { return Ok(()) };
        if self.store.world_transform(x) == Some(want) {
            return Ok(());
        }
        let frame = self.store.frame_of(x).and_then(|f| self.store.world_transform(f));
        let local = want.local_in(frame.as_ref());
        let v = from.store.row_version(ComponentId::TRANSFORM, x).unwrap_or_default();
        self.store.insert_raw(ComponentId::TRANSFORM, x, bytemuck::bytes_of(&local))?;
        self.store.set_row_version(ComponentId::TRANSFORM, x, v);
        if !fp.rows.contains(&(x, pe_sim::Transform::ID)) {
            fp.rows.push((x, pe_sim::Transform::ID));
        }
        Ok(())
    }

    fn put_gone(
        &mut self,
        from: &World,
        x: ObjectId,
        removals: &BTreeSet<ObjectId>,
        fp: &mut Footprint,
        orphans: &mut Vec<ObjectId>,
    ) -> Result<(), WorldError> {
        if self.store.exists(x) {
            let children: Vec<ObjectId> = self.store.children(x).collect();
            for c in children {
                self.store.set_parent_keep_world(c, None, None)?;
                // A child that is a later removal itself goes too: it is neither kept nor moved (@design-reviewer).
                if !removals.contains(&c) {
                    fp.reparented.push((c, true));
                    orphans.push(c);
                }
            }
            self.store.destroy(x)?;
            fp.removed.push(x);
            if self.claims.contains_key(&x) {
                Arc::make_mut(&mut self.claims).remove(&x);
            }
            crate::input::copy_object(&mut self.inputs, &from.inputs, x);
            crate::per_player::copy_object(&mut self.per_player, &from.per_player, x);
        }
        let theirs = from.tombstones.get(&x);
        if self.tombstones.get(&x) != theirs {
            let t = Arc::make_mut(&mut self.tombstones);
            match theirs {
                Some(s) => {
                    t.put(x, Arc::clone(s));
                }
                None => {
                    t.remove(&x);
                }
            }
        }
        Ok(())
    }

    /// Whether `x`, which O lacks, sits in W under an object O has (through W-only ancestors only, or directly).
    fn under_o_object(&self, from: &World, x: ObjectId) -> bool {
        let mut at = x;
        while let Some(q) = self.store.parent(at) {
            if from.store.exists(q) {
                return true;
            }
            at = q;
        }
        false
    }

    /// The depth variant of ruling A, for the put-back itself (@harness-eng's landing_depth finding): a parent link the
    /// copy changed (or an object it brought back) can carry what sits under it in W past the depth limit, though the
    /// attempt never read it. Each object the copy took past the limit (within it before) has the topmost object on
    /// its path below the moved one whose parent in W isn't its parent in O (one O lacks, or one B moved there) made
    /// a root at its world pose, after ruling A's detaches and before the claims ([`PutBack::detached`]). Objects
    /// already deeper (a lowered limit, 3.3) are left alone.
    fn detach_too_deep(
        &mut self,
        from: &World,
        before: &World,
        moved: &[ObjectId],
        out: &mut PutBack,
    ) -> Result<(), WorldError> {
        let limit = self.depth_limit;
        let mut tops: BTreeSet<ObjectId> = BTreeSet::new();
        for &x in moved {
            if !self.store.exists(x) {
                continue;
            }
            for d in self.store.subtree(x) {
                if depth(&self.store, d) <= limit || (before.store.exists(d) && depth(&before.store, d) > limit) {
                    continue;
                }
                let (mut at, mut top) = (d, None);
                while at != x {
                    let Some(p) = self.store.parent(at) else { break };
                    if from.store.parent(at) != Some(p) || !from.store.exists(at) {
                        top = Some(at);
                    }
                    at = p;
                }
                // None only where O holds `d` this deep too (a lowered limit, 3.3): a copied parent link comes from a
                // structural read, whose depth or cycle check read the chain above it, so above `x` W's links are O's
                // (@design-reviewer's L1).
                debug_assert!(top.is_some() || depth(&from.store, d) > limit, "no top for {d:?} past the limit");
                tops.extend(top);
            }
        }
        let nested = |w: &World, t: ObjectId| {
            let mut at = t;
            while let Some(p) = w.store.parent(at) {
                if tops.contains(&p) {
                    return true;
                }
                at = p;
            }
            false
        };
        let tops: Vec<ObjectId> = tops.iter().copied().filter(|&t| !nested(self, t)).collect();
        for top in tops {
            self.root_keeping_pose(top, &mut out.footprint)?;
            out.detached.push(top);
        }
        Ok(())
    }

    /// Ruling A: each W-only child of a walked child list, after the records are back, has its topmost W-only
    /// ancestor made a root at its world pose, when that ancestor sits under an object O has.
    fn detach_w_only(
        &mut self,
        from: &World,
        walked: &BTreeSet<ObjectId>,
        out: &mut PutBack,
    ) -> Result<(), WorldError> {
        let mut tops: BTreeSet<ObjectId> = BTreeSet::new();
        for &p in walked {
            if !self.store.exists(p) {
                continue;
            }
            for c in self.store.children(p) {
                if from.store.exists(c) {
                    continue;
                }
                let mut top = c;
                while let Some(q) = self.store.parent(top)
                    && !from.store.exists(q)
                {
                    top = q;
                }
                if self.store.parent(top).is_some() {
                    tops.insert(top);
                }
            }
        }
        for top in tops {
            self.root_keeping_pose(top, &mut out.footprint)?;
            out.detached.push(top);
        }
        Ok(())
    }
}

/// A two-merge's landing writes (@coordinator-opus's ruling on merge model v4 M1, after @fable-reviewer;
/// @harness-eng's merge.rs `land_prior`). Trusted writes on B2's copy W2, outside any entry: no row version moves
/// (7.3), as in [`World::put_back`].
impl World {
    /// Makes `id` a root keeping its world pose: an orphan whose parent main deleted first (or whose tombstone
    /// expired), or the depth variant's detach. If the world pose can't be kept (a rewritten transform past the
    /// limits), it becomes a root keeping its local transform, as a leave's moves do, so the landing never fails on a
    /// live object. An object already a root changes nothing.
    pub fn make_root_keep_pose(&mut self, id: ObjectId) -> Result<Footprint, WorldError> {
        if !self.store.exists(id) {
            return Err(WorldError::UnknownObject(id));
        }
        let mut fp = Footprint::default();
        self.root_keeping_pose(id, &mut fp)?;
        Ok(fp)
    }

    fn root_keeping_pose(&mut self, id: ObjectId, fp: &mut Footprint) -> Result<(), WorldError> {
        if self.store.parent(id).is_none() {
            return Ok(());
        }
        let kept = match self.store.set_parent_keep_world(id, None, None) {
            Ok(()) => true,
            Err(_) => {
                self.store.set_parent(id, None, None)?;
                false
            }
        };
        fp.reparented.push((id, kept));
        Ok(())
    }

    /// A deleted parent's subtree in B2's copy, split by each object's joined frame (the frame it last came under
    /// the deleted object, by its create or a reparent there): first each of `roots`, the top of a part that joined
    /// at or after the delete, is made a root at its world pose with its subtree whole
    /// ([`World::make_root_keep_pose`]); then exactly `destroy`, the objects that joined before it, is destroyed,
    /// leaving no tombstone (no entry's delete removed them, so nothing can undelete them). Their claims, cooldowns
    /// and per-player rows go with them, as a leave's bodies' do. A hand or player body in `destroy` is made a root at
    /// its pose instead (left where it is if its parent stays) and returned, in id order, the topmost on each path
    /// only, with everything under it (a body's drawn shape and hands included): a landing can't be refused. Then the footprint, the roots made and
    /// the removals, for pe-replica's `effects()`.
    ///
    /// The sets must fit, or this is `LandingSet` and nothing changes: no object in both, each root's parent (if it
    /// has one) in `destroy`, and every child of a destroyed object in `destroy`, in `roots`, or a hand or body.
    /// merge.rs guarantees that, so a refusal is an engine error. An object not live is `UnknownObject`.
    pub fn settle_landing(
        &mut self,
        destroy: &BTreeSet<ObjectId>,
        roots: &[ObjectId],
    ) -> Result<(Vec<ObjectId>, Footprint), WorldError> {
        if let Some(&x) = destroy.iter().chain(roots).find(|&&x| !self.store.exists(x)) {
            return Err(WorldError::UnknownObject(x));
        }
        // A hand, a player body, or a body's drawn shape (8.2's logic-placed objects), and anything in `destroy` under
        // one that is in `destroy` too: kept.
        let embodied = |w: &World, o: ObjectId| w.placed_by_logic(o).is_some();
        let kept = |w: &World, o: ObjectId| {
            let mut at = Some(o);
            while let Some(a) = at.filter(|a| destroy.contains(a)) {
                if embodied(w, a) {
                    return true;
                }
                at = w.store.parent(a);
            }
            false
        };
        let rooted: BTreeSet<ObjectId> = roots.iter().copied().collect();
        let (spared, gone): (BTreeSet<ObjectId>, BTreeSet<ObjectId>) =
            destroy.iter().copied().partition(|&o| kept(self, o));
        // Of the kept ones, only the topmost on each path is made a root: the rest stay under it.
        let spared: BTreeSet<ObjectId> =
            spared.iter().copied().filter(|&o| self.store.parent(o).is_none_or(|p| !spared.contains(&p))).collect();
        let misfit = rooted
            .iter()
            .copied()
            .find(|&r| destroy.contains(&r) || self.store.parent(r).is_some_and(|p| !destroy.contains(&p)));
        let misfit = misfit.or_else(|| {
            gone.iter()
                .flat_map(|&x| self.store.children(x).collect::<Vec<_>>())
                .find(|&c| !destroy.contains(&c) && !rooted.contains(&c) && !embodied(self, c))
        });
        if let Some(object) = misfit {
            return Err(WorldError::LandingSet { object });
        }
        let saved = self.clone();
        let mut fp = Footprint::default();
        let mut detached = Vec::new();
        let done = (|| -> Result<(), WorldError> {
            // Roots first, then the hands and bodies, each keeping its subtree.
            for &r in &rooted {
                self.root_keeping_pose(r, &mut fp)?;
            }
            let loose: BTreeSet<ObjectId> = gone
                .iter()
                .flat_map(|&x| self.store.children(x).collect::<Vec<_>>())
                .filter(|c| !gone.contains(c))
                .collect();
            for &h in &loose {
                self.root_keeping_pose(h, &mut fp)?;
            }
            // A kept one whose parent stays is left where it is, and reported too.
            let kept: BTreeSet<ObjectId> =
                loose.into_iter().filter(|o| !rooted.contains(o)).chain(spared.iter().copied()).collect();
            detached = kept.into_iter().collect();
            if self.claims.keys().any(|o| gone.contains(o)) {
                Arc::make_mut(&mut self.claims).retain(|o, _| !gone.contains(o));
            }
            if self.inputs.cooldowns.keys().any(|(_, o)| gone.contains(o)) {
                Arc::make_mut(&mut self.inputs).cooldowns.retain(|(_, o), _| !gone.contains(o));
            }
            if gone.iter().any(|&o| self.per_player.names(o)) {
                let t = Arc::make_mut(&mut self.per_player);
                for &o in &gone {
                    t.drop_object(o);
                }
            }
            // Every child of a destroyed object is now destroyed too or a root, so destroying each topmost one
            // destroys exactly the set.
            let tops: Vec<ObjectId> =
                gone.iter().copied().filter(|&x| self.store.parent(x).is_none_or(|p| !gone.contains(&p))).collect();
            for x in tops {
                debug_assert!(self.store.subtree(x).iter().all(|o| gone.contains(o)), "closed under the set");
                self.store.destroy(x)?;
            }
            fp.removed.extend(gone.iter().copied());
            Ok(())
        })();
        if let Err(e) = done {
            *self = saved;
            return Err(e);
        }
        self.settle_made(&saved.store, &fp);
        Ok((detached, fp))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use pe_core::{MemberKey, ObjectId};
    use pe_sim::Transform;

    use crate::components::{Hand, Player, register_player};
    use crate::{BlobStore, GENESIS, World};

    /// @design-reviewer's L1: a player body in the set, with its drawn shape and a hand under it, is kept whole as
    /// one root; only the topmost is reported.
    #[test]
    fn a_landing_keeps_a_body_whole_with_its_shape_and_hand() {
        let oid = ObjectId::from_u128;
        let mut w = World::new(1, BlobStore::default());
        register_player(&mut w.store);
        let owner = MemberKey([1; 32]);
        for (id, parent) in [(1, None), (7, Some(1)), (13, Some(7)), (14, Some(13)), (15, Some(13))] {
            w.create(oid(id), parent.map(oid), owner, GENESIS).expect("created");
            w.insert(oid(id), Transform::local([0.0, 1.0, id as f64])).expect("transform");
        }
        w.insert(oid(13), Player { owner, ..bytemuck::Zeroable::zeroed() }).expect("a body");
        w.insert(oid(15), Hand { owner, ..bytemuck::Zeroable::zeroed() }).expect("a hand");
        let pose = w.store.world_transform(oid(13));
        let destroy = BTreeSet::from([oid(7), oid(13), oid(14), oid(15)]);
        let (detached, fp) = w.settle_landing(&destroy, &[]).expect("the sets fit");
        assert_eq!(detached, [oid(13)]);
        assert_eq!(fp.removed, [oid(7)]);
        assert!(w.store.parent(oid(13)).is_none());
        assert_eq!(w.store.world_transform(oid(13)), pose);
        assert_eq!(w.store.children(oid(13)).collect::<Vec<_>>(), [oid(14), oid(15)], "the shape and hand stay on it");
    }
}
