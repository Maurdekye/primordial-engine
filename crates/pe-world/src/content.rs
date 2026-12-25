//! Domain content (design domain-eng d1, 1.2; @coordinator-opus, C2 "save content"): a set of
//! objects with their rows and the blob bytes they reference, outside any world. One format carries the home domain's
//! save file, the shipped starter set, and objects taken out of or put into My Domain.
//!
//! - **Content, not state.** It holds what an object *is* (its rows), never what happened to it: no row
//!   versions, no velocities (`BodyState`), holds, history or members. Putting it into a world is ordinary `Create` ops
//!   ([`Content::place`]; an insert's, pe-api), so the objects get ids derived on the destination's line (2.1,
//!   "Carrying between worlds") and the edit path checks every row.
//! - **A saved domain keeps its objects' ids** ([`Content::ids`]), and opens with them. A copy has none, so no two things
//!   ever share one.
//! - **Placement.** A top-level object's `Transform` is stored relative to the content's origin (its `chunk` is zero
//!   and its `pos` is the offset from the origin, rotation and scale kept), so content can be put down anywhere.
//!   Rows of deeper objects are kept as they are (they are relative to their parent).
//! - **Items hold engine components only.** A script's rows go with the script itself, in a section of their own
//!   ([`Content::scripts`]), which a whole domain's save has ([`Content::whole`]). A copy of single objects leaves scripts
//!   out so far and counts their rows ([`Content::skipped_rows`]). `Pos` fields inside rows are copied unchanged, as `Copy`
//!   does.
//! - **Links go by position** (3.6a). In content a link to an object holds the object's place among the items plus one,
//!   so it names the same object wherever the content goes. A link out of what is copied can't be kept: a material comes
//!   along ([`LinkType::Material`]), any other link becomes empty.
//! - **It names its rows' layouts** (format 2; release compatibility, A9): a table of the components it uses, each with
//!   its schema hash, so a row is never read as another layout. Format 1 named none and is read for good, as the layouts
//!   it always had ([`crate::saved::FORMAT_1`]).
//! - **It carries a hash of its bytes** (format 2; @world-model): so damage is told apart from another build's content. A
//!   flipped bit in the component table would otherwise read as a component this build doesn't know, and one in a row as
//!   another value.
//! - **Named sections follow the rest** (format 3): each a name and its bytes. One this build doesn't know or can't read
//!   is passed over and named to the caller ([`Content::unread`]), and everything else still opens. Content that needs none
//!   is written as format 2, which the versions before sections read.
//! - **Swappable.** The byte format ([`Content::encode`]) is versioned and small. @fable-reviewer's git layout (M3+)
//!   replaces the home's single file; the rows stay the same.
//!
//! Decoding is checked everywhere: malformed bytes give a [`ContentError`], never a panic.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use pe_core::{Frame, MemberKey, ObjectId, Offset, Pos};
use pe_seams::Reason;
use pe_sim::{ComponentDesc, ComponentId, LinkType, Place, SimStore, Transform};

use crate::apply::Draft;
use crate::components::{
    BlobRef, Collider, Hand, Material, Name, OneThing, Playback, Player, Protection, RigidBody, ids,
};
use crate::edit::{Actor, MAX_ROW_BYTES, Op, Row, Target, Transaction};
use crate::file::Manifest;
use crate::guests::Maker;
use crate::here::Found;
use crate::inline;
use crate::links::{links, relink, typed};
use crate::piles::{self, Pile};
use crate::saved::{content_desc, format_1_hash, is_settings, saved_desc};
use crate::saved_scripts::Scripts;
use crate::script::is_kept_for_it;
use crate::templates::playback_at;
use crate::together::Brings;
use crate::world::World;

/// The first bytes of encoded content, in every version: an older build tells a later one's save by the number after them
/// ([`Content::newer_format`]), and would take one that starts otherwise for damaged.
pub const MAGIC: &[u8; 16] = b"pe.content\0\0\0\0\0\0";
/// The format version [`Content::encode`] writes. A decoder keeps every version it ever accepted (2.3): 1, without the
/// component table, is v0.2.0's.
pub const VERSION: u16 = 3;
/// The version of content that needs no section.
const WITHOUT_SECTIONS: u16 = 2;
/// A section's name: the scripts ([`Content::scripts`]) and the steps ([`Content::steps`]).
const SCRIPTS: &str = "scripts";
const STEPS: &str = "steps";
/// And the objects' ids ([`Content::ids`]).
const IDS: &str = "ids";
/// And its piles ([`Content::piles`]).
const PILES: &str = "piles";
/// The most sections content may have.
const MAX_SECTIONS: usize = 64;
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
    /// The items' ids in the domain it was saved from, in their order; `NONE`, or past the end, for one without.
    /// Only a whole domain has them, and only its opening reads them ([`Content::placed_ids`]). In a part of a domain, a
    /// link can also hold the id of an object that isn't in it ([`is_real`]); nothing else ever has such a link, or it would
    /// lead into somebody else's domain.
    pub ids: Vec<ObjectId>,
    /// What the physics remembers of the piles in it, its things by their items' places. As with the ids, only a whole
    /// domain has them.
    pub piles: Vec<Pile>,
    /// The items' places among their siblings in the domain it was saved from, in their order: [`Place::NONE`], or past the
    /// end, for one that goes behind the item before it under the same parent. None at all if that is all of them. Not
    /// encoded: only a home's own file has them ([`crate::savelog::Entry::place`]), so its saves go on where they were.
    pub places: Vec<Place>,
    /// When the items were made ([`pe_sim::Node::made`]), in their order; 0, or past the end, for one of which nobody knows.
    /// Not encoded either.
    pub made: Vec<u32>,
    /// The items below which something comes by itself, or did ([`pe_sim::Node::apart`]). Not encoded either: whoever opens a whole home
    /// could work it out, but not whoever opens a part of one.
    pub apart: BTreeSet<u32>,
    /// The scripts of a saved domain, with their rows on the items.
    pub scripts: Scripts,
    /// How many steps the domain had made when it was saved ([`World::steps`]); 0 for what is no whole domain. Scripts
    /// count by it, and it says what is older than what ([`pe_sim::Node::made`]).
    pub steps: u64,
    /// The names of the sections this build couldn't read, for the caller to report. Not encoded.
    pub unread: Vec<String>,
    /// Who made each item of a saved home (world-model.md 7.8a); none for what world logic made, and for all that is no
    /// home's own file. Not encoded: players pass other content on, and a player's key is no one else's business.
    pub makers: BTreeMap<u32, Maker>,
    /// Whose things an admin took away from a saved domain, and up to which step ([`crate::cleared`]). Not encoded, for the
    /// same reason.
    pub cleared: crate::cleared::Cleared,
    /// Rows of scripts that were left out, for the caller to report. Not encoded.
    pub skipped_rows: usize,
    /// Display blobs and files' chunks [`Content::from_world`] left out because this machine hasn't got them yet, for
    /// the caller to report. The rows still name them. Not encoded.
    pub missing: usize,
    /// Materials a copy left behind because someone else protects them, for the caller to report: what used them draws
    /// grey. Not encoded.
    pub kept_back: Vec<KeptBack>,
    /// More may stand loose on what was copied than what came along: it is farther away than this machine has the domain
    /// ([`World::taken_with`]). For the caller to report. Not encoded.
    pub loose_left: bool,
    /// Materials that a copy did without because they aren't here, for the caller to report: what used them draws grey. Whether they
    /// are far away or were deleted long ago, nobody can tell who has only a part of the domain. Not encoded.
    pub materials_away: usize,
    /// Objects of an older save whose rows held something no row may now, put right as they were read, for the caller to
    /// report. Not encoded.
    pub corrected: usize,
    /// It is only a part of a saved domain, which is opened with what lies around its arrival point
    /// ([`crate::savelog::InPart`]). Not encoded.
    pub part: Option<std::sync::Arc<crate::savelog::InPart>>,
    /// It is a whole saved domain of which only parts were loaded at times: what was taken away since from places that weren't there then
    /// ([`crate::savelog::by_place::Part`]). `None` if there's nothing. Not encoded.
    pub late: Option<std::sync::Arc<crate::savelog::by_place::Part>>,
}

/// A material outside what was copied, whose owner is not who copies.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeptBack {
    /// Its object's name, empty without one.
    pub name: String,
    pub owner: MemberKey,
}

/// An object [`Content::place`] left out, and why the world refused it.
#[derive(Clone, Debug, PartialEq)]
pub struct LeftOut {
    pub item: u32,
    pub why: Reason,
}

/// The largest an import of several things may be to be made one, in metres: the longest side of the box around it, along
/// the world's axes as it comes in (@coordinator-opus, 2026-12-24). A larger one would be loaded whole from kilometres away.
/// An import that is one body is one thing by itself at any size, and is.
pub const ONE_THING_ACROSS: f64 = 32.0;

/// Whether a top-level object and what is below it are one thing (3.5), so that it can be moved as a whole wherever only a
/// part of the world is loaded. What moves freely by itself counts for none.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Together {
    /// They are, or [`Content::make_one`] made them.
    One,
    /// They are this many things, and too large to be one: so many metres across.
    Apart { things: usize, across: f64 },
}

/// What [`Content::place`] couldn't put into the world.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Placed {
    /// The objects left out, less what was only under them.
    pub left: Vec<LeftOut>,
    /// The scripts left out, with their rows.
    pub refused: Vec<crate::script::AssetId>,
}

impl Placed {
    /// Whether all of it is in the world.
    pub fn whole(&self) -> bool {
        self.left.is_empty() && self.refused.is_empty()
    }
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
    /// Something of it isn't here: only a part of the domain is ([`World::here`], [`World::is_part`]).
    Part,
    /// Something of it is a guess ([`World::open`]): only a part of the domain is loaded, and what isn't may have changed it.
    Guess,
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
            ContentError::Part => write!(f, "only a part of the domain is loaded"),
            ContentError::Guess => write!(f, "it depends on a part of the domain that isn't loaded"),
            e => write!(f, "{e:?}"),
        }
    }
}

impl Content {
    /// Appends `other`'s objects after this content's, each top-level object still followed by its subtree, and takes
    /// in its blobs (a home given the courtyard, v0.2.0). They get ids of their own, and were made now: after the steps
    /// this domain has made.
    pub fn append(&mut self, other: &Content) {
        let base = self.items.len() as u32;
        let moved = |id: ObjectId| item_at(id).map_or(ObjectId::NONE, |i| at_item(i + base));
        self.items.extend(other.items.iter().map(|it| {
            let mut rows = it.rows.clone();
            each_row(&mut rows, |desc, row| relink(desc, row, moved));
            Item { parent: it.parent.map(|p| p + base), rows }
        }));
        let mut made = std::mem::take(&mut self.made);
        made.resize(base as usize, 0);
        made.resize(self.items.len(), pe_sim::Node::made_at(self.steps));
        self.set_made(made);
        for (h, b) in &other.blobs {
            self.blobs.entry(*h).or_insert_with(|| b.clone());
        }
        self.skipped_rows += self.scripts.appended(&other.scripts, base);
    }

    /// Gives the items these ids, in their order: none at all if every one is `NONE`.
    pub(crate) fn set_ids(&mut self, ids: Vec<ObjectId>) {
        self.ids = if ids.iter().all(|id| id.is_none()) { Vec::new() } else { ids };
    }

    /// Gives the items these places, in their order ([`Content::places`]).
    pub(crate) fn set_places(&mut self, places: Vec<Place>) {
        self.places = Vec::new();
        if places != self.places_of(0..self.items.len()) {
            self.places = places;
        }
    }

    /// Gives the items these times, in their order ([`Content::made`]): none at all if every one is 0.
    pub(crate) fn set_made(&mut self, made: Vec<u32>) {
        self.made = if made.iter().all(|m| *m == 0) { Vec::new() } else { made };
    }

    /// The places of the items `r`, whole top-level objects: each its own, or the one behind the item before it under the
    /// same parent.
    pub(crate) fn places_of(&self, r: std::ops::Range<usize>) -> Vec<Place> {
        let mut last: HashMap<u32, Place> = HashMap::new();
        r.map(|i| {
            let Some(p) = self.items[i].parent else { return Place::NONE };
            let own = self.places.get(i).copied().filter(|at| *at != Place::NONE);
            let at = own.unwrap_or_else(|| Place::after(last.get(&p).copied()));
            last.insert(p, at);
            at
        })
        .collect()
    }

    /// The steps a domain opened from this has made before ([`World::steps`]): as many as were saved, but at least so many
    /// that whatever is made from then on goes behind all the items' places and is no older than any of them. A damaged
    /// file can have lost the count.
    pub(crate) fn steps_before(&self) -> u64 {
        let places = self.places.iter().map(|p| p.step() + 1);
        let made = self.made.iter().map(|m| u64::from(*m) * pe_sim::Node::STEPS);
        places.chain(made).fold(self.steps, u64::max)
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

    /// The content of `roots` in `world` (each with its subtree), placed relative to `origin`, as `taker` may have it
    /// ([`Content::kept_back`]). Every root must be a root of the world, and none may hold a member's hand or body.
    pub fn from_world(
        world: &World,
        roots: &[ObjectId],
        origin: Pos,
        taker: Option<MemberKey>,
    ) -> Result<Content, ContentError> {
        Content::copy_from_world(world, roots, origin, taker, false).map(|(c, _)| c)
    }

    /// [`Content::from_world`] of all of a domain's `roots`, to save it whole: with its scripts and what they hold
    /// ([`Scripts::of_world`]), its step count and its objects' ids.
    pub fn whole(
        world: &World,
        roots: &[ObjectId],
        origin: Pos,
        taker: Option<MemberKey>,
    ) -> Result<Content, ContentError> {
        if world.lacks_some() {
            return Err(ContentError::Part);
        }
        let (mut c, index) = Content::copy_from_world(world, roots, origin, taker, false)?;
        let scripts = Scripts::of_world(world, &index);
        for s in &scripts.scripts {
            c.take_blob(world, s.source, false)?;
        }
        for (_, id, row) in &scripts.rows {
            if let Some(desc) = scripts.desc(*id) {
                c.take_blobs(world, desc, row)?;
            }
        }
        // (A material that came along from a hand can have a script's row, which wasn't counted.)
        c.skipped_rows = c.skipped_rows.saturating_sub(scripts.rows.len());
        c.steps = world.steps();
        c.scripts = scripts;
        let mut ids = vec![ObjectId::NONE; c.items.len()];
        index.iter().for_each(|(x, i)| ids[*i as usize] = *x);
        c.set_ids(ids);
        let (mut places, mut made) = (vec![Place::NONE; c.items.len()], vec![0; c.items.len()]);
        for (x, i) in &index {
            let n = world.store().node(*x);
            (places[*i as usize], made[*i as usize]) = (n.place, n.made);
            if n.apart != 0 {
                c.apart.insert(*i);
            }
        }
        for (at, _) in places.iter_mut().zip(&c.items).filter(|(_, it)| it.parent.is_none()) {
            *at = Place::NONE;
        }
        c.set_places(places);
        c.set_made(made);
        Ok(c)
    }

    /// (The domain browsing services, phase 1b) Object `id` with its subtree, a root or not, as content of its own
    /// placed relative to `origin` ([`Content::from_world`]'s rules otherwise): a non-root's top-level transform is its
    /// world pose, so the copy stands where the object stands. What Take out copies of one object inside a folder.
    pub fn object_from_world(
        world: &World,
        id: ObjectId,
        origin: Pos,
        taker: Option<MemberKey>,
    ) -> Result<Content, ContentError> {
        Content::copy_from_world(world, &[id], origin, taker, true).map(|(c, _)| c)
    }

    fn copy_from_world(
        world: &World,
        roots: &[ObjectId],
        origin: Pos,
        taker: Option<MemberKey>,
        any: bool,
    ) -> Result<(Content, BTreeMap<ObjectId, u32>), ContentError> {
        let store = world.store();
        let mut c = Content::default();
        // Every object's place in the content, for the links between them.
        let mut index: BTreeMap<ObjectId, u32> = BTreeMap::new();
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
            let weighed = RigidBody::weighed_from_above(store, root);
            let (taken, more) = world.taken_with(root)?;
            c.loose_left |= more;
            for (j, &x) in taken.iter().enumerate() {
                if store.has::<Hand>(x) || store.has::<Player>(x) {
                    return Err(ContentError::MemberObject(x));
                }
                let parent = if j == 0 { None } else { store.parent(x).and_then(|p| index.get(&p).copied()) };
                // The top one's place is its world pose, also when it isn't a root (`object_from_world`).
                let mut rows = c.rows_from(world, x, (j == 0).then_some(origin), |_| true)?;
                if let Some(&d) = weighed.get(&x) {
                    weigh(&mut rows, d);
                }
                index.insert(x, c.items.len() as u32);
                c.items.push(Item { parent, rows });
            }
        }
        for m in c.materials_outside(&index) {
            if world.isnt_here(m) {
                c.materials_away += 1;
                continue;
            }
            world.has_it_right(m)?;
            let Some(uses) = store.get_raw(ids::MATERIAL, m).and_then(material_rows) else { continue };
            if let Some(owner) = world.protected_by(m).filter(|o| Some(*o) != taker) {
                let text = store.get::<Name>(m).and_then(|n| world.blobs().get(&n.text));
                let name = text.map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
                c.kept_back.push(KeptBack { name, owner });
                continue;
            }
            let rows = c.rows_from(world, m, None, |x| uses.contains(&x))?;
            index.insert(m, c.bring(rows));
        }
        c.point(&index);
        Ok((c, index))
    }

    /// The rows of `x` that content holds ([`object_rows`]) and `keep` allows, links as the world has them. Takes in the
    /// blobs they name.
    fn rows_from(
        &mut self,
        world: &World,
        x: ObjectId,
        top: Option<Pos>,
        keep: impl Fn(ComponentId) -> bool,
    ) -> Result<Rows, ContentError> {
        let (mut rows, skipped) = object_rows(world, x, top)?;
        self.skipped_rows += skipped;
        rows.retain(|r| keep(r.0));
        for (id, row) in &rows {
            let desc = world.store().registry().get(*id).expect("it has the row");
            self.take_blobs(world, desc, row)?;
        }
        Ok(rows)
    }

    /// Takes in the blobs a row of `desc` names, a file's chunks with its manifest.
    fn take_blobs(&mut self, world: &World, desc: &pe_sim::ComponentDesc, row: &[u8]) -> Result<(), ContentError> {
        for b in inline::named(desc, row) {
            let chunks = b.file.then(|| Manifest::of(world.blobs(), &b.r)).flatten();
            for r in std::iter::once(b.r).chain(chunks.iter().flat_map(Manifest::chunks)) {
                self.take_blob(world, r, b.sim)?;
            }
        }
        Ok(())
    }

    fn take_blob(&mut self, world: &World, r: BlobRef, sim: bool) -> Result<(), ContentError> {
        if r.is_none() || self.blobs.contains_key(&r.hash) {
            return Ok(());
        }
        match world.blobs().get(&r) {
            Some(bytes) => drop(self.blobs.insert(r.hash, bytes.to_vec())),
            None if sim => return Err(ContentError::MissingBlob(r)),
            None => self.missing += 1,
        }
        Ok(())
    }

    /// The objects outside `index` that a link to a material names, each once, in the items' order.
    fn materials_outside(&self, index: &BTreeMap<ObjectId, u32>) -> Vec<ObjectId> {
        let mut seen = BTreeSet::new();
        let mut out = Vec::new();
        for (c, row) in self.items.iter().flat_map(|it| &it.rows) {
            for (to, takes) in content_desc(*c).into_iter().flat_map(|d| typed(d, row)) {
                if takes == Some(LinkType::Material) && !index.contains_key(&to) && seen.insert(to) {
                    out.push(to);
                }
            }
        }
        out
    }

    /// Adds an object with `rows` that others of the content link to: under the top object, or as one more when several
    /// are copied together. Returns its place.
    fn bring(&mut self, mut rows: Vec<(ComponentId, Vec<u8>)>) -> u32 {
        rows.insert(0, (ComponentId::TRANSFORM, bytemuck::bytes_of(&Transform::IDENTITY).to_vec()));
        let parent = if self.tops().nth(1).is_none() { Some(0) } else { None };
        self.items.push(Item { parent, rows });
        self.items.len() as u32 - 1
    }

    /// Turns each link from the id it was copied with into its object's place, by `index`; one to anything else is
    /// emptied.
    fn point(&mut self, index: &BTreeMap<ObjectId, u32>) {
        let to = |id: ObjectId| index.get(&id).map_or(ObjectId::NONE, |&i| at_item(i));
        for it in &mut self.items {
            each_row(&mut it.rows, |desc, row| relink(desc, row, to));
        }
    }

    /// The links of item `item`: the component, the field's index, the element and the item it names. An edit's `Create`
    /// can't hold them, so whoever inserts content gives it [`Content::unlinked`] rows and sets each link with a
    /// `SetLink`.
    pub fn links_of(&self, item: u32) -> Vec<(ComponentId, u16, u32, u32)> {
        let mut out = Vec::new();
        for (c, row) in self.items.get(item as usize).iter().flat_map(|it| &it.rows) {
            let Some(desc) = content_desc(*c) else { continue };
            for (k, f) in desc.fields().iter().enumerate().filter(|(_, f)| f.kind == pe_sim::FieldKind::ObjectRef) {
                for e in 0..f.count {
                    let at = f.offset as usize + e as usize * crate::links::LINK;
                    let id = row.get(at..at + crate::links::LINK);
                    let id = id.and_then(|b| bytemuck::try_pod_read_unaligned(b).ok());
                    out.extend(id.and_then(item_at).map(|to| (*c, k as u16, e, to)));
                }
            }
        }
        out
    }

    /// A row of component `c` as content holds it, its links emptied.
    pub fn unlinked(c: ComponentId, row: &[u8]) -> Vec<u8> {
        let mut row = row.to_vec();
        if let Some(desc) = content_desc(c) {
            relink(desc, &mut row, |_| ObjectId::NONE);
        }
        row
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
        // Its objects whole, then the materials outside them, which come along ([`Content::from_world`]), less the rows
        // that stay behind.
        let subtree: BTreeSet<ObjectId> = world.taken_with(root)?.0.into_iter().collect();
        let mut all: Vec<(ObjectId, Option<Vec<ComponentId>>)> = Vec::new();
        for &x in &subtree {
            if store.has::<Hand>(x) || store.has::<Player>(x) {
                return Err(ContentError::MemberObject(x));
            }
            all.push((x, None));
        }
        let engine = |id: ComponentId| {
            ![ComponentId::NODE, ids::BODY_STATE, ids::MADE].contains(&id) && id.0 < ComponentId::FIRST_USER
        };
        let mut outside = BTreeSet::new();
        for desc in store.registry().iter().filter(|d| engine(d.id())) {
            for (to, takes) in
                subtree.iter().filter_map(|&x| store.get_raw(desc.id(), x)).flat_map(|row| typed(desc, row))
            {
                if takes == Some(LinkType::Material) && !subtree.contains(&to) && outside.insert(to) {
                    if world.isnt_here(to) {
                        continue;
                    }
                    world.has_it_right(to)?;
                    let uses = store.get_raw(ids::MATERIAL, to).and_then(material_rows);
                    all.extend(uses.map(|u| (to, Some(u))));
                }
            }
        }
        let mut shape = Shape::default();
        let mut seen = BTreeSet::new();
        for (x, only) in &all {
            for desc in store.registry().iter().filter(|d| engine(d.id())) {
                let id = desc.id();
                let Some(row) = store.get_raw(id, *x) else { continue };
                if only.as_ref().is_some_and(|o| !o.contains(&id)) {
                    continue;
                }
                shape.protected |= id == ids::PROTECTION;
                for b in inline::named(desc, row) {
                    shape.files |= b.file;
                    if seen.insert(b.r.hash) {
                        shape.blobs.push((b.r, b.sim));
                    }
                }
            }
        }
        Ok(shape)
    }

    /// Puts this content into `w` at `frame`, as roots at `origin` plus their stored offsets, by edits `draft` makes: a
    /// saved home's, built on this machine and never sent, so no limit on an entry's size holds. The blobs go into the
    /// world's store. Every object's id is known before the first is made ([`Content::placed_ids`]).
    ///
    /// An object the world refuses is left out with what is under it, and everything else goes in under the id it would
    /// have had: a link to one left out counts as empty, and one that leads out of a part of a domain stays
    /// ([`Content::ids`]). Then its scripts' components and rows go in, for the world to run
    /// once they are built.
    pub fn place(&self, w: &mut World, frame: Frame, origin: Pos, draft: &Draft) -> Placed {
        let (placed, ids) = self.put_in(w, frame, origin, draft);
        self.settle_in(w, &ids);
        placed
    }

    /// Sets the marks ([`crate::together`]) of what [`Self::put_in`] made as `ids`, once all of its rows are there, the scripts'
    /// too: those it was saved with, and whatever else it calls for as a whole. Before that an object with nothing but a script
    /// would count as a mere group for a moment, and keep the mark of one.
    pub(crate) fn settle_in(&self, w: &mut World, ids: &[ObjectId]) {
        let marked = self.apart.iter().filter_map(|&i| ids.get(i as usize).copied());
        w.settle_placed(marked.collect(), ids);
    }

    /// [`Self::place`] without the marks ([`Self::settle_in`]). And the id of each item, also of those left out.
    pub(crate) fn put_in(&self, w: &mut World, frame: Frame, origin: Pos, draft: &Draft) -> (Placed, Vec<ObjectId>) {
        for bytes in self.blobs.values() {
            w.blobs().put(bytes);
        }
        let batches = self.batches();
        let ids = self.placed_ids(draft);
        let places = self.places_of(0..self.items.len());
        let id_of = |i: u32| ids.get(i as usize).copied();
        let outward = |id: ObjectId| !self.ids.is_empty() && is_real(id);
        let real = |id: ObjectId| {
            if outward(id) { id } else { item_at(id).and_then(id_of).unwrap_or(ObjectId::NONE) }
        };
        let mut left = Vec::new();
        for (k, batch) in batches.iter().enumerate() {
            let at = |i: u32| (i - batch.start) as usize;
            let own = &ids[batch.start as usize..batch.end as usize];
            let mut out = vec![false; batch.len()];
            let leave = |out: &mut [bool], left: &mut Vec<LeftOut>, item: u32, why: Reason| {
                left.push(LeftOut { item, why });
                out[at(item)] = true;
                for i in item + 1..batch.end {
                    out[at(i)] |= self.items[i as usize].parent.is_some_and(|p| out[at(p)]);
                }
            };
            let mut rows: Vec<Vec<Row>> = Vec::with_capacity(batch.len());
            for i in batch.clone() {
                let it = &self.items[i as usize];
                let mut raw = it.rows.clone();
                each_row(&mut raw, |desc, row| relink(desc, row, real));
                if it.parent.is_none()
                    && let Some((_, t)) = raw.iter_mut().find(|r| r.0 == ComponentId::TRANSFORM)
                {
                    match placed(t, origin) {
                        Ok(there) => *t = there,
                        Err(_) => leave(&mut out, &mut left, i, Reason::OutOfRange),
                    }
                }
                rows.push(raw.into_iter().map(|(component, bytes)| Row { component, instance: 0, bytes }).collect());
            }
            loop {
                let made: Vec<u32> = batch.clone().filter(|&i| !out[at(i)]).collect();
                if made.is_empty() {
                    break;
                }
                let mut tx = empty();
                tx.ops.extend(made.iter().map(|&i| Op::Create {
                    new: i - batch.start,
                    parent: self.items[i as usize].parent.map_or(Target::Root, |p| Target::New(p - batch.start)),
                    index: Some(places[i as usize]).filter(|p| *p != Place::NONE),
                    rows: rows[at(i)].clone(),
                }));
                match w.apply_unsent(frame, &Draft { seq: draft.seq + k as u64, ..*draft }, &tx, own) {
                    Ok(()) => break,
                    Err((Some(op), why)) => leave(&mut out, &mut left, made[op as usize], why),
                    // The world as a whole is over a limit: the last top-level object goes, until the rest fits.
                    Err((None, why)) => {
                        let last = made.iter().rev().find(|&&i| self.items[i as usize].parent.is_none());
                        leave(&mut out, &mut left, *last.expect("a batch starts with a top"), why);
                    }
                }
            }
        }
        left.sort_by_key(|l| l.item);
        let made = |i: usize| self.made.get(i).copied().unwrap_or(0);
        let there: Vec<_> =
            (0..).zip(&ids).filter(|(_, id)| w.store().exists(**id)).map(|(i, id)| (*id, made(i))).collect();
        w.set_made(there.into_iter());
        let refused = self.scripts.put_into(w, id_of, outward);
        w.set_makers(self.makers.iter().filter_map(|(&i, m)| Some((id_of(i)?, *m))).collect());
        if !self.cleared.is_empty() {
            w.cleared = std::sync::Arc::new(self.cleared.clone());
        }
        (Placed { left, refused }, ids)
    }

    /// The ids [`Content::place`] gives the items with `draft`: the one each was saved with ([`Content::ids`]), or one
    /// derived from `draft` and its place. A file can say anything: an id that is another item's before it, a home's
    /// scenery's, a player's hand's or body's, the physics' own or one that a link would take for an item is as good as none.
    pub(crate) fn placed_ids(&self, draft: &Draft) -> Vec<ObjectId> {
        let mut taken: HashSet<ObjectId> = crate::preset::home::scenery_ids().into();
        taken.extend([ObjectId::NONE, ObjectId::from_u128(u128::MAX)]);
        let mut may = |id: &ObjectId| item_at(*id).is_none() && id.of_player().is_none() && taken.insert(*id);
        let mut saved = self.ids.iter().copied().map(|id| Some(id).filter(&mut may));
        let runs = self.batches().into_iter().zip(draft.seq..);
        let derived = runs.flat_map(|(b, seq)| {
            (0..b.end - b.start).map(move |k| ObjectId::created(draft.line, draft.author, draft.chain, seq, k))
        });
        derived.map(|d| saved.next().flatten().unwrap_or(d)).collect()
    }

    /// The items in runs of whole top-level objects, each run about as large as an edit may be, or one object.
    fn batches(&self) -> Vec<std::ops::Range<u32>> {
        let ends: Vec<u32> = self.tops().skip(1).chain([self.items.len() as u32]).collect();
        let mut out: Vec<std::ops::Range<u32>> = Vec::new();
        let mut size = 0;
        for (start, end) in self.tops().zip(ends) {
            let n: usize = (start..end).flat_map(|i| &self.items[i as usize].rows).map(|r| r.1.len() + 32).sum();
            match out.last_mut() {
                Some(b) if size + n <= MAX_ROW_BYTES => (b.end, size) = (end, size + n),
                _ => {
                    out.push(start..end);
                    size = n;
                }
            }
        }
        out
    }

    /// Top-level object `top` (an index from [`Content::tops`]) with its subtree, as content of its own, as `taker` may
    /// have it ([`Content::kept_back`]): the items renumbered from 0, and only the blobs its rows reference. `None` if
    /// `top` is not a top-level item.
    pub fn subtree(&self, top: u32, taker: Option<MemberKey>) -> Option<Content> {
        self.items.get(top as usize)?.parent.is_none().then(|| self.subtree_of(top, taker)).flatten()
    }

    /// Copies into `out` the blobs that `it`'s rows reference, a file's chunks with its manifest. A part of a file that
    /// isn't in this content is counted there ([`Content::missing`]).
    fn blobs_into(&self, out: &mut Content, it: &Item) {
        for (c, bytes) in &it.rows {
            for n in content_desc(*c).map(|d| inline::named(d, bytes)).unwrap_or_default() {
                let Some(b) = self.blobs.get(&n.r.hash) else {
                    out.missing += usize::from(n.file);
                    continue;
                };
                out.blobs.insert(n.r.hash, b.clone());
                let file = n.file.then(|| Manifest::decode(b, crate::file::MAX_FILE)).flatten();
                for h in file.iter().flat_map(Manifest::chunks).map(|c| c.hash) {
                    match self.blobs.get(&h) {
                        Some(b) => drop(out.blobs.insert(h, b.clone())),
                        None => out.missing += 1,
                    }
                }
            }
        }
    }

    /// This content with every playing `Playback` at 0 and no step count: equal for two saves of a world where only time
    /// went on, so such a save is no change (3.2).
    pub fn at_rest(&self) -> Content {
        let mut c = self.clone();
        c.steps = 0;
        for (_, row) in c.items.iter_mut().flat_map(|it| &mut it.rows).filter(|r| r.0 == ids::PLAYBACK) {
            if let Ok(p) = bytemuck::try_pod_read_unaligned::<Playback>(row)
                && p.playing != 0
            {
                *row = bytemuck::bytes_of(&Playback { position: 0, ..p }).to_vec();
            }
        }
        c
    }

    /// Whether time goes on in it: a `Playback` is playing, or it has a step count.
    pub fn plays(&self) -> bool {
        if self.steps != 0 {
            return true;
        }
        let rows = self.items.iter().flat_map(|it| &it.rows).filter(|r| r.0 == ids::PLAYBACK);
        rows.filter_map(|r| bytemuck::try_pod_read_unaligned::<Playback>(&r.1).ok()).any(|p| p.playing != 0)
    }

    /// (The domain browsing services, phase 1b) Item `item`, top-level or not, with its subtree, as content of its own
    /// ([`Content::subtree`]'s rules): a nested item's transform is its [`Content::placement`], so it stands where it
    /// stood. What Take out and Add copy of one object inside a folder. `None` past the last item, or for a nested
    /// item whose placement leaves the range.
    pub fn subtree_of(&self, item: u32, taker: Option<MemberKey>) -> Option<Content> {
        let nested = self.items.get(item as usize)?.parent.is_some();
        let placed = if nested { Some(self.placement(item)?) } else { None };
        let mut out = Content::default();
        let inside = self.subtree_items(item);
        let (weighed, density) = self.weighed_from_above(item, &inside);
        for &i in &inside {
            let mut it = self.items[i as usize].clone();
            if weighed.contains(&i) {
                weigh(&mut it.rows, density);
            }
            // Its parent's place in the copy; the item itself has none there.
            it.parent = it.parent.and_then(|p| inside.binary_search(&p).ok()).map(|p| p as u32);
            if let Some(placed) = placed.filter(|_| i == item) {
                it.rows.retain(|r| r.0 != ComponentId::TRANSFORM);
                it.rows.push((ComponentId::TRANSFORM, bytemuck::bytes_of(&placed).to_vec()));
                it.rows.sort_by_key(|r| r.0);
            }
            self.blobs_into(&mut out, &it);
            out.items.push(it);
        }
        let mut index: BTreeMap<ObjectId, u32> =
            inside.iter().enumerate().map(|(k, &i)| (at_item(i), k as u32)).collect();
        for m in out.materials_outside(&index) {
            let Some(i) = item_at(m) else { continue };
            let Some(uses) = self.row_of(i, ids::MATERIAL).and_then(material_rows) else { continue };
            if let Some(owner) = self.protected_by(i).filter(|o| Some(*o) != taker) {
                let name = self.item_view(i).map(|v| v.name).unwrap_or_default();
                out.kept_back.push(KeptBack { name, owner });
                continue;
            }
            let mut it = self.items[i as usize].clone();
            it.rows.retain(|r| uses.contains(&r.0));
            self.blobs_into(&mut out, &it);
            index.insert(m, out.bring(it.rows));
        }
        out.point(&index);
        out.skipped_rows = self.scripts.rows.iter().filter(|r| inside.binary_search(&r.0).is_ok()).count();
        Some(out)
    }

    /// The owner of the nearest `Protection` on item `item` or above it.
    fn protected_by(&self, item: u32) -> Option<MemberKey> {
        let mut at = Some(item);
        while let Some(i) = at {
            if let Some(b) = self.row_of(i, ids::PROTECTION) {
                return bytemuck::try_pod_read_unaligned::<Protection>(b).ok().map(|p| p.owner);
            }
            at = self.items.get(i as usize)?.parent;
        }
        None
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
        let mut sections: Vec<(&str, Vec<u8>)> = Vec::new();
        if !self.scripts.is_empty() {
            sections.push((SCRIPTS, self.scripts.encode()));
        }
        if self.steps != 0 {
            sections.push((STEPS, self.steps.to_le_bytes().to_vec()));
        }
        if !self.ids.is_empty() {
            let ids = self.ids.iter().copied().chain(std::iter::repeat(ObjectId::NONE)).take(self.items.len());
            sections.push((IDS, ids.flat_map(|id| id.to_u128().to_le_bytes()).collect()));
        }
        if !self.piles.is_empty() {
            sections.push((PILES, piles::encode(&self.piles)));
        }
        let version = if sections.is_empty() { WITHOUT_SECTIONS } else { VERSION };
        w.extend_from_slice(&version.to_le_bytes());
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
        if version == VERSION {
            w.extend_from_slice(&(sections.len() as u64).to_le_bytes());
        }
        for (name, bytes) in &sections {
            for b in [name.as_bytes(), bytes] {
                w.extend_from_slice(&(b.len() as u64).to_le_bytes());
                w.extend_from_slice(b);
            }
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
        let version = r.u16().ok_or(M("version"))?;
        let table = match version {
            1 => None,
            WITHOUT_SECTIONS..=VERSION => {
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
        let mut used = BTreeSet::new();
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
        let past = |to| item_at(to).is_none_or(|i| i as usize >= items.len());
        for (c, row) in items.iter().flat_map(|it| &it.rows) {
            if content_desc(*c).is_some_and(|d| links(d, row).any(past)) {
                return Err(M("link"));
            }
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
        let mut c = Content { items, blobs, ..Content::default() };
        if version == VERSION {
            c.sections(&mut r)?;
        }
        if !r.0.is_empty() {
            return Err(M("trailing bytes"));
        }
        // An older save's objects become what they are now.
        Ok(crate::convert::convert(c))
    }
}

impl Content {
    /// Reads the sections after the rest of format 3. One this build doesn't know, or whose bytes it can't read, is
    /// another build's, since the whole's hash held: it is named and passed over.
    fn sections(&mut self, r: &mut Rd) -> Result<(), ContentError> {
        const M: ContentError = ContentError::Malformed("section");
        for _ in 0..r.count(MAX_SECTIONS).ok_or(M)? {
            let n = r.count(256).ok_or(M)?;
            let name = std::str::from_utf8(r.take(n).ok_or(M)?).map_err(|_| M)?;
            let n = r.count(usize::MAX).ok_or(M)?;
            let bytes = r.take(n).ok_or(M)?;
            let read = match name {
                SCRIPTS if self.scripts.is_empty() => {
                    let has = |b: &BlobRef| self.blobs.get(&b.hash).is_some_and(|x| x.len() as u64 == b.len);
                    Scripts::decode(bytes, self.items.len(), has).map(|(s, bad)| {
                        self.scripts = s;
                        self.unread.extend(bad.iter().map(|i| format!("{SCRIPTS}, number {}", i + 1)));
                    })
                }
                STEPS => bytes.try_into().ok().map(|b| self.steps = u64::from_le_bytes(b)),
                PILES => piles::decode(bytes).map(|all| {
                    let here = |n| (n < self.items.len() as u64).then_some(n);
                    self.piles = piles::apart(all).into_iter().filter(|p| p.renumbered(here).is_some()).collect();
                }),
                IDS => (bytes.len() == 16 * self.items.len()).then(|| {
                    let all = bytes.as_chunks::<16>().0.iter();
                    self.set_ids(all.map(|b| ObjectId::from_u128(u128::from_le_bytes(*b))).collect());
                }),
                _ => None,
            };
            if read.is_none() {
                self.unread.push(name.to_string());
            }
        }
        Ok(())
    }
}

/// Item `i` as a link in content holds it: its place plus one, so none is the empty link.
pub(crate) fn at_item(i: u32) -> ObjectId {
    ObjectId::from_u128(u128::from(i) + 1)
}

/// The item a link in content names; `None` for an id no item has.
pub(crate) fn item_at(id: ObjectId) -> Option<u32> {
    u32::try_from(id.to_u128().checked_sub(1)?).ok()
}

/// Whether `id` can be an object's of a world: as a link in a content or a saved home's file, no item's place and no number.
/// An object's id is a hash, so none is as small as those. Nor is it a player's hand or body ([`ObjectId::of_player`]): no file has any, and
/// no edit makes one.
pub(crate) fn is_real(id: ObjectId) -> bool {
    id.to_u128() > 1 << 64 && id != ObjectId::from_u128(u128::MAX) && id.of_player().is_none()
}

/// The rows a material is, whose `Material` row is `row`: that and the built-in shader's inputs, which stand for a
/// player's shader where it can't be drawn. (A player's shader's own inputs go with the scripts' rows.)
fn material_rows(row: &[u8]) -> Option<Vec<ComponentId>> {
    bytemuck::try_pod_read_unaligned::<Material>(row).ok()?;
    Some(vec![ids::MATERIAL, ids::STANDARD])
}

/// Calls `f` on each row content has a description of.
pub(crate) fn each_row(rows: &mut [(ComponentId, Vec<u8>)], mut f: impl FnMut(&pe_sim::ComponentDesc, &mut [u8])) {
    for (c, row) in rows {
        if let Some(desc) = content_desc(*c) {
            f(desc, row);
        }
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
    /// The kind of its [`crate::components::outline`], if it has one.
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
    /// Its [`crate::components::outline`], if it has one.
    pub shape: Option<(u32, [f32; 3])>,
    /// Whether it is a folder (its contents are stored, not played).
    pub folder: bool,
}

impl Content {
    /// Those of `inside`, item `top` and what is under it, whose colliders weigh what a body above `top` says, and that
    /// body's density: [`RigidBody::weighed_from_above`], of content.
    fn weighed_from_above(&self, top: u32, inside: &[u32]) -> (BTreeSet<u32>, f32) {
        let body = |i: u32| {
            let b: RigidBody = bytemuck::pod_read_unaligned(self.row_of(i, ids::RIGID_BODY)?);
            (b.active != 0).then_some(b.density)
        };
        let above = |i: u32| self.items[i as usize].parent;
        let over = std::iter::successors(above(top), |&i| above(i)).find_map(body);
        let Some(density) = over.filter(|_| body(top).is_none()) else { return (BTreeSet::new(), 0.0) };
        // Parents come first.
        let mut parts = BTreeSet::from([top]);
        for &i in inside.iter().filter(|&&i| i != top) {
            if above(i).is_some_and(|p| parts.contains(&p)) && body(i).is_none() {
                parts.insert(i);
            }
        }
        parts.retain(|&i| self.row_of(i, ids::COLLIDER).is_some());
        (parts, density)
    }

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
        fn row<T: bytemuck::AnyBitPattern>(b: Option<&[u8]>) -> Option<T> {
            bytemuck::try_pod_read_unaligned(b?).ok()
        }
        let drawn = row::<crate::components::Renderer>(self.row_of(item, ids::RENDERER));
        let solid = row::<crate::components::Collider>(self.row_of(item, ids::COLLIDER));
        let shape = crate::components::outline(drawn.as_ref(), solid.as_ref());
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

    /// Makes top-level item `top` with what is below it one thing, if it is several and at most [`ONE_THING_ACROSS`], as its
    /// scale is now: for an import. It gets a [`OneThing`], which whoever has it can take off again.
    pub fn make_one(&mut self, top: u32) -> Together {
        let mut s = SimStore::new(std::sync::Arc::new(crate::components::engine_registry()), 0);
        crate::components::register_folder(&mut s);
        let read = [
            ComponentId::TRANSFORM,
            ids::RIGID_BODY,
            ids::COLLIDER,
            ids::RENDERER,
            ids::ACTIVE,
            ids::FOLDER,
            ids::ONE_THING,
            ids::SEPARATE,
        ];
        let id = |i: u32| ObjectId::from_u128(u128::from(i) + 1);
        for (i, it) in (top..).zip(self.items.iter().skip(top as usize)) {
            if i > top && it.parent.is_none() {
                break;
            }
            if s.create(id(i)).is_err() || it.parent.is_some_and(|p| s.set_parent(id(i), Some(id(p)), None).is_err()) {
                continue;
            }
            for (c, row) in it.rows.iter().filter(|r| read.contains(&r.0)) {
                // A row the world would refuse isn't this one's business.
                let _ = s.insert_raw(*c, id(i), row);
            }
        }
        let (things, across) = crate::places::spread(&s, id(top));
        if things.iter().all(|t| *t == id(top)) {
            return Together::One;
        }
        if across > ONE_THING_ACROSS {
            return Together::Apart { things: things.len(), across };
        }
        let rows = &mut self.items[top as usize].rows;
        rows.retain(|r| r.0 != ids::ONE_THING);
        rows.push((ids::ONE_THING, bytemuck::bytes_of(&OneThing::default()).to_vec()));
        rows.sort_by_key(|r| r.0);
        Together::One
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

/// The cells in which something isn't as it was saved last ([`crate::WorldSnapshot::unsaved`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Unsaved {
    /// Where something changed, came into being or went.
    pub changed: BTreeSet<pe_core::coords::CellKey>,
    /// Those that something left for another one, and that one: the file still has it in the first.
    pub crossed: BTreeSet<pe_core::coords::CellKey>,
}

impl crate::WorldSnapshot {
    /// [`Content::from_world`] of the world this snapshot shows (a running session's save, off the simulation thread).
    pub fn content(&self, roots: &[ObjectId], origin: Pos, taker: Option<MemberKey>) -> Result<Content, ContentError> {
        Content::from_world(&self.world, roots, origin, taker)
    }

    /// [`Content::whole`] of the world this snapshot shows.
    pub fn whole_content(
        &self,
        roots: &[ObjectId],
        origin: Pos,
        taker: Option<MemberKey>,
    ) -> Result<Content, ContentError> {
        Content::whole(&self.world, roots, origin, taker)
    }

    /// (The domain browsing services, phase 1b) [`Content::object_from_world`] of the world this snapshot shows.
    pub fn object_content(&self, id: ObjectId, origin: Pos, taker: Option<MemberKey>) -> Result<Content, ContentError> {
        Content::object_from_world(&self.world, id, origin, taker)
    }

    /// (Q6) [`Content::shape_in_world`] of the world this snapshot shows: what a copy of `root` would hold, read
    /// without copying a blob.
    pub fn content_shape(&self, root: ObjectId) -> Result<Shape, ContentError> {
        Content::shape_in_world(&self.world, root)
    }

    /// The objects whose content rows, per-player settings or place in the tree differ between `then` and now, two states of one
    /// world: made, changed or gone. Players' bodies and hands aren't content, nor what is under them, so a player who
    /// only moves changes nothing here. It costs what was written between the two, not the home's size.
    pub fn content_changes(&self, then: &Self) -> BTreeSet<ObjectId> {
        let (new, old) = (self.world.store(), then.world.store());
        let skip = [ids::BODY_STATE];
        let mut out: BTreeSet<ObjectId> = new.changed_since(&old.keep_rows(&skip), &skip).into_iter().collect();
        if !std::sync::Arc::ptr_eq(&self.world.per_player, &then.world.per_player) {
            out.extend(self.world.per_player.modes.changed_objects(&then.world.per_player.modes));
        }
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

    /// The cells in which something isn't as it was in `then`, the state that was saved last. It costs what changed.
    pub fn unsaved(&self, then: &Self) -> Unsaved {
        let mut out = Unsaved::default();
        let changed = self.content_changes(then);
        if changed.is_empty() {
            return out;
        }
        let (now, was) = (self.world.places(), then.world.places());
        for x in changed {
            let (is, was) = (now.cell(x).or_else(|| self.world.went_from(x)), was.cell(x));
            let crossed = is.is_some() && was.is_some() && is != was;
            let to = if crossed { &mut out.crossed } else { &mut out.changed };
            to.extend(is.into_iter().chain(was));
        }
        out
    }

    /// [`World::content_roots`] of the world this snapshot shows.
    pub fn content_roots(&self, exclude: &[ObjectId]) -> Vec<ObjectId> {
        self.world.content_roots(exclude)
    }
}

impl World {
    /// What a copy of `x` that leaves the domain takes: `x`, then what is below it depth-first, children in their order. And
    /// whether more may stand loose on it elsewhere.
    ///
    /// With all of the domain here that is all below it. Of a part (3.5a) an object is taken only with all its own parts, and with
    /// the loose things on it that are here and have theirs. What a mere group holds may lie anywhere, so one that may have more
    /// is refused, as is a guess, which would be the truth where it goes. This is one machine's reading of what it has, not a verdict:
    /// others may read otherwise.
    fn taken_with(&self, x: ObjectId) -> Result<(Vec<ObjectId>, bool), ContentError> {
        let s = self.store();
        if !self.lacks_some() {
            return Ok((s.subtree(x), false));
        }
        // While a domain still arrives in portions there needn't be a map, and without one it would count as whole.
        let has_all_below = |x| self.brings_all_below(x) || !self.is_part() && self.children_whole(x);
        // Without cells there are no marks that say where more may hang.
        let group = self.along(x) == Brings::Nothing && !has_all_below(x);
        if !self.goes_by_cell() || group || self.is_alone(x) {
            return Err(ContentError::Part);
        }
        let (mut out, mut more, mut stack) = (Vec::new(), false, vec![x]);
        while let Some(at) = stack.pop() {
            self.has_it_right(at)?;
            more |= !has_all_below(at);
            out.push(at);
            let (whole, half): (Vec<_>, Vec<_>) = s.children(at).partition(|&c| !self.is_alone(c));
            more |= !half.is_empty();
            stack.extend(whole.into_iter().rev());
        }
        Ok((out, more))
    }

    /// Whether something of the domain may not be here: it has a range and isn't held whole, or is still arriving.
    fn lacks_some(&self) -> bool {
        self.is_part() || !self.here().is_all() && self.holds_all().is_none()
    }

    /// Whether `x` isn't here and nothing here shows that it is gone.
    fn isnt_here(&self, x: ObjectId) -> bool {
        match self.find(x) {
            Found::NotHere => true,
            Found::Never => self.is_part(),
            _ => false,
        }
    }

    /// Whether what this machine has of `x` is all there is to it by itself and the truth. One that is gone counts as that.
    fn has_it_right(&self, x: ObjectId) -> Result<(), ContentError> {
        if self.isnt_here(x) {
            Err(ContentError::Part)
        } else if self.open().things.contains_key(&x) {
            Err(ContentError::Guess)
        } else {
            Ok(())
        }
    }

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

/// Gives the collider among `rows` the density `d` for its own, if it has none.
fn weigh(rows: &mut Rows, d: f32) {
    for (_, row) in rows.iter_mut().filter(|r| r.0 == ids::COLLIDER) {
        if bytemuck::pod_read_unaligned::<Collider>(row).own_density == 0 {
            *row = Collider::weighing(row, d);
        }
    }
}

/// The rows of one object as content has them, in ascending component order, and how many a script's component has, which
/// content doesn't keep yet. What the runner keeps for a script ([`is_kept_for_it`]) is no loss and isn't counted. `top`:
/// it stands at the top, its place relative to that origin.
pub(crate) fn object_rows(world: &World, x: ObjectId, top: Option<Pos>) -> Result<(Rows, usize), ContentError> {
    let store = world.store();
    let (mut rows, mut skipped) = (Vec::new(), 0);
    for desc in store.registry().iter().filter(|d| ![ComponentId::NODE, ids::BODY_STATE, ids::MADE].contains(&d.id())) {
        let id = desc.id();
        let Some(row) = store.get_raw(id, x) else { continue };
        if id.0 >= ComponentId::FIRST_USER {
            skipped += usize::from(!is_kept_for_it(desc.name()));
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
    for b in inline::named(desc, row) {
        out.push((b.r, b.sim));
        if b.file
            && let Some(m) = get(&b.r).and_then(|x| Manifest::decode(x.as_ref(), crate::file::MAX_FILE))
        {
            out.extend(m.chunks().map(|c| (c, b.sim)));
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

pub(crate) fn empty() -> Transaction {
    Transaction {
        actor: Actor::Person,
        label: None,
        preconditions: Vec::new(),
        ops: Vec::new(),
        blobs: Vec::new(),
        inline: Vec::new(),
    }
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
    fn table(&mut self) -> Result<BTreeSet<ComponentId>, ContentError> {
        const M: ContentError = ContentError::Malformed("component table");
        let n = self.count(MAX_ROWS).ok_or(M)?;
        let mut t = BTreeSet::new();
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
    use pe_sim::Component as _;

    /// An import of several fixed parts is made one thing if it is at most 32 m along its longest side, at the scale it comes
    /// in with; a larger one stays as it is and says how many it is. One with one body at the top, and what moves freely,
    /// need nothing.
    #[test]
    fn an_import_that_is_not_too_large_is_made_one_thing() {
        use crate::components::{body_kind, shape_kind};
        let row = |c, b: &[u8]| (c, b.to_vec());
        let place = |x: f64| Transform::local([x, 0.0, 0.0]);
        let house = |scale: f32, walls: &[f64], kind: u32| {
            let top = Transform::IDENTITY.with_scale([scale; 3]);
            let mut items = vec![Item { parent: None, rows: vec![row(Transform::ID, bytemuck::bytes_of(&top))] }];
            for &x in walls {
                let body = RigidBody { kind, ..RigidBody::default() };
                let solid = Collider { kind: shape_kind::SPHERE, size: [1.0; 3], ..Collider::default() };
                let rows = vec![
                    row(Transform::ID, bytemuck::bytes_of(&place(x))),
                    row(Collider::ID, bytemuck::bytes_of(&solid)),
                    row(RigidBody::ID, bytemuck::bytes_of(&body)),
                ];
                items.push(Item { parent: Some(0), rows });
            }
            Content { items, ..Content::default() }
        };
        let marked = |c: &Content| c.items[0].rows.iter().any(|r| r.0 == OneThing::ID);
        let made = |mut c: Content| {
            let was = c.clone();
            let t = c.make_one(0);
            let mut again = c.clone();
            assert_eq!((again.make_one(0), &again), (t, &c), "and once more changes nothing");
            assert_eq!(marked(&c), c != was);
            (t, marked(&c))
        };
        let walls = [-10.0, 0.0, 19.0];
        assert_eq!(made(house(1.0, &walls, body_kind::STATIC)), (Together::One, true), "31 m");
        // The group itself is the fourth.
        let apart = Together::Apart { things: 4, across: 62.0 };
        assert_eq!(made(house(2.0, &walls, body_kind::STATIC)), (apart, false));
        assert_eq!(made(house(1.0, &walls, body_kind::DYNAMIC)), (Together::One, false), "free things in a group");
        // A floor in one piece is measured along its sides, not to its corners: 30 m; turned by an eighth, 42 m.
        let floor = |turned: f32| {
            let mut c = house(1.0, &[-10.0, 10.0], body_kind::STATIC);
            let (sin, cos) = (turned.to_radians() / 2.0).sin_cos();
            let at = Transform::IDENTITY.with_rot([0.0, sin, 0.0, cos]);
            let solid = Collider { kind: shape_kind::BOX, size: [15.0, 0.1, 15.0], ..Collider::default() };
            c.items[1].rows[0].1 = bytemuck::bytes_of(&at).to_vec();
            c.items[1].rows[1].1 = bytemuck::bytes_of(&solid).to_vec();
            made(c)
        };
        assert_eq!(floor(0.0), (Together::One, true));
        let (Together::Apart { things: 3, across }, false) = floor(45.0) else { panic!("a turned floor is larger") };
        assert!((42.0..43.0).contains(&across), "{across}");
        let mut single = house(2.0, &[], 0);
        single.items[0].rows.push(row(RigidBody::ID, bytemuck::bytes_of(&RigidBody::STATIC_DEFAULT)));
        for x in walls {
            single.items.push(Item { parent: Some(0), rows: vec![row(Transform::ID, bytemuck::bytes_of(&place(x)))] });
        }
        assert_eq!(made(single), (Together::One, false));
    }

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
            members: vec![(MemberKey([7; 32]), crate::perm::ADMIN | crate::perm::EDITOR)],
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
