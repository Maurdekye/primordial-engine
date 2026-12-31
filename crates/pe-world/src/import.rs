//! Import (world-model.md 6.5, repair rung 2 and a joiner): a world patched from records, each checked against the
//! agreed root before anything is applied, with the absent leaves removed. The byte formats are 6.6's.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

use pe_core::coords::{CellKey, MAX_LEVEL};
use pe_core::{EntryRef, Frame, Hash, LineId, MemberKey, ObjectId, Pos};
use pe_seams::placed::{GROUPS, STATICS};
use pe_seams::{CutImport, DomainId, ImportError, LeafKey, Nibbles, Node, Record, SimRate};
use pe_sim::{ComponentDesc, ComponentId, FieldKind, RowVersion, WorldTransform};

use crate::components::ids;
use crate::input::{HandPose, InputSettings, Pack};
use crate::script::AssetId;
use crate::stones::Trace;
use crate::tree::{TABLE_SIDES, TableSide, WITH_OBJECT, row_object, schema_hash, table, table_hash};
use crate::world::{Claim, Tombstone, World};

/// A reader over a record's bytes; every read is checked, so a short or malformed record is an error, never a panic.
struct Rd<'a>(&'a [u8]);

impl<'a> Rd<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        if self.0.len() < n {
            return None;
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Some(a)
    }
    fn arr<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N).map(|b| b.try_into().expect("N bytes"))
    }
    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }
    fn u16(&mut self) -> Option<u16> {
        self.arr().map(u16::from_le_bytes)
    }
    fn u32(&mut self) -> Option<u32> {
        self.arr().map(u32::from_le_bytes)
    }
    fn u64(&mut self) -> Option<u64> {
        self.arr().map(u64::from_le_bytes)
    }
    fn u128(&mut self) -> Option<u128> {
        self.arr().map(u128::from_le_bytes)
    }
    fn f32(&mut self) -> Option<f32> {
        self.arr().map(f32::from_le_bytes)
    }
    fn lp(&mut self) -> Option<&'a [u8]> {
        let n = usize::try_from(self.u64()?).ok()?;
        self.take(n)
    }
    fn pos(&mut self) -> Option<Pos> {
        let (p, n) = Pos::decode(self.0).ok()?;
        self.take(n)?;
        Some(p)
    }
    fn id(&mut self) -> Option<ObjectId> {
        Some(ObjectId::from_u128(self.u128()?))
    }
    /// One of the cells there are.
    fn cell(&mut self) -> Option<CellKey> {
        let level = i32::from_le_bytes(self.arr()?);
        let c = [self.arr()?, self.arr()?, self.arr()?].map(i128::from_le_bytes);
        Some(CellKey { level, c }).filter(|c| level <= MAX_LEVEL && pe_seams::cubes::is_cube(c))
    }
    fn opt_id(&mut self) -> Option<Option<ObjectId>> {
        match self.u8()? {
            0 => Some(None),
            1 => Some(Some(self.id()?)),
            _ => None,
        }
    }
    fn end(&self) -> Option<()> {
        self.0.is_empty().then_some(())
    }
}

fn read_node(r: &mut Rd) -> Option<pe_sim::Node> {
    Some(pe_sim::Node {
        parent: r.id()?,
        place: pe_sim::Place::from_u128(r.u128()?),
        creator: MemberKey(r.arr()?),
        version_entry: r.arr()?,
        version_op: r.u32()?,
        made: r.u32()?,
        apart: r.u32().filter(|a| *a <= 1)?,
        _pad: 0,
    })
}

fn read_version(r: &mut Rd) -> Option<RowVersion> {
    Some(RowVersion { entry: r.arr()?, op: r.u32()?, tag: r.arr()?, _pad: 0 })
}

/// Canonical row bytes back to stored ones: each `Pos` field's canonical encoding back to its 48-byte row.
fn stored_row(d: &ComponentDesc, canonical: &[u8]) -> Option<Vec<u8>> {
    let mut fields: Vec<_> = d.fields().iter().filter(|f| f.kind == FieldKind::Pos).collect();
    fields.sort_by_key(|f| f.offset);
    let mut out = Vec::with_capacity(d.size());
    let mut r = Rd(canonical);
    for f in fields {
        let gap = (f.offset as usize).checked_sub(out.len())?;
        out.extend_from_slice(r.take(gap)?);
        for _ in 0..f.count {
            out.extend_from_slice(bytemuck::bytes_of(&r.pos()?.to_row()));
        }
    }
    let rest = d.size().checked_sub(out.len())?;
    out.extend_from_slice(r.take(rest)?);
    r.end()?;
    Some(out)
}

/// One decoded object record.
struct ObjectRecord {
    id: ObjectId,
    node: pe_sim::Node,
    rows: Vec<(ComponentId, Vec<u8>, RowVersion)>,
}

fn decode_object(world: &World, bytes: &[u8]) -> Option<ObjectRecord> {
    let mut r = Rd(bytes);
    let id = r.id()?;
    let node = read_node(&mut r)?;
    let n = r.u32()?;
    let mut rows = Vec::new();
    let mut last: Option<ComponentId> = None;
    for _ in 0..n {
        let c = ComponentId(r.u128()?);
        if c == ComponentId::NODE || last.is_some_and(|l| l >= c) {
            return None;
        }
        last = Some(c);
        let d = world.store.registry().get(c)?;
        if r.arr::<32>()? != schema_hash(d).0 || r.u16()? != 0 {
            return None;
        }
        let v = read_version(&mut r)?;
        rows.push((c, stored_row(d, r.lp()?)?, v));
    }
    r.end()?;
    Some(ObjectRecord { id, node, rows })
}

/// The leaf a record proves, checked up its proof to `target` (6.5): the root node, the domain, then the trie's inner
/// nodes, each naming the next. Returns the domain node.
fn check_object(target: Hash, domain: DomainId, id: ObjectId, bytes: &[u8], proof: &[Arc<Node>]) -> Option<Node> {
    let [world, dom, inner @ ..] = proof else { return None };
    let Node::World { domains, .. } = &**world else { return None };
    if world.hash()? != target {
        return None;
    }
    let Node::Domain { domain: d, objects, .. } = &**dom else { return None };
    if *d != domain || domains.iter().find(|x| x.0 == domain)?.1 != dom.hash()? {
        return None;
    }
    let nibbles = Nibbles::of_id(id);
    let mut child = Node::Leaf { id, object_hash: pe_seams::object_hash(bytes) }.hash()?;
    for node in inner.iter().rev() {
        let Node::Inner { prefix, children } = &**node else { return None };
        if !nibbles.starts_with(prefix) {
            return None;
        }
        let n = nibbles.as_slice()[prefix.len()];
        if children.iter().find(|c| c.0 == n)?.1 != child {
            return None;
        }
        child = node.hash()?;
    }
    (child == *objects).then(|| (**dom).clone())
}

/// [`check_object`] for a record in the tree by cell, an object's or the rows' of a table: the root node, the domain, then
/// down that tree ([`pe_seams::placed::proves`]). Where it lies there isn't looked at: the import works that out itself, and
/// the root says whether it's right.
fn check_placed(target: Hash, domain: DomainId, rec: &Record) -> Option<Node> {
    let [world, dom, below @ ..] = &rec.proof[..] else { return None };
    let (Node::World { domains, .. }, Node::Domain { domain: d, objects, .. }) = (&**world, &**dom) else {
        return None;
    };
    let named = world.hash()? == target && *d == domain && domains.iter().find(|x| x.0 == domain)?.1 == dom.hash()?;
    (named && pe_seams::placed::proves(*objects, below, &rec.key, &rec.bytes)).then(|| (**dom).clone())
}

/// What a table has of an object now: its rows, or none.
type RowsNow<'a> = Vec<(&'a [u8], &'a [u8])>;

/// The rows in table `t`'s record of the one object `id`, or of none at all for the zero id.
fn rows_of_one(t: u8, id: ObjectId, record: &[u8]) -> Option<RowsNow<'_>> {
    let rows = table_entries(record).filter(|r| !r.is_empty() && WITH_OBJECT.contains(&t))?;
    rows.iter().all(|(k, _)| row_object(t, k).unwrap_or(ObjectId::NONE) == id).then_some(rows)
}

/// The config record (S2 v1.3's `LeafKey::Config`): its proof is `[Node::World]`, and it checks as
/// `H("pe.config", bytes) == World.config`.
fn check_config(target: Hash, bytes: &[u8], proof: &[Arc<Node>]) -> Option<()> {
    let [world] = proof else { return None };
    let Node::World { config, .. } = &**world else { return None };
    (world.hash()? == target && *config == Hash::of("pe.config", bytes)).then_some(())
}

/// The world settings a config record carries (6.6's config bytes, in order).
struct Config {
    seed: u64,
    line: LineId,
    m1_marker: Option<LineId>,
    agree_settings: Vec<u8>,
    rate: SimRate,
    depth_limit: u32,
    gravity: [f32; 3],
    origin: Pos,
    input_settings: InputSettings,
    blob_shapes: bool,
    player_kind: crate::player::PlayerKind,
    steps_before: u64,
}

/// Decodes 6.6's config bytes exactly: every item present, nothing after the last, and each value one the world's own
/// setters accept, so the decoded config re-encodes to the same bytes.
fn decode_config(bytes: &[u8]) -> Option<Config> {
    let mut r = Rd(bytes);
    let seed = r.u64()?;
    let line = LineId(Hash(r.arr()?));
    let m1_marker = match r.u8()? {
        0 => None,
        1 => Some(LineId(Hash(r.arr()?))),
        _ => return None,
    };
    let agree_settings = r.lp()?.to_vec();
    let rate = SimRate::new(r.u32()?)?;
    let depth_limit = r.u32()?;
    if !(1..=crate::world::DEPTH_LIMIT_MAX).contains(&depth_limit) {
        return None;
    }
    let gravity = [r.f32()?, r.f32()?, r.f32()?];
    if !gravity.iter().all(|g| g.is_finite()) {
        return None;
    }
    let origin = r.pos()?;
    let input_settings = InputSettings {
        claim_ms: r.u32()?,
        cooldown_ms: r.u32()?,
        push_budget: r.u32()?,
        reach_mm: r.u32()?,
        slack_mm: r.u32()?,
    };
    if !input_settings.valid() {
        return None;
    }
    // Config item 8: a byte 0 or 1, like the marker's; no default when it is absent.
    let blob_shapes = match r.u8()? {
        0 => false,
        1 => true,
        _ => return None,
    };
    // Config item 9: a kind this build knows, the same way.
    let player_kind = crate::player::PlayerKind::from_u8(r.u8()?)?;
    // Config item 10: there only when it isn't 0, so a world without it has the bytes it always had.
    let steps_before = if r.0.is_empty() { 0 } else { r.u64().filter(|&n| n != 0)? };
    r.end()?;
    Some(Config {
        seed,
        line,
        m1_marker,
        agree_settings,
        rate,
        depth_limit,
        gravity,
        origin,
        input_settings,
        blob_shapes,
        player_kind,
        steps_before,
    })
}

fn check_table(target: Hash, index: u8, bytes: &[u8], proof: &[Arc<Node>]) -> Option<()> {
    let [world, tables] = proof else { return None };
    let Node::World { tables: t, .. } = &**world else { return None };
    if world.hash()? != target || tables.hash()? != *t {
        return None;
    }
    let Node::Tables(hashes) = &**tables else { return None };
    (*hashes.get(index as usize)? == table_hash(index, bytes)?).then_some(())
}

/// A table record's entries: `count u64 ‖ lp(key) ‖ lp(value) …`.
pub(crate) fn mismatch() -> ImportError {
    ImportError::RootMismatch { got: Hash::ZERO }
}

/// A registry of exactly `descs` (the built-ins among them, as every world registers them).
pub(crate) fn registry_of(
    descs: impl IntoIterator<Item = pe_sim::ComponentDesc>,
) -> Result<pe_sim::Registry, ImportError> {
    let mut r = pe_sim::Registry::new();
    for d in descs {
        r.register_engine(d).map_err(|_| mismatch())?;
    }
    Ok(r)
}

/// The description of `id` that `tree::desc_bytes` wrote as `bytes`; `None` for any other bytes.
pub(crate) fn decode_desc(id: ComponentId, bytes: &[u8]) -> Option<pe_sim::ComponentDesc> {
    let mut r = Rd(bytes);
    let name = std::str::from_utf8(r.lp()?).ok()?.to_string();
    let size = r.u32()?;
    let n = r.u32()? as usize;
    if n > bytes.len() {
        return None;
    }
    let mut fields = Vec::with_capacity(n);
    for _ in 0..n {
        let fname = std::str::from_utf8(r.lp()?).ok()?.to_string();
        let (kind, color) = crate::tree::field_of_byte(r.arr::<1>()?[0])?;
        let offset = r.u32()?;
        let count = r.u32()?;
        let note = std::str::from_utf8(r.lp()?).ok()?;
        let mut f = pe_sim::FieldDesc::new(&fname, kind, offset as usize, count).with_note(note)?;
        f.color = color;
        fields.push(f);
    }
    let mut d = pe_sim::ComponentDesc::new(id, &name, fields).ok()?;
    if !r.0.is_empty() {
        d = d.with_default(r.0).ok()?;
    }
    (d.size() == size as usize && crate::tree::desc_bytes(&d) == bytes).then_some(d)
}

/// A registry table record's entries (6.6): each `asset ‖ schema hash ‖ description` under its id, checked strictly
/// (the schema hash and the re-encoded description must match).
fn decode_registry(bytes: &[u8]) -> Option<Vec<(AssetId, pe_sim::ComponentDesc)>> {
    let mut out = Vec::new();
    for (k, v) in table_entries(bytes)? {
        let id = ComponentId(u128::from_be_bytes(k.try_into().ok()?));
        let mut r = Rd(v);
        let asset: AssetId = r.arr()?;
        let schema: [u8; 32] = r.arr()?;
        let desc = r.0;
        let d = decode_desc(id, desc).filter(|_| Hash::of("pe.schema", desc).0 == schema)?;
        out.push((asset, d));
    }
    Some(out)
}

pub(crate) fn table_entries(bytes: &[u8]) -> Option<Vec<(&[u8], &[u8])>> {
    let mut r = Rd(bytes);
    let n = r.u64()?;
    let mut out = Vec::new();
    for _ in 0..n {
        out.push((r.lp()?, r.lp()?));
    }
    r.end()?;
    out.windows(2).all(|w| w[0].0 < w[1].0).then_some(out)
}

fn key_id(k: &[u8]) -> Option<ObjectId> {
    Some(ObjectId::from_u128(u128::from_be_bytes(k.try_into().ok()?)))
}

fn key_member(k: &[u8]) -> Option<MemberKey> {
    Some(MemberKey(k.try_into().ok()?))
}

/// Adds one row of the hand packs' table. `None` if it doesn't decode.
fn add_pack(to: &mut crate::input::InputTables, k: &[u8], v: &[u8]) -> Option<()> {
    // A player body's pack (8.2): the id then a tag byte.
    if k.len() == 17 {
        let id = key_id(&k[..16])?;
        match k[16] {
            crate::player::KEY_BODY_HAND => {
                to.body_packs.insert(id, crate::player::decode_body_pack(v)?);
            }
            crate::player::KEY_MOVE => {
                to.moves.insert(id, crate::player::decode_move_pack(v)?);
            }
            crate::player::KEY_GROUND => {
                to.grounds.insert(id, crate::player::decode_ground(v)?);
            }
            crate::player::KEY_FINGERS => {
                let s: crate::fingers::FingerSet = v.try_into().ok()?;
                // The table holds only sets, never the empty one (it ends a hand's fingers).
                if !crate::fingers::set_valid(&s) || s == crate::fingers::FINGERS_END {
                    return None;
                }
                to.fingers.insert(id, s);
            }
            _ => return None,
        }
        return Some(());
    }
    let mut r = Rd(v);
    let stamp = Frame(r.u64()?);
    let hold = r.u8()?;
    let n = r.u32()?;
    let mut poses = Vec::new();
    for _ in 0..n {
        let pos = r.pos()?;
        let rot = [r.f32()?, r.f32()?, r.f32()?, r.f32()?];
        let grip = r.f32()?;
        let engaged = match r.u8()? {
            0 => false,
            1 => true,
            _ => return None,
        };
        poses.push(HandPose { pos, rot, grip, engaged, fingers: None });
    }
    // Its finger section, if any of its poses carries a set.
    if !r.0.is_empty() {
        let (sets, used) = crate::fingers::read_section(r.0, poses.len())?;
        for (q, f) in poses.iter_mut().zip(sets) {
            q.fingers = f;
        }
        r.0 = &r.0[used..];
    }
    r.end()?;
    to.packs.insert(key_id(k)?, Pack { stamp, poses, hold });
    Some(())
}

impl World {
    /// Rung 2's and a joiner's world-model part (6.5; pe-replica's `WorldModel::import`): this world patched from
    /// `import`'s records at the cut's frame, every record checked against `import.target_root` before anything is
    /// applied, with every leaf in `import.absent` removed.
    ///
    /// Refused, with this world unchanged:
    /// - `BadProof(i)` if record `i` does not check against the target root, or does not decode (a config record
    ///   whose values a world cannot hold does not decode);
    /// - `NeedsPhysicsImage(id)` if a record brings a `Body`, replaces an object that has one, or `absent` removes one,
    ///   without the physics image;
    /// - `RateMismatch` if the checked config record names a rate other than this world's (M1 runs one rate);
    /// - `PhysicsCheck` if the image's `global` is not the target's `physics_global`;
    /// - `RootMismatch` for a registry or modules table other than this world's (M1 imports neither). The lines
    ///   table, the branch record, imports like any other table.
    ///
    /// `import.absent` is not proven here: removing a leaf has no record to check. The caller's comparison of the
    /// patched root with the target root is what covers it (pe-replica restores the live state on a mismatch), so that
    /// comparison must travel with every use of this call. The physics check needs a domain node, which only an object
    /// record's proof carries: an import with a physics image and no object record takes the image's `global` as
    /// given, and the root comparison covers that too (@chunks-reviewer's Lows on ce6b13f0).
    ///
    /// A `LeafKey::Config` record sets every config setting (6.6), the seed included, so a joiner imports into a
    /// bare `World::new` (engine registry, default settings). The caller (pe-replica) compares the patched root with
    /// the target, which also covers a config that was not imported.
    pub fn import(&self, domain: DomainId, import: &CutImport) -> Result<World, ImportError> {
        // A whole world lacks nothing.
        self.import_as(domain, import, false, true)
            .map(|w| w.unwrap_or_else(|_| unreachable!("only a part is asked for more")))
    }

    /// (Regions, step 2) [`World::import`] of a part of a world into this one, which is empty: every record is checked as
    /// there, and the root isn't, since the rest is missing. `Ok(Err(ids))`: objects that these hang below and that aren't
    /// among them, which an honest world always has. They are to come too.
    ///
    /// Each object's record has its place among its siblings, so those that aren't here leave the order of the others as it is. It
    /// is a world to step, never one to sign or to give to anybody, and the whole is imported anew from all of the records.
    pub fn import_part(
        &self,
        domain: DomainId,
        import: &CutImport,
    ) -> Result<Result<World, Vec<ObjectId>>, ImportError> {
        self.import_as(domain, import, true, true)
    }

    /// (Regions) The settings and tables of [`World::common_bytes`] into this world, which is empty. No root proves them.
    pub(crate) fn import_common(&self, import: &CutImport) -> Result<World, ImportError> {
        self.import_as(DomainId(0), import, true, false)?.map_err(|_| ImportError::BadProof(0))
    }

    /// (Regions, step 2) Whether this is only a part of a world ([`World::import_part`]). What goes over all of it, or over all
    /// that hangs under something, can't be done yet: the lists go on over what isn't here, so it would be taken for all there is
    /// (@engine-architect).
    pub fn is_part(&self) -> bool {
        self.part
    }

    /// For tests: a world that something is missing from.
    #[doc(hidden)]
    pub fn set_part(&mut self, part: bool) {
        self.part = part;
    }

    /// Whether the physics that came with a part of a world, `statics` and `groups` by their hashes, are the ones its records
    /// name: the bodies that are still to come, or `PhysicsCheck` if one that is here is another.
    pub fn bodies_to_come(
        &self,
        statics: Option<&Arc<pe_seams::Trie>>,
        groups: Option<&Arc<pe_seams::Trie>>,
    ) -> Result<Vec<ObjectId>, ImportError> {
        let mut to_come = Vec::new();
        for (t, came) in [(STATICS, statics), (GROUPS, groups)] {
            let named = self.bodies.of(t);
            let mut ids = std::collections::BTreeSet::new();
            named.iter().for_each(|n| n.ids(&mut ids));
            for id in ids {
                match pe_seams::Trie::get(came, id) {
                    None => to_come.push(id),
                    here if here == pe_seams::Trie::get(named, id) => {}
                    Some(_) => return Err(ImportError::PhysicsCheck),
                }
            }
        }
        Ok(to_come)
    }

    fn import_as(
        &self,
        domain: DomainId,
        import: &CutImport,
        part: bool,
        proven: bool,
    ) -> Result<Result<World, Vec<ObjectId>>, ImportError> {
        let target = import.target_root;
        let mut raw_objects = Vec::new();
        let mut tables: Vec<(u8, &Record)> = Vec::new();
        let mut physics_leaf = None;
        let mut config = None;
        // Of each table whose rows go with their objects, what it has now of those that come or go (the tree by cell).
        let mut rows_now: BTreeMap<u8, BTreeMap<ObjectId, RowsNow<'_>>> = BTreeMap::new();
        for k in &import.absent {
            match k {
                LeafKey::Placed(id) => {
                    WITH_OBJECT.iter().for_each(|t| drop(rows_now.entry(*t).or_default().insert(*id, Vec::new())));
                }
                LeafKey::Rows { table, id } => drop(rows_now.entry(*table).or_default().insert(*id, Vec::new())),
                _ => {}
            }
        }
        for (i, rec) in import.records.iter().enumerate() {
            match rec.key {
                LeafKey::Object(id) => {
                    let dom =
                        check_object(target, domain, id, &rec.bytes, &rec.proof).ok_or(ImportError::BadProof(i))?;
                    if let Node::Domain { physics, .. } = dom {
                        physics_leaf = Some(physics);
                    }
                    raw_objects.push((i, id, &rec.bytes[..]));
                }
                LeafKey::Placed(id) => {
                    let dom = check_placed(target, domain, rec).ok_or(ImportError::BadProof(i))?;
                    if let Node::Domain { physics, .. } = dom {
                        physics_leaf = Some(physics);
                    }
                    let (own, rows) = pe_seams::placed::read_record(&rec.bytes).ok_or(ImportError::BadProof(i))?;
                    raw_objects.push((i, id, own));
                    for t in WITH_OBJECT {
                        let now = match rows.iter().find(|r| r.0 == t) {
                            Some((_, rows)) => rows_of_one(t, id, rows).ok_or(ImportError::BadProof(i))?,
                            None => Vec::new(),
                        };
                        rows_now.entry(t).or_default().insert(id, now);
                    }
                    if rows.iter().any(|(t, _)| !WITH_OBJECT.contains(t)) {
                        return Err(ImportError::BadProof(i));
                    }
                }
                LeafKey::Rows { table, id } => {
                    check_placed(target, domain, rec).ok_or(ImportError::BadProof(i))?;
                    let now = rows_of_one(table, id, &rec.bytes).ok_or(ImportError::BadProof(i))?;
                    rows_now.entry(table).or_default().insert(id, now);
                }
                LeafKey::Table(t) if (t as usize) < table::COUNT => {
                    if proven {
                        check_table(target, t, &rec.bytes, &rec.proof).ok_or(ImportError::BadProof(i))?;
                    }
                    tables.push((t, rec));
                }
                LeafKey::Config => {
                    if proven {
                        check_config(target, &rec.bytes, &rec.proof).ok_or(ImportError::BadProof(i))?;
                    }
                    let c = decode_config(&rec.bytes).ok_or(ImportError::BadProof(i))?;
                    // M1 runs a world at one rate (6.6): a checked config naming another rate is a fault to
                    // report, never a rate to adopt.
                    if c.rate != self.rate {
                        return Err(ImportError::RateMismatch { world: c.rate, mine: self.rate });
                    }
                    config = Some(c);
                }
                LeafKey::Table(_) | LeafKey::Physics(_) => return Err(ImportError::BadProof(i)),
            }
        }
        // The registry first (6.6): the union of this world's and the target's, the target's entry winning, so every
        // object record decodes as the target encoded it; pruned to the target's after the patch.
        let target_registry = match tables.iter().find(|(t, _)| *t == table::REGISTRY) {
            Some((_, rec)) => {
                let i = import.records.iter().position(|r| std::ptr::eq(r, *rec)).unwrap_or(0);
                Some(decode_registry(&rec.bytes).ok_or(ImportError::BadProof(i))?)
            }
            None => None,
        };
        let mut base = self.clone();
        // The rows come from the target, not from this world's last cut.
        (base.motion_at, base.rows_of, base.brought_back) = (None, None, Arc::default());
        base.digests = true;
        base.part = part;
        if let Some(entries) = &target_registry {
            let mut merged: BTreeMap<ComponentId, pe_sim::ComponentDesc> =
                self.store.registry().iter().map(|d| (d.id(), d.clone())).collect();
            let mut assets = (*self.script_ids).clone();
            for (asset, d) in entries {
                merged.insert(d.id(), d.clone());
                if *asset == [0; 32] {
                    assets.remove(&d.id());
                } else {
                    assets.insert(d.id(), *asset);
                }
            }
            base.store.set_registry(Arc::new(registry_of(merged.into_values())?)).map_err(|_| mismatch())?;
            base.script_ids = Arc::new(assets);
        }
        let mut objects = Vec::new();
        for (i, id, bytes) in raw_objects {
            let o = decode_object(&base, bytes).filter(|o| o.id == id).ok_or(ImportError::BadProof(i))?;
            objects.push((i, o));
        }
        if part {
            let here: std::collections::BTreeSet<ObjectId> = objects.iter().map(|(_, o)| o.id).collect();
            let above: std::collections::BTreeSet<ObjectId> =
                objects.iter().filter_map(|(_, o)| o.node.parent.some()).filter(|p| !here.contains(p)).collect();
            if !above.is_empty() {
                return Ok(Err(above.into_iter().collect()));
            }
        }
        let has_body = |w: &World, id| w.store.get_raw(ids::RIGID_BODY, id).is_some();
        if import.physics.is_none() && !part {
            for (_, o) in &objects {
                if o.rows.iter().any(|r| r.0 == ids::RIGID_BODY) || has_body(self, o.id) {
                    return Err(ImportError::NeedsPhysicsImage(o.id));
                }
            }
            for k in &import.absent {
                if let LeafKey::Object(id) | LeafKey::Placed(id) = k
                    && has_body(self, *id)
                {
                    return Err(ImportError::NeedsPhysicsImage(*id));
                }
            }
        }
        let mut w = base;
        if let Some(c) = config {
            w.store.set_seed(c.seed);
            w.line = c.line;
            w.m1_marker = c.m1_marker;
            w.agree_settings = c.agree_settings.into();
            w.depth_limit = c.depth_limit;
            w.gravity = c.gravity;
            w.origin = c.origin;
            w.input_settings = c.input_settings;
            w.blob_shapes = c.blob_shapes;
            w.player_kind = c.player_kind;
            w.steps_before = c.steps_before;
        }
        if let Some(img) = &import.physics {
            if physics_leaf.is_some_and(|p| p != img.global) {
                return Err(ImportError::PhysicsCheck);
            }
            w.physics_global = img.global;
        }
        for k in &import.absent {
            match k {
                LeafKey::Object(id) | LeafKey::Placed(id) => {
                    w.store.import_remove(*id);
                }
                LeafKey::Table(t) => w.clear_table(*t),
                // With the rows, below.
                LeafKey::Rows { .. } | LeafKey::Physics(_) | LeafKey::Config => {}
            }
        }
        for (i, o) in &objects {
            let rows: Vec<_> = o.rows.iter().map(|(c, b, v)| (*c, b.as_slice(), *v)).collect();
            w.store.import_object(o.id, &o.node, &rows).map_err(|_| ImportError::BadProof(*i))?;
        }
        let tables_imported: Vec<u8> = tables.iter().map(|(t, _)| *t).collect();
        for (t, rec) in tables {
            if t == table::REGISTRY {
                continue;
            }
            let i = import.records.iter().position(|r| std::ptr::eq(r, rec)).unwrap_or(0);
            w.import_table(t, &rec.bytes).ok_or(ImportError::BadProof(i))??;
        }
        for (t, now) in rows_now {
            for (id, rows) in now {
                w.set_rows(t, id, &rows).ok_or(ImportError::BadProof(import.records.len()))?;
            }
        }
        // The members' rights and the table that gives them are two tables of one thing.
        if !w.members.iter().map(|(k, p)| (*k, *p)).eq(w.gov.all_rights()) {
            return Err(mismatch());
        }
        // Prune to the target's registry: a component it lacks must have no rows left, or the patched world cannot
        // be the target's (`RootMismatch`); the importer itself is untouched either way.
        if let Some(entries) = target_registry {
            let keep: BTreeMap<ComponentId, AssetId> = entries.iter().map(|(a, d)| (d.id(), *a)).collect();
            if w.store.registry().iter().any(|d| !keep.contains_key(&d.id()) && w.store.count(d.id()) > 0) {
                return Err(mismatch());
            }
            w.store
                .set_registry(Arc::new(registry_of(entries.into_iter().map(|(_, d)| d))?))
                .map_err(|_| mismatch())?;
            w.script_ids = Arc::new(keep.into_iter().filter(|(_, a)| *a != [0; 32]).collect());
        }
        // The inline blobs (3.4; S2 v1.8): each one an imported row references, in its one order; every inline-class
        // blob the rows need must arrive or be here already. A simulation blob, or this machine could step
        // differently; a display blob (a name), since nothing fetches inline blobs later (phase 3b, now that
        // pe-diverge's fetch carries the donor's `export_blobs`).
        let mut ids: Vec<ObjectId> = objects.iter().map(|(_, o)| o.id).collect();
        ids.extend(import.records.iter().filter_map(|r| match r.key {
            LeafKey::Rows { table: table::TOMBSTONES, id } => Some(id),
            _ => None,
        }));
        let tombstones = tables_imported.contains(&table::TOMBSTONES);
        let mut refs = crate::inline::state_refs(&w, &ids, tombstones);
        // The source archives, when the modules table is imported (logic.md 4.1a): this machine builds every version
        // itself (D11), so it must hold each one's archive, as an inline blob must be held.
        if tables_imported.contains(&table::MODULES) {
            for r in crate::inline::archive_refs(&w) {
                refs.entry(r).or_default();
            }
        }
        let mut given = std::collections::BTreeSet::new();
        for (i, b) in import.blobs.iter().enumerate() {
            let r = crate::components::BlobRef::of(b);
            if !refs.contains_key(&r) || given.last().is_some_and(|l: &crate::components::BlobRef| l.hash >= r.hash) {
                return Err(ImportError::BadBlob(i));
            }
            given.insert(r);
        }
        if let Some(r) = refs.keys().find(|r| !given.contains(*r) && self.blobs().get(r).is_none()) {
            return Err(ImportError::MissingBlob(Hash(r.hash)));
        }
        for b in &import.blobs {
            w.blobs().put(b);
        }
        w.store.set_frame(import.cut.at.frame);
        // An imported world starts a history of its own: its first cut lists every row (L4 (b) ruling E).
        w.cut_base = None;
        Ok(Ok(w))
    }

    /// Re-solve step 4, L4's handover at P0: each of `ids` becomes `from`'s object, its record as `from` holds it, or
    /// gone if `from` has none; nothing else changes (tables, config, other objects). Both worlds must be states of
    /// one session under one registry (a masked job's copy and the live history's keyframe): refused, with this world
    /// unchanged, for another registry (`RootMismatch`). Nothing is proven: `from` is this machine's own state.
    /// The rows are taken as they are, not written as a record and read again.
    pub fn copy_objects_from(&mut self, from: &World, ids: &[ObjectId]) -> Result<(), ImportError> {
        if self.store.registry().iter().map(|d| d.id()).ne(from.store.registry().iter().map(|d| d.id())) {
            return Err(mismatch());
        }
        let same = |(a, b): (&pe_sim::ComponentDesc, &pe_sim::ComponentDesc)| schema_hash(a) == schema_hash(b);
        if !self.store.registry().iter().zip(from.store.registry().iter()).all(same) {
            return Err(mismatch());
        }
        let mut w = self.clone();
        w.store.import_from(&from.store, ids);
        debug_assert!(ids.iter().all(|&id| w.object_record(id) == from.object_record(id)));
        w.settle_guests(self, ids.iter().copied());
        *self = w;
        Ok(())
    }

    /// The table rows keyed by `ids` become `from`'s (L4 (b): a masked job's handover, and a join's refresh, take a
    /// leaf-side object's table rows from P0's world or the rewind's keyframe along with its record). For each table
    /// whose rows name objects ([`crate::tree::TABLE_SIDES`]): this world's rows naming one of `ids` go, `from`'s
    /// rows naming one of them come in, and every other row stays, unread ([`World::set_rows`]). They go through the import
    /// decoder, so the tables hold exactly what `from`'s rows say. `from` must be another state of the
    /// same world, as for [`World::copy_objects_from`]; refused, with this world unchanged, for another registry
    /// (`RootMismatch`) or a table that doesn't decode (`BadProof`, the table's index).
    pub fn copy_table_rows_from(&mut self, from: &World, ids: &[ObjectId]) -> Result<(), ImportError> {
        if self.store.registry().iter().map(|d| d.id()).ne(from.store.registry().iter().map(|d| d.id())) {
            return Err(mismatch());
        }
        let mut w = self.clone();
        for t in crate::tree::object_tables() {
            for &id in ids {
                let theirs = from.rows_naming(t, id);
                let theirs: Vec<(&[u8], &[u8])> = theirs.iter().map(|(k, v)| (&k[..], &v[..])).collect();
                w.set_rows(t, id, &theirs).ok_or(ImportError::BadProof(usize::from(t)))?;
            }
        }
        *self = w;
        Ok(())
    }

    /// The records of `ids`, each with the table rows that name it (6.6), as a part goes over the network, and the blobs that
    /// travel with them, by rising hash. One that is gone has its mark, under an empty record of its own. Ids of which nothing
    /// is here are left out.
    pub fn records_of(&self, ids: impl IntoIterator<Item = ObjectId>) -> (Vec<Vec<u8>>, Vec<Arc<[u8]>>) {
        let ids: Vec<ObjectId> = ids.into_iter().collect();
        let refs = crate::inline::state_refs(self, &ids, false);
        let gone = |x| {
            let stone = crate::tree::cells::rows_record(self, table::TOMBSTONES, x)?;
            Some(pe_seams::placed::record(&[], &[(table::TOMBSTONES, stone)]))
        };
        let records = ids.iter().filter_map(|&x| crate::tree::cells::record(self, x).or_else(|| gone(x))).collect();
        (records, refs.keys().filter_map(|r| self.blobs().get(r)).collect())
    }

    /// A world with the objects of these [`Self::records_of`], of a state of this session at `frame`, and what belongs to no
    /// object as this one has it: to put them in from ([`World::put_in`]). Nothing here is proven: whoever asks for them
    /// compares their hashes with signed ones, or marks them as told. Refused are records that don't decode, or two of one
    /// object, a blob nobody asked for, and records whose blobs are neither among `blobs` nor here.
    pub fn from_records(&self, frame: Frame, records: &[&[u8]], blobs: &[&[u8]]) -> Result<World, ImportError> {
        let mut w = self.bare();
        w.store.set_frame(frame);
        let mut ids = std::collections::BTreeSet::new();
        for (i, bytes) in records.iter().enumerate() {
            let bad = ImportError::BadProof(i);
            let (own, rows) = pe_seams::placed::read_record(bytes).ok_or(bad.clone())?;
            if let ([], [(table::TOMBSTONES, stone)]) = (own, &rows[..]) {
                let entries = table_entries(stone).ok_or(bad.clone())?;
                let id =
                    entries.first().and_then(|(k, _)| row_object(table::TOMBSTONES, k)).filter(|id| ids.insert(*id));
                let id = id.filter(|_| entries.len() == 1).ok_or(bad.clone())?;
                w.set_rows(table::TOMBSTONES, id, &entries).ok_or(bad)?;
                continue;
            }
            let o = decode_object(&w, own).filter(|o| ids.insert(o.id)).ok_or(bad.clone())?;
            let own: Vec<_> = o.rows.iter().map(|(c, b, v)| (*c, b.as_slice(), *v)).collect();
            w.store.import_object(o.id, &o.node, &own).map_err(|_| bad.clone())?;
            for (t, rows) in rows {
                let rows = rows_of_one(t, o.id, rows).ok_or(bad.clone())?;
                w.set_rows(t, o.id, &rows).ok_or(bad.clone())?;
            }
        }
        let refs = crate::inline::state_refs(&w, &ids.into_iter().collect::<Vec<_>>(), false);
        let mut given = std::collections::BTreeSet::new();
        for (i, b) in blobs.iter().enumerate() {
            let r = crate::components::BlobRef::of(b);
            if !refs.contains_key(&r) || !given.insert(r) {
                return Err(ImportError::BadBlob(i));
            }
        }
        if let Some(r) = refs.keys().find(|r| !given.contains(*r) && self.blobs().get(r).is_none()) {
            return Err(ImportError::MissingBlob(Hash(r.hash)));
        }
        for b in blobs {
            w.blobs().put(b);
        }
        Ok(w)
    }

    fn clear_table(&mut self, t: u8) {
        match t {
            table::GOVERNANCE => {
                self.members = Arc::default();
                self.members_before = None;
            }
            table::ROLES => self.gov = Arc::default(),
            table::CLAIMS => self.claims = Arc::default(),
            table::COOLDOWNS => Arc::make_mut(&mut self.inputs).cooldowns.clear(),
            table::TOMBSTONES => self.tombstones = Arc::default(),
            table::HAND_PACKS => {
                let t = Arc::make_mut(&mut self.inputs);
                t.packs.clear();
                t.body_packs.clear();
                t.moves.clear();
                t.grounds.clear();
                t.fingers.clear();
            }
            table::PUSH_WINDOWS => Arc::make_mut(&mut self.inputs).pushes.clear(),
            table::LINES => self.branch = Arc::default(),
            table::FIELD_MODES => Arc::make_mut(&mut self.per_player).modes = Default::default(),
            table::FEED => Arc::make_mut(&mut self.per_player).feed = Default::default(),
            table::CYCLE_PINS => self.cycle_pins = Arc::default(),
            table::GUESTS => self.guests = Arc::default(),
            table::CLEARED => self.cleared = Arc::default(),
            table::ARRIVED => self.arrivals = Arc::default(),
            table::AGREED => self.agreed = Arc::default(),
            table::CALLED => self.called = Default::default(),
            table::FREED => self.freed = Default::default(),
            table::PRESENCE => self.present.clear(),
            table::STARTED => self.present.clear_started(),
            table::HAPPENED => self.happened = Default::default(),
            table::STOPS => self.stops = Default::default(),
            table::SOUGHT => self.sought = Default::default(),
            _ => {}
        }
    }

    /// Gives `id` exactly `rows` in table `t`, one whose rows name an object; for the zero id those that name none, a whole
    /// component's mode. Nothing is read or written of any other object's. `None` if they don't decode: the table may be half
    /// written then.
    fn set_rows(&mut self, t: u8, id: ObjectId, rows: &[(&[u8], &[u8])]) -> Option<()> {
        let ours = self.rows_naming(t, id);
        if ours.iter().map(|(k, v)| (&k[..], &v[..])).eq(rows.iter().copied()) {
            return Some(());
        }
        if !ours.is_empty() {
            self.drop_rows(t, id);
        }
        self.add_rows(t, rows)
    }

    /// Takes out what table `t` has of `id`, as [`World::set_rows`] has it.
    fn drop_rows(&mut self, t: u8, id: ObjectId) {
        match t {
            table::CLAIMS => {
                Arc::make_mut(&mut self.claims).remove(&id);
            }
            table::COOLDOWNS => Arc::make_mut(&mut self.inputs).cooldowns.retain(|(_, o), _| *o != id),
            table::TOMBSTONES => {
                Arc::make_mut(&mut self.tombstones).remove(&id);
            }
            table::HAND_PACKS => {
                let i = Arc::make_mut(&mut self.inputs);
                i.packs.remove(&id);
                i.body_packs.remove(&id);
                i.moves.remove(&id);
                i.grounds.remove(&id);
                i.fingers.remove(&id);
            }
            table::FIELD_MODES => {
                Arc::make_mut(&mut self.per_player).modes.drop_of((id != ObjectId::NONE).then_some(id))
            }
            table::FEED => Arc::make_mut(&mut self.per_player).feed.drop_object(id),
            table::HAPPENED => drop(self.happened.remove(&id)),
            table::STOPS => drop(self.stops.remove(&id)),
            table::SOUGHT => drop(self.sought.remove(&id)),
            STATICS | GROUPS => self.bodies.set(t, id, None),
            _ => {}
        }
    }

    /// Adds `rows` to table `t`, one whose rows name an object. `None` if one doesn't decode.
    fn add_rows(&mut self, t: u8, rows: &[(&[u8], &[u8])]) -> Option<()> {
        match t {
            table::CLAIMS => {
                let claims = Arc::make_mut(&mut self.claims);
                for (k, v) in rows {
                    let mut r = Rd(v);
                    let c = Claim {
                        hand: r.id()?,
                        member: MemberKey(r.arr()?),
                        since: Frame(r.u64()?),
                        until: Frame(r.u64()?),
                    };
                    r.end()?;
                    claims.insert(key_id(k)?, c);
                }
            }
            table::COOLDOWNS => {
                let cooldowns = &mut Arc::make_mut(&mut self.inputs).cooldowns;
                for (k, v) in rows {
                    if k.len() != 48 {
                        return None;
                    }
                    let until = Frame(u64::from_le_bytes((*v).try_into().ok()?));
                    cooldowns.insert((key_member(&k[..32])?, key_id(&k[32..])?), until);
                }
            }
            table::TOMBSTONES => {
                for (k, v) in rows {
                    let id = key_id(k)?;
                    let mark = self.read_mark(id, v)?;
                    let t = Arc::make_mut(&mut self.tombstones);
                    match mark {
                        Mark::Stone(s) => t.insert(id, *s),
                        Mark::Trace(s) => t.leave(id, s),
                    }
                }
            }
            table::HAND_PACKS => {
                let i = Arc::make_mut(&mut self.inputs);
                rows.iter().try_for_each(|(k, v)| add_pack(i, k, v))?;
            }
            table::FIELD_MODES => {
                let rows = crate::per_player::Tables::modes_from(rows)?;
                Arc::make_mut(&mut self.per_player).modes.add(rows);
            }
            table::FEED => {
                let rows = crate::per_player::Tables::feed_from(rows)?;
                Arc::make_mut(&mut self.per_player).feed.add(rows);
            }
            table::HAPPENED => {
                for (k, v) in rows {
                    let trace = crate::happened::Trace(pe_seams::Short((*v).try_into().ok()?));
                    self.happened.insert(key_id(k)?, trace);
                }
            }
            table::STOPS => {
                for (k, v) in rows {
                    let since = crate::still::Since(u64::from_le_bytes((*v).try_into().ok()?));
                    self.stops.insert(key_id(k)?, since);
                }
            }
            table::SOUGHT => {
                for (k, v) in rows {
                    let (reader, what) = k.split_at_checked(16)?;
                    let since = Frame(u64::from_le_bytes((*v).try_into().ok()?));
                    let mut of = self.sought.get(&key_id(reader)?).cloned().unwrap_or_default();
                    Arc::make_mut(&mut of).insert(key_id(what)?, since);
                    self.sought.insert(key_id(reader)?, of);
                }
            }
            STATICS | GROUPS => {
                for (k, v) in rows {
                    self.bodies.set(t, key_id(k)?, Some(Hash((*v).try_into().ok()?)));
                }
            }
            _ => return None,
        }
        Some(())
    }

    /// Replaces table `t` from its record. `None` if the record does not decode, or is not a branch record a world
    /// could hold (the lines table, [`crate::branch`]). The registry is applied by `import` itself.
    fn import_table(&mut self, t: u8, bytes: &[u8]) -> Option<Result<(), ImportError>> {
        let entries = table_entries(bytes)?;
        if matches!(TABLE_SIDES.get(usize::from(t))?, TableSide::Object(_)) {
            self.clear_table(t);
            return self.add_rows(t, &entries).map(Ok);
        }
        match t {
            table::LINES => self.branch = Arc::new(crate::branch::BranchTable::from_entries(&entries)?),
            table::CYCLE_PINS => self.cycle_pins = Arc::new(crate::cycle_pins::from_entries(&entries)?),
            table::GUESTS => self.guests = Arc::new(crate::guests::Guests::from_entries(&entries)?),
            table::CLEARED => self.cleared = Arc::new(crate::cleared::from_entries(&entries)?),
            table::ARRIVED => self.arrivals = Arc::new(crate::arrive::from_entries(&entries)?),
            table::AGREED => self.agreed = Arc::new(crate::agreed::from_entries(&entries)?),
            table::CALLED => self.called = crate::called::from_entries(&entries)?,
            table::FREED => self.freed = crate::freed::from_entries(&entries)?,
            table::PRESENCE => self.present.set_entries(&entries)?,
            table::STARTED => self.present.set_started(&entries)?,
            table::MODULES => {
                let (mut m, mut i, mut p) = (BTreeMap::new(), BTreeMap::new(), BTreeMap::new());
                for (k, v) in entries {
                    let a = <AssetId>::try_from(k).ok()?;
                    let (current, idle, pending) = crate::script::modules_value_from(v)?;
                    if let Some(c) = current {
                        m.insert(a, c);
                    }
                    if let Some(c) = idle {
                        i.insert(a, c);
                    }
                    if let Some(c) = pending {
                        p.insert(a, c);
                    }
                }
                self.modules = Arc::new(m);
                self.local_commits.clear();
                self.removed_commits.clear();
                self.script_left = false;
                self.pending = Arc::new(p);
                self.idle = Arc::new(i);
            }
            table::GOVERNANCE => {
                let mut m = BTreeMap::new();
                for (k, v) in entries {
                    m.insert(key_member(k)?, u32::from_le_bytes(v.try_into().ok()?));
                }
                self.members = Arc::new(m);
                self.members_before = None;
            }
            table::ROLES => self.gov = Arc::new(pe_seams::GovTable::from_rows(entries)?),
            table::PUSH_WINDOWS => {
                let mut m = BTreeMap::new();
                for (k, v) in entries {
                    let mut r = Rd(v);
                    let n = r.u32()?;
                    let mut q = VecDeque::new();
                    for _ in 0..n {
                        q.push_back((Frame(r.u64()?), f64::from_bits(r.u64()?)));
                    }
                    r.end()?;
                    m.insert(key_member(k)?, q);
                }
                Arc::make_mut(&mut self.inputs).pushes = m;
            }
            // A number that no table has yet ([`table::UNUSED`]).
            _ if entries.is_empty() => {}
            _ => return None,
        }
        Some(Ok(()))
    }

    fn read_mark(&self, id: ObjectId, v: &[u8]) -> Option<Mark> {
        let mut r = Rd(v);
        let by = EntryRef(Hash(r.arr()?));
        let frame = Frame(r.u64()?);
        let expires = Frame(r.u64()?);
        let cell = match r.u8()? {
            0 => None,
            1 => Some(r.cell()?),
            _ => return None,
        };
        if r.0.is_empty() {
            return Some(Mark::Trace(Trace { by, frame, ends: expires, cell }));
        }
        let mut elsewhere: Vec<CellKey> = Vec::new();
        for _ in 0..r.u32()? {
            // In order, so none comes twice and no count makes room for more than there is.
            elsewhere.push(r.cell().filter(|c| elsewhere.last().is_none_or(|last| last < c))?);
        }
        let parent = r.opt_id()?;
        let owner = match r.u8()? {
            0 => None,
            1 => Some(MemberKey(r.arr()?)),
            _ => return None,
        };
        let world = match r.u8()? {
            0 => None,
            1 => {
                let pos = r.pos()?;
                let rot = [r.f32()?, r.f32()?, r.f32()?, r.f32()?];
                let scale = [r.f32()?, r.f32()?, r.f32()?];
                Some(WorldTransform { pos, rot, scale })
            }
            _ => return None,
        };
        let node = read_node(&mut r)?;
        let n = r.u32()?;
        let mut rows = Vec::new();
        for _ in 0..n {
            let c = ComponentId(r.u128()?);
            let version = read_version(&mut r)?;
            let d = self.store.registry().get(c)?;
            rows.push((c, stored_row(d, r.lp()?)?, version));
        }
        // Per-player field modes (logic.md 7.4): present only when there are some.
        let mut modes = Vec::new();
        if !r.0.is_empty() {
            let n = r.u32()?;
            if n == 0 || n as usize > crate::per_player::MAX_PER_OBJECT {
                return None;
            }
            let mut raw = Vec::with_capacity(n as usize);
            for _ in 0..n {
                raw.push((r.take(35)?, r.take(34)?));
            }
            modes = crate::per_player::Tables::modes_from(&raw)?.iter().map(|(k, r)| (k, *r)).collect();
            // Only its own object's rows: an undelete puts them back in the live table, so a component-wide row or
            // another object's would change modes it never had (@world-model's M2).
            if modes.iter().any(|(k, _)| k.object != Some(id)) {
                return None;
            }
        }
        r.end()?;
        let stone = Tombstone { by, frame, expires, cell, elsewhere, parent, owner, world, node, rows, modes };
        Some(Mark::Stone(Box::new(stone)))
    }
}

/// A row of the tombstones table, read.
enum Mark {
    Stone(Box<Tombstone>),
    Trace(Trace),
}

#[cfg(test)]
mod tests {
    use super::decode_config;
    use crate::per_player::{MAX_PER_OBJECT, Mode, ModeKey, ModeRow, Selector};
    use crate::tree::{table, table_record};
    use crate::world::Tombstone;
    use crate::{BlobStore, World};
    use pe_core::{EntryRef, Frame, Hash, ObjectId};
    use pe_sim::ComponentId;
    use std::sync::Arc;

    fn mode(component: u128, field: u16, object: Option<u128>) -> (ModeKey, ModeRow) {
        (
            ModeKey { component: ComponentId(component), field, object: object.map(ObjectId::from_u128) },
            ModeRow { mode: Mode::Decoupled, selector: Selector::Latest },
        )
    }

    /// A world's tombstones table as a record, with one stone for object 5 holding `modes`, imported into a fresh world.
    fn import_stone(modes: Vec<(ModeKey, ModeRow)>) -> bool {
        let mut w = World::new(3, BlobStore::default());
        let stone = Tombstone {
            by: EntryRef(Hash([1; 32])),
            frame: Frame(1),
            expires: Frame(100),
            cell: None,
            elsewhere: Vec::new(),
            parent: None,
            owner: None,
            world: None,
            node: Default::default(),
            rows: Vec::new(),
            modes,
        };
        Arc::make_mut(&mut w.tombstones).insert(ObjectId::from_u128(5), stone);
        let record = table_record(&w.table_entries(table::TOMBSTONES));
        let mut fresh = World::new(3, BlobStore::default());
        matches!(fresh.import_table(table::TOMBSTONES, &record), Some(Ok(())))
    }

    /// A tombstone holds only its own object's mode rows: an undelete puts them back in the live table, so another
    /// object's row, or a component-wide one, would change modes it never had (@world-model's M2).
    #[test]
    fn a_tombstone_with_another_objects_mode_rows_is_refused() {
        assert!(import_stone(vec![mode(2000, 0, Some(5)), mode(2000, 1, Some(5))]), "its own rows");
        assert!(!import_stone(vec![mode(2000, 0, Some(5)), mode(2000, 1, Some(6))]), "another object's row");
        assert!(!import_stone(vec![mode(2000, 0, None)]), "a component-wide row");
    }

    /// The field modes table holds at most 16 rows per object at import, as a live one does, so a delete never makes
    /// a tombstone the decoder refuses (@world-model's M3).
    #[test]
    fn the_field_modes_table_holds_the_per_object_cap_at_import() {
        let table_of = |n: u16, object: u128| {
            let mut w = World::new(3, BlobStore::default());
            let t = Arc::make_mut(&mut w.per_player);
            for f in 0..n {
                let (k, r) = mode(2000, f, Some(object));
                t.modes.insert(k, r);
            }
            // Component-wide rows don't count against an object's cap.
            for f in 0..20 {
                let (k, r) = mode(2001, f, None);
                t.modes.insert(k, r);
            }
            table_record(&w.table_entries(table::FIELD_MODES))
        };
        let cap = MAX_PER_OBJECT as u16;
        let mut fresh = World::new(3, BlobStore::default());
        assert!(matches!(fresh.import_table(table::FIELD_MODES, &table_of(cap, 5)), Some(Ok(()))));
        assert!(fresh.import_table(table::FIELD_MODES, &table_of(cap + 1, 5)).is_none());
        // With the cap held, a delete's stone decodes again.
        let full: Vec<_> = (0..cap).map(|f| mode(2000, f, Some(5))).collect();
        assert!(import_stone(full));
    }

    /// Config item 8 (6.6): the byte before the last is 0 or 1; any other value is refused.
    #[test]
    fn the_blob_shapes_byte_decodes_exactly() {
        let mut w = World::new(3, BlobStore::default());
        let off = w.config_bytes();
        let at = off.len() - 2;
        assert_eq!(off[at], 0);
        assert!(!decode_config(&off).unwrap().blob_shapes);
        w.set_blob_shapes(true);
        let on = w.config_bytes();
        assert_eq!((on.len(), on[at]), (off.len(), 1));
        assert!(decode_config(&on).unwrap().blob_shapes);
        let mut bad = on.clone();
        bad[at] = 2;
        assert!(decode_config(&bad).is_none());
    }

    /// Config item 9 (6.6): the last byte is a player kind; any other value, a missing byte or one after it is refused.
    #[test]
    fn the_player_kind_byte_decodes_exactly() {
        use crate::player::PlayerKind;
        let mut w = World::new(3, BlobStore::default());
        let walked = w.config_bytes();
        assert_eq!(walked.last(), Some(&0), "walked by default");
        assert_eq!(decode_config(&walked).unwrap().player_kind, PlayerKind::Walked);
        w.set_player_kind(PlayerKind::Physical);
        let on = w.config_bytes();
        assert_eq!((on.len(), on.last()), (walked.len(), Some(&1)));
        assert_eq!(decode_config(&on).unwrap().player_kind, PlayerKind::Physical);
        let mut bad = on.clone();
        *bad.last_mut().unwrap() = 2;
        assert!(decode_config(&bad).is_none());
        assert!(decode_config(&on[..on.len() - 1]).is_none(), "no default when the byte is absent");
        let mut long = on.clone();
        long.push(0);
        assert!(decode_config(&long).is_none());
    }

    /// Config item 10: a domain that goes on from an earlier session says how many steps it had made; any other world has
    /// the bytes it always had.
    #[test]
    fn the_earlier_steps_decode_exactly_and_are_absent_without_any() {
        let mut w = World::new(3, BlobStore::default());
        let without = w.config_bytes();
        assert_eq!(decode_config(&without).unwrap().steps_before, 0);
        w.set_steps_before(1 << 40);
        let with = w.config_bytes();
        assert_eq!(with.len(), without.len() + 8);
        assert_eq!(decode_config(&with).unwrap().steps_before, 1 << 40);
        let mut none = without.clone();
        none.extend([0; 8]);
        assert!(decode_config(&none).is_none(), "0 is written by leaving it out");
        assert!(decode_config(&with[..with.len() - 1]).is_none());
    }
}
