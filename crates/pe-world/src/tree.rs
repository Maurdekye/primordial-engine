//! The hash tree (world-model.md 6): object records and leaves, the world tables, the config hash, the canonical
//! path-compressed 16-way trie per domain, and the S2 [`Tree`] calls on a world.
//!
//! The byte-level definitions are 6.6's; every node's hash is `pe_seams::Node::hash`, the one definition. This first
//! version computes from the rows and tables each time a tree is built: no hash is cached, so [`Tree::verify`] has
//! nothing to compare and always passes. The incremental leaf cache (6.4) comes later, measured first.

use pe_core::commit::Hasher;
use pe_core::coords::PosRow;
use pe_core::{Hash, LineId, ObjectId, Pos};
use pe_seams::{DomainId, Frame, LeafKey, Mismatch, Nibbles, Node, Record, Tree, TreePath};
use pe_sim::{ComponentDesc, ComponentId, FieldKind, RowVersion, WorldTransform};

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use crate::putback::Read;
use crate::world::World;

/// The largest record an edit may leave (6.6, R_max; @coordinator-opus): an object's record or a
/// table's, in bytes. pe-diverge refuses a claimed record longer than this, since a record pulled in pieces can only
/// be checked once whole; pe-world refuses an edit that would take a record past it, as `TooLarge` with this limit.
/// A ceiling far above use: about six full-size copy-then-deletes in one minute reach it in the tombstones table.
pub const MAX_RECORD_BYTES: usize = 256 << 20;

#[cfg(feature = "test-util")]
thread_local! {
    /// A test's lower ceiling, on its own thread only (`test_util::set_record_limit`).
    pub(crate) static RECORD_LIMIT: std::cell::Cell<usize> = const { std::cell::Cell::new(MAX_RECORD_BYTES) };
}

/// The ceiling apply checks: [`MAX_RECORD_BYTES`], or a test's lower one.
pub(crate) fn record_limit() -> usize {
    #[cfg(feature = "test-util")]
    {
        RECORD_LIMIT.with(|c| c.get())
    }
    #[cfg(not(feature = "test-util"))]
    {
        MAX_RECORD_BYTES
    }
}

/// The world tables, in their order in the tables root (6.6): the `LeafKey::Table` index is the position.
pub mod table {
    pub const REGISTRY: u8 = 0;
    pub const LINES: u8 = 1;
    pub const MODULES: u8 = 2;
    pub const GOVERNANCE: u8 = 3;
    pub const CLAIMS: u8 = 4;
    pub const COOLDOWNS: u8 = 5;
    pub const TOMBSTONES: u8 = 6;
    pub const HAND_PACKS: u8 = 7;
    pub const PUSH_WINDOWS: u8 = 8;
    /// Per-player fields (logic.md 7.4): which fields are per-player, and each member's published values.
    pub const FIELD_MODES: u8 = 9;
    pub const FEED: u8 = 10;
    /// Pinned cycle breaks (logic.md 3.5).
    pub const CYCLE_PINS: u8 = 11;
    pub const COUNT: usize = 12;
}

/// One table: its entries as (key bytes, value bytes), in key order.
type Entries = Vec<(Vec<u8>, Vec<u8>)>;

fn lp(out: &mut Vec<u8>, b: &[u8]) {
    out.extend_from_slice(&(b.len() as u64).to_le_bytes());
    out.extend_from_slice(b);
}

fn id_be(id: ObjectId) -> [u8; 16] {
    id.to_u128().to_be_bytes()
}

/// The field kind a frozen 6.6 code names, if any.
pub(crate) fn kind_of_code(c: u8) -> Option<FieldKind> {
    const ALL: [FieldKind; 18] = [
        FieldKind::U8,
        FieldKind::U16,
        FieldKind::U32,
        FieldKind::U64,
        FieldKind::I8,
        FieldKind::I16,
        FieldKind::I32,
        FieldKind::I64,
        FieldKind::F32,
        FieldKind::F64,
        FieldKind::Bool,
        FieldKind::ObjectRef,
        FieldKind::BlobRef,
        FieldKind::SimBlobRef,
        FieldKind::Pos,
        FieldKind::MemberKey,
        FieldKind::EntryRef,
        FieldKind::Hash,
    ];
    ALL.into_iter().find(|&k| kind_code(k) == c)
}

pub(crate) fn kind_code(k: FieldKind) -> u8 {
    match k {
        FieldKind::U8 => 0,
        FieldKind::U16 => 1,
        FieldKind::U32 => 2,
        FieldKind::U64 => 3,
        FieldKind::I8 => 4,
        FieldKind::I16 => 5,
        FieldKind::I32 => 6,
        FieldKind::I64 => 7,
        FieldKind::F32 => 8,
        FieldKind::F64 => 9,
        FieldKind::Bool => 10,
        FieldKind::ObjectRef => 11,
        FieldKind::BlobRef => 12,
        FieldKind::SimBlobRef => 13,
        FieldKind::Pos => 14,
        FieldKind::MemberKey => 15,
        FieldKind::EntryRef => 16,
        FieldKind::Hash => 17,
    }
}

/// A field's kind byte (6.6, 3.6): the kind's code in the low five bits, its colour space's code (0 for none) in the
/// high three, so a field without a colour space has the byte it always had.
pub(crate) fn field_byte(f: &pe_sim::FieldDesc) -> u8 {
    f.kind_byte(kind_code(f.kind))
}

/// The kind and colour space of a [`field_byte`]; `None` for an unknown kind or space.
pub(crate) fn field_of_byte(b: u8) -> Option<(FieldKind, Option<pe_sim::ColorSpace>)> {
    let (k, space) = pe_sim::FieldDesc::split_kind_byte(b)?;
    Some((kind_of_code(k)?, space))
}

/// A component description's bytes (6.6): `lp(name) ‖ row size ‖ field count ‖ per field, in offset order: lp(name)
/// ‖ kind byte ([`field_byte`]) ‖ offset ‖ count ‖ lp(unit)`. pe-sim keeps fields sorted by offset.
pub(crate) fn desc_bytes(d: &ComponentDesc) -> Vec<u8> {
    let mut b = Vec::new();
    lp(&mut b, d.name().as_bytes());
    b.extend_from_slice(&(d.size() as u32).to_le_bytes());
    b.extend_from_slice(&(d.fields().len() as u32).to_le_bytes());
    for f in d.fields() {
        lp(&mut b, f.name.as_bytes());
        b.push(field_byte(f));
        b.extend_from_slice(&f.offset.to_le_bytes());
        b.extend_from_slice(&f.count.to_le_bytes());
        lp(&mut b, f.unit.as_bytes());
    }
    b
}

/// The schema hash of a component description (6.6): `H("pe.schema" ‖ description bytes)`.
pub fn schema_hash(d: &ComponentDesc) -> Hash {
    Hash::of("pe.schema", &desc_bytes(d))
}

/// A row's canonical bytes (6.3): the stored bytes, each `Pos` field replaced by its canonical encoding (4.5).
fn canonical_row(d: &ComponentDesc, row: &[u8]) -> Vec<u8> {
    if !d.fields().iter().any(|f| f.kind == FieldKind::Pos) {
        return row.to_vec();
    }
    let mut out = Vec::with_capacity(row.len());
    let mut at = 0usize;
    let mut fields: Vec<_> = d.fields().iter().filter(|f| f.kind == FieldKind::Pos).collect();
    fields.sort_by_key(|f| f.offset);
    for f in fields {
        let start = f.offset as usize;
        out.extend_from_slice(&row[at..start]);
        for k in 0..f.count as usize {
            let o = start + k * size_of::<PosRow>();
            let raw = &row[o..o + size_of::<PosRow>()];
            let pos = bytemuck::try_pod_read_unaligned::<PosRow>(raw).ok().and_then(|r| Pos::from_row(r).ok());
            match pos {
                Some(p) => p.encode(&mut out),
                // A stored row passed validation, so this cannot happen; the raw bytes keep the hash total.
                None => out.extend_from_slice(raw),
            }
        }
        at = start + f.count as usize * size_of::<PosRow>();
    }
    out.extend_from_slice(&row[at..]);
    out
}

/// The length of `canonical_row(d, row)`, building it only for a row with a `Pos`, whose encoding is variable.
fn canonical_len(d: &ComponentDesc, row: &[u8]) -> usize {
    if d.fields().iter().any(|f| f.kind == FieldKind::Pos) { canonical_row(d, row).len() } else { row.len() }
}

/// The bytes of [`node_bytes`]: five links, creator, two entries, four `u32`s.
const NODE_LEN: usize = 5 * 16 + 3 * 32 + 4 * 4;
/// The bytes of [`version_bytes`].
const VERSION_LEN: usize = 52;

/// The length of an object's record ([`record_in`]) without building it; `None` if it does not exist. Checked
/// against [`MAX_RECORD_BYTES`] after an edit.
pub fn record_len(store: &pe_sim::SimStore, id: ObjectId) -> Option<usize> {
    if !store.exists(id) {
        return None;
    }
    let mut n = 16 + NODE_LEN + 4;
    for d in store.registry().iter().filter(|d| d.id() != ComponentId::NODE) {
        if let Some(row) = store.get_raw(d.id(), id) {
            n += 16 + 32 + 2 + VERSION_LEN + 8 + canonical_len(d, row);
        }
    }
    Some(n)
}

/// The length of the tombstones table's record (`table_record` of its entries) without building it. Checked against
/// [`MAX_RECORD_BYTES`] after an edit that adds tombstones.
pub fn tombstones_record_len(w: &World) -> usize {
    let reg = w.store.registry();
    let mut n = 8;
    for t in w.tombstones.values() {
        let mut pose = Vec::new();
        world_pose_bytes(&mut pose, &t.world);
        let mut v = 32 + 8 + 8 + if t.parent.is_some() { 17 } else { 1 } + 4 + pose.len() + NODE_LEN + 4;
        for (c, bytes, _) in &t.rows {
            v += 16 + VERSION_LEN + 8 + reg.get(*c).map_or(bytes.len(), |d| canonical_len(d, bytes));
        }
        v += crate::per_player::tombstone_modes_len(&t.modes);
        n += 8 + 16 + 8 + v;
    }
    n
}

/// A `Node` record's bytes (6.6); keep [`NODE_LEN`] in step: the five links, creator, the two version entries, the two ops, `born_on`, then 4
/// zero bytes.
fn node_bytes(out: &mut Vec<u8>, n: &pe_sim::Node) {
    for l in [n.parent, n.first_child, n.last_child, n.prev_sibling, n.next_sibling] {
        out.extend_from_slice(&l.to_u128().to_le_bytes());
    }
    out.extend_from_slice(&n.creator.0);
    out.extend_from_slice(&n.version_entry);
    out.extend_from_slice(&n.structural_entry);
    for v in [n.version_op, n.structural_op, n.born_on, 0] {
        out.extend_from_slice(&v.to_le_bytes());
    }
}

/// A row version's bytes (6.6): entry, op, tag (52 bytes; pe-sim's padding is not part of it).
fn version_bytes(out: &mut Vec<u8>, v: &RowVersion) {
    out.extend_from_slice(&v.entry);
    out.extend_from_slice(&v.op.to_le_bytes());
    out.extend_from_slice(&v.tag);
}

fn world_pose_bytes(out: &mut Vec<u8>, w: &Option<WorldTransform>) {
    match w {
        None => out.push(0),
        Some(w) => {
            out.push(1);
            w.pos.encode(out);
            for x in w.rot.iter().chain(&w.scale) {
                out.extend_from_slice(&x.to_le_bytes());
            }
        }
    }
}

/// An object's record (6.6) in `store`, from its rows alone; `None` if it does not exist.
/// Keep [`record_len`] in step with this encoding (6.6, R_max).
fn record_in(store: &pe_sim::SimStore, id: ObjectId) -> Option<Vec<u8>> {
    if !store.exists(id) {
        return None;
    }
    let mut b = Vec::new();
    b.extend_from_slice(&id.to_u128().to_le_bytes());
    node_bytes(&mut b, &store.node(id));
    let reg = store.registry();
    let mut rows: Vec<(&ComponentDesc, &[u8], RowVersion)> = Vec::new();
    for d in reg.iter() {
        if d.id() == ComponentId::NODE {
            continue;
        }
        if let Some(row) = store.get_raw(d.id(), id) {
            rows.push((d, row, store.row_version(d.id(), id).unwrap_or(RowVersion::NONE)));
        }
    }
    rows.sort_by_key(|(d, ..)| d.id());
    b.extend_from_slice(&(rows.len() as u32).to_le_bytes());
    for (d, row, v) in rows {
        b.extend_from_slice(&d.id().0.to_le_bytes());
        b.extend_from_slice(&schema_hash(d).0);
        // One instance per component in M1 (3.2's instances come with their slice).
        b.extend_from_slice(&0u16.to_le_bytes());
        version_bytes(&mut b, &v);
        lp(&mut b, &canonical_row(d, row));
    }
    Some(b)
}

/// An object's leaf hash in `store`, from its rows alone.
fn leaf_in(store: &pe_sim::SimStore, id: ObjectId) -> Option<Hash> {
    record_in(store, id).map(|r| Hash::of("pe.obj", &r))
}

impl World {
    /// An object's record (6.6), the preimage of its leaf hash; `None` if it does not exist.
    pub fn object_record(&self, id: ObjectId) -> Option<Vec<u8>> {
        record_in(&self.store, id)
    }

    /// An object's leaf hash (6.3): `H("pe.obj" ‖ record)`. The cached one (6.4) if no write touched the object since
    /// the last [`World::refresh_tree_cache`], else computed from its rows.
    pub fn object_hash(&self, id: ObjectId) -> Option<Hash> {
        match self.store.cached_hash(id) {
            Some(h) => Some(Hash(h)),
            None => leaf_in(&self.store, id),
        }
    }

    /// Stores the leaf hash of every object written since the last refresh (6.4), so later roots rehash only the
    /// objects written after it. Roots are equal with or without it; it only saves work. pe-replica's call, at cuts.
    /// Returns those objects in id order, each with its leaf hash now, `None` if it no longer exists (every object,
    /// the first time): L4's live leaf log keeps them per cut (re-solve step 4).
    pub fn refresh_tree_cache(&mut self) -> Vec<(ObjectId, Option<Hash>)> {
        let fresh = self.store.refresh_hashes(|s, id| leaf_in(s, id).expect("a live object has a record").0);
        fresh.into_iter().map(|(id, h)| (id, h.map(Hash))).collect()
    }

    /// [`World::root_hash`] with some objects' leaves given (re-solve step 4, L4's masked root): each of `leaves`
    /// (in id order, no repeats) is that object's leaf hash, or its absence for `None`, whatever this world holds for
    /// it; every other object's leaf is this world's.
    pub fn root_hash_with(&self, domain: DomainId, leaves: &[(ObjectId, Option<Hash>)]) -> Hash {
        debug_assert!(leaves.windows(2).all(|w| w[0].0 < w[1].0), "leaves in id order, no repeats");
        let mut items: BTreeMap<ObjectId, Hash> = (self.store.objects().iter())
            .map(|&id| (id, self.object_hash(id).expect("a live object has a record")))
            .collect();
        for &(id, h) in leaves {
            match h {
                Some(h) => items.insert(id, h),
                None => items.remove(&id),
            };
        }
        let items: Vec<(ObjectId, Nibbles, Hash)> =
            items.into_iter().map(|(id, h)| (id, Nibbles::of_id(id), h)).collect();
        let trie = (!items.is_empty()).then(|| Trie::build(&items, 0));
        WorldTree::with_trie(self, domain, trie).root
    }

    /// Rehashes every object from its rows alone and compares it with its cached leaf (@diverge-eng's R-H3): the
    /// first object whose cached hash differs, as a mismatch at its objects path.
    pub fn verify_tree_cache(&self, domain: DomainId) -> Result<(), Mismatch> {
        for &id in self.store.objects() {
            let Some(cached) = self.store.cached_hash(id) else { continue };
            let computed = leaf_in(&self.store, id).expect("a live object has a record");
            if computed.0 != cached {
                let path = TreePath::Objects { domain, prefix: Nibbles::of_id(id) };
                return Err(Mismatch { path, cached: Hash(cached), computed });
            }
        }
        Ok(())
    }

    /// The config bytes (6.6).
    pub fn config_bytes(&self) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&self.store.seed().to_le_bytes());
        b.extend_from_slice(&self.line.0.0);
        match &self.m1_marker {
            None => b.push(0),
            Some(l) => {
                b.push(1);
                b.extend_from_slice(&l.0.0);
            }
        }
        lp(&mut b, &self.agree_settings);
        b.extend_from_slice(&self.rate.hz().to_le_bytes());
        b.extend_from_slice(&self.depth_limit.to_le_bytes());
        for g in self.gravity {
            b.extend_from_slice(&g.to_le_bytes());
        }
        self.origin.encode(&mut b);
        let s = self.input_settings;
        for v in [s.claim_ms, s.cooldown_ms, s.push_budget, s.reach_mm, s.slack_mm] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        b.push(u8::from(self.blob_shapes));
        b
    }

    /// The world's line id (6.6, config item 2): all zero until the world has one.
    pub fn line(&self) -> LineId {
        self.line
    }

    /// Continues this world on `line` (F3's n = 2 branch, world-model.md 2.3; @diverge-eng's design v5, L3): the
    /// state stays as it is, and only the config record's line id, so the root, changes. Objects keep the ids they
    /// were made with on the old line. Trusted: called by the replica at the branch's frame, on every machine that
    /// continues the world on the new line, never by an edit.
    pub fn switch_line(&mut self, line: LineId) {
        self.line = line;
    }

    /// Sets pe-agree's settings record (6.6, config item 4): opaque bytes pe-world never parses. Set by the creator at
    /// genesis; later only by an agreed entry at a frame.
    pub fn set_agree_settings(&mut self, bytes: &[u8]) {
        self.agree_settings = Arc::from(bytes);
    }

    /// pe-agree's settings record, as set (empty until then).
    pub fn agree_settings(&self) -> &[u8] {
        &self.agree_settings
    }

    /// The entries of world table `index` (6.6), in key order. An unknown index has none.
    pub fn table_entries(&self, index: u8) -> Vec<(Vec<u8>, Vec<u8>)> {
        let mut e: Entries = Vec::new();
        match index {
            table::REGISTRY => {
                for d in self.store.registry().iter() {
                    let desc = desc_bytes(d);
                    // The registering script asset, zero for an engine component (6.6, slice D).
                    let mut v = self.script_ids.get(&d.id()).copied().unwrap_or([0; 32]).to_vec();
                    v.extend_from_slice(&Hash::of("pe.schema", &desc).0);
                    v.extend_from_slice(&desc);
                    e.push((d.id().0.to_be_bytes().to_vec(), v));
                }
            }
            table::MODULES => {
                // Each asset's current row and pending commit, in asset order (logic.md 6.2a).
                let assets: std::collections::BTreeSet<_> = self.modules.keys().chain(self.pending.keys()).collect();
                for a in assets {
                    let v = crate::script::modules_value(self.modules.get(a), self.pending.get(a));
                    e.push((a.to_vec(), v));
                }
            }
            table::GOVERNANCE => {
                for (k, p) in self.members.iter() {
                    e.push((k.0.to_vec(), p.to_le_bytes().to_vec()));
                }
            }
            table::CLAIMS => {
                for (o, c) in self.claims.iter() {
                    let mut v = c.hand.to_u128().to_le_bytes().to_vec();
                    v.extend_from_slice(&c.member.0);
                    v.extend_from_slice(&c.since.0.to_le_bytes());
                    v.extend_from_slice(&c.until.0.to_le_bytes());
                    e.push((id_be(*o).to_vec(), v));
                }
            }
            table::COOLDOWNS => {
                for ((m, o), u) in self.inputs.cooldowns.iter() {
                    let mut k = m.0.to_vec();
                    k.extend_from_slice(&id_be(*o));
                    e.push((k, u.0.to_le_bytes().to_vec()));
                }
            }
            table::TOMBSTONES => {
                // Keep `tombstones_record_len` in step with this encoding (6.6, R_max).
                for (id, t) in self.tombstones.iter() {
                    let mut v = t.by.0.0.to_vec();
                    v.extend_from_slice(&t.frame.0.to_le_bytes());
                    v.extend_from_slice(&t.expires.0.to_le_bytes());
                    match t.parent {
                        None => v.push(0),
                        Some(p) => {
                            v.push(1);
                            v.extend_from_slice(&p.to_u128().to_le_bytes());
                        }
                    }
                    v.extend_from_slice(&t.place.to_le_bytes());
                    world_pose_bytes(&mut v, &t.world);
                    node_bytes(&mut v, &t.node);
                    let mut rows: Vec<_> = t.rows.iter().collect();
                    rows.sort_by_key(|(c, ..)| *c);
                    v.extend_from_slice(&(rows.len() as u32).to_le_bytes());
                    for (c, bytes, rv) in rows {
                        v.extend_from_slice(&c.0.to_le_bytes());
                        version_bytes(&mut v, rv);
                        match self.store.registry().get(*c) {
                            Some(d) => lp(&mut v, &canonical_row(d, bytes)),
                            None => lp(&mut v, bytes),
                        }
                    }
                    // Its per-player field modes (logic.md 7.4), only when it had any, so a tombstone without them
                    // has the bytes it always had: a count (at least 1), then each row's key and value bytes.
                    crate::per_player::tombstone_modes_bytes(&mut v, &t.modes);
                    e.push((id_be(*id).to_vec(), v));
                }
            }
            table::HAND_PACKS => {
                for (hand, p) in self.inputs.packs.iter() {
                    let mut v = p.stamp.0.to_le_bytes().to_vec();
                    v.push(p.hold);
                    v.extend_from_slice(&(p.poses.len() as u32).to_le_bytes());
                    for q in &p.poses {
                        q.pos.encode(&mut v);
                        for x in q.rot.iter().chain([&q.grip]) {
                            v.extend_from_slice(&x.to_le_bytes());
                        }
                        v.push(u8::from(q.engaged));
                    }
                    e.push((id_be(*hand).to_vec(), v));
                }
                // Player bodies' packs (8.2), under 17-byte keys: none in a world without bodies, so its table is
                // the one it always had. Then the whole table in key order.
                if !self.inputs.body_packs.is_empty()
                    || !self.inputs.moves.is_empty()
                    || !self.inputs.grounds.is_empty()
                {
                    let key = |id: ObjectId, tag: u8| {
                        let mut k = id_be(id).to_vec();
                        k.push(tag);
                        k
                    };
                    for (hand, p) in self.inputs.body_packs.iter() {
                        e.push((key(*hand, crate::player::KEY_BODY_HAND), crate::player::encode_body_pack(p)));
                    }
                    for (body, p) in self.inputs.moves.iter() {
                        e.push((key(*body, crate::player::KEY_MOVE), crate::player::encode_move_pack(p)));
                    }
                    for (body, &(ground, until)) in self.inputs.grounds.iter() {
                        e.push((key(*body, crate::player::KEY_GROUND), crate::player::encode_ground(ground, until)));
                    }
                    e.sort_unstable_by(|a, b| a.0.cmp(&b.0));
                }
            }
            table::PUSH_WINDOWS => {
                for (m, q) in self.inputs.pushes.iter() {
                    let mut v = (q.len() as u32).to_le_bytes().to_vec();
                    for (f, n) in q {
                        v.extend_from_slice(&f.0.to_le_bytes());
                        v.extend_from_slice(&n.to_bits().to_le_bytes());
                    }
                    e.push((m.0.to_vec(), v));
                }
            }
            // The branch record (F3's n = 2 branch); empty for a world that never branched, as in all of M1's sessions.
            table::LINES => e = self.branch.entries(),
            table::FIELD_MODES => e = self.per_player.mode_entries(),
            table::FEED => e = self.per_player.feed_entries(),
            table::CYCLE_PINS => e = crate::cycle_pins::entries(&self.cycle_pins),
            _ => {}
        }
        e.sort();
        e
    }

    /// The S2 tree of this world as one domain (6.2), computed from the rows and tables now.
    pub fn tree(&self, domain: DomainId) -> WorldTree<'_> {
        WorldTree::new(self, domain)
    }

    /// The world root of this world as one domain (6.2).
    pub fn root_hash(&self, domain: DomainId) -> Hash {
        self.tree(domain).root
    }
}

/// A table's record (6.6): `count u64 ‖ lp(key) ‖ lp(value) …`, in key order. Its hash adds the context and index.
pub fn table_record(entries: &[(Vec<u8>, Vec<u8>)]) -> Vec<u8> {
    let mut b = (entries.len() as u64).to_le_bytes().to_vec();
    for (k, v) in entries {
        lp(&mut b, k);
        lp(&mut b, v);
    }
    b
}

/// A table's hash (6.6): `H("pe.table" ‖ index u8 ‖ record)`.
pub fn table_hash(index: u8, record: &[u8]) -> Hash {
    let mut h = Hasher::new("pe.table");
    h.write_u8(index).write(record);
    h.finish()
}

/// One node of the canonical trie, with its hash.
enum Trie {
    Leaf { id: ObjectId, object_hash: Hash, hash: Hash },
    Inner { prefix: Nibbles, children: Vec<(u8, Trie)>, hash: Hash },
}

impl Trie {
    fn hash(&self) -> Hash {
        match self {
            Trie::Leaf { hash, .. } | Trie::Inner { hash, .. } => *hash,
        }
    }

    fn node(&self) -> Node {
        match self {
            Trie::Leaf { id, object_hash, .. } => Node::Leaf { id: *id, object_hash: *object_hash },
            Trie::Inner { prefix, children, .. } => {
                Node::Inner { prefix: prefix.clone(), children: children.iter().map(|(n, c)| (*n, c.hash())).collect() }
            }
        }
    }

    /// The canonical trie over `items` (sorted by id, at least one), all sharing their first `depth` nibbles (6.2):
    /// a leaf alone, otherwise an inner node at the depth where the first and last ids first differ.
    fn build(items: &[(ObjectId, Nibbles, Hash)], depth: usize) -> Trie {
        if let [(id, _, object_hash)] = items {
            let hash = Node::Leaf { id: *id, object_hash: *object_hash }.hash().expect("a leaf always hashes");
            return Trie::Leaf { id: *id, object_hash: *object_hash, hash };
        }
        let (first, last) = (items[0].1.as_slice(), items[items.len() - 1].1.as_slice());
        let d = (depth..Nibbles::MAX).find(|&d| first[d] != last[d]).expect("distinct ids differ in some nibble");
        let mut children = Vec::new();
        let mut at = 0;
        while at < items.len() {
            let n = items[at].1.as_slice()[d];
            let end = at + items[at..].iter().take_while(|x| x.1.as_slice()[d] == n).count();
            children.push((n, Trie::build(&items[at..end], d + 1)));
            at = end;
        }
        let prefix = Nibbles::new(first[..d].to_vec()).expect("a prefix of an id");
        let node =
            Node::Inner { prefix: prefix.clone(), children: children.iter().map(|(n, c)| (*n, c.hash())).collect() };
        let hash = node.hash().expect("a canonical inner node always hashes");
        Trie::Inner { prefix, children, hash }
    }

    /// The node covering `prefix` (6.5): the shallowest one whose own prefix starts with it, with the nodes above
    /// it on the way down.
    fn covering<'t>(&'t self, prefix: &Nibbles, path: &mut Vec<&'t Trie>) -> Option<&'t Trie> {
        match self {
            Trie::Leaf { id, .. } => Nibbles::of_id(*id).starts_with(prefix).then_some(self),
            Trie::Inner { prefix: p, children, .. } => {
                if p.starts_with(prefix) {
                    return Some(self);
                }
                if !prefix.starts_with(p) {
                    return None;
                }
                let n = prefix.as_slice()[p.len()];
                let (_, child) = children.iter().find(|(c, _)| *c == n)?;
                path.push(self);
                child.covering(prefix, path)
            }
        }
    }
}

/// A world's canonical objects trie (6.2), `None` with no objects.
fn trie_of(world: &World) -> Option<Trie> {
    let items: Vec<(ObjectId, Nibbles, Hash)> = world
        .store
        .objects()
        .iter()
        .map(|&id| (id, Nibbles::of_id(id), world.object_hash(id).expect("a live object has a record")))
        .collect();
    (!items.is_empty()).then(|| Trie::build(&items, 0))
}

/// pe-world's S2 tree on one world state (6.2, 6.5): built from the rows and tables when made.
pub struct WorldTree<'a> {
    world: &'a World,
    domain: DomainId,
    trie: Option<Trie>,
    tables: Vec<Hash>,
    config: Hash,
    root: Hash,
}

impl<'a> WorldTree<'a> {
    fn new(world: &'a World, domain: DomainId) -> WorldTree<'a> {
        WorldTree::with_trie(world, domain, trie_of(world))
    }

    /// The tree with `trie` as its objects part ([`World::root_hash_with`]).
    fn with_trie(world: &'a World, domain: DomainId, trie: Option<Trie>) -> WorldTree<'a> {
        let tables: Vec<Hash> =
            (0..table::COUNT as u8).map(|i| table_hash(i, &table_record(&world.table_entries(i)))).collect();
        let config = Hash::of("pe.config", &world.config_bytes());
        let mut t = WorldTree { world, domain, trie, tables, config, root: Hash::ZERO };
        t.root = t.world_node().hash().expect("one domain is in order");
        t
    }

    fn objects_root(&self) -> Hash {
        self.trie.as_ref().map_or_else(|| Node::Empty.hash().expect("empty hashes"), Trie::hash)
    }

    fn domain_node(&self) -> Node {
        Node::Domain { domain: self.domain, objects: self.objects_root(), physics: self.world.physics_global }
    }

    fn tables_node(&self) -> Node {
        Node::Tables(self.tables.clone())
    }

    fn world_node(&self) -> Node {
        Node::World {
            frame: self.world.frame(),
            config: self.config,
            tables: self.tables_node().hash().expect("tables hash"),
            domains: vec![(self.domain, self.domain_node().hash().expect("a domain hashes"))],
        }
    }

    fn objects_node(&self, prefix: &Nibbles) -> Node {
        let mut path = Vec::new();
        match self.trie.as_ref().and_then(|t| t.covering(prefix, &mut path)) {
            Some(n) => n.node(),
            None => Node::Empty,
        }
    }
}

impl Tree for WorldTree<'_> {
    fn root(&self) -> Hash {
        self.root
    }

    fn frame(&self) -> Frame {
        self.world.frame()
    }

    fn node(&self, path: &TreePath) -> Option<Node> {
        match path {
            TreePath::World => Some(self.world_node()),
            TreePath::Tables => Some(self.tables_node()),
            TreePath::Domain(d) => (*d == self.domain).then(|| self.domain_node()),
            TreePath::Objects { domain, prefix } => (*domain == self.domain).then(|| self.objects_node(prefix)),
        }
    }

    fn export(&self, keys: &[LeafKey]) -> Vec<Record> {
        let mut out = Vec::new();
        for &key in keys {
            match key {
                LeafKey::Object(id) => {
                    let Some(bytes) = self.world.object_record(id) else { continue };
                    let mut path = Vec::new();
                    let Some(trie) = &self.trie else { continue };
                    if trie.covering(&Nibbles::of_id(id), &mut path).is_none() {
                        continue;
                    }
                    let mut proof = vec![self.world_node(), self.domain_node()];
                    proof.extend(path.iter().map(|t| t.node()));
                    out.push(Record { key, bytes: bytes.into(), proof });
                }
                LeafKey::Table(i) if (i as usize) < table::COUNT => {
                    let bytes = table_record(&self.world.table_entries(i));
                    out.push(Record { key, bytes: bytes.into(), proof: vec![self.world_node(), self.tables_node()] });
                }
                LeafKey::Config => {
                    out.push(Record { key, bytes: self.world.config_bytes().into(), proof: vec![self.world_node()] });
                }
                LeafKey::Table(_) | LeafKey::Physics(_) => {}
            }
        }
        out
    }

    fn object_hashes(&self, ids: &[ObjectId]) -> Vec<(ObjectId, Option<Hash>)> {
        ids.iter().map(|&id| (id, self.world.object_hash(id))).collect()
    }

    /// Every cached leaf against its rows (6.4). The tables, the config and the inner nodes are computed fresh for
    /// each tree, so only the leaves can disagree.
    fn verify(&self) -> Result<(), Mismatch> {
        self.world.verify_tree_cache(self.domain)
    }

    /// The blobs these leaves need (3.4; S2 v1.8), as far as this machine has the bytes, in ascending order of hash:
    /// the inline-class blobs an object's rows reference, and every tombstone's kept rows when the tombstones table is
    /// among the keys; and the source archives the modules table names when it is among them (logic.md 4.1a), so a
    /// joiner can build the world's scripts.
    fn export_blobs(&self, keys: &[LeafKey]) -> Vec<bytes::Bytes> {
        let ids: Vec<ObjectId> =
            keys.iter().filter_map(|k| if let LeafKey::Object(id) = k { Some(*id) } else { None }).collect();
        let tombstones = keys.contains(&LeafKey::Table(table::TOMBSTONES));
        let mut refs: std::collections::BTreeSet<_> =
            crate::inline::state_refs(self.world, &ids, tombstones).into_keys().collect();
        if keys.contains(&LeafKey::Table(table::MODULES)) {
            refs.extend(crate::inline::archive_refs(self.world));
        }
        (refs.iter()).filter_map(|r| self.world.blobs().get(r)).map(|b| bytes::Bytes::copy_from_slice(&b)).collect()
    }
}

/// What differs between two states of a world (the single-pass merge's two-merge case, divergence.md 9.2;
/// @coordinator-opus): when a merge's base is below an earlier merge's landing A1, W2 gets a put-back of
/// exactly what changed between O2 just before A1 and `S_A1`. [`World::changed_since`] finds it by the hash tree.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StateDiff {
    /// The objects that differ, in id order, live in either state: a leaf only one state has or whose record differs
    /// (rows, versions, `Node` links: a move changes the old and new parents' and siblings' records too), and every
    /// object an object-keyed table entry differs for (a claim, a cooldown, a tombstone, a hand or body pack or move,
    /// a field-mode row or a feed value).
    pub objects: Vec<ObjectId>,
    /// The records that differ, for the put-back (`put_back(from, &reads, &[])` makes `before` into `self`'s state
    /// for them): an object only one state has (`Exists`: brought back whole, or removed), else each row whose bytes
    /// or version differ and the `Node` row when its record or links differ; and every table row that differs, by its
    /// key (@coordinator-opus: tables count as rows): a registered component, a module row, a role, a
    /// claim, a cooldown, a tombstone (as `Exists`), a hand, body or move pack, a push window, a field mode, a feed
    /// value.
    pub reads: Vec<Read>,
    /// The world tables (6.6 indices) that differ and have no keyed record: only the lines table (the branch
    /// record), which a put-back never copies [I]; the caller decides.
    pub tables: Vec<u8>,
    /// The config differs (6.6).
    pub config: bool,
    /// The domain's `physics_global` record differs (replica.md 3.4).
    pub physics_global: bool,
}

impl StateDiff {
    /// Nothing differs but, perhaps, the frame.
    pub fn is_empty(&self) -> bool {
        self.objects.is_empty()
            && self.reads.is_empty()
            && self.tables.is_empty()
            && !self.config
            && !self.physics_global
    }
}

impl World {
    /// What differs between `before` and `self` (6.2's tree; the frame is not compared). The objects come from the two
    /// tries, descending only where hashes differ, so the walk is linear in what changed (times the trie's depth).
    /// The tries themselves are built from the leaf caches (6.4), rehashing only objects written since the last
    /// refresh, but with O(n) inner nodes until the tree is incremental [I]. The tables are compared by entry.
    pub fn changed_since(&self, before: &World) -> StateDiff {
        let mut objects = BTreeSet::new();
        match (trie_of(before), trie_of(self)) {
            (Some(a), Some(b)) => Trie::diff(&a, &b, &mut objects),
            (Some(t), None) | (None, Some(t)) => t.leaves(&mut objects),
            (None, None) => {}
        }
        let mut reads = BTreeSet::new();
        for &x in &objects {
            let (was, is) = (before.store.exists(x), self.store.exists(x));
            if was != is {
                reads.insert(Read::Exists(x));
                continue;
            }
            if !is {
                continue;
            }
            if bytemuck::bytes_of(&before.store.node(x)) != bytemuck::bytes_of(&self.store.node(x)) {
                reads.insert(Read::Row(x, ComponentId::NODE));
            }
            let comps: BTreeSet<ComponentId> =
                before.store.object_rows(x).into_iter().chain(self.store.object_rows(x)).map(|(c, ..)| c).collect();
            for c in comps {
                let row = |w: &World| w.store.get_raw(c, x).map(|b| (b.to_vec(), w.store.row_version(c, x)));
                if row(before) != row(self) {
                    reads.insert(Read::Row(x, c));
                }
            }
        }
        let mut tables = Vec::new();
        for i in 0..table::COUNT as u8 {
            let (a, b) = (before.table_entries(i), self.table_entries(i));
            if a == b {
                continue;
            }
            let mut whole = false;
            for key in changed_keys(&a, &b) {
                if let Some(o) = table_object(i, key) {
                    objects.insert(o);
                }
                match table_read(i, key) {
                    Some(r) => {
                        reads.insert(r);
                    }
                    None => whole = true,
                }
            }
            if whole {
                tables.push(i);
            }
        }
        StateDiff {
            objects: objects.into_iter().collect(),
            reads: reads.into_iter().collect(),
            tables,
            config: before.config_bytes() != self.config_bytes(),
            physics_global: before.physics_global != self.physics_global,
        }
    }
}

/// The keys whose entries differ between two tables in key order: in one only, or with another value.
fn changed_keys<'e>(a: &'e Entries, b: &'e Entries) -> Vec<&'e [u8]> {
    let (mut i, mut j, mut out) = (0, 0, Vec::new());
    while i < a.len() || j < b.len() {
        match (a.get(i), b.get(j)) {
            (Some(x), Some(y)) if x.0 == y.0 => {
                if x.1 != y.1 {
                    out.push(x.0.as_slice());
                }
                i += 1;
                j += 1;
            }
            (Some(x), Some(y)) if x.0 < y.0 => {
                out.push(x.0.as_slice());
                i += 1;
            }
            (Some(_) | None, Some(y)) => {
                out.push(y.0.as_slice());
                j += 1;
            }
            (Some(x), None) => {
                out.push(x.0.as_slice());
                i += 1;
            }
            (None, None) => unreachable!("the loop runs while either has an entry"),
        }
    }
    out
}

/// The keyed record an entry of table `index` is, from its 6.6 key bytes; `None` for the lines table (or a key that
/// doesn't decode, which a world's own table never has).
fn table_read(index: u8, key: &[u8]) -> Option<Read> {
    let id = |b: &[u8]| -> Option<ObjectId> { Some(ObjectId::from_u128(u128::from_be_bytes(b.try_into().ok()?))) };
    let comp = |b: &[u8]| -> Option<ComponentId> { Some(ComponentId(u128::from_be_bytes(b.try_into().ok()?))) };
    let k32 = |b: &[u8]| -> Option<[u8; 32]> { b.try_into().ok() };
    let member = |b: &[u8]| k32(b).map(pe_core::MemberKey);
    Some(match index {
        table::REGISTRY => Read::Registry(comp(key)?),
        table::MODULES => Read::Module(k32(key)?),
        table::GOVERNANCE => Read::Member(member(key)?),
        table::PUSH_WINDOWS => Read::Push(member(key)?),
        table::CLAIMS => Read::Claim(id(key)?),
        table::TOMBSTONES => Read::Exists(id(key)?),
        table::COOLDOWNS if key.len() == 48 => Read::Cooldown(member(&key[..32])?, id(&key[32..])?),
        table::HAND_PACKS => match key.len() {
            16 => Read::Pack(id(key)?, 0),
            17 => Read::Pack(id(&key[..16])?, key[16]),
            _ => return None,
        },
        table::FIELD_MODES if key.len() == 35 => Read::Mode(crate::per_player::ModeKey {
            component: comp(&key[..16])?,
            field: u16::from_be_bytes([key[16], key[17]]),
            object: match key[18] {
                1 => Some(id(&key[19..35])?),
                _ => None,
            },
        }),
        table::FEED if key.len() == 66 => Read::Feed(crate::per_player::FeedKey {
            object: id(&key[..16])?,
            component: comp(&key[16..32])?,
            field: u16::from_be_bytes([key[32], key[33]]),
            member: member(&key[34..66])?,
        }),
        _ => return None,
    })
}

/// The object an entry of table `index` is keyed by, from its 6.6 key bytes; `None` for a table or entry no object
/// keys.
fn table_object(index: u8, key: &[u8]) -> Option<ObjectId> {
    let id = |b: &[u8]| -> Option<ObjectId> { Some(ObjectId::from_u128(u128::from_be_bytes(b.try_into().ok()?))) };
    match index {
        // `id`, a hand or body pack's `id ‖ tag`, and a feed value's `id ‖ component ‖ field ‖ member`.
        table::CLAIMS | table::TOMBSTONES | table::HAND_PACKS | table::FEED => id(key.get(..16)?),
        // `member (32) ‖ id`.
        table::COOLDOWNS => id(key.get(key.len().checked_sub(16)?..)?),
        // `component (16) ‖ field (2) ‖ 1 ‖ id`, or `‖ 0 ‖ zeros` for a whole component's mode.
        table::FIELD_MODES => match key.get(18)? {
            1 => id(key.get(19..35)?),
            _ => None,
        },
        _ => None,
    }
}

impl Trie {
    /// The nibbles this node covers: a leaf's whole id, an inner node's prefix.
    fn prefix(&self) -> Nibbles {
        match self {
            Trie::Leaf { id, .. } => Nibbles::of_id(*id),
            Trie::Inner { prefix, .. } => prefix.clone(),
        }
    }

    /// Every leaf beneath this node.
    fn leaves(&self, out: &mut BTreeSet<ObjectId>) {
        match self {
            Trie::Leaf { id, .. } => {
                out.insert(*id);
            }
            Trie::Inner { children, .. } => children.iter().for_each(|(_, c)| c.leaves(out)),
        }
    }

    /// The ids whose leaf is in one of `a` and `b` only, or differs. Equal hashes cover equal subtrees (a node's hash
    /// binds its prefix and children), so only differing paths are walked.
    fn diff(a: &Trie, b: &Trie, out: &mut BTreeSet<ObjectId>) {
        if a.hash() == b.hash() {
            return;
        }
        let (pa, pb) = (a.prefix(), b.prefix());
        match (a, b) {
            (Trie::Inner { children: ca, .. }, Trie::Inner { children: cb, .. }) if pa == pb => {
                let (mut i, mut j) = (0, 0);
                while i < ca.len() || j < cb.len() {
                    match (ca.get(i), cb.get(j)) {
                        (Some((n, x)), Some((m, y))) if n == m => {
                            Trie::diff(x, y, out);
                            i += 1;
                            j += 1;
                        }
                        (Some((n, x)), Some((m, _))) if n < m => {
                            x.leaves(out);
                            i += 1;
                        }
                        (Some(_) | None, Some((_, y))) => {
                            y.leaves(out);
                            j += 1;
                        }
                        (Some((_, x)), None) => {
                            x.leaves(out);
                            i += 1;
                        }
                        (None, None) => unreachable!("the loop runs while either has a child"),
                    }
                }
            }
            // Two leaves of one id (equal prefixes: a leaf's is all 32 nibbles, an inner node's shorter).
            _ if pa == pb => a.leaves(out),
            _ if pa.len() < pb.len() && pb.starts_with(&pa) => Trie::descend(a, b, pa.len(), out),
            _ if pb.len() < pa.len() && pa.starts_with(&pb) => Trie::descend(b, a, pb.len(), out),
            // Disjoint prefixes: nothing in common.
            _ => {
                a.leaves(out);
                b.leaves(out);
            }
        }
    }

    /// `shallow` is an inner node whose prefix is a strict prefix of `deep`'s: `deep` pairs with its child at the
    /// next nibble; every other child, and `deep` if there is none, differs whole.
    fn descend(shallow: &Trie, deep: &Trie, at: usize, out: &mut BTreeSet<ObjectId>) {
        let Trie::Inner { children, .. } = shallow else {
            unreachable!("a leaf's prefix is a whole id, which no other prefix extends")
        };
        let n = deep.prefix().as_slice()[at];
        let mut paired = false;
        for (c, t) in children {
            if *c == n {
                paired = true;
                Trie::diff(t, deep, out);
            } else {
                t.leaves(out);
            }
        }
        if !paired {
            deep.leaves(out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 6.6 freezes the field-kind numbers; pe-sim's declaration order is the same today. A reordered or extended
    /// `FieldKind` fails here, not silently in a root.
    #[test]
    fn kind_numbers_are_frozen() {
        use FieldKind::*;
        let all = [
            U8, U16, U32, U64, I8, I16, I32, I64, F32, F64, Bool, ObjectRef, BlobRef, SimBlobRef, Pos, MemberKey,
            EntryRef, Hash,
        ];
        for (i, k) in all.into_iter().enumerate() {
            assert_eq!(kind_code(k), i as u8, "{k:?}");
            assert_eq!(k as u8, i as u8, "pe-sim's FieldKind order moved: {k:?}");
        }
    }
}

#[cfg(test)]
mod unit_tests {
    use super::*;
    use crate::components::{Shape, engine_registry, ids};
    use pe_sim::{Component, FieldDesc};

    /// world-model.md 3.6: the engine's units are in the registry, and a unit is part of the hashed description.
    #[test]
    fn units_are_hashed() {
        let r = engine_registry();
        let units = |c| r.get(c).unwrap().fields().iter().map(|f| (f.name.clone(), f.unit.clone())).collect::<Vec<_>>();
        assert!(units(ids::SHAPE).contains(&("density".into(), "kg/m^3".into())));
        assert!(units(ComponentId::TRANSFORM).contains(&("pos".into(), "m".into())));
        assert!(units(ids::APPEARANCE).iter().all(|(_, u)| u.is_empty()));
        let shape = Shape::desc();
        let bare = ComponentDesc::new(
            shape.id(),
            shape.name(),
            shape.fields().iter().map(|f| FieldDesc { unit: String::new(), ..f.clone() }).collect(),
        )
        .unwrap();
        assert_ne!(schema_hash(&shape), schema_hash(&bare));
        let b = desc_bytes(&shape);
        assert!(b.windows(8 + 6).any(|w| w == [&6u64.to_le_bytes()[..], b"kg/m^3"].concat()));
    }
}
