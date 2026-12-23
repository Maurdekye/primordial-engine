//! Domain content (design domain-eng d1, 1.2; @coordinator-opus, C2 "save content"): a set of
//! objects with their rows and the blob bytes they reference, outside any world. One format carries the home domain's
//! save file, the shipped starter set, and objects taken out of or put into My Domain.
//!
//! - **Content, not state.** It holds what an object *is* (its rows), never what happened to it: no ids, no row
//!   versions, no velocities (`BodyState`), holds, history or members. Putting it into a world is ordinary `Create`
//!   ops ([`Content::transactions`]), so the objects get ids derived on the destination's line (2.1, "Carrying
//!   between worlds") and the edit path checks every row.
//! - **Placement.** A top-level object's `Transform` is stored relative to the content's origin (its `chunk` is zero
//!   and its `pos` is the offset from the origin, rotation and scale kept), so content can be put down anywhere.
//!   Rows of deeper objects are kept as they are (they are relative to their parent).
//! - **Engine components only, in v1.** Rows of script components (ids from [`ComponentId::FIRST_USER`]) need their
//!   module and registration carried too; [`Content::from_world`] leaves them out and counts them
//!   ([`Content::skipped_rows`]). `Pos` fields inside rows and object references are copied unchanged, as `Copy` does.
//! - **It names its rows' layouts** (format 2; release compatibility, A9): a table of the components it uses, each with
//!   its schema hash, so a row is never read as another layout. Format 1 named none and is read for good, as the layouts
//!   it always had ([`crate::saved::FORMAT_1`]).
//! - **It carries a hash of its bytes** (format 2; @world-model): so damage is told apart from another build's content. A
//!   flipped bit in the component table would otherwise read as a component this build doesn't know, and one in a row as
//!   another value.
//! - **Swappable.** The byte format ([`Content::encode`]) is versioned and small. @fable-reviewer's git layout (M3+)
//!   replaces the home's single file; the rows stay the same.
//!
//! Decoding is checked everywhere: malformed bytes give a [`ContentError`], never a panic.

use std::collections::{BTreeMap, BTreeSet};

use pe_core::{ObjectId, Offset, Pos};
use pe_sim::{ComponentDesc, ComponentId, Registry, SimStore, Transform};

use crate::components::{BlobRef, Hand, Name, Playback, Player, ids};
use crate::edit::{Actor, MAX_EDIT_BYTES, MAX_ROW_BYTES, Op, Row, Target, Transaction};
use crate::file::{Manifest, holds_file};
use crate::inline;
use crate::saved::{content_desc, format_1_hash, is_settings, saved_desc};
use crate::templates::playback_at;
use crate::world::{BlobStore, World};

/// The first bytes of encoded content, in every version: an older build tells a later one's save by the number after them
/// ([`Content::newer_format`]), and would take one that starts otherwise for damaged.
pub const MAGIC: &[u8; 16] = b"pe.content\0\0\0\0\0\0";
/// The format version [`Content::encode`] writes. A decoder keeps every version it ever accepted (2.3): 1, without the
/// component table, is v0.2.0's.
pub const VERSION: u16 = 2;
/// The prefix of content's text form ([`Content::to_text`]).
pub const TEXT_PREFIX: &str = "pe2c:";
/// The prefix format 1's text form had. [`Content::from_text`] reads either; the bytes say which format they are.
pub const TEXT_PREFIX_1: &str = "pe1c:";
/// Where the bytes start that encoded content's hash covers: after the magic, the version and the hash itself.
const HASHED_FROM: usize = MAGIC.len() + 2 + 32;
const HEX: &[u8; 16] = b"0123456789abcdef";
/// The most objects one content may hold.
pub const MAX_OBJECTS: usize = 1 << 20;
/// The most rows one object may carry.
pub const MAX_ROWS: usize = 256;
/// The largest blob a content may carry.
pub const MAX_BLOB: usize = 64 << 20;

/// One object of a content.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    /// The index of its parent among the content's items, always an earlier one; `None` for a top-level object.
    pub parent: Option<u32>,
    /// Its rows, in ascending component order, without `Node` or `BodyState`.
    pub rows: Vec<(ComponentId, Vec<u8>)>,
}

/// Objects outside any world (module doc).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Content {
    /// Parents before children; each top-level object is followed by its whole subtree, depth-first.
    pub items: Vec<Item>,
    /// The bytes of every blob the rows reference, and of every chunk of a file they name (`crate::file`), by hash.
    pub blobs: BTreeMap<[u8; 32], Vec<u8>>,
    /// Rows [`Content::from_world`] left out (script components), for the caller to report. Not encoded.
    pub skipped_rows: usize,
    /// Display blobs and files' chunks [`Content::from_world`] left out because this machine hasn't got them yet, for
    /// the caller to report. The rows still name them. Not encoded.
    pub missing: usize,
}

/// (Q6) What a copy of one root's subtree would hold, without its bytes ([`Content::shape_in_world`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Shape {
    /// Every blob its rows reference, once each, with whether a simulation field holds it.
    pub blobs: Vec<(BlobRef, bool)>,
    /// Some object in it has a `Protection` row.
    pub protected: bool,
    /// Some row in it names a file, whose chunks `blobs` doesn't list (`crate::file`).
    pub files: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContentError {
    /// The bytes are not content, or are malformed (with what was being read).
    Malformed(&'static str),
    /// Content of this format version, which is later than [`VERSION`]: a newer build wrote it. It isn't damaged, so
    /// nothing may replace it (release compatibility, A9).
    Newer(u16),
    /// It holds a component this build doesn't know: another build wrote it (a test kit, or a later release that didn't
    /// raise the format). Not damaged, as with [`ContentError::Newer`].
    Component(ComponentId),
    /// It holds this component in a layout this build can't read. Not damaged either.
    Layout(&'static str),
    /// The object is not in the world.
    Unknown(ObjectId),
    /// The object, or one under it, is a member's hand or body, which belongs to the member, not the domain.
    MemberObject(ObjectId),
    /// The object is not a root, so it has no world placement of its own.
    NotRoot(ObjectId),
    /// A row references a simulation blob whose bytes this machine lacks. A display blob that isn't here doesn't stop a
    /// copy ([`Content::missing`]): it may still be on its way (blobs.md).
    MissingBlob(BlobRef),
    /// A top-level object's placement would leave the position range.
    OutOfRange,
    /// One top-level object's subtree is too large for one transaction.
    TooLarge { item: u32 },
}

impl ContentError {
    /// Whether another build wrote the content, one this build can't read: it isn't damaged, so nothing may replace it.
    pub fn other_build(&self) -> bool {
        matches!(self, ContentError::Newer(_) | ContentError::Component(_) | ContentError::Layout(_))
    }
}

/// For a player: why content that came from somewhere (a file, another player, a tool) can't be read.
impl std::fmt::Display for ContentError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ContentError::Newer(v) => write!(f, "a newer version of the game made it (content format {v})"),
            ContentError::Component(c) => {
                write!(f, "another version of the game made it, with a kind of data this one doesn't know ({})", c.0)
            }
            ContentError::Layout(name) => {
                write!(f, "another version of the game made it, with {name} data this one can't read")
            }
            ContentError::Malformed(what) => write!(f, "its bytes are damaged ({what})"),
            e => write!(f, "{e:?}"),
        }
    }
}

impl Content {
    /// Appends `other`'s objects after this content's, each top-level object still followed by its subtree, and takes
    /// in its blobs (a home given the courtyard, v0.2.0).
    pub fn append(&mut self, other: &Content) {
        let base = self.items.len() as u32;
        self.items
            .extend(other.items.iter().map(|it| Item { parent: it.parent.map(|p| p + base), rows: it.rows.clone() }));
        for (h, b) in &other.blobs {
            self.blobs.entry(*h).or_insert_with(|| b.clone());
        }
    }

    /// Takes the rows of a domain's settings root (`Limits`, `Access`, `Invited`) off every object, and gives how many
    /// objects had one. Content never holds them now ([`World::content_roots`]), but a home saved by a build from before
    /// 2026-12-17 can: a player could still copy another domain's `World settings`. The edit path refuses such a row, and
    /// with it the whole home, so the home's loader calls this. The objects themselves stay.
    pub fn strip_settings(&mut self) -> usize {
        let mut n = 0;
        for it in &mut self.items {
            let before = it.rows.len();
            it.rows.retain(|r| !is_settings(r.0));
            n += usize::from(it.rows.len() != before);
        }
        n
    }

    /// The top-level objects, as item indices.
    pub fn tops(&self) -> impl Iterator<Item = u32> + '_ {
        self.items.iter().enumerate().filter(|(_, it)| it.parent.is_none()).map(|(i, _)| i as u32)
    }

    /// The content of `roots` in `world` (each with its subtree), placed relative to `origin`. Every root must be a
    /// root of the world, and none may hold a member's hand or body.
    pub fn from_world(world: &World, roots: &[ObjectId], origin: Pos) -> Result<Content, ContentError> {
        Content::copy_from_world(world, roots, origin, false)
    }

    /// (The domain browsing services, phase 1b) Object `id` with its subtree, a root or not, as content of its own
    /// placed relative to `origin` ([`Content::from_world`]'s rules otherwise): a non-root's top-level transform is its
    /// world pose, so the copy stands where the object stands. What Take out copies of one object inside a folder.
    pub fn object_from_world(world: &World, id: ObjectId, origin: Pos) -> Result<Content, ContentError> {
        Content::copy_from_world(world, &[id], origin, true)
    }

    fn copy_from_world(world: &World, roots: &[ObjectId], origin: Pos, any: bool) -> Result<Content, ContentError> {
        let store = world.store();
        let registry = store.registry().clone();
        let mut c = Content::default();
        for &root in roots {
            if !store.exists(root) {
                return Err(ContentError::Unknown(root));
            }
            if store.parent(root).is_some() && !any {
                return Err(ContentError::NotRoot(root));
            }
            // Nor is a part of a body or a hand content, such as a body's drawn shape.
            let mut over = store.parent(root);
            while let Some(p) = over {
                if store.has::<Hand>(p) || store.has::<Player>(p) {
                    return Err(ContentError::MemberObject(p));
                }
                over = store.parent(p);
            }
            let subtree = store.subtree(root);
            let mut index: BTreeMap<ObjectId, u32> = BTreeMap::new();
            for (j, &x) in subtree.iter().enumerate() {
                if store.has::<Hand>(x) || store.has::<Player>(x) {
                    return Err(ContentError::MemberObject(x));
                }
                let parent = if j == 0 { None } else { store.parent(x).and_then(|p| index.get(&p).copied()) };
                // The top one's place is its world pose, also when it isn't a root (`object_from_world`).
                let (rows, skipped) = object_rows(world, x, (j == 0).then_some(origin))?;
                c.skipped_rows += skipped;
                for (id, row) in &rows {
                    let Some(desc) = registry.get(*id) else { continue };
                    for (r, sim) in blobs_of(desc, row, |r| world.blobs().get(r)) {
                        if c.blobs.contains_key(&r.hash) {
                            continue;
                        }
                        match world.blobs().get(&r) {
                            Some(bytes) => drop(c.blobs.insert(r.hash, bytes.to_vec())),
                            None if sim => return Err(ContentError::MissingBlob(r)),
                            None => c.missing += 1,
                        }
                    }
                }
                index.insert(x, c.items.len() as u32);
                c.items.push(Item { parent, rows });
            }
        }
        Ok(c)
    }

    /// (Q6) What a copy of `root`'s subtree ([`Content::from_world`]) would hold, read without copying a blob: every
    /// blob its rows reference, once each, with whether a simulation field holds it, and whether any object in it has
    /// a `Protection` row. The same rows as the copy: no node or body state, no script component; the same errors.
    pub fn shape_in_world(world: &World, root: ObjectId) -> Result<Shape, ContentError> {
        let store = world.store();
        if !store.exists(root) {
            return Err(ContentError::Unknown(root));
        }
        if store.parent(root).is_some() {
            return Err(ContentError::NotRoot(root));
        }
        let mut shape = Shape::default();
        let mut seen = std::collections::BTreeSet::new();
        for &x in &store.subtree(root) {
            if store.has::<Hand>(x) || store.has::<Player>(x) {
                return Err(ContentError::MemberObject(x));
            }
            for desc in store.registry().iter().filter(|d| d.id() != ComponentId::NODE && d.id() != ids::BODY_STATE) {
                let id = desc.id();
                let Some(row) = store.get_raw(id, x) else { continue };
                if id.0 >= ComponentId::FIRST_USER {
                    continue;
                }
                shape.protected |= id == ids::PROTECTION;
                shape.files |=
                    holds_file(id) && inline::row_blobs(desc, row).is_some_and(|b| b.iter().any(|(r, _)| !r.is_none()));
                for (r, sim) in inline::row_blobs(desc, row).unwrap_or_default() {
                    if !r.is_none() && seen.insert(r.hash) {
                        shape.blobs.push((r, sim));
                    }
                }
            }
        }
        Ok(shape)
    }

    /// The `Create` ops that put this content into a world, under `parent` (top-level objects at `origin` plus their
    /// stored offsets), split into transactions that each hold whole top-level subtrees and fit one edit
    /// ([`MAX_EDIT_BYTES`]). The blobs go into `blobs`, and each transaction lists the blobs its rows reference and
    /// carries the bytes of those that travel inside an entry ([`inline::is_carried`]), so the transactions can be
    /// signed and sent as they are. `registry` gives the rows' field layouts; rows of unknown components are refused
    /// later by the edit path, as any edit's would be.
    pub fn transactions(
        &self,
        registry: &Registry,
        blobs: &BlobStore,
        parent: Target,
        origin: Pos,
        actor: Actor,
        label: &str,
    ) -> Result<Vec<Transaction>, ContentError> {
        if matches!(parent, Target::New(_)) {
            return Err(ContentError::Malformed("parent is a new object"));
        }
        for bytes in self.blobs.values() {
            blobs.put(bytes);
        }
        let mut out = Vec::new();
        let mut tx = empty(&actor, label);
        let mut size = 0usize;
        let tops: Vec<u32> = self.tops().collect();
        for (t, &top) in tops.iter().enumerate() {
            let end = tops.get(t + 1).copied().unwrap_or(self.items.len() as u32);
            // The group: this top-level object and its subtree, its new indices from 0.
            let mut group = empty(&actor, label);
            let mut map: BTreeMap<u32, u32> = BTreeMap::new();
            for i in top..end {
                let item = &self.items[i as usize];
                let new = group.ops.len() as u32;
                let p = match item.parent {
                    None => parent,
                    Some(q) => Target::New(*map.get(&q).ok_or(ContentError::Malformed("parent outside subtree"))?),
                };
                let mut rows = Vec::with_capacity(item.rows.len());
                for (c, bytes) in &item.rows {
                    let bytes =
                        if i == top && *c == ComponentId::TRANSFORM { placed(bytes, origin)? } else { bytes.clone() };
                    if let Some(desc) = registry.get(*c) {
                        for (r, sim) in inline::row_blobs(desc, &bytes).unwrap_or_default() {
                            if r.is_none() || group.blobs.contains(&r) {
                                continue;
                            }
                            group.blobs.push(r);
                            if inline::is_carried(&r, sim)
                                && let Some(b) = blobs.get(&r)
                            {
                                group.inline.push(b.to_vec());
                            }
                        }
                    }
                    rows.push(Row { component: *c, instance: 0, bytes });
                }
                group.ops.push(Op::Create { new, parent: p, index: None, rows });
                map.insert(i, new);
            }
            let n = group.encode().len();
            if n > MAX_EDIT_BYTES {
                return Err(ContentError::TooLarge { item: top });
            }
            // A conservative running size: each group's own encoding, headers included.
            if !tx.ops.is_empty() && size + n > MAX_EDIT_BYTES {
                out.push(std::mem::replace(&mut tx, empty(&actor, label)));
                size = 0;
            }
            let by = tx.ops.len() as u32;
            append(&mut tx, shift(group, by));
            size += n;
        }
        if !tx.ops.is_empty() {
            out.push(tx);
        }
        for t in &mut out {
            t.blobs.sort();
            t.blobs.dedup();
            t.inline.sort_by_key(|b| BlobRef::of(b).hash);
            t.inline.dedup();
        }
        Ok(out)
    }

    /// Top-level object `top` (an index from [`Content::tops`]) with its subtree, as content of its own: the items
    /// renumbered from 0, and only the blobs its rows reference (`registry` gives the rows' layouts; a row of a
    /// component it lacks keeps none). `None` if `top` is not a top-level item.
    pub fn subtree(&self, top: u32, registry: &Registry) -> Option<Content> {
        if self.items.get(top as usize)?.parent.is_some() {
            return None;
        }
        let end = self.tops().find(|&t| t > top).unwrap_or(self.items.len() as u32);
        let mut out = Content::default();
        for i in top..end {
            let mut it = self.items[i as usize].clone();
            it.parent = it.parent.map(|p| p - top);
            self.blobs_into(&mut out, &it, registry);
            out.items.push(it);
        }
        Some(out)
    }

    /// Copies into `out` the blobs that `it`'s rows reference, a file's chunks with its manifest. A part of a file that isn't
    /// in this content is counted there ([`Content::missing`]).
    fn blobs_into(&self, out: &mut Content, it: &Item, registry: &Registry) {
        for (c, bytes) in &it.rows {
            let refs = registry.get(*c).and_then(|d| inline::row_blobs(d, bytes)).unwrap_or_default();
            for (r, _) in refs.into_iter().filter(|(r, _)| !r.is_none()) {
                let Some(b) = self.blobs.get(&r.hash) else {
                    out.missing += usize::from(holds_file(*c));
                    continue;
                };
                out.blobs.insert(r.hash, b.clone());
                let file = holds_file(*c).then(|| Manifest::decode(b, crate::file::MAX_FILE)).flatten();
                for h in file.iter().flat_map(Manifest::chunks).map(|c| c.hash) {
                    match self.blobs.get(&h) {
                        Some(b) => drop(out.blobs.insert(h, b.clone())),
                        None => out.missing += 1,
                    }
                }
            }
        }
    }

    /// This content with every playing `Playback` at 0: equal for two saves of a world where only a song played on, so
    /// such a save is no change (3.2).
    pub fn at_rest(&self) -> Content {
        let mut c = self.clone();
        for (_, row) in c.items.iter_mut().flat_map(|it| &mut it.rows).filter(|r| r.0 == ids::PLAYBACK) {
            if let Ok(p) = bytemuck::try_pod_read_unaligned::<Playback>(row)
                && p.playing != 0
            {
                *row = bytemuck::bytes_of(&Playback { position: 0, ..p }).to_vec();
            }
        }
        c
    }

    /// Whether any `Playback` in it is playing.
    pub fn plays(&self) -> bool {
        let rows = self.items.iter().flat_map(|it| &it.rows).filter(|r| r.0 == ids::PLAYBACK);
        rows.filter_map(|r| bytemuck::try_pod_read_unaligned::<Playback>(&r.1).ok()).any(|p| p.playing != 0)
    }

    /// (The domain browsing services, phase 1b) Item `item`, top-level or not, with its subtree, as content of its own
    /// ([`Content::subtree`]'s rules): a nested item's transform is its [`Content::placement`], so it stands where it
    /// stood. What Take out and Add copy of one object inside a folder. `None` past the last item, or for a nested
    /// item whose placement leaves the range.
    pub fn subtree_of(&self, item: u32, registry: &Registry) -> Option<Content> {
        if self.items.get(item as usize)?.parent.is_none() {
            return self.subtree(item, registry);
        }
        let placed = self.placement(item)?;
        let mut out = Content::default();
        let inside = self.subtree_items(item);
        for &i in &inside {
            let mut it = self.items[i as usize].clone();
            // Its parent's place in the copy; the item itself has none there.
            it.parent = it.parent.and_then(|p| inside.binary_search(&p).ok()).map(|p| p as u32);
            if i == item {
                it.rows.retain(|r| r.0 != ComponentId::TRANSFORM);
                it.rows.push((ComponentId::TRANSFORM, bytemuck::bytes_of(&placed).to_vec()));
                it.rows.sort_by_key(|r| r.0);
            }
            self.blobs_into(&mut out, &it, registry);
            out.items.push(it);
        }
        Some(out)
    }

    /// Item `item` and everything under it, as item indices in order. By their parents, not by their run: decoding only
    /// checks that a parent comes before its child and within the same top-level item.
    fn subtree_items(&self, item: u32) -> Vec<u32> {
        let mut inside = vec![item];
        for (i, it) in self.items.iter().enumerate().skip(item as usize + 1) {
            match it.parent {
                None => break,
                Some(p) if inside.binary_search(&p).is_ok() => inside.push(i as u32),
                Some(_) => {}
            }
        }
        inside
    }

    /// Item `item`'s transform from the content's origin, as a top-level item's is stored (chunk 0): its own composed
    /// down from its top-level ancestor's. `None` past the last item, or if the composed position leaves the range.
    pub fn placement(&self, item: u32) -> Option<Transform> {
        let mut chain = vec![item];
        let mut at = item;
        while let Some(p) = self.items.get(at as usize)?.parent {
            chain.push(p);
            at = p;
        }
        let top = self.item_view(chain.pop()?)?.transform;
        let mut wt = pe_sim::WorldTransform::root(&Transform { chunk: [0; 3], ..top })?;
        while let Some(i) = chain.pop() {
            wt = wt.compose(&self.item_view(i)?.transform)?;
        }
        Some(Transform { chunk: [0; 3], pos: (wt.pos - Pos::ORIGIN).0, rot: wt.rot, scale: wt.scale, _pad: 0 })
    }

    /// The text form, for a JSON field (pe-api's `insert`): [`TEXT_PREFIX`] and the bytes in lower-case hex.
    pub fn to_text(&self) -> String {
        let bytes = self.encode();
        let mut s = String::with_capacity(TEXT_PREFIX.len() + 2 * bytes.len());
        s.push_str(TEXT_PREFIX);
        for b in bytes {
            s.push(char::from(HEX[usize::from(b >> 4)]));
            s.push(char::from(HEX[usize::from(b & 15)]));
        }
        s
    }

    /// Reads [`Content::to_text`]'s form.
    pub fn from_text(text: &str) -> Result<Content, ContentError> {
        let hex = text.strip_prefix(TEXT_PREFIX).or_else(|| text.strip_prefix(TEXT_PREFIX_1));
        let hex = hex.ok_or(ContentError::Malformed("text prefix"))?.as_bytes();
        if hex.len() % 2 != 0 {
            return Err(ContentError::Malformed("hex"));
        }
        let nibble = |c: u8| match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            _ => None,
        };
        let bytes: Option<Vec<u8>> =
            hex.as_chunks::<2>().0.iter().map(|p| Some((nibble(p[0])? << 4) | nibble(p[1])?)).collect();
        Content::decode(&bytes.ok_or(ContentError::Malformed("hex"))?)
    }

    /// The canonical bytes: [`MAGIC`], [`VERSION`], the BLAKE3 hash of everything after it, the component table (each
    /// component the rows use, once, in ascending order, with its schema hash), the items, then the blobs in ascending
    /// order of hash. A row of a component this build has no description of can't be labelled, so it is left out; none is
    /// ever there (`tests/saved_layouts.rs`).
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Vec::new();
        w.extend_from_slice(MAGIC);
        w.extend_from_slice(&VERSION.to_le_bytes());
        w.extend_from_slice(&[0; 32]);
        let table: BTreeMap<ComponentId, u64> = (self.items.iter().flat_map(|it| &it.rows))
            .filter_map(|r| {
                let desc = content_desc(r.0);
                debug_assert!(desc.is_some(), "component {} is in no list of `saved`", r.0.0);
                Some((r.0, desc?.schema_hash()))
            })
            .collect();
        w.extend_from_slice(&(table.len() as u64).to_le_bytes());
        for (c, hash) in &table {
            w.extend_from_slice(&c.0.to_le_bytes());
            w.extend_from_slice(&hash.to_le_bytes());
        }
        w.extend_from_slice(&(self.items.len() as u64).to_le_bytes());
        for it in &self.items {
            let rows = || it.rows.iter().filter(|r| table.contains_key(&r.0));
            w.extend_from_slice(&it.parent.unwrap_or(u32::MAX).to_le_bytes());
            w.extend_from_slice(&(rows().count() as u32).to_le_bytes());
            for (c, bytes) in rows() {
                w.extend_from_slice(&c.0.to_le_bytes());
                w.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
                w.extend_from_slice(bytes);
            }
        }
        w.extend_from_slice(&(self.blobs.len() as u64).to_le_bytes());
        for bytes in self.blobs.values() {
            w.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
            w.extend_from_slice(bytes);
        }
        let hash = BlobRef::of(&w[HASHED_FROM..]).hash;
        w[HASHED_FROM - 32..HASHED_FROM].copy_from_slice(&hash);
        w
    }

    /// The format version of content a later build wrote, by its first 18 bytes; `None` for any other bytes.
    pub fn newer_format(head: &[u8]) -> Option<u16> {
        let v = head.strip_prefix(MAGIC)?.first_chunk().map(|v| u16::from_le_bytes(*v))?;
        (v > VERSION).then_some(v)
    }

    /// Reads [`Content::encode`]'s bytes, checking their hash, every count, parent and order, and that this build reads each
    /// component's rows as they were written; or format 1's, which have no hash and no component table.
    pub fn decode(bytes: &[u8]) -> Result<Content, ContentError> {
        use ContentError::Malformed as M;
        let mut r = Rd(bytes);
        if r.take(MAGIC.len()).ok_or(M("magic"))? != MAGIC {
            return Err(M("magic"));
        }
        let table = match r.u16().ok_or(M("version"))? {
            1 => None,
            VERSION => {
                // Before the table is read: an unknown component in sound bytes is another build's, in damaged ones it is
                // damage, and the home's older saves are tried.
                let hash = r.take(32).ok_or(M("hash"))?;
                if BlobRef::of(r.0).hash != hash {
                    return Err(M("hash"));
                }
                Some(r.table()?)
            }
            v if v > VERSION => return Err(ContentError::Newer(v)),
            _ => return Err(M("version")),
        };
        let mut used = std::collections::BTreeSet::new();
        let n = r.count(MAX_OBJECTS).ok_or(M("item count"))?;
        let mut items = Vec::with_capacity(n.min(4096));
        // Each top-level item is followed by its whole subtree: a parent is never before the latest top.
        let mut top = 0usize;
        for i in 0..n {
            let parent = match r.u32().ok_or(M("parent"))? {
                u32::MAX => {
                    top = i;
                    None
                }
                p if (p as usize) < i && (p as usize) >= top => Some(p),
                _ => return Err(M("parent")),
            };
            let k = r.u32().ok_or(M("row count"))? as usize;
            if k > MAX_ROWS {
                return Err(M("row count"));
            }
            let mut rows: Vec<(ComponentId, Vec<u8>)> = Vec::with_capacity(k);
            for _ in 0..k {
                let c = ComponentId(r.u128().ok_or(M("component"))?);
                if c == ComponentId::NODE || c == ids::BODY_STATE || rows.last().is_some_and(|l| l.0 >= c) {
                    return Err(M("component"));
                }
                if used.insert(c) {
                    match &table {
                        Some(t) if !t.contains(&c) => return Err(M("component table")),
                        // Format 1 homes from before 2026-12-17 can hold settings rows, in layouts nothing reads: the
                        // home's loader takes them off ([`Content::strip_settings`]).
                        None if !is_settings(c) => {
                            readable(c, format_1_hash(c).ok_or(ContentError::Component(c))?)?;
                        }
                        _ => {}
                    }
                }
                let len = r.count(MAX_ROW_BYTES).ok_or(M("row"))?;
                // A settings row can be in a layout nothing describes any more.
                if saved_desc(c).is_some_and(|d| d.size() != len) {
                    return Err(M("row size"));
                }
                rows.push((c, r.take(len).ok_or(M("row"))?.to_vec()));
            }
            items.push(Item { parent, rows });
        }
        if table.is_some_and(|t| t.len() != used.len()) {
            return Err(M("component table"));
        }
        let nb = r.count(MAX_OBJECTS).ok_or(M("blob count"))?;
        let mut blobs = BTreeMap::new();
        let mut last: Option<[u8; 32]> = None;
        for _ in 0..nb {
            let len = r.count(MAX_BLOB).ok_or(M("blob"))?;
            let b = r.take(len).ok_or(M("blob"))?.to_vec();
            let h = BlobRef::of(&b).hash;
            if last.is_some_and(|l| l >= h) {
                return Err(M("blob order"));
            }
            last = Some(h);
            blobs.insert(h, b);
        }
        if !r.0.is_empty() {
            return Err(M("trailing bytes"));
        }
        Ok(Content { items, blobs, ..Content::default() })
    }
}

/// Whether this build reads rows of component `c` that were written in the layout `hash` names.
pub(crate) fn readable(c: ComponentId, hash: u64) -> Result<(), ContentError> {
    let d = saved_desc(c).ok_or(ContentError::Component(c))?;
    if d.schema_hash() == hash { Ok(()) } else { Err(ContentError::Layout(d.name())) }
}

/// Builds content object by object, each with a `Name` and its blob (the starter set, other presets' objects).
#[derive(Default)]
pub struct Builder(Content);

impl Builder {
    /// A top-level object: its `Transform` row is relative to the content's origin (`Transform::local`). Returns its
    /// item index.
    pub fn top(&mut self, rows: &[Row], name: &str) -> u32 {
        self.push(None, rows, name)
    }

    /// An object under item `parent`, which must be the last top-level object or one of its subtree, so that each
    /// top-level object is followed by its whole subtree ([`Content::decode`] refuses any other order).
    pub fn child(&mut self, parent: u32, rows: &[Row], name: &str) -> u32 {
        self.push(Some(parent), rows, name)
    }

    pub fn finish(self) -> Content {
        self.0
    }

    /// Adds a blob's bytes for the content's rows to reference, and returns its reference (a mesh's, a material's).
    pub fn blob(&mut self, bytes: &[u8]) -> BlobRef {
        let r = BlobRef::of(bytes);
        self.0.blobs.entry(r.hash).or_insert_with(|| bytes.to_vec());
        r
    }

    fn push(&mut self, parent: Option<u32>, rows: &[Row], name: &str) -> u32 {
        let text = BlobRef::of(name.as_bytes());
        self.0.blobs.insert(text.hash, name.as_bytes().to_vec());
        let mut out: Vec<(ComponentId, Vec<u8>)> = rows.iter().map(|r| (r.component, r.bytes.clone())).collect();
        out.retain(|r| r.0 != ids::NAME);
        out.push((ids::NAME, bytemuck::bytes_of(&Name { text }).to_vec()));
        out.sort_by_key(|r| r.0);
        self.0.items.push(Item { parent, rows: out });
        self.0.items.len() as u32 - 1
    }
}

/// What a map of content shows of a top-level item (pe-app's My Domain).
#[derive(Clone, Debug, PartialEq)]
pub struct TopView {
    pub name: String,
    /// Its position from the content's origin, in metres.
    pub pos: [f64; 3],
    /// Its `Shape.kind`, if it has a shape.
    pub shape: Option<u32>,
    /// Whether it is a folder (its contents are stored, not played).
    pub folder: bool,
}

/// (The domain browsing services) What an index of content shows of any item, top-level or not (pe-app's
/// `mydomain::index`): [`TopView`]'s facts with the item's place in the tree, its local transform and its shape's size.
#[derive(Clone, Debug, PartialEq)]
pub struct ItemView {
    pub name: String,
    /// Its parent among the content's items; `None` for a top-level item.
    pub parent: Option<u32>,
    /// Its transform in its parent's frame (a top-level item's: from the content's origin); identity without one.
    pub transform: Transform,
    /// Its `Shape.kind` and `Shape.size`, if it has a shape.
    pub shape: Option<(u32, [f32; 3])>,
    /// Whether it is a folder (its contents are stored, not played).
    pub folder: bool,
}

impl Content {
    fn row_of(&self, item: u32, c: ComponentId) -> Option<&[u8]> {
        self.items.get(item as usize)?.rows.iter().find(|r| r.0 == c).map(|r| r.1.as_slice())
    }

    /// What an index shows of item `item`, top-level or not; `None` past the last item.
    pub fn item_view(&self, item: u32) -> Option<ItemView> {
        let parent = self.items.get(item as usize)?.parent;
        let transform = self
            .row_of(item, ComponentId::TRANSFORM)
            .and_then(|b| bytemuck::try_pod_read_unaligned::<Transform>(b).ok())
            .unwrap_or(Transform::IDENTITY);
        let shape = self
            .row_of(item, ids::SHAPE)
            .and_then(|b| bytemuck::try_pod_read_unaligned::<crate::components::Shape>(b).ok())
            .map(|s| (s.kind, s.size));
        let name = self
            .row_of(item, ids::NAME)
            .and_then(|b| bytemuck::try_pod_read_unaligned::<Name>(b).ok())
            .and_then(|n| self.blobs.get(&n.text.hash))
            .map(|b| String::from_utf8_lossy(b).into_owned())
            .unwrap_or_default();
        Some(ItemView { name, parent, transform, shape, folder: self.row_of(item, ids::FOLDER).is_some() })
    }

    /// What a map shows of top-level item `top`; `None` if it isn't one.
    pub fn top_view(&self, top: u32) -> Option<TopView> {
        if self.items.get(top as usize)?.parent.is_some() {
            return None;
        }
        let pos = self
            .row_of(top, ComponentId::TRANSFORM)
            .and_then(|b| bytemuck::try_pod_read_unaligned::<Transform>(b).ok())
            .map_or([0.0; 3], |t| t.pos);
        let v = self.item_view(top)?;
        Some(TopView { name: v.name, pos, shape: v.shape.map(|s| s.0), folder: v.folder })
    }

    /// Moves top-level item `top` to `x`, `z` from the origin, keeping its height, rotation and scale. Whether it
    /// moved: an index that isn't a top-level item with a transform doesn't.
    pub fn move_top(&mut self, top: u32, x: f64, z: f64) -> bool {
        let Some(it) = self.items.get_mut(top as usize).filter(|it| it.parent.is_none()) else { return false };
        let Some(row) = it.rows.iter_mut().find(|r| r.0 == ComponentId::TRANSFORM) else { return false };
        let Ok(mut t) = bytemuck::try_pod_read_unaligned::<Transform>(&row.1) else { return false };
        t.pos[0] = x;
        t.pos[2] = z;
        row.1 = bytemuck::bytes_of(&t).to_vec();
        true
    }

    /// Raises top-level item `top` by `dy` metres (lowers it for a negative `dy`), keeping the rest of its transform.
    /// Whether it moved: an index that isn't a top-level item with a transform doesn't.
    pub fn raise_top(&mut self, top: u32, dy: f64) -> bool {
        self.items.get(top as usize).is_some_and(|it| it.parent.is_none()) && self.raise_item(top, dy)
    }

    /// Raises item `item`, top-level or not, by `dy` metres in its parent's frame (its local transform's y), keeping
    /// the rest of its transform. Whether it moved: an index without a transform doesn't.
    pub fn raise_item(&mut self, item: u32, dy: f64) -> bool {
        let Some(it) = self.items.get_mut(item as usize) else { return false };
        let Some(row) = it.rows.iter_mut().find(|r| r.0 == ComponentId::TRANSFORM) else { return false };
        let Ok(mut t) = bytemuck::try_pod_read_unaligned::<Transform>(&row.1) else { return false };
        t.pos[1] += dy;
        row.1 = bytemuck::bytes_of(&t).to_vec();
        true
    }

    /// Raises every top-level item by `dy` metres ([`Content::raise_top`]), so the whole content moves as one; returns
    /// how many moved.
    pub fn raise(&mut self, dy: f64) -> usize {
        let tops: Vec<u32> = self.tops().collect();
        tops.into_iter().filter(|&t| self.raise_top(t, dy)).count()
    }
}

impl crate::WorldSnapshot {
    /// [`Content::from_world`] of the world this snapshot shows (a running session's save, off the simulation thread).
    pub fn content(&self, roots: &[ObjectId], origin: Pos) -> Result<Content, ContentError> {
        Content::from_world(&self.world, roots, origin)
    }

    /// (The domain browsing services, phase 1b) [`Content::object_from_world`] of the world this snapshot shows.
    pub fn object_content(&self, id: ObjectId, origin: Pos) -> Result<Content, ContentError> {
        Content::object_from_world(&self.world, id, origin)
    }

    /// (Q6) [`Content::shape_in_world`] of the world this snapshot shows: what a copy of `root` would hold, read
    /// without copying a blob.
    pub fn content_shape(&self, root: ObjectId) -> Result<Shape, ContentError> {
        Content::shape_in_world(&self.world, root)
    }

    /// The objects whose content rows, or whose place in the tree, differ between `then` and now, two states of one
    /// world: made, changed or gone. Players' bodies and hands aren't content, nor what is under them, so a player who
    /// only moves changes nothing here. It costs what was written between the two, not the home's size. An object is
    /// listed too often rather than too seldom: a neighbour in the list of roots is in its `Node`.
    pub fn content_changes(&self, then: &Self) -> BTreeSet<ObjectId> {
        let (new, old) = (self.world.store(), then.world.store());
        let skip = [ids::BODY_STATE];
        let mut out: BTreeSet<ObjectId> = new.changed_since(&old.keep_rows(&skip), &skip).into_iter().collect();
        // Content now or then: not in the tree of a player's body or hand, as `World::content_roots` has it.
        let members = |s: &SimStore| -> BTreeSet<ObjectId> {
            s.rows(ids::HAND).chain(s.rows(ids::PLAYER)).map(|(x, _)| root_of(s, x)).collect()
        };
        let (new_members, old_members) = (members(new), members(old));
        out.retain(|&x| {
            (new.exists(x) && !new_members.contains(&root_of(new, x)))
                || (old.exists(x) && !old_members.contains(&root_of(old, x)))
        });
        out
    }

    /// [`World::content_roots`] of the world this snapshot shows.
    pub fn content_roots(&self, exclude: &[ObjectId]) -> Vec<ObjectId> {
        self.world.content_roots(exclude)
    }
}

impl World {
    /// The roots that make up a domain's content: every root except those in `exclude` (a domain's own scenery), those
    /// holding a member's hand or body, and the domain's settings root (one holding a [`ids::SETTINGS`] row: its
    /// `Limits` or `Access`, which no player carries off; the coordinator's ruling 12-17), in id order.
    pub fn content_roots(&self, exclude: &[ObjectId]) -> Vec<ObjectId> {
        let store = self.store();
        let settings = |x: ObjectId| ids::SETTINGS.iter().any(|&c| store.get_raw(c, x).is_some());
        store
            .roots()
            .filter(|r| !exclude.contains(r))
            .filter(|&r| {
                !store.subtree(r).iter().any(|&x| store.has::<Hand>(x) || store.has::<Player>(x) || settings(x))
            })
            .collect()
    }
}

/// One object's rows ([`Item::rows`]).
pub(crate) type Rows = Vec<(ComponentId, Vec<u8>)>;

/// The rows of one object as content has them, in ascending component order, and how many a script's component has, which
/// content doesn't keep yet. `top`: it stands at the top, its place relative to that origin.
pub(crate) fn object_rows(world: &World, x: ObjectId, top: Option<Pos>) -> Result<(Rows, usize), ContentError> {
    let store = world.store();
    let (mut rows, mut skipped) = (Vec::new(), 0);
    for desc in store.registry().iter().filter(|d| d.id() != ComponentId::NODE && d.id() != ids::BODY_STATE) {
        let id = desc.id();
        let Some(row) = store.get_raw(id, x) else { continue };
        if id.0 >= ComponentId::FIRST_USER {
            skipped += 1;
            continue;
        }
        let row = match top {
            Some(origin) if id == ComponentId::TRANSFORM && store.parent(x).is_some() => {
                let wt = store.world_transform(x).ok_or(ContentError::OutOfRange)?;
                relative(bytemuck::bytes_of(&wt.local_in(None)), origin)?
            }
            Some(origin) if id == ComponentId::TRANSFORM => relative(row, origin)?,
            // A frame of this world means nothing in another: where it has got to, from frame 0 (3.2).
            _ if id == ids::PLAYBACK => {
                let now = playback_at(store, x, world.frame().0, world.rate().hz()).expect("it has the row");
                bytemuck::bytes_of(&Playback { anchor: 0, ..now }).to_vec()
            }
            _ => row.to_vec(),
        };
        rows.push((id, row));
    }
    rows.sort_by_key(|r| r.0);
    Ok((rows, skipped))
}

/// The blobs that a row of `desc`'s component names, a file's chunks behind its manifest, and whether the simulation reads
/// each. `get` gives a blob's bytes, if they are here: a file whose manifest isn't names no chunks yet.
pub(crate) fn blobs_of<B: AsRef<[u8]>>(
    desc: &ComponentDesc,
    row: &[u8],
    get: impl Fn(&BlobRef) -> Option<B>,
) -> Vec<(BlobRef, bool)> {
    let mut out = Vec::new();
    for (r, sim) in inline::row_blobs(desc, row).unwrap_or_default().into_iter().filter(|(r, _)| !r.is_none()) {
        out.push((r, sim));
        if holds_file(desc.id())
            && let Some(m) = get(&r).and_then(|b| Manifest::decode(b.as_ref(), crate::file::MAX_FILE))
        {
            out.extend(m.chunks().map(|c| (c, sim)));
        }
    }
    out
}

/// A row as it is compared with a saved one: a playing `Playback` at 0, since a song that only played on is no change.
/// Nor is a skip while it plays: its place is saved with the next real change (3.2).
pub(crate) fn row_at_rest(id: ComponentId, row: &[u8]) -> std::borrow::Cow<'_, [u8]> {
    match bytemuck::try_pod_read_unaligned::<Playback>(row) {
        Ok(p) if id == ids::PLAYBACK && p.playing != 0 => {
            bytemuck::bytes_of(&Playback { position: 0, ..p }).to_vec().into()
        }
        _ => row.into(),
    }
}

/// The root of the tree `x` is in.
pub(crate) fn root_of(s: &SimStore, mut x: ObjectId) -> ObjectId {
    while let Some(p) = s.parent(x) {
        x = p;
    }
    x
}

/// A root transform's row made relative to `origin`.
fn relative(row: &[u8], origin: Pos) -> Result<Vec<u8>, ContentError> {
    let t: Transform = bytemuck::try_pod_read_unaligned(row).map_err(|_| ContentError::Malformed("transform"))?;
    let at = t.root_pos().ok_or(ContentError::OutOfRange)?;
    let d = at - origin;
    Ok(bytemuck::bytes_of(&Transform { chunk: [0; 3], pos: d.0, ..t }).to_vec())
}

/// A stored top-level transform placed at `origin`.
fn placed(row: &[u8], origin: Pos) -> Result<Vec<u8>, ContentError> {
    let t: Transform = bytemuck::try_pod_read_unaligned(row).map_err(|_| ContentError::Malformed("transform"))?;
    if t.chunk != [0; 3] {
        return Err(ContentError::Malformed("transform"));
    }
    let at = origin.checked_add(Offset(t.pos)).map_err(|_| ContentError::OutOfRange)?;
    let p = Transform::at(at);
    Ok(bytemuck::bytes_of(&Transform { chunk: p.chunk, pos: p.pos, ..t }).to_vec())
}

fn empty(actor: &Actor, label: &str) -> Transaction {
    Transaction {
        actor: actor.clone(),
        label: Some(label.chars().take(crate::edit::MAX_LABEL).collect()),
        preconditions: Vec::new(),
        ops: Vec::new(),
        blobs: Vec::new(),
        inline: Vec::new(),
    }
}

/// `b`'s ops and blobs after `t`'s (`b`'s new indices must already follow `t`'s).
fn append(t: &mut Transaction, b: Transaction) {
    t.ops.extend(b.ops);
    t.blobs.extend(b.blobs);
    t.inline.extend(b.inline);
}

/// `t` with every new index and every `New` target moved up by `by` (the caller's parent is never `New`).
fn shift(mut t: Transaction, by: u32) -> Transaction {
    for op in &mut t.ops {
        if let Op::Create { new, parent, .. } = op {
            *new += by;
            if let Target::New(k) = parent {
                *k += by;
            }
        }
    }
    t
}

/// Checked reading of saved bytes ([`crate::savelog`] reads with it too).
pub(crate) struct Rd<'a>(pub(crate) &'a [u8]);

impl<'a> Rd<'a> {
    pub(crate) fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        if self.0.len() < n {
            return None;
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Some(a)
    }
    pub(crate) fn u16(&mut self) -> Option<u16> {
        Some(u16::from_le_bytes(self.take(2)?.try_into().ok()?))
    }
    pub(crate) fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
    pub(crate) fn u128(&mut self) -> Option<u128> {
        Some(u128::from_le_bytes(self.take(16)?.try_into().ok()?))
    }
    /// Format 2's component table: the components it names, each one this build reads as written.
    fn table(&mut self) -> Result<std::collections::BTreeSet<ComponentId>, ContentError> {
        const M: ContentError = ContentError::Malformed("component table");
        let n = self.count(MAX_ROWS).ok_or(M)?;
        let mut t = std::collections::BTreeSet::new();
        for _ in 0..n {
            let c = ComponentId(self.u128().ok_or(M)?);
            let hash = u64::from_le_bytes(self.take(8).and_then(|b| b.try_into().ok()).ok_or(M)?);
            if t.last().is_some_and(|l| *l >= c) {
                return Err(M);
            }
            // No save holds a settings row, so its layout isn't frozen: content that was handed one still decodes after a
            // release changes it (@engine-architect).
            if !is_settings(c) {
                readable(c, hash)?;
            }
            t.insert(c);
        }
        Ok(t)
    }
    /// A u64 count, at most `max`.
    pub(crate) fn count(&mut self, max: usize) -> Option<usize> {
        let n = u64::from_le_bytes(self.take(8)?.try_into().ok()?);
        usize::try_from(n).ok().filter(|&n| n <= max)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::BlobStore;
    use crate::preset::home::starter;
    use crate::preset::{Preset, Session, m1_session_with};
    use pe_core::{Frame, LineId, MemberKey};

    /// What a home's saver asks before it collects anything: a player who moves changes no content, a moved, deleted or
    /// taken object does, and only that one is named. Red with the filter for players' trees off, and with any one table
    /// left out of the comparison.
    #[test]
    fn content_changes_names_what_changed_and_no_player() {
        let session = Session {
            seed: 5,
            origin: Pos::ORIGIN,
            preset: Preset::Home,
            line: LineId(pe_core::Hash([4; 32])),
            rate: pe_seams::SimRate::DEFAULT,
            gravity: [0.0, -9.81, 0.0],
            agree: vec![],
            members: vec![(MemberKey([7; 32]), crate::perm::ADMIN | crate::perm::EDIT)],
        };
        let start = m1_session_with(&session, BlobStore::default(), Some(&starter())).unwrap();
        let then = start.snapshot(Frame(0));
        let changes = |w: &World| w.snapshot(Frame(1)).content_changes(&then).into_iter().collect::<Vec<_>>();
        let nudge = |w: &mut World, x: ObjectId| w.store.get_mut::<Transform>(x).unwrap().scale[0] += 0.5;
        assert_eq!(changes(&start), [], "the same state");

        let hand = start.store.rows(ids::HAND).next().unwrap().0;
        let mut w = start.clone();
        for x in w.store.subtree(root_of(&start.store, hand)) {
            if w.store.has::<Transform>(x) {
                nudge(&mut w, x);
            }
        }
        assert_eq!(changes(&w), [], "a player moved");

        let tops = start.content_roots(&[]);
        nudge(&mut w, tops[1]);
        assert_eq!(changes(&w), [tops[1]], "one object moved");
        nudge(&mut w, tops[1]);
        w.store.get_mut::<Transform>(tops[1]).unwrap().scale[0] -= 1.0;
        assert_eq!(changes(&w), [], "and is back");

        w.store.remove::<Name>(tops[2]).unwrap();
        assert_eq!(changes(&w), [tops[2]], "a row went");

        let mut w = start.clone();
        w.store.set_parent_keep_world(tops[1], Some(hand), None).unwrap();
        assert!(changes(&w).contains(&tops[1]), "into a hand: it left the content");
        let held = w.snapshot(Frame(1));
        nudge(&mut w, tops[1]);
        assert!(w.snapshot(Frame(2)).content_changes(&held).is_empty(), "held, it moves with the player");

        let mut w = start.clone();
        w.store.destroy(tops[1]).unwrap();
        assert!(changes(&w).contains(&tops[1]), "deleted");
    }
}
