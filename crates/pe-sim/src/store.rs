use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use pe_core::{Error, Frame, ObjectId};

use crate::column::{Column, RowVersion};
use crate::hierarchy::Node;
use crate::registry::{Component, ComponentDesc, ComponentId, Registry};
use crate::transform::{Maintenance, Transform};

/// The sim state of one world (design 16, 6.1): its frame, its objects and one sorted column per component.
/// Object ids are derived by their creators (world-model.md 2.1), never allocated here.
///
/// Everything here is rolled back, hashed and sync-checked. The registry is configuration: it is shared,
/// not snapshotted.
///
/// **Writes through [`SimStore::get_mut`] and [`SimStore::column_mut`] are not validated.** Inserts
/// are. Sim code must not write NaN (4.3 rule 6); [`SimStore::check_values`] finds any that got in, and
/// runs at check frames (4.3 rule 9).
#[derive(Clone, Debug)]
pub struct SimStore {
    pub(crate) registry: Arc<Registry>,
    pub(crate) frame: Frame,
    pub(crate) seed: u64,
    /// Live objects, sorted.
    pub(crate) objects: Arc<Vec<ObjectId>>,
    pub(crate) columns: BTreeMap<ComponentId, Column>,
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
    /// must be in its footprint), or `None` while off, the usual case. A write to the same value counts too. A hierarchy op rewrites its
    /// neighbours' links and pe-world stamps versions through [`SimStore::set_node_record`]; both come through here.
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
pub(crate) struct Recorder(Option<Arc<Mutex<BTreeSet<StoreRead>>>>);

impl Clone for Recorder {
    fn clone(&self) -> Recorder {
        Recorder(None)
    }
}

/// Per-object hashes, opaque to pe-sim (pe-world stores its leaf hashes here), and the objects whose rows changed
/// since they were stored. Every row write marks its object; a restore marks everything.
#[derive(Clone, Debug)]
pub(crate) struct HashCache {
    all_dirty: bool,
    dirty: Arc<BTreeSet<ObjectId>>,
    hashes: Arc<BTreeMap<ObjectId, [u8; 32]>>,
}

/// The stale marks a store keeps before it forgets those of gone objects, besides two for each object and stored hash
/// ([`SimStore::trim_stale`]).
const STALE_SPARE: usize = 1024;

impl Default for HashCache {
    fn default() -> Self {
        HashCache { all_dirty: true, dirty: Arc::default(), hashes: Arc::default() }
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
            objects: Arc::new(Vec::new()),
            columns: BTreeMap::new(),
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
    /// objects a hierarchy op relinked (the moved object, its old and new parent, its old and new neighbours) and
    /// objects whose record fields were set. Destroyed objects are left out. Stops the log; empty if it was off.
    pub fn take_node_log(&mut self) -> Vec<ObjectId> {
        let log = self.node_log.take().unwrap_or_default();
        log.into_iter().filter(|&id| self.objects.binary_search(&id).is_ok()).collect()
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
        self.reads = Recorder(on.then(|| Arc::new(Mutex::new(BTreeSet::new()))));
    }

    /// Whether a recorder is on.
    pub fn recording(&self) -> bool {
        self.reads.0.is_some()
    }

    /// A clone that shares this store's recorder (an apply's working copy, whose reads are the entry's).
    pub fn clone_recording(&self) -> SimStore {
        let mut c = self.clone();
        c.reads = Recorder(self.reads.0.clone());
        c
    }

    /// The records read since recording started, in order, leaving the set empty and recording on. Empty if off.
    pub fn take_reads(&self) -> BTreeSet<StoreRead> {
        self.reads.0.as_ref().map_or_else(BTreeSet::new, |r| std::mem::take(&mut *r.lock().expect("the read set")))
    }

    /// Runs `f` with what it reads left out of the read set: a copy of content that decides no verdict (a delete's
    /// tombstone, which keeps the rows as they are). Notes `f` makes are dropped; the set is as it was before.
    pub fn unrecorded<R>(&self, f: impl FnOnce() -> R) -> R {
        let Some(r) = &self.reads.0 else { return f() };
        let saved = std::mem::take(&mut *r.lock().expect("the read set"));
        let out = f();
        *r.lock().expect("the read set") = saved;
        out
    }

    /// Notes a read if recording: pe-world's own table entries (`StoreRead::Table`), or any other.
    #[inline]
    pub fn note(&self, read: StoreRead) {
        if let Some(r) = &self.reads.0 {
            r.lock().expect("the read set").insert(read);
        }
    }

    /// A copy that shares no buffer with this store or its snapshots (tools and benchmarks; a plain
    /// `clone` shares buffers copy-on-write, which is equivalent and cheaper).
    pub fn deep_clone(&self) -> SimStore {
        let mut c = self.clone();
        c.objects = Arc::new(self.objects.to_vec());
        for col in c.columns.values_mut() {
            col.ids = Arc::new(col.ids.to_vec());
            col.data = Arc::new(col.data.to_vec());
            col.versions = Arc::new(col.versions.to_vec());
        }
        c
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
    pub fn objects(&self) -> &[ObjectId] {
        &self.objects
    }

    pub fn exists(&self, id: ObjectId) -> bool {
        self.note(StoreRead::Exists(id));
        self.objects.binary_search(&id).is_ok()
    }

    /// Creates an object with a given id, as a root with no components but its [`Node`]. Ids are derived by the
    /// caller (world-model.md 2.1); an id already present is refused.
    pub fn create(&mut self, id: ObjectId) -> Result<(), Error> {
        if id.is_none() {
            return Err(Error::UnknownObject(id));
        }
        let at = match self.objects.binary_search(&id) {
            Ok(_) => return Err(Error::DuplicateObject(id)),
            Err(at) => at,
        };
        Arc::make_mut(&mut self.objects).insert(at, id);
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
        self.unlink(id);
        for &d in &doomed {
            self.touch(d);
        }
        let objects = Arc::make_mut(&mut self.objects);
        for &d in &doomed {
            if let Ok(i) = objects.binary_search(&d) {
                objects.remove(i);
            }
        }
        for col in self.columns.values_mut() {
            for &d in &doomed {
                if let Ok(i) = col.find(d) {
                    col.remove(i);
                }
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
        let size = row.len();
        let col = self.columns.entry(c).or_insert_with(|| Column::new(size));
        match col.find(id) {
            Ok(i) => col.row_mut(i).copy_from_slice(row),
            Err(i) => col.insert(i, id, row),
        }
    }

    /// Removes a row without checks.
    pub(crate) fn drop_row(&mut self, c: ComponentId, id: ObjectId) -> bool {
        let Some(col) = self.columns.get_mut(&c) else { return false };
        match col.find(id) {
            Ok(i) => {
                col.remove(i);
                self.touch(id);
                true
            }
            Err(_) => false,
        }
    }

    /// A row's edit version (world-model.md 7.3), or `None` if there is no such row.
    pub fn row_version(&self, c: ComponentId, id: ObjectId) -> Option<RowVersion> {
        self.note(StoreRead::Row(c, id));
        let col = self.columns.get(&c)?;
        col.find(id).ok().map(|i| col.version(i))
    }

    /// Sets a row's edit version. pe-world's call, after an edit wrote the row; trusted writes never move it.
    /// Returns whether the row exists.
    pub fn set_row_version(&mut self, c: ComponentId, id: ObjectId, v: RowVersion) -> bool {
        let Some(col) = self.columns.get_mut(&c) else { return false };
        let Ok(i) = col.find(id) else { return false };
        col.set_version(i, RowVersion { _pad: 0, ..v });
        self.touch(id);
        true
    }

    pub(crate) fn row(&self, c: ComponentId, id: ObjectId) -> Option<&[u8]> {
        self.note(StoreRead::Row(c, id));
        self.row_quiet(c, id)
    }

    /// [`row`](Self::row) without noting the read: for a lookup whose own read is noted otherwise.
    pub(crate) fn row_quiet(&self, c: ComponentId, id: ObjectId) -> Option<&[u8]> {
        let col = self.columns.get(&c)?;
        col.find(id).ok().map(|i| col.row(i))
    }

    pub(crate) fn row_mut(&mut self, c: ComponentId, id: ObjectId) -> Option<&mut [u8]> {
        self.columns.get(&c)?.find(id).ok()?;
        self.touch(id);
        let col = self.columns.get_mut(&c)?;
        let i = col.find(id).ok()?;
        Some(col.row_mut(i))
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

    /// Import (world-model.md 6.5): sets an object's whole state from a checked record, creating it if absent. Its
    /// `Node` row becomes `node` as given, links included, and its rows become exactly `rows`, each stored as given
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
        if let Err(at) = self.objects.binary_search(&id) {
            Arc::make_mut(&mut self.objects).insert(at, id);
        }
        let had: Vec<ComponentId> = self
            .columns
            .iter()
            .filter(|(c, col)| **c != ComponentId::NODE && col.find(id).is_ok())
            .map(|(c, _)| *c)
            .collect();
        for c in had {
            self.drop_row(c, id);
        }
        self.put_row(ComponentId::NODE, id, bytemuck::bytes_of(node));
        self.log_node(id);
        for &(c, row, v) in rows {
            self.put_row(c, id, row);
            self.set_row_version(c, id, v);
        }
        Ok(())
    }

    /// Import's removal of an absent leaf (world-model.md 6.5): the object and its rows go, with no hierarchy fixup
    /// (its neighbours' links come from their own records). Returns whether it existed.
    pub fn import_remove(&mut self, id: ObjectId) -> bool {
        let Ok(i) = self.objects.binary_search(&id) else { return false };
        self.touch(id);
        Arc::make_mut(&mut self.objects).remove(i);
        for col in self.columns.values_mut() {
            if let Ok(i) = col.find(id) {
                col.remove(i);
            }
        }
        true
    }

    /// An object's rows other than its `Node`, each with its version, in component id order: what
    /// [`SimStore::import_object`] takes. Empty for an unknown id. Linear in the columns.
    pub fn object_rows(&self, id: ObjectId) -> Vec<(ComponentId, &[u8], RowVersion)> {
        self.columns
            .iter()
            .filter(|(c, _)| **c != ComponentId::NODE)
            .filter_map(|(c, col)| col.find(id).ok().map(|i| (*c, col.row(i), col.version(i))))
            .collect()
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

    /// The ids and rows of a component, in id order.
    pub fn column<T: Component>(&self) -> (&[ObjectId], &[T]) {
        match self.columns.get(&T::ID) {
            Some(col) => (&col.ids, bytemuck::cast_slice(col.bytes())),
            None => (&[], &[]),
        }
    }

    /// The ids and packed rows of component `c`, in id order: row `i` is `bytes[i * size .. (i + 1) * size]`, with
    /// `size` from the registry's description. For components with no Rust type on the host (a script's, WS-logic
    /// N12). Empty for an unknown component or one with no rows. Read-only; writes go through `insert_raw`.
    pub fn column_raw(&self, c: ComponentId) -> (&[ObjectId], &[u8]) {
        match self.columns.get(&c) {
            Some(col) => (&col.ids, col.bytes()),
            None => (&[], &[]),
        }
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

    /// The ids and writable rows of a component, in id order (not validated). Copies the column first if a
    /// snapshot shares it.
    pub fn column_mut<T: Component>(&mut self) -> (&[ObjectId], &mut [T]) {
        assert!(T::ID != ComponentId::NODE, "Node is managed by the hierarchy API");
        // Any row may be written through the slice, so every object in the column is marked.
        if let Some(col) = self.columns.get(&T::ID) {
            let ids = Arc::clone(&col.ids);
            for &id in ids.iter() {
                self.touch(id);
            }
        }
        match self.columns.get_mut(&T::ID) {
            Some(col) => {
                let (ids, bytes) = col.all_mut();
                (ids, bytemuck::cast_slice_mut(bytes))
            }
            None => (&[], &mut []),
        }
    }

    // ---- cached object hashes (world-model.md 6.4) -----------------------------------------------

    /// Marks an object's cached hash stale.
    pub(crate) fn touch(&mut self, id: ObjectId) {
        if !self.hashes.all_dirty && !self.hashes.dirty.contains(&id) {
            Arc::make_mut(&mut self.hashes.dirty).insert(id);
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
        if dirty.len() > 2 * (self.objects.len() + hashes.len()) + STALE_SPARE {
            let objects = &self.objects;
            let keep = |id: &ObjectId| hashes.contains_key(id) || objects.binary_search(id).is_ok();
            *dirty = Arc::new(dirty.iter().copied().filter(keep).collect());
        }
    }

    /// Marks every cached hash stale (a restore, a fresh store).
    pub(crate) fn touch_all(&mut self) {
        self.hashes = HashCache::default();
    }

    /// The hash stored for `id` by [`SimStore::refresh_hashes`], if no write has touched the object since.
    pub fn cached_hash(&self, id: ObjectId) -> Option<[u8; 32]> {
        if self.hashes.all_dirty || self.hashes.dirty.contains(&id) {
            return None;
        }
        self.hashes.hashes.get(&id).copied()
    }

    /// The objects whose cached hash is stale, or `None` if every one is (some may no longer exist).
    pub fn stale_hashes(&self) -> Option<&BTreeSet<ObjectId>> {
        (!self.hashes.all_dirty).then_some(&*self.hashes.dirty)
    }

    /// Recomputes the hash of every stale object that exists with `f`, drops the hashes of objects that are gone,
    /// and clears the stale marks. Afterwards every live object has a cached hash. Returns what it refreshed, in id
    /// order: each stale object with its hash now, `None` if it is gone (every object, the first time).
    pub fn refresh_hashes(&mut self, f: impl Fn(&SimStore, ObjectId) -> [u8; 32]) -> Vec<(ObjectId, Option<[u8; 32]>)> {
        if self.hashes.all_dirty {
            let fresh: BTreeMap<ObjectId, [u8; 32]> = self.objects.iter().map(|&id| (id, f(self, id))).collect();
            let all = fresh.iter().map(|(&id, &h)| (id, Some(h))).collect();
            self.hashes = HashCache { all_dirty: false, dirty: Arc::default(), hashes: Arc::new(fresh) };
            return all;
        }
        if self.hashes.dirty.is_empty() {
            return Vec::new();
        }
        let stale = std::mem::take(&mut self.hashes.dirty);
        let fresh: Vec<(ObjectId, Option<[u8; 32]>)> =
            stale.iter().map(|&id| (id, self.exists(id).then(|| f(self, id)))).collect();
        let hashes = Arc::make_mut(&mut self.hashes.hashes);
        for &(id, h) in &fresh {
            match h {
                Some(h) => hashes.insert(id, h),
                None => hashes.remove(&id),
            };
        }
        fresh
    }

    pub fn iter<T: Component>(&self) -> impl Iterator<Item = (ObjectId, &T)> {
        let (ids, rows) = self.column::<T>();
        ids.iter().copied().zip(rows.iter())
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
            for (i, &id) in col.ids.iter().enumerate() {
                if let Some(field) = desc.invalid_field(col.row(i)) {
                    return Err(Error::InvalidValue { component: c.0, object: id, field: field.to_string() });
                }
            }
        }
        let flags = self.transform_frame_flags();
        for ((id, t), has_frame) in self.iter::<Transform>().zip(flags) {
            if let Err(field) = t.validate(has_frame) {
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
