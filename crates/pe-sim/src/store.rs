use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use pe_core::{Error, Frame, IdMap, ObjectId};

use crate::column::{Column, RowVersion};
use crate::hierarchy::Node;
use crate::order::Lists;
use crate::registry::{Component, ComponentDesc, ComponentId, Registry};
use crate::transform::{Maintenance, Transform};

/// The sim state of one world (design 16, 6.1): its frame and one sorted column per component. Every object has a [`Node`]
/// row, so that column is also the list of the objects.
/// Object ids are derived by their creators (world-model.md 2.1), never allocated here.
///
/// Everything here is rolled back, hashed and sync-checked. The registry is configuration: it is shared,
/// not snapshotted.
///
/// **Writes through [`SimStore::get_mut`] are not validated.** Inserts are. Sim code must not write NaN (4.3 rule 6); [`SimStore::check_values`] finds any that got in, and
/// runs at check frames (4.3 rule 9).
#[derive(Clone, Debug)]
pub struct SimStore {
    pub(crate) registry: Arc<Registry>,
    pub(crate) frame: Frame,
    pub(crate) seed: u64,
    pub(crate) columns: BTreeMap<ComponentId, Column>,
    /// The objects without a parent: a set that follows from the `Node` rows, kept so nobody looks for them among all.
    pub(crate) roots: IdMap<()>,
    /// Every object's children in their order: it follows from the `Node` rows too.
    pub(crate) lists: Lists,
    /// Each object's cached hash (world-model.md 6.4), kept beside the rows it describes so a copy or a restore of
    /// the store never pairs rows with another state's hashes.
    pub(crate) hashes: HashCache,
    /// What the last maintenance pass can save the next one ([`SimStore::maintain_transforms`]).
    pub(crate) maintenance: Maintenance,
    /// The records read while a recorder is on (pe-world's read sets for the single-pass merge): every row lookup
    /// and existence check, and the keyed table entries pe-world notes. Not state: no hash, save or restore sees it.
    /// A plain clone drops it; [`SimStore::clone_recording`] shares it. Off, the usual case, costs a branch per read.
    pub(crate) reads: Recorder,
    /// The objects whose `Node` row was written since [`SimStore::begin_node_log`] (L4 (b): a record an apply changed
    /// must be in its footprint), or `None` while off, the usual case. A write to the same value counts too. Hierarchy
    /// ops write the moved object's row and pe-world stamps versions through [`SimStore::set_node_record`]; both come
    /// through here.
    /// Not state: no hash, save or restore sees it. A clone carries it, so a work copy made while it is on keeps
    /// logging; pe-world turns it on on the work copy and takes it before the copy becomes the world.
    pub(crate) node_log: Option<BTreeSet<ObjectId>>,
}

/// One record a read consulted (the single-pass merge's read sets, divergence.md 9.3), in a fixed order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum StoreRead {
    /// Whether the object exists (a tombstone lookup follows from it).
    Exists(ObjectId),
    /// One row with its version; the `Node` row is the object's parent link and place.
    Row(ComponentId, ObjectId),
    /// The object's child list, walked (a subtree walk or a depth check: the children reached as descendants).
    Children(ObjectId),
    /// An entry of a world table that pe-world keeps beside the store, keyed by the object and, where the table has
    /// one, a 32-byte key (a member's): pe-world's table index, opaque here.
    Table(u8, ObjectId, [u8; 32]),
}

/// The read set's carrier: shared by the clones that [`SimStore::clone_recording`] makes, dropped by any other clone,
/// so a copy taken for a hash, a dry run or another world never writes into the set.
#[derive(Debug, Default)]
pub(crate) struct Recorder {
    /// Whether either is on: the one thing a read looks at.
    on: bool,
    reads: Option<Arc<Mutex<BTreeSet<StoreRead>>>>,
    missed: Option<Arc<Mutex<Missed>>>,
}

impl Missed {
    /// Whether nothing rests on what hangs below `id` ([`SimStore::note_aside`]).
    pub fn is_aside(&self, id: ObjectId) -> bool {
        self.aside.contains(&id)
    }
}

/// A read set that is put aside ([`SimStore::stop_reads`]).
pub struct HeldReads(Option<Arc<Mutex<BTreeSet<StoreRead>>>>);

impl Clone for Recorder {
    fn clone(&self) -> Recorder {
        Recorder::default()
    }
}

impl Recorder {
    fn new(reads: Option<Arc<Mutex<BTreeSet<StoreRead>>>>, missed: Option<Arc<Mutex<Missed>>>) -> Recorder {
        Recorder { on: reads.is_some() || missed.is_some(), reads, missed }
    }
}

/// What reads may have missed in a store that holds a part of a world ([`SimStore::note_missed`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Missed {
    /// Objects that were asked for, in whatever way, and aren't in the store.
    pub objects: BTreeSet<ObjectId>,
    /// Objects in the store whose children were asked for: there may be more of them than it has.
    pub lists: BTreeSet<ObjectId>,
    /// Objects in the store that were asked for: what the answer rests on.
    pub read: BTreeSet<ObjectId>,
    /// Removed objects with which others went whose marks aren't here.
    pub rest: BTreeSet<ObjectId>,
    /// New objects of whoever reads, which nobody has yet ([`SimStore::note_new`]).
    new: BTreeSet<ObjectId>,
    /// Objects whose lists don't count ([`SimStore::note_aside`]).
    aside: BTreeSet<ObjectId>,
    /// Those whose lists count all the same ([`SimStore::note_asked`]).
    asked: BTreeSet<ObjectId>,
}

/// Per-object hashes, opaque to pe-sim (pe-world stores its leaf hashes here), and the objects whose rows changed
/// since they were stored. Every row write marks its object; a restore marks everything.
#[derive(Clone, Debug)]
pub(crate) struct HashCache {
    all_dirty: bool,
    /// A set.
    dirty: IdMap<()>,
    hashes: IdMap<[u8; 32]>,
}

/// The stale marks a store keeps before it forgets those of gone objects, besides two for each object and stored hash
/// ([`SimStore::trim_stale`]).
const STALE_SPARE: usize = 1024;

impl Default for HashCache {
    fn default() -> Self {
        HashCache { all_dirty: true, dirty: IdMap::new(), hashes: IdMap::new() }
    }
}

impl SimStore {
    /// An empty world at frame 0. `seed` is the session seed that [`TickCtx::rng`](crate::TickCtx::rng)
    /// streams derive from.
    pub fn new(registry: Arc<Registry>, seed: u64) -> Self {
        SimStore {
            registry,
            frame: Frame::ZERO,
            seed,
            columns: BTreeMap::new(),
            roots: IdMap::new(),
            lists: Lists::default(),
            hashes: HashCache::default(),
            maintenance: Maintenance::default(),
            reads: Recorder::default(),
            node_log: None,
        }
    }

    /// Starts the node log ([`SimStore::take_node_log`]), empty.
    pub fn begin_node_log(&mut self) {
        self.node_log = Some(BTreeSet::new());
    }

    /// The objects whose `Node` row was written since [`SimStore::begin_node_log`], in id order: created objects,
    /// objects a hierarchy op moved (no other object's row changes with them) and
    /// objects whose record fields were set. Destroyed objects are left out. Stops the log; empty if it was off.
    pub fn take_node_log(&mut self) -> Vec<ObjectId> {
        let log = self.node_log.take().unwrap_or_default();
        log.into_iter().filter(|&id| self.live(id)).collect()
    }

    /// Notes a write of `id`'s `Node` row in the node log, if it is on.
    #[inline]
    pub(crate) fn log_node(&mut self, id: ObjectId) {
        if let Some(l) = &mut self.node_log {
            l.insert(id);
        }
    }

    /// Starts recording the records read (a fresh, empty set), or stops.
    pub fn record_reads(&mut self, on: bool) {
        self.reads = Recorder::new(on.then(Arc::default), self.reads.missed.take());
    }

    /// Starts noting what reads miss (from nothing), or stops. For a store with a part of a world: it is noted here, where every
    /// read of an object comes through, so that no caller can take what isn't here for what isn't there.
    pub fn note_missed(&mut self, on: bool) {
        self.reads = Recorder::new(self.reads.reads.take(), on.then(Arc::default));
    }

    /// What reads missed since [`SimStore::note_missed`], and no longer noted from here on.
    pub fn take_missed(&mut self) -> Missed {
        let missed = self.reads.missed.as_ref().map(|m| std::mem::take(&mut *m.lock().expect("what was missed")));
        self.note_missed(false);
        let mut missed = missed.unwrap_or_default();
        let Missed { lists, aside, asked, .. } = &mut missed;
        lists.retain(|x| !aside.contains(x));
        lists.extend(asked.iter());
        missed
    }

    /// `id` is about to be made by whoever reads: that it isn't in the store is no miss.
    pub fn note_new(&self, id: ObjectId) {
        if let Some(m) = &self.reads.missed {
            m.lock().expect("what was missed").new.insert(id);
        }
    }

    /// Something rests on all that hangs below `id`, though it looks at only what is here.
    pub fn note_list(&self, id: ObjectId) {
        if let Some(m) = &self.reads.missed {
            m.lock().expect("what was missed").lists.insert(id);
        }
    }

    /// [`Self::note_list`] for something that was asked for by name: it counts though `id` is put aside, before or after.
    pub fn note_asked(&self, id: ObjectId) {
        if let Some(m) = &self.reads.missed {
            m.lock().expect("what was missed").asked.insert(id);
        }
    }

    /// Nothing rests on the lists of these: whoever has one of their children has them above it, and does the same.
    pub fn note_aside(&self, ids: impl IntoIterator<Item = ObjectId>) {
        if let Some(m) = &self.reads.missed {
            m.lock().expect("what was missed").aside.extend(ids);
        }
    }

    /// Runs `f`, which goes by what everybody has who has the objects it looks at: the lists it reads count as none that were asked
    /// for. All else it reads or misses is noted.
    pub fn without_lists<R>(&self, f: impl FnOnce() -> R) -> R {
        let Some(m) = &self.reads.missed else { return f() };
        let lists = m.lock().expect("what was missed").lists.clone();
        let out = f();
        m.lock().expect("what was missed").lists = lists;
        out
    }

    /// Something rests on all that went with `id`, which is gone, and not all of that is here.
    pub fn note_rest(&self, id: ObjectId) {
        if let Some(m) = &self.reads.missed {
            m.lock().expect("what was missed").rest.insert(id);
        }
    }

    /// Whether the records read are recorded.
    pub fn recording(&self) -> bool {
        self.reads.reads.is_some()
    }

    /// Whether anything notes what is read or missed.
    pub fn noting(&self) -> bool {
        self.reads.on
    }

    /// A clone that shares this store's recorder (an apply's working copy, whose reads are the entry's).
    pub fn clone_recording(&self) -> SimStore {
        let mut c = self.clone();
        c.reads = Recorder::new(self.reads.reads.clone(), self.reads.missed.clone());
        c
    }

    /// The records read since recording started, in order, leaving the set empty and recording on. Empty if off.
    pub fn take_reads(&self) -> BTreeSet<StoreRead> {
        self.reads.reads.as_ref().map_or_else(BTreeSet::new, |r| std::mem::take(&mut *r.lock().expect("the read set")))
    }

    /// From here on what is read is left out of the read set, until [`SimStore::reads_again`] gets back what this gives. What is
    /// missed is noted as ever. For a change that no verdict rests on.
    pub fn stop_reads(&mut self) -> HeldReads {
        let mut held = std::mem::take(&mut self.reads);
        self.reads = Recorder::new(None, held.missed.take());
        HeldReads(held.reads)
    }

    pub fn reads_again(&mut self, held: HeldReads) {
        let missed = self.reads.missed.take();
        self.reads = Recorder::new(held.0, missed);
    }

    /// Runs `f` with what it reads left out of the read set: a copy of content that decides no verdict (a delete's
    /// tombstone, which keeps the rows as they are). Notes `f` makes are dropped; the set is as it was before.
    pub fn unrecorded<R>(&self, f: impl FnOnce() -> R) -> R {
        let Recorder { on: true, reads, missed } = &self.reads else { return f() };
        let reads_saved = reads.as_ref().map(|r| std::mem::take(&mut *r.lock().expect("the read set")));
        let missed_saved = missed.as_ref().map(|m| m.lock().expect("what was missed").clone());
        let out = f();
        if let (Some(r), Some(saved)) = (reads, reads_saved) {
            *r.lock().expect("the read set") = saved;
        }
        if let (Some(m), Some(saved)) = (missed, missed_saved) {
            *m.lock().expect("what was missed") = saved;
        }
        out
    }

    /// Notes a read if recording: pe-world's own table entries (`StoreRead::Table`), or any other.
    #[inline]
    pub fn note(&self, read: StoreRead) {
        if self.reads.on {
            self.note_it(read);
        }
    }

    #[cold]
    fn note_it(&self, read: StoreRead) {
        if let Some(r) = &self.reads.reads {
            r.lock().expect("the read set").insert(read);
        }
        if let Some(m) = &self.reads.missed {
            let (StoreRead::Exists(id) | StoreRead::Row(_, id) | StoreRead::Children(id) | StoreRead::Table(_, id, _)) =
                read;
            let mut m = m.lock().expect("what was missed");
            if !self.live(id) {
                if !id.is_none() && !m.new.contains(&id) {
                    m.objects.insert(id);
                }
            } else {
                m.read.insert(id);
                if matches!(read, StoreRead::Children(_)) {
                    m.lists.insert(id);
                }
            }
        }
    }

    pub fn registry(&self) -> &Arc<Registry> {
        &self.registry
    }

    /// Replaces the registry whole (world-model.md 6.6's import of a registry table). Refused, with nothing changed,
    /// if a component that has rows here would lose its description or change size.
    pub fn set_registry(&mut self, registry: Arc<Registry>) -> Result<(), Error> {
        for (id, col) in &self.columns {
            match registry.get(*id) {
                Some(d) if d.size() == col.size => {}
                _ if col.len() == 0 => {}
                _ => return Err(Error::SchemaMismatch { component: id.0 }),
            }
        }
        self.columns.retain(|id, col| col.len() > 0 || registry.get(*id).is_some());
        // An object's hash says how its components are described too.
        if self.columns.keys().any(|&c| registry.get(c) != self.registry.get(c)) {
            self.hashes = HashCache::default();
        }
        self.registry = registry;
        Ok(())
    }

    /// Registers a component in this live world (world-model.md 7.9: a script commit's `Register`), copy-on-write:
    /// the registry is part of the state, so a snapshot taken before keeps the old one and a restore of it drops the
    /// component again. The same description again is a no-op; another under the same id, or an id below
    /// [`ComponentId::FIRST_USER`], is an error, with nothing changed.
    pub fn register(&mut self, desc: ComponentDesc) -> Result<(), Error> {
        if self.registry.get(desc.id()) == Some(&desc) {
            return Ok(());
        }
        let mut r = (*self.registry).clone();
        r.register(desc)?;
        self.registry = Arc::new(r);
        Ok(())
    }

    /// As [`register`](Self::register), for an engine component under a reserved id: world logic's own components
    /// that only some worlds carry (pe-world's `Player`, registered by a preset with player bodies), so a world without
    /// them keeps the registry, and the root, it always had. For engine crates only.
    pub fn register_engine(&mut self, desc: ComponentDesc) -> Result<(), Error> {
        if self.registry.get(desc.id()) == Some(&desc) {
            return Ok(());
        }
        let mut r = (*self.registry).clone();
        r.register_engine(desc)?;
        self.registry = Arc::new(r);
        Ok(())
    }

    pub fn frame(&self) -> Frame {
        self.frame
    }

    /// Sets the frame counter. The schedule advances it; a state transfer or a scene load may set it.
    pub fn set_frame(&mut self, f: Frame) {
        self.frame = f;
    }

    pub fn seed(&self) -> u64 {
        self.seed
    }

    /// Sets the session seed: an import that takes a world's config (world-model.md 6.6) takes its seed too.
    pub fn set_seed(&mut self, seed: u64) {
        self.seed = seed;
    }

    // ---- objects ---------------------------------------------------------------------------------

    /// Live objects, in id order.
    pub fn objects(&self) -> impl ExactSizeIterator<Item = ObjectId> + Clone + '_ {
        self.rows(ComponentId::NODE).map(|(id, _)| id)
    }

    /// [`SimStore::exists`], without noting the read.
    fn live(&self, id: ObjectId) -> bool {
        self.columns.get(&ComponentId::NODE).is_some_and(|col| col.has(id))
    }

    pub fn exists(&self, id: ObjectId) -> bool {
        self.note(StoreRead::Exists(id));
        self.live(id)
    }

    /// Creates an object with a given id, as a root with no components but its [`Node`]. Ids are derived by the
    /// caller (world-model.md 2.1); an id already present is refused.
    pub fn create(&mut self, id: ObjectId) -> Result<(), Error> {
        if id.is_none() {
            return Err(Error::UnknownObject(id));
        }
        if self.live(id) {
            return Err(Error::DuplicateObject(id));
        }
        self.put_row(ComponentId::NODE, id, bytemuck::bytes_of(&Node::ROOT));
        self.log_node(id);
        Ok(())
    }

    /// Destroys an object and its whole subtree. Every component row of every destroyed object goes.
    pub fn destroy(&mut self, id: ObjectId) -> Result<(), Error> {
        if !self.exists(id) {
            return Err(Error::UnknownObject(id));
        }
        let doomed = self.subtree(id);
        for &d in &doomed {
            self.unlist(d);
            self.touch(d);
        }
        for col in self.columns.values_mut() {
            for &d in &doomed {
                col.remove(d);
            }
        }
        self.trim_stale();
        Ok(())
    }

    // ---- columns ---------------------------------------------------------------------------------

    fn desc(&self, c: ComponentId) -> Result<&ComponentDesc, Error> {
        self.registry.get(c).ok_or(Error::UnknownComponent(c.0))
    }

    /// Inserts or overwrites a row without checks (the caller has validated it).
    pub(crate) fn put_row(&mut self, c: ComponentId, id: ObjectId, row: &[u8]) {
        self.touch(id);
        if c == ComponentId::NODE {
            let n: Node = bytemuck::pod_read_unaligned(row);
            self.list(id, &n);
        }
        let size = row.len();
        self.columns.entry(c).or_insert_with(|| Column::new(size)).put(id, row);
    }

    /// `id`'s `Node` row, with no read noted.
    fn node_quiet(&self, id: ObjectId) -> Option<Node> {
        self.row_quiet(ComponentId::NODE, id).map(bytemuck::pod_read_unaligned)
    }

    /// `id`'s `Node` row is about to become `n`: it goes to its new place among the roots or its siblings.
    fn list(&mut self, id: ObjectId, n: &Node) {
        let old = self.node_quiet(id);
        if old.is_some_and(|o| (o.parent, o.place) == (n.parent, n.place)) {
            return;
        }
        if let Some(p) = old.and_then(|o| Some((o.parent.some()?, o.place))) {
            self.lists.remove(p.0, id, p.1);
        }
        match n.parent.some() {
            Some(p) => {
                self.lists.insert(p, id, n.place);
                self.roots.remove(&id);
            }
            None => drop(self.roots.insert(id, ())),
        }
    }

    /// `id` is about to go: it leaves the roots or its siblings.
    fn unlist(&mut self, id: ObjectId) {
        if let Some(n) = self.node_quiet(id) {
            match n.parent.some() {
                Some(p) => self.lists.remove(p, id, n.place),
                None => drop(self.roots.remove(&id)),
            }
        }
    }

    /// Removes a row without checks.
    pub(crate) fn drop_row(&mut self, c: ComponentId, id: ObjectId) -> bool {
        let had = self.columns.get_mut(&c).is_some_and(|col| col.remove(id));
        if had {
            self.touch(id);
        }
        had
    }

    /// A row's edit version (world-model.md 7.3), or `None` if there is no such row.
    pub fn row_version(&self, c: ComponentId, id: ObjectId) -> Option<RowVersion> {
        self.note(StoreRead::Row(c, id));
        self.columns.get(&c).filter(|col| col.has(id)).map(|col| col.version(id))
    }

    /// Sets a row's edit version. pe-world's call, after an edit wrote the row; trusted writes never move it.
    /// Returns whether the row exists.
    pub fn set_row_version(&mut self, c: ComponentId, id: ObjectId, v: RowVersion) -> bool {
        let Some(col) = self.columns.get_mut(&c).filter(|col| col.has(id)) else { return false };
        col.set_version(id, RowVersion { _pad: 0, ..v });
        self.touch(id);
        true
    }

    pub(crate) fn row(&self, c: ComponentId, id: ObjectId) -> Option<&[u8]> {
        self.note(StoreRead::Row(c, id));
        self.row_quiet(c, id)
    }

    /// [`row`](Self::row) without noting the read: for a lookup whose own read is noted otherwise.
    pub(crate) fn row_quiet(&self, c: ComponentId, id: ObjectId) -> Option<&[u8]> {
        self.columns.get(&c)?.get(id)
    }

    pub(crate) fn row_mut(&mut self, c: ComponentId, id: ObjectId) -> Option<&mut [u8]> {
        if !self.columns.get(&c)?.has(id) {
            return None;
        }
        self.touch(id);
        self.columns.get_mut(&c)?.get_mut(id)
    }

    /// Inserts or overwrites a component row given as raw little-endian bytes (logic modules, MCP, scene
    /// loading). Validated: the object exists, the size matches and the values are legal; a `Transform` is
    /// also checked against its limits (see [`crate::transform`]). A data edit: the row is stored as given,
    /// so the result does not depend on the order rows are inserted in. (Whole states travel as snapshots.)
    pub fn insert_raw(&mut self, c: ComponentId, id: ObjectId, row: &[u8]) -> Result<(), Error> {
        if c == ComponentId::NODE {
            return Err(Error::Reserved { component: c.0 });
        }
        let desc = self.desc(c)?;
        if row.len() != desc.size() {
            return Err(Error::WrongSize { component: c.0, expected: desc.size(), got: row.len() });
        }
        if let Some(field) = desc.invalid_field(row) {
            return Err(Error::InvalidValue { component: c.0, object: id, field: field.to_string() });
        }
        if !self.exists(id) {
            return Err(Error::UnknownObject(id));
        }
        if c == ComponentId::TRANSFORM {
            return self.insert_transform(id, bytemuck::pod_read_unaligned::<Transform>(row));
        }
        self.put_row(c, id, row);
        Ok(())
    }

    /// [`insert_raw`](Self::insert_raw) for many rows of one component. If their ids rise, those that replace a row go in
    /// in one pass, so what their ways through the table have in common is gone and copied once. The first error is
    /// `insert_raw`'s for that row; the rows before it may have been written.
    pub fn insert_rows(&mut self, c: ComponentId, rows: &[(ObjectId, &[u8])]) -> Result<(), Error> {
        let together =
            c != ComponentId::NODE && c != ComponentId::TRANSFORM && rows.windows(2).all(|w| w[0].0 < w[1].0);
        if !together || rows.len() < 2 || self.recording() || !self.columns.contains_key(&c) {
            return rows.iter().try_for_each(|&(id, row)| self.insert_raw(c, id, row));
        }
        let desc = self.desc(c)?;
        let mut there = self.columns[&c].rows.iter();
        let mut new = Vec::new();
        for &(id, row) in rows {
            if row.len() != desc.size() {
                return Err(Error::WrongSize { component: c.0, expected: desc.size(), got: row.len() });
            }
            if let Some(field) = desc.invalid_field(row) {
                return Err(Error::InvalidValue { component: c.0, object: id, field: field.to_string() });
            }
            // An object with a row exists.
            if there.seek(id).is_none() {
                if !self.exists(id) {
                    return Err(Error::UnknownObject(id));
                }
                new.push((id, row));
            }
        }
        let ids: Vec<ObjectId> = rows.iter().map(|r| r.0).collect();
        self.touch_rising(&ids);
        let col = self.columns.get_mut(&c).expect("looked at above");
        col.rows_mut(&ids, |k, row| row.copy_from_slice(rows[k].1));
        for (id, row) in new {
            self.put_row(c, id, row);
        }
        Ok(())
    }

    /// Import (world-model.md 6.5): sets an object's whole state from a checked record, creating it if absent. Its
    /// `Node` row becomes `node` as given, parent and place included, and its rows become exactly `rows`, each stored as given
    /// with its version; rows it had that `rows` lacks go. No hierarchy check: the caller imports a set of records
    /// that is consistent as a whole and checks the result against the agreed root. Refused, with nothing changed,
    /// for `ObjectId::NONE`, a `Node` row in `rows`, an unknown component, a wrong size or an invalid value.
    pub fn import_object(
        &mut self,
        id: ObjectId,
        node: &Node,
        rows: &[(ComponentId, &[u8], RowVersion)],
    ) -> Result<(), Error> {
        if id.is_none() {
            return Err(Error::UnknownObject(id));
        }
        for &(c, row, _) in rows {
            if c == ComponentId::NODE {
                return Err(Error::Reserved { component: c.0 });
            }
            let desc = self.desc(c)?;
            if row.len() != desc.size() {
                return Err(Error::WrongSize { component: c.0, expected: desc.size(), got: row.len() });
            }
            if let Some(field) = desc.invalid_field(row) {
                return Err(Error::InvalidValue { component: c.0, object: id, field: field.to_string() });
            }
        }
        // What isn't here has no rows.
        if self.live(id) {
            let had = self.columns.iter().filter(|(c, col)| **c != ComponentId::NODE && col.has(id));
            let had: Vec<ComponentId> = had.map(|(c, _)| *c).collect();
            for c in had {
                self.drop_row(c, id);
            }
        }
        debug_assert!(self.columns.iter().all(|(c, col)| *c == ComponentId::NODE || !col.has(id)));
        self.put_row(ComponentId::NODE, id, bytemuck::bytes_of(node));
        self.log_node(id);
        for &(c, row, v) in rows {
            self.put_row(c, id, row);
            self.set_row_version(c, id, v);
        }
        Ok(())
    }

    /// The objects with a row of `c` that come after `id`, in id order; after [`ObjectId::NONE`] it is all of them. Costs
    /// the depth to begin.
    pub fn ids_after(&self, c: ComponentId, id: ObjectId) -> impl Iterator<Item = ObjectId> + '_ {
        self.columns.get(&c).into_iter().flat_map(move |col| col.rows.iter_after(id)).map(|(id, _)| *id)
    }

    /// Whether what is kept beside the `Node` rows agrees with `id`'s: it is among the roots exactly if it has no parent, it
    /// stands in its parent's list where its row says, and the first root and the next one after it are some, as are the
    /// first child of its parent and the next one after it. If not, that is put right here, for this state and those that
    /// come of it. For a check that goes round during play: any `false` is a fault.
    pub fn check_links(&mut self, id: ObjectId) -> bool {
        let is_root = |s: &SimStore, id| s.node_quiet(id).is_some_and(|n| n.parent.is_none());
        let first = self.roots.keys().next().copied();
        let next = self.roots.iter_after(id).next().map(|(r, _)| *r);
        let mut right = true;
        for x in [Some(id), first, next].into_iter().flatten() {
            let root = is_root(self, x);
            if self.roots.contains_key(&x) != root {
                right = false;
                if root {
                    self.roots.insert(x, ());
                } else {
                    self.roots.remove(&x);
                }
            }
        }
        if let Some(n) = self.node_quiet(id)
            && let Some(p) = n.parent.some()
        {
            let stands = |(c, at)| self.node_quiet(c).is_some_and(|m| (m.parent, m.place) == (p, at));
            let near = self.lists.near(p, id, n.place).into_iter().flatten().all(stands);
            if !near || !self.lists.has(p, id, n.place) {
                right = false;
                // All of them, not only this one: a child that stands wrongly in it may be missing where it belongs.
                self.lists = self.lists_anew();
            }
        }
        right
    }

    /// [`SimStore::lists`] from the rows alone.
    fn lists_anew(&self) -> Lists {
        let col = self.columns.get(&ComponentId::NODE);
        let nodes =
            col.into_iter().flat_map(|c| c.rows.iter()).map(|(id, row)| (*id, bytemuck::pod_read_unaligned(row)));
        Lists::of(nodes.filter_map(|(id, n): (ObjectId, Node)| Some((id, n.parent.some()?, n.place))))
    }

    /// Puts `id`, which is no object, among the roots: a fault made on purpose, for tests of [`SimStore::check_links`].
    #[doc(hidden)]
    pub fn fault_a_root(&mut self, id: ObjectId) {
        self.roots.insert(id, ());
    }

    /// Import's removal of an absent leaf (world-model.md 6.5): the object and its rows go, and its
    /// children keep naming it (their own records say where they are). Returns whether it existed.
    pub fn import_remove(&mut self, id: ObjectId) -> bool {
        if !self.live(id) {
            return false;
        }
        self.unlist(id);
        self.touch(id);
        for col in self.columns.values_mut() {
            col.remove(id);
        }
        true
    }

    /// Each of `ids` becomes the object that `from` has, or goes if it has none: as [`SimStore::import_object`] and
    /// [`SimStore::import_remove`] one after another, but a component that few objects have costs only these. Both must be of the same
    /// registry, so every row of `from` is a valid one here.
    pub fn import_from(&mut self, from: &SimStore, ids: &[ObjectId]) {
        let (mut come, go): (Vec<ObjectId>, Vec<ObjectId>) = ids.iter().partition(|&&id| from.exists(id));
        for id in go {
            self.import_remove(id);
        }
        come.sort_unstable();
        come.dedup();
        for &id in come.iter().filter(|&&id| self.live(id)).collect::<Vec<_>>() {
            let had = self.columns.iter_mut().filter(|(c, _)| **c != ComponentId::NODE);
            had.for_each(|(_, col)| _ = col.remove(id));
        }
        for &id in &come {
            let node = from.row_quiet(ComponentId::NODE, id).expect("it exists");
            self.put_row(ComponentId::NODE, id, node);
            self.log_node(id);
        }
        for (&c, theirs) in from.columns.iter().filter(|(c, _)| **c != ComponentId::NODE) {
            let few = theirs.len() < come.len();
            let of: Vec<ObjectId> = match few {
                true => theirs.rows.keys().copied().filter(|x| come.binary_search(x).is_ok()).collect(),
                false => come.iter().copied().filter(|&x| theirs.has(x)).collect(),
            };
            if of.is_empty() {
                continue;
            }
            let col = self.columns.entry(c).or_insert_with(|| Column::new(theirs.size));
            for id in of {
                col.put(id, theirs.get(id).expect("it has the row"));
                // What is new in a column has none yet.
                let v = theirs.version(id);
                if v != RowVersion::NONE {
                    col.set_version(id, v);
                }
            }
        }
    }

    /// An object's rows other than its `Node`, each with its version, in component id order: what
    /// [`SimStore::import_object`] takes. Empty for an unknown id. Linear in the columns.
    pub fn object_rows(&self, id: ObjectId) -> Vec<(ComponentId, &[u8], RowVersion)> {
        self.columns
            .iter()
            .filter(|(c, _)| **c != ComponentId::NODE)
            .filter_map(|(c, col)| col.get(id).map(|row| (*c, row, col.version(id))))
            .collect()
    }

    /// Whether `id` has a row of any component that `which` holds for. Linear in the columns.
    pub fn has_row_of(&self, id: ObjectId, which: impl Fn(ComponentId) -> bool) -> bool {
        self.columns.keys().any(|&c| which(c) && self.row(c, id).is_some())
    }

    pub fn get_raw(&self, c: ComponentId, id: ObjectId) -> Option<&[u8]> {
        self.row(c, id)
    }

    /// Removes a component row. Returns whether there was one.
    pub fn remove_raw(&mut self, c: ComponentId, id: ObjectId) -> Result<bool, Error> {
        if c == ComponentId::NODE {
            return Err(Error::Reserved { component: c.0 });
        }
        self.desc(c)?;
        if c == ComponentId::TRANSFORM {
            return self.remove_transform(id);
        }
        Ok(self.drop_row(c, id))
    }

    /// Inserts or overwrites a typed component (validated, like [`SimStore::insert_raw`]).
    pub fn insert<T: Component>(&mut self, id: ObjectId, value: T) -> Result<(), Error> {
        self.insert_raw(T::ID, id, bytemuck::bytes_of(&value))
    }

    pub fn get<T: Component>(&self, id: ObjectId) -> Option<&T> {
        self.row(T::ID, id).map(bytemuck::from_bytes)
    }

    /// Writable access, not validated (see the type docs). The hierarchy's [`Node`] is not writable.
    pub fn get_mut<T: Component>(&mut self, id: ObjectId) -> Option<&mut T> {
        assert!(T::ID != ComponentId::NODE, "Node is managed by the hierarchy API");
        self.row_mut(T::ID, id).map(bytemuck::from_bytes_mut)
    }

    pub fn remove<T: Component>(&mut self, id: ObjectId) -> Result<bool, Error> {
        self.remove_raw(T::ID, id)
    }

    pub fn has<T: Component>(&self, id: ObjectId) -> bool {
        self.row(T::ID, id).is_some()
    }

    /// A component column's generations, `(members, rows)`: `members` changes whenever a row is added or removed,
    /// and `rows` whenever a row may have been written, added or removed (edit versions aside). Equal values, from
    /// any two states of any stores in this process, mean the same ids (members) or the same ids and rows (rows): each
    /// change takes a value never handed out before, and a copy or a restore keeps the values of the state it copies.
    /// `(0, 0)` for a component with no column (no rows). For callers that cache what they derive from a few
    /// components (pe-replica's stale-body pass, E4); never hashed or sent.
    pub fn column_gens(&self, c: ComponentId) -> (u64, u64) {
        self.columns.get(&c).map_or((0, 0), |col| (col.members_gen, col.rows_gen))
    }

    // ---- cached object hashes (world-model.md 6.4) -----------------------------------------------

    /// Marks an object's cached hash stale.
    pub(crate) fn touch(&mut self, id: ObjectId) {
        if !self.hashes.all_dirty && !self.hashes.dirty.contains_key(&id) {
            self.hashes.dirty.insert(id, ());
        }
    }

    /// [`SimStore::touch`] for each of `ids`, which rise.
    pub(crate) fn touch_rising(&mut self, ids: &[ObjectId]) {
        if self.hashes.all_dirty {
            return;
        }
        let mut dirty = self.hashes.dirty.iter();
        let new: Vec<ObjectId> = ids.iter().copied().filter(|&id| dirty.seek(id).is_none()).collect();
        for id in new {
            self.hashes.dirty.insert(id, ());
        }
    }

    /// Forgets the stale marks of objects that are gone and have no stored hash, once there are more marks than live
    /// objects and stored hashes can account for. Between two refreshes, which may be hours apart where another thread
    /// takes the roots, a world that keeps making and destroying objects would otherwise keep a mark for each.
    ///
    /// Not at each destroy: [`refresh_hashes`](Self::refresh_hashes) lists the gone, and pe-replica's root log needs those
    /// that a state saved since the last refresh still holds. It refreshes at each cut, far below this bound.
    fn trim_stale(&mut self) {
        let HashCache { dirty, hashes, .. } = &mut self.hashes;
        let nodes = self.columns.get(&ComponentId::NODE);
        if dirty.len() > 2 * (nodes.map_or(0, Column::len) + hashes.len()) + STALE_SPARE {
            let keep = |id: &ObjectId| hashes.contains_key(id) || nodes.is_some_and(|col| col.has(*id));
            *dirty = dirty.keys().copied().filter(keep).map(|id| (id, ())).collect();
        }
    }

    /// Marks every cached hash stale (a restore, a fresh store).
    pub(crate) fn touch_all(&mut self) {
        self.hashes = HashCache::default();
    }

    /// Makes the rows of `c` those of `from`, versions included, sharing them, whatever they were: for a caller that then
    /// writes the ones that differ. Every cached hash is stale afterwards, as nobody looked which rows changed.
    pub fn share_column(&mut self, from: &SimStore, c: ComponentId) {
        assert!(c != ComponentId::NODE, "Node is managed by the hierarchy API");
        match from.columns.get(&c) {
            Some(col) => self.columns.insert(c, col.clone()),
            None => self.columns.remove(&c),
        };
        self.touch_all();
    }

    /// The hash stored for `id` by [`SimStore::refresh_hashes`], if no write has touched the object since.
    pub fn cached_hash(&self, id: ObjectId) -> Option<[u8; 32]> {
        if self.hashes.all_dirty || self.hashes.dirty.contains_key(&id) {
            return None;
        }
        self.hashes.hashes.get(&id).copied()
    }

    /// The objects whose cached hash is stale, or `None` if every one is (some may no longer exist).
    pub fn stale_hashes(&self) -> Option<&IdMap<()>> {
        (!self.hashes.all_dirty).then_some(&self.hashes.dirty)
    }

    /// Recomputes the hash of every stale object that exists with `f`, drops the hashes of objects that are gone,
    /// and clears the stale marks. Afterwards every live object has a cached hash. Returns what it refreshed, in id
    /// order: each stale object with its hash now, `None` if it is gone (every object, the first time).
    pub fn refresh_hashes(&mut self, f: impl Fn(&SimStore, ObjectId) -> [u8; 32]) -> Vec<(ObjectId, Option<[u8; 32]>)> {
        if self.hashes.all_dirty {
            let fresh: Vec<(ObjectId, [u8; 32])> = self.objects().map(|id| (id, f(self, id))).collect();
            let all = fresh.iter().map(|&(id, h)| (id, Some(h))).collect();
            self.hashes = HashCache { all_dirty: false, dirty: IdMap::new(), hashes: fresh.into_iter().collect() };
            return all;
        }
        if self.hashes.dirty.is_empty() {
            return Vec::new();
        }
        let stale: Vec<ObjectId> = std::mem::take(&mut self.hashes.dirty).keys().copied().collect();
        let fresh: Vec<(ObjectId, Option<[u8; 32]>)> =
            stale.iter().map(|&id| (id, self.exists(id).then(|| f(self, id)))).collect();
        // Those that had a hash in one pass, then the new ones and the gone.
        let mut done = vec![false; fresh.len()];
        self.hashes.hashes.leaves_mut(&stale, |k, leaf, i| {
            if let Some(h) = fresh[k].1 {
                (leaf[i].1, done[k]) = (h, true);
            }
        });
        for (&(id, h), _) in fresh.iter().zip(done).filter(|(_, done)| !done) {
            match h {
                Some(h) => self.hashes.hashes.insert(id, h),
                None => self.hashes.hashes.remove(&id),
            };
        }
        fresh
    }

    /// The rows of a component, in id order.
    pub fn iter<T: Component>(&self) -> impl Iterator<Item = (ObjectId, &T)> {
        self.rows(T::ID).map(|(id, row)| (id, bytemuck::from_bytes(row)))
    }

    /// The object of the `n`th row in a component's column, in id order from 0. It doesn't go over the others.
    pub fn nth_id(&self, c: ComponentId, n: usize) -> Option<ObjectId> {
        self.columns.get(&c)?.rows.nth(n).map(|(id, _)| *id)
    }

    /// Rows in a component's column.
    pub fn count(&self, c: ComponentId) -> usize {
        self.columns.get(&c).map_or(0, Column::len)
    }

    /// Checks every row of every column for NaN, infinities and bad bools, and every `Transform` against its
    /// limits (4.3 rules 6 and 9). Returns the first offender in (component, object) order.
    pub fn check_values(&self) -> Result<(), Error> {
        for (&c, col) in &self.columns {
            let desc = self.desc(c)?;
            for (&id, row) in &col.rows {
                if let Some(field) = desc.invalid_field(row) {
                    return Err(Error::InvalidValue { component: c.0, object: id, field: field.to_string() });
                }
            }
        }
        let framed = self.framed();
        for (id, t) in self.iter::<Transform>() {
            if let Err(field) = t.validate(framed.binary_search(&id).is_ok()) {
                return Err(Error::InvalidValue {
                    component: ComponentId::TRANSFORM.0,
                    object: id,
                    field: field.to_string(),
                });
            }
        }
        Ok(())
    }

    /// [`SimStore::check_values`], then [`SimStore::state_hash`]. Sync checks use this (review P21-5): a NaN
    /// is a deterministic error on every peer, never a hash of platform-specific NaN bits.
    pub fn checked_state_hash(&self) -> Result<u64, Error> {
        self.check_values()?;
        Ok(self.state_hash())
    }
}
