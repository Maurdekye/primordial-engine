//! A mock S2 v1.2 replica and a small in-process network for pe-diverge's tests.
//!
//! The mock's state is objects, tables and one physics blob under a real S2 v1 tree: a world root over the tables root
//! and one domain, whose objects sit in a path-compressed nibble trie, every node hashed with `Node::hash`. Leaf,
//! table and physics hashes are cached, as a real replica caches them. Every object's record holds everything a step
//! reads (a counter and a wake frame). A sleeping object keeps its record and cached hash until it wakes, so a damaged
//! record with a stale cache stays invisible to roots until something rehashes it. Bound bodies need the physics
//! image to be imported. Every frame is kept, so an imported record can be checked against an honest peer afterwards.
//!
//! Like pe-replica: only `finalize` moves `Cv` and the floor; `replay_to` verifies `Cv`, replays and re-simulates to
//! the present without moving either; `import_at_cut` checks every record's proof against the target root before
//! changing anything, imports from empty when it holds no root of its own at the cut, and never rehashes anything else.
//! Replays and imports can be made to answer `Pending` for some frames, and a trim at or above the floor makes roots
//! from a frame on `Damaged`.

#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use pe_diverge::msg::Msg;
use pe_diverge::{Action, Config, Diverge};
use pe_seams::{
    Advance, Cut, CutImport, CutRef, DivergeEvent, DomainId, EntryRef, EntrySource, FinalCut, Finalized, Frame,
    FrameClock, FrameView, GroupSel, Hash, HostTime, ImportError, LeafKey, LineId, MemberKey, Mismatch, Nibbles, Node,
    ObjectId, Outcome, PhysicsImage, Pos, Record, Replica, RigTransform, RootError, SelfTest, Signature, SignedEntry,
    Tree, TreePath, ViewCounters,
};

pub const NS_PER_FRAME: i64 = 16_666_667;
pub const DOMAIN: DomainId = DomainId(0);
/// The world's config bytes, and their hash as the world node names it (S2 v1.3: `H("pe.config", bytes)`).
const CONFIG_BYTES: &[u8] = b"mock config";
fn config_hash() -> Hash {
    let mut h = pe_seams::Hasher::new("pe.config");
    h.write(CONFIG_BYTES);
    h.finish()
}

/// Spread small object numbers over the whole id space, so the trie branches near its top (an odd multiplier is a
/// bijection on u128).
pub fn spread(n: u128) -> u128 {
    n.wrapping_mul(0x9e37_79b9_7f4a_7c15_f39c_c060_5ced_c835)
}
pub fn oid(n: u128) -> ObjectId {
    ObjectId::from_u128(spread(n))
}
pub fn obj(n: u128) -> LeafKey {
    LeafKey::Object(oid(n))
}

fn obj_hash(id: u128, b: &[u8]) -> Hash {
    let mut v = id.to_le_bytes().to_vec();
    v.extend_from_slice(b);
    Hash::of("mock.obj", &v)
}
fn table_hash(t: u8, b: &[u8]) -> Hash {
    let mut v = vec![t];
    v.extend_from_slice(b);
    Hash::of("mock.table", &v)
}
fn phys_hash(b: &[u8]) -> Hash {
    Hash::of("mock.phys", b)
}

fn nib(id: u128, i: usize) -> u8 {
    ((id >> (124 - 4 * i)) & 0xf) as u8
}

/// The ids range a nibble prefix covers.
fn range(prefix: &[u8]) -> (u128, u128) {
    let mut lo = 0u128;
    for (i, n) in prefix.iter().enumerate() {
        lo |= u128::from(*n) << (124 - 4 * i);
    }
    let rest = 128 - 4 * prefix.len() as u32;
    let mask = if rest == 128 { u128::MAX } else { (1u128 << rest) - 1 };
    (lo, lo | mask)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cell {
    pub bytes: Vec<u8>,
    pub cache: Hash,
}

impl Cell {
    fn obj(id: u128, bytes: Vec<u8>) -> Cell {
        Cell { cache: obj_hash(id, &bytes), bytes }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct St {
    pub frame: u64,
    pub objs: BTreeMap<u128, Cell>,
    pub tables: BTreeMap<u8, Cell>,
    pub phys: Cell,
}

fn val(b: &[u8]) -> u64 {
    u64::from_le_bytes(b[..8].try_into().unwrap())
}
fn wake(b: &[u8]) -> u64 {
    u64::from_le_bytes(b[8..16].try_into().unwrap())
}
fn rec(v: u64, w: u64) -> Vec<u8> {
    let mut b = v.to_le_bytes().to_vec();
    b.extend_from_slice(&w.to_le_bytes());
    b
}

impl St {
    fn new(n: u128, sleepers: &[(u128, u64)]) -> St {
        let objs = (1..=n)
            .map(|k| {
                let w = sleepers.iter().find(|s| s.0 == k).map(|s| s.1).unwrap_or(0);
                (spread(k), Cell::obj(spread(k), rec(0, w)))
            })
            .collect();
        let tables = [(0u8, b"settings: v1".to_vec()), (1u8, b"admins: a b".to_vec())]
            .into_iter()
            .map(|(t, b)| (t, Cell { cache: table_hash(t, &b), bytes: b }))
            .collect();
        let p = 0u64.to_le_bytes().to_vec();
        St { frame: 0, objs, tables, phys: Cell { cache: phys_hash(&p), bytes: p } }
    }

    /// No objects, no tables, no physics: what an import from empty starts from.
    fn empty(frame: u64) -> St {
        St {
            frame,
            objs: BTreeMap::new(),
            tables: BTreeMap::new(),
            phys: Cell { bytes: Vec::new(), cache: Hash::ZERO },
        }
    }

    fn ids_under(&self, prefix: &[u8]) -> Vec<u128> {
        let (lo, hi) = range(prefix);
        self.objs.range(lo..=hi).map(|(id, _)| *id).collect()
    }

    /// The objects-trie node covering `prefix`.
    fn obj_node(&self, prefix: &[u8]) -> Node {
        let ids = self.ids_under(prefix);
        match ids.as_slice() {
            [] => Node::Empty,
            [id] => Node::Leaf { id: ObjectId::from_u128(*id), object_hash: self.objs[id].cache },
            [first, .., last] => {
                let lcp = (0..32).take_while(|&i| nib(*first, i) == nib(*last, i)).count();
                let p: Vec<u8> = (0..lcp).map(|i| nib(*first, i)).collect();
                let mut children = Vec::new();
                for n in 0..16u8 {
                    let mut c = p.clone();
                    c.push(n);
                    let node = self.obj_node(&c);
                    if node != Node::Empty {
                        children.push((n, node.hash().unwrap()));
                    }
                }
                Node::Inner { prefix: Nibbles::new(p).unwrap(), children }
            }
        }
    }
    fn tables_node(&self) -> Node {
        Node::Tables(self.tables.values().map(|c| c.cache).collect())
    }
    fn domain_node(&self) -> Node {
        Node::Domain { domain: DOMAIN, objects: self.obj_node(&[]).hash().unwrap(), physics: self.phys.cache }
    }
    fn world_node(&self) -> Node {
        Node::World {
            frame: Frame(self.frame),
            config: config_hash(),
            tables: self.tables_node().hash().unwrap(),
            domains: vec![(DOMAIN, self.domain_node().hash().unwrap())],
        }
    }
    pub fn root(&self) -> Hash {
        self.world_node().hash().unwrap()
    }
    fn node(&self, path: &TreePath) -> Option<Node> {
        match path {
            TreePath::World => Some(self.world_node()),
            TreePath::Tables => Some(self.tables_node()),
            TreePath::Domain(d) if *d == DOMAIN => Some(self.domain_node()),
            TreePath::Objects { domain, prefix } if *domain == DOMAIN => Some(self.obj_node(prefix.as_slice())),
            _ => None,
        }
    }
    fn export(&self, keys: &[LeafKey]) -> Vec<Record> {
        // The nodes on the proofs' paths are built once per call: a whole-state export of a large world would
        // otherwise rebuild the trie for every record.
        let (world, domain, tables) = (self.world_node(), self.domain_node(), self.tables_node());
        let mut memo: BTreeMap<Vec<u8>, Node> = BTreeMap::new();
        keys.iter()
            .filter_map(|k| match k {
                LeafKey::Object(o) => {
                    let id = o.to_u128();
                    let c = self.objs.get(&id)?;
                    let mut proof = vec![world.clone(), domain.clone()];
                    let mut p = Vec::new();
                    while let Node::Inner { prefix, children } =
                        memo.entry(p.clone()).or_insert_with(|| self.obj_node(&p)).clone()
                    {
                        let depth = prefix.len();
                        p = prefix.as_slice().to_vec();
                        p.push(nib(id, depth));
                        proof.push(Node::Inner { prefix, children });
                    }
                    Some(Record { key: *k, bytes: Bytes::from(c.bytes.clone()), proof })
                }
                LeafKey::Table(t) => {
                    let c = self.tables.get(t)?;
                    Some(Record {
                        key: *k,
                        bytes: Bytes::from(c.bytes.clone()),
                        proof: vec![world.clone(), tables.clone()],
                    })
                }
                LeafKey::Config => {
                    Some(Record { key: *k, bytes: Bytes::from_static(CONFIG_BYTES), proof: vec![world.clone()] })
                }
                LeafKey::Physics(_) => None,
            })
            .collect()
    }
    /// The full rehash: the first cached hash that disagrees with its record.
    fn mismatch(&self) -> Option<Mismatch> {
        for (id, c) in &self.objs {
            let fresh = obj_hash(*id, &c.bytes);
            if fresh != c.cache {
                let prefix = Nibbles::of_id(ObjectId::from_u128(*id));
                return Some(Mismatch {
                    path: TreePath::Objects { domain: DOMAIN, prefix },
                    cached: c.cache,
                    computed: fresh,
                });
            }
        }
        for (t, c) in &self.tables {
            let fresh = table_hash(*t, &c.bytes);
            if fresh != c.cache {
                return Some(Mismatch { path: TreePath::Tables, cached: c.cache, computed: fresh });
            }
        }
        let fresh = phys_hash(&self.phys.bytes);
        (fresh != self.phys.cache).then_some(Mismatch {
            path: TreePath::Domain(DOMAIN),
            cached: self.phys.cache,
            computed: fresh,
        })
    }
}

pub struct MockTree {
    st: St,
    named: BTreeSet<u128>,
    sizes: BTreeMap<u128, usize>,
    have: BTreeMap<Hash, Bytes>,
}

/// A named object's blob: its name ([`name_of`]), or one of the length `sizes` gives it, as a mesh would be.
pub fn blob_for(sizes: &BTreeMap<u128, usize>, id: u128) -> Bytes {
    match sizes.get(&id) {
        None => name_of(id),
        Some(len) => {
            let seed = id.to_le_bytes();
            Bytes::from((0..*len).map(|i| seed[i % 16] ^ (i / 16) as u8).collect::<Vec<u8>>())
        }
    }
}

/// The inline-class simulation blob a named object's row references (world-model.md 3.4): a name, under 256 bytes.
/// Padded to 200 bytes, so a reply's names weigh against its budget.
pub fn name_of(id: u128) -> Bytes {
    Bytes::from(format!("ball {id:<195}").into_bytes())
}

impl Tree for MockTree {
    fn root(&self) -> Hash {
        self.st.root()
    }
    fn frame(&self) -> Frame {
        Frame(self.st.frame)
    }
    fn node(&self, path: &TreePath) -> Option<Node> {
        self.st.node(path)
    }
    fn export(&self, keys: &[LeafKey]) -> Vec<Record> {
        self.st.export(keys)
    }
    /// As pe-world's: the blobs these objects' rows reference, as far as this machine has them, in order of hash.
    fn export_blobs(&self, keys: &[LeafKey]) -> Vec<Bytes> {
        let mut out = BTreeMap::new();
        for k in keys {
            if let LeafKey::Object(o) = k
                && self.named.contains(&o.to_u128())
                && self.st.objs.contains_key(&o.to_u128())
            {
                let h = Hash::plain(&blob_for(&self.sizes, o.to_u128()));
                if let Some(b) = self.have.get(&h) {
                    out.insert(h, b.clone());
                }
            }
        }
        out.into_values().collect()
    }
    fn object_hashes(&self, ids: &[ObjectId]) -> Vec<(ObjectId, Option<Hash>)> {
        ids.iter().map(|id| (*id, self.st.objs.get(&id.to_u128()).map(|c| c.cache))).collect()
    }
    fn verify(&self) -> Result<(), Mismatch> {
        match self.st.mismatch() {
            Some(m) => Err(m),
            None => Ok(()),
        }
    }
}

/// Whether a record's proof leads from `root` down to its bytes, every node checked by `Node::hash` against the hash
/// its parent names.
fn proves(r: &Record, root: &Hash) -> bool {
    let Some(Node::World { tables, domains, .. }) = r.proof.first() else { return false };
    if r.proof[0].hash() != Some(*root) {
        return false;
    }
    match r.key {
        LeafKey::Table(t) => match r.proof.get(1) {
            Some(n @ Node::Tables(hs)) if r.proof.len() == 2 && n.hash() == Some(*tables) => {
                hs.get(usize::from(t)) == Some(&table_hash(t, &r.bytes))
            }
            _ => false,
        },
        LeafKey::Object(o) => {
            let id = o.to_u128();
            let Some(d @ Node::Domain { domain, objects, .. }) = r.proof.get(1) else { return false };
            if *domain != DOMAIN || domains.iter().find(|x| x.0 == DOMAIN).map(|x| x.1) != d.hash() {
                return false;
            }
            let mut named = *objects;
            for n in &r.proof[2..] {
                let Node::Inner { prefix, children } = n else { return false };
                if n.hash() != Some(named) || !Nibbles::of_id(o).starts_with(prefix) {
                    return false;
                }
                let Some(h) = children.iter().find(|c| c.0 == nib(id, prefix.len())).map(|c| c.1) else {
                    return false;
                };
                named = h;
            }
            Node::Leaf { id: o, object_hash: obj_hash(id, &r.bytes) }.hash() == Some(named)
        }
        LeafKey::Config => {
            let Some(Node::World { config, .. }) = r.proof.first() else { return false };
            r.proof.len() == 1 && {
                let mut h = pe_seams::Hasher::new("pe.config");
                h.write(&r.bytes);
                h.finish() == *config
            }
        }
        LeafKey::Physics(_) => false,
    }
}

pub struct Mock {
    pub now: u64,
    pub states: BTreeMap<u64, St>,
    roots: BTreeMap<u64, Hash>,
    pub cv: Option<u64>,
    pub floor: u64,
    /// finalize calls for a cut below the floor: pe-replica counts each as a protocol fault.
    pub below_floor: u32,
    /// A computational fault: this object steps differently here.
    pub faulty: Option<u128>,
    /// A computational fault in physics: this machine steps the physics blob differently, so a repair needs the image.
    pub faulty_physics: bool,
    /// Bound bodies: importing one needs the physics image.
    pub bound: BTreeSet<u128>,
    /// Every record imported, with the frame it was imported at; and every import asked for.
    pub imported: Vec<(u64, Record)>,
    pub imports: Vec<CutImport>,
    /// Replays and imports answer `Pending` for this many frames after they start.
    pub pending_frames: u64,
    replay: Option<(CutRef, u64)>,
    replayed: Option<(CutRef, Hash)>,
    importing: Option<(CutRef, Hash, u64)>,
    /// S3 trimmed at or above the floor from this frame on: a root at any cut from it is `Damaged`.
    pub damaged_from: Option<u64>,
    /// S3's `kept_from`: a replay from a `Cv` below it is `NotKept`.
    pub kept_from: u64,
    pub finalize_calls: u64,
    /// Every import is refused with this, after it is recorded (a replica that cannot take the agreed state, 4.3).
    pub refuse: Option<ImportError>,
    /// Finalize answers `NotReady` this many times more, as a replica not yet caught up to the cut would.
    pub not_ready: u32,
    /// Objects whose rows reference an inline-class simulation blob ([`name_of`]), and the blobs this machine has.
    pub named: BTreeSet<u128>,
    /// Named objects whose blob is not their name but this many bytes ([`blob_for`]; set with [`Mock::set_blob_len`]).
    pub sizes: BTreeMap<u128, usize>,
    pub blobs: BTreeMap<Hash, Bytes>,
    /// As pe-replica: a replay forgets the votes that kept its cut's snapshot, so the root there is not held again
    /// until `root_at_cut` is asked (replica.md 4.1).
    pub forget_after_replay: bool,
    /// With `forget_after_replay`: `root_at_cut` at a forgotten cut answers `Pending` this many times first (S2 v1.1).
    pub root_pending: u32,
    unheld: BTreeSet<u64>,
    /// Every list `set_served` was given (S2 v1.9), in order.
    pub served: Vec<Vec<Hash>>,
    /// Script modules (divergence.md 4.2): the vote holds (frames), the modules the world names with their source
    /// lengths (S2 v1.18), and those this machine holds.
    pub holds: Vec<u64>,
    pub module_srcs: Vec<(Hash, u64)>,
    pub modules_held: BTreeSet<Hash>,
}

impl Mock {
    pub fn new(objects: u128, sleepers: &[(u128, u64)]) -> Mock {
        let mut m = Mock {
            now: 0,
            states: BTreeMap::new(),
            roots: BTreeMap::new(),
            cv: None,
            floor: 0,
            below_floor: 0,
            faulty: None,
            faulty_physics: false,
            bound: (1..=objects).filter(|k| k % 10 == 0).map(spread).collect(),
            imported: Vec::new(),
            imports: Vec::new(),
            pending_frames: 0,
            replay: None,
            replayed: None,
            importing: None,
            damaged_from: None,
            kept_from: 0,
            finalize_calls: 0,
            not_ready: 0,
            forget_after_replay: false,
            root_pending: 0,
            unheld: BTreeSet::new(),
            served: Vec::new(),
            holds: Vec::new(),
            module_srcs: Vec::new(),
            modules_held: BTreeSet::new(),
            refuse: None,
            named: (1..=objects).filter(|k| k % 4 == 1).map(spread).collect(),
            sizes: BTreeMap::new(),
            blobs: BTreeMap::new(),
        };
        m.blobs = m.named.iter().map(|id| (Hash::plain(&name_of(*id)), name_of(*id))).collect();
        m.put(St::new(objects, sleepers));
        m
    }

    fn put(&mut self, st: St) {
        self.roots.insert(st.frame, st.root());
        self.states.insert(st.frame, st);
    }

    fn step(&self, s: &St, frame: u64) -> St {
        let mut n = s.clone();
        n.frame = frame;
        for (id, c) in n.objs.iter_mut() {
            if frame < wake(&c.bytes) {
                continue;
            }
            let extra = u64::from(self.faulty.map(spread) == Some(*id));
            let mut b = rec(val(&c.bytes).wrapping_add((*id as u64 % 7) + 1 + extra), wake(&c.bytes));
            b.extend_from_slice(&c.bytes[16..]);
            *c = Cell::obj(*id, b);
        }
        n.phys.bytes = (val(&n.phys.bytes) + 3 + u64::from(self.faulty_physics)).to_le_bytes().to_vec();
        n.phys.cache = phys_hash(&n.phys.bytes);
        n
    }

    pub fn advance_one(&mut self) {
        let next = self.step(&self.states[&self.now], self.now + 1);
        self.now += 1;
        self.put(next);
    }

    fn restep_from(&mut self, from: u64) {
        for f in from + 1..=self.now {
            let next = self.step(&self.states[&(f - 1)], f);
            self.put(next);
        }
    }

    pub fn root_of(&self, f: u64) -> Hash {
        self.roots[&f]
    }

    fn edit(&mut self, at: u64, change: impl FnOnce(&mut St)) {
        let mut st = self.states[&at].clone();
        change(&mut st);
        self.put(st);
        self.restep_from(at);
    }

    /// Take another machine's state at `at` (as an import finished outside any repair would), and step on from it.
    pub fn adopt(&mut self, other: &Mock, at: u64) {
        let st = other.states[&at].clone();
        self.edit(at, |s| *s = st);
    }

    /// Damage one object's record at `at`. With `rehash`, its cached hash follows (a fault in live state hashed as
    /// usual); without, the cache goes stale (damage in a saved state).
    pub fn corrupt(&mut self, n: u128, at: u64, rehash: bool) {
        let id = spread(n);
        self.edit(at, |st| {
            let c = st.objs.get_mut(&id).unwrap();
            c.bytes[0] ^= 0x5a;
            if rehash {
                c.cache = obj_hash(id, &c.bytes);
            }
        });
    }

    /// Named object `n`'s blob becomes `len` bytes long, here and in this machine's store.
    pub fn set_blob_len(&mut self, n: u128, len: usize) {
        let id = spread(n);
        assert!(self.named.contains(&id), "object {n} names no blob");
        self.blobs.remove(&Hash::plain(&blob_for(&self.sizes, id)));
        self.sizes.insert(id, len);
        let b = blob_for(&self.sizes, id);
        self.blobs.insert(Hash::plain(&b), b);
    }

    /// Object `n`'s record grows by `extra` bytes from frame 0 on, kept by every step: a record longer than a reply.
    pub fn pad(&mut self, n: u128, extra: usize) {
        let id = spread(n);
        self.edit(0, |st| {
            let c = st.objs.get_mut(&id).unwrap();
            c.bytes.extend((0..extra).map(|i| (i % 251) as u8));
            c.cache = obj_hash(id, &c.bytes);
        });
    }

    /// An object this replica alone has, from `at` on (hashed as usual).
    pub fn spawn_extra(&mut self, id: u128, at: u64) {
        self.edit(at, |st| {
            st.objs.insert(id, Cell::obj(id, rec(0, 0)));
        });
    }

    /// An object this replica alone lacks, from `at` on.
    pub fn remove(&mut self, id: u128, at: u64) {
        self.edit(at, |st| {
            st.objs.remove(&id);
        });
    }

    /// Damage a table (governance) at `at`, hashed as usual.
    pub fn corrupt_table(&mut self, t: u8, at: u64) {
        self.edit(at, |st| {
            let c = st.tables.get_mut(&t).unwrap();
            c.bytes[0] ^= 1;
            c.cache = table_hash(t, &c.bytes);
        });
    }

    /// Damage the physics blob at `at`, hashed as usual.
    pub fn corrupt_physics(&mut self, at: u64) {
        self.edit(at, |st| {
            st.phys.bytes[0] ^= 1;
            st.phys.cache = phys_hash(&st.phys.bytes);
        });
    }

    /// S3's time cap trimmed frames from `at` up (S3 v1.2) after this replica stepped them wrongly: from `at` on its
    /// state is wrong, and any root at a cut from `at` is `Damaged`.
    pub fn trim_from(&mut self, at: u64) {
        self.damaged_from = Some(at);
        self.corrupt(1, at, true);
        self.remove(spread(2), at);
    }

    fn held(&self, root: &Hash) -> Option<u64> {
        self.roots.iter().rev().find(|(f, r)| *r == root && !self.unheld.contains(f)).map(|(f, _)| *f)
    }

    fn damaged_at(&self, f: u64) -> bool {
        self.damaged_from.is_some_and(|d| d <= f)
    }

    /// Restore `Cv`, verify it, and re-simulate from it to the present, which becomes the live state.
    fn run_replay(&mut self, cut: &CutRef) -> Result<Hash, RootError> {
        let cv = self.cv.ok_or(RootError::NotKept)?;
        if self.states[&cv].mismatch().is_some() || self.damaged_at(cut.frame.0) {
            return Err(RootError::Damaged);
        }
        self.restep_from(cv);
        Ok(self.root_of(cut.frame.0))
    }
}

impl Replica for Mock {
    fn domain(&self) -> DomainId {
        DOMAIN
    }
    fn vote_holds(&self) -> Vec<Frame> {
        self.holds.iter().copied().map(Frame).collect()
    }
    fn module_sources(&self) -> Vec<(Hash, u64)> {
        self.module_srcs.clone()
    }
    fn module(&self, hash: &Hash) -> Option<Bytes> {
        self.modules_held.contains(hash).then(|| Bytes::from_static(b"module"))
    }
    fn frame(&self) -> Frame {
        Frame(self.now + 1)
    }
    fn set_budget(&mut self, _simulated: Duration) {}
    fn set_served(&mut self, roots: &[Hash]) {
        self.served.push(roots.to_vec());
    }
    fn advance(&mut self, present: Frame, _source: &mut dyn EntrySource) -> Advance {
        let mut stepped = 0;
        while self.now + 1 < present.0 {
            self.advance_one();
            stepped += 1;
        }
        Advance { stepped, caught_up: true, ..Advance::default() }
    }
    fn outcome(&self, _entry: &EntryRef) -> Option<(Frame, Outcome)> {
        None
    }
    fn root_at_cut(&mut self, cut: &Cut, _source: &mut dyn EntrySource) -> Result<Hash, RootError> {
        let f = cut.at.frame.0;
        if f > self.now {
            return Err(RootError::NotYetSimulated);
        }
        if self.damaged_at(f) {
            return Err(RootError::Damaged);
        }
        if self.unheld.contains(&f) && self.root_pending > 0 {
            self.root_pending -= 1;
            return Err(RootError::Pending);
        }
        let root = self.roots.get(&f).copied().ok_or(RootError::NotKept)?;
        self.unheld.remove(&f);
        Ok(root)
    }
    fn finalize(&mut self, cut: &FinalCut, _source: &mut dyn EntrySource) -> Finalized {
        self.finalize_calls += 1;
        if self.not_ready > 0 {
            self.not_ready -= 1;
            return Finalized::NotReady;
        }
        let f = cut.cut.at.frame.0;
        if f < self.floor {
            // As pe-replica: a cut below the floor is a protocol fault, answered NotReady.
            self.below_floor += 1;
            return Finalized::NotReady;
        }
        if f > self.now || self.importing.is_some_and(|i| i.0 == cut.cut.at && self.now < i.2) {
            return Finalized::NotReady;
        }
        if self.damaged_at(f) {
            return Finalized::Damaged;
        }
        let mine = self.root_of(f);
        self.floor = self.floor.max(f);
        if mine == cut.root {
            self.cv = Some(f);
            Finalized::Agreed
        } else {
            Finalized::Diverged { mine }
        }
    }
    fn replay_to(&mut self, cut: &Cut, _source: &mut dyn EntrySource) -> Result<Hash, RootError> {
        if let Some((_, root)) = self.replayed.filter(|r| r.0 == cut.at) {
            return Ok(root);
        }
        match self.replay {
            Some((c, ready)) if c == cut.at => {
                if self.now < ready {
                    return Err(RootError::Pending);
                }
                self.replay = None;
            }
            _ => {
                if self.cv.is_none_or(|cv| cv < self.kept_from) {
                    return Err(RootError::NotKept);
                }
                if self.pending_frames > 0 {
                    self.replay = Some((cut.at, self.now + self.pending_frames));
                    return Err(RootError::Pending);
                }
            }
        }
        let root = self.run_replay(&cut.at)?;
        self.replayed = Some((cut.at, root));
        if self.forget_after_replay {
            self.unheld.insert(cut.at.frame.0);
        }
        Ok(root)
    }
    fn tree(&self, root: &Hash) -> Option<Box<dyn Tree + '_>> {
        let f = self.held(root)?;
        Some(Box::new(MockTree {
            st: self.states[&f].clone(),
            named: self.named.clone(),
            sizes: self.sizes.clone(),
            have: self.blobs.clone(),
        }))
    }
    fn physics_image(&self, root: &Hash) -> Option<PhysicsImage> {
        let f = self.held(root)?;
        let p = &self.states[&f].phys;
        Some(PhysicsImage {
            domain: DOMAIN,
            frame: Frame(f),
            global: phys_hash(&p.bytes),
            bytes: Bytes::from(p.bytes.clone()),
        })
    }
    fn import_at_cut(
        &mut self,
        _group: &GroupSel,
        import: CutImport,
        _source: &mut dyn EntrySource,
    ) -> Result<Hash, ImportError> {
        let at = import.cut.at;
        if let Some((c, target, ready)) = self.importing.filter(|i| i.0 == at && i.1 == import.target_root) {
            if self.now < ready {
                return Err(ImportError::Pending);
            }
            self.importing = None;
            let _ = c;
            return Ok(target);
        }
        self.imports.push(import.clone());
        if let Some(e) = &self.refuse {
            return Err(e.clone());
        }
        let f = at.frame.0;
        if f > self.now {
            return Err(ImportError::NotKept);
        }
        // No root of mine at the cut: the import is the whole state, from empty.
        let mut st = if self.damaged_at(f) { St::empty(f) } else { self.states[&f].clone() };
        for (i, r) in import.records.iter().enumerate() {
            if !proves(r, &import.target_root) {
                return Err(ImportError::BadProof(i));
            }
            if let LeafKey::Object(o) = r.key
                && self.bound.contains(&o.to_u128())
                && import.physics.is_none()
            {
                return Err(ImportError::NeedsPhysicsImage(o));
            }
        }
        if let Some(img) = &import.physics
            && phys_hash(&img.bytes) != img.global
        {
            return Err(ImportError::PhysicsCheck);
        }
        // As pe-world (S2 v1.8): each blob one an imported row references, in ascending order of hash; a referenced
        // blob neither given nor here is missing.
        let refs: BTreeSet<Hash> = import
            .records
            .iter()
            .filter_map(|r| if let LeafKey::Object(o) = r.key { Some(o.to_u128()) } else { None })
            .filter(|id| self.named.contains(id))
            .map(|id| Hash::plain(&blob_for(&self.sizes, id)))
            .collect();
        let mut given = BTreeSet::new();
        for (i, b) in import.blobs.iter().enumerate() {
            let h = Hash::plain(b);
            if !refs.contains(&h) || given.last().is_some_and(|l| *l >= h) {
                return Err(ImportError::BadBlob(i));
            }
            given.insert(h);
        }
        if let Some(h) = refs.iter().find(|h| !given.contains(*h) && !self.blobs.contains_key(*h)) {
            return Err(ImportError::MissingBlob(*h));
        }
        for k in &import.absent {
            match k {
                LeafKey::Object(o) => {
                    st.objs.remove(&o.to_u128());
                }
                LeafKey::Table(t) => {
                    st.tables.remove(t);
                }
                LeafKey::Physics(_) | LeafKey::Config => {}
            }
        }
        for r in &import.records {
            match r.key {
                LeafKey::Object(o) => {
                    st.objs.insert(o.to_u128(), Cell::obj(o.to_u128(), r.bytes.to_vec()));
                }
                LeafKey::Table(t) => {
                    st.tables.insert(t, Cell { cache: table_hash(t, &r.bytes), bytes: r.bytes.to_vec() });
                }
                // The mock's config is constant: the record checked, and there is nothing to set.
                LeafKey::Physics(_) | LeafKey::Config => {}
            }
        }
        if let Some(img) = &import.physics {
            st.phys = Cell { cache: img.global, bytes: img.bytes.to_vec() };
        }
        let got = st.root();
        if got != import.target_root {
            return Err(ImportError::RootMismatch { got });
        }
        for b in &import.blobs {
            self.blobs.insert(Hash::plain(b), b.clone());
        }
        for r in &import.records {
            self.imported.push((f, r.clone()));
        }
        self.put(st);
        self.restep_from(f);
        if self.damaged_at(f) {
            self.damaged_from = None;
        }
        if self.pending_frames > 0 {
            self.importing = Some((at, got, self.now + self.pending_frames));
            return Err(ImportError::Pending);
        }
        Ok(got)
    }
    fn view(&self) -> Arc<FrameView> {
        Arc::new(FrameView {
            frame: Frame(self.now),
            domain: DOMAIN,
            sim_time: HostTime(self.now as i64 * NS_PER_FRAME),
            final_frame: self.cv.map(Frame),
            health: pe_seams::Health::Agreed,
            local_rig: RigTransform { pos: Pos::ORIGIN, rotation: [0.0, 0.0, 0.0, 1.0], scale: 1.0 },
            objects: Vec::new(),
            effects: Vec::new(),
            retracted: Vec::new(),
            counters: ViewCounters::default(),
            changes: Vec::new(),
            activations: Vec::new(),
            activations_retracted: Vec::new(),
            hits: Vec::new(),
            hits_from: None,
            heads: Vec::new(),
        })
    }
}

/// The mock steps on its own rules, whatever the entries. It holds the newest final cut, set when the net decides
/// one, unless the peer is made to lag on finality. A test may give it entries by frame, which only the bundle's
/// evidence reads (divergence.md 6), and a `kept_from` below which `entries_at` answers `None`.
#[derive(Default)]
pub struct NoEntries {
    pub final_cut: Option<FinalCut>,
    pub entries: BTreeMap<u64, Vec<SignedEntry>>,
    pub kept_from: u64,
}

/// An entry stamped for `stamp`, told apart by `n`: only its bytes matter here (it is never verified).
pub fn entry(stamp: u64, n: u8) -> SignedEntry {
    SignedEntry {
        entry: pe_seams::Entry {
            line: LineId(Hash([1; 32])),
            author: MemberKey([n; 32]),
            chain: pe_seams::ChainId::new(LineId(Hash([1; 32])), MemberKey([n; 32]), [n; 32]),
            seq: 1,
            prev: None,
            nonce: Some([n; 32]),
            domain: DOMAIN,
            stamp: Frame(stamp),
            class: pe_seams::Class::Input,
            payload: Bytes::from(vec![n; 4]),
        },
        sig: Signature([n; 64]),
    }
}

impl EntrySource for NoEntries {
    fn final_cut(&self) -> Option<&FinalCut> {
        self.final_cut.as_ref()
    }
    fn entries_at(&self, frame: Frame) -> Option<&[SignedEntry]> {
        if frame.0 < self.kept_from {
            return None;
        }
        Some(self.entries.get(&frame.0).map_or(&[][..], |v| v.as_slice()))
    }
    fn kept_from(&self) -> Frame {
        Frame(self.kept_from)
    }
    fn keep_final_from(&mut self, _cv: Frame, _floor: Frame) {}
    fn take_changed_from(&mut self) -> Option<Frame> {
        None
    }
}

pub struct Clock;

impl FrameClock for Clock {
    fn rate_hz(&self) -> u32 {
        60
    }
    fn frame_at(&self, now: HostTime) -> Option<Frame> {
        Some(Frame((now.0 / NS_PER_FRAME) as u64))
    }
    fn host_time_of(&self, frame: Frame) -> HostTime {
        HostTime(frame.0 as i64 * NS_PER_FRAME)
    }
}

/// How a source lies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lie {
    None,
    /// Flips a byte of every record it serves, keeping the proof.
    Records,
    /// Changes a child hash in every inner node it serves.
    Nodes,
    /// Answers every request `Busy`, forever, naming this wait in microseconds.
    Busy(u64),
    /// Sends no inline blobs with its records.
    NoBlobs,
    /// Sends a blob no row references with its records.
    JunkBlob,
    /// Answers a pull of blobs `NotHeld`, as a source that no longer holds them would.
    NoPulledBlobs,
    /// Names 266 blobs at the cap (about 249 MiB, within one reply's `MAX_NAMED`) that no row references, in every
    /// record reply.
    HugeNames,
    /// Sends each record piece one byte short.
    ShortPiece,
    /// Flips a byte of every record piece it sends, keeping its length.
    BadPiece,
}

pub struct Peer {
    pub key: MemberKey,
    pub d: Diverge,
    pub r: Mock,
    pub src: NoEntries,
    pub lie: Lie,
    /// Answers nothing.
    pub silent: bool,
    pub events: Vec<DivergeEvent>,
    pub actions: Vec<Action>,
    /// Repair-lane messages this peer sent.
    pub sent: Vec<Msg>,
    /// Its self-test fails (a lasting fault the guard catches).
    pub self_test_fails: bool,
    /// Its verdict for a split, once run: the split, whether it passed, and the frame it ran.
    pub verdict: Option<(CutRef, bool, u64)>,
    /// Frames before the other peers see its verdict (it sits in a slow revote).
    pub verdict_delay: u64,
    /// `RootSplit` emissions this peer misses before it sees one (it was in another view).
    pub skip_splits: u32,
    /// This peer's `PhysicsReply` messages reach their requester this many frames late (a large image, a slow link
    /// or a saturated requester: the M1 redo's F1).
    pub physics_delay: u64,
    /// Every repair-lane message this peer sends reaches its receiver this many frames late (a link's one-way delay;
    /// K4 R4': 40 ms each way is between 2 and 3 frames at 60 Hz).
    pub link_delay: u64,
}

pub struct Net {
    pub peers: Vec<Peer>,
    pub cut_every: u64,
    /// As pe-agree (agreement.md L4'): a split ends its view at once, and the next view proposes the same height
    /// again at a newer frame. Off, the split cut is decided again as it is.
    pub repropose: bool,
    /// As S3 v1.3: the pending split is emitted again each frame as verdicts arrive. Off, verdicts show only at the
    /// next decision, which asks every member's root at the cut again.
    pub reemit: bool,
    pub height: u64,
    pub line: LineId,
    pub pending_split: Option<Cut>,
    /// The voters' roots at the pending split's cut, for its re-emissions.
    pub pending_groups: BTreeMap<Hash, Vec<MemberKey>>,
    /// Messages held back by a sender's `physics_delay`: (frame due, from, to, bytes).
    delayed: Vec<(u64, MemberKey, MemberKey, Vec<u8>)>,
    /// When each delayed `PhysicsReply` was sent and delivered, in frames, with its image's bytes.
    pub physics_log: Vec<(u64, u64, usize)>,
}

pub fn key(i: usize) -> MemberKey {
    MemberKey(Hash::of("mock.member", &[i as u8]).0)
}

impl Net {
    pub fn new(n: usize, objects: u128, sleepers: &[(u128, u64)]) -> Net {
        Net::with_config(n, objects, sleepers, Config::default())
    }

    pub fn with_config(n: usize, objects: u128, sleepers: &[(u128, u64)], cfg: Config) -> Net {
        let peers = (0..n)
            .map(|i| Peer {
                key: key(i),
                d: Diverge::new(key(i), cfg.clone()),
                r: Mock::new(objects, sleepers),
                src: NoEntries::default(),
                lie: Lie::None,
                silent: false,
                events: Vec::new(),
                actions: Vec::new(),
                sent: Vec::new(),
                self_test_fails: false,
                verdict: None,
                verdict_delay: 0,
                skip_splits: 0,
                physics_delay: 0,
                link_delay: 0,
            })
            .collect();
        Net {
            peers,
            cut_every: 8,
            repropose: false,
            reemit: false,
            height: 0,
            line: LineId::origin(),
            pending_split: None,
            delayed: Vec::new(),
            physics_log: Vec::new(),
            pending_groups: BTreeMap::new(),
        }
    }

    /// The cut of the root split under way, if any.
    pub fn split_cut(&self) -> Option<&Cut> {
        self.pending_split.as_ref()
    }

    pub fn now(&self) -> HostTime {
        HostTime(self.peers[0].r.now as i64 * NS_PER_FRAME)
    }

    pub fn index(&self, k: &MemberKey) -> usize {
        self.peers.iter().position(|p| p.key == *k).unwrap()
    }

    /// The agreement stand-in: the quorum root is a root at least `quorum(n)` peers hold; with none, a root split.
    fn decide(&mut self, cut: Cut) {
        let now = self.now();
        let mut groups: BTreeMap<Hash, Vec<MemberKey>> = BTreeMap::new();
        for p in &mut self.peers {
            if let Ok(r) = p.r.root_at_cut(&cut, &mut p.src) {
                groups.entry(r).or_default().push(p.key);
            }
        }
        let q = pe_seams::quorum(self.peers.len());
        match groups.iter().find(|(_, v)| v.len() >= q) {
            Some((root, voters)) => {
                self.pending_split = None;
                let fc =
                    FinalCut { cut, root: *root, voters: voters.iter().map(|k| (*k, Signature([0; 64]))).collect() };
                for p in &mut self.peers {
                    p.src.final_cut = Some(fc.clone());
                    let f = p.r.finalize(&fc, &mut p.src);
                    p.d.on_final(&fc, f, &mut p.r, &mut p.src, now, &Clock);
                }
            }
            None => {
                self.emit_split(&cut, &groups);
                self.pending_split = Some(cut);
                self.pending_groups = groups;
            }
        }
    }

    /// `RootSplit` for `cut`, with each voter's verdict as each observer sees it now.
    fn emit_split(&mut self, cut: &Cut, groups: &BTreeMap<Hash, Vec<MemberKey>>) {
        let now = self.now();
        let frame = self.peers[0].r.now;
        // Each observer sees each voter's verdict for this split once it has arrived (S3 v1.3): its own at
        // once, another's `verdict_delay` frames after it ran.
        let shown: Vec<(MemberKey, CutRef, bool, u64, u64)> = self
            .peers
            .iter()
            .filter_map(|p| p.verdict.map(|(c, ok, at)| (p.key, c, ok, at, p.verdict_delay)))
            .collect();
        for p in &mut self.peers {
            if p.skip_splits > 0 {
                p.skip_splits -= 1;
                continue;
            }
            let me = p.key;
            let test = |m: &MemberKey| match shown.iter().find(|v| v.0 == *m) {
                Some((v, c, ok, at, delay)) if *c == cut.at && (*v == me || frame >= at + delay) => {
                    if *ok {
                        SelfTest::Passed { split: *c }
                    } else {
                        SelfTest::Failed { split: *c }
                    }
                }
                _ => SelfTest::NotRun,
            };
            let roots: Vec<(Hash, Vec<(MemberKey, SelfTest)>)> =
                groups.iter().map(|(h, v)| (*h, v.iter().map(|m| (*m, test(m))).collect())).collect();
            p.d.on_root_split(cut, &roots, &mut p.r, &mut p.src, now, &Clock);
        }
    }

    pub fn step(&mut self) {
        for p in &mut self.peers {
            p.r.advance_one();
        }
        let f = self.peers[0].r.now;
        if f.is_multiple_of(self.cut_every) {
            match self.pending_split.take() {
                Some(cut) if self.repropose => {
                    let at = CutRef { frame: Frame(f - 2), ..cut.at };
                    self.decide(Cut { at, heads: Vec::new() })
                }
                Some(cut) => self.decide(cut),
                None => {
                    self.height += 1;
                    let cut = Cut {
                        at: CutRef { line: self.line, height: self.height, frame: Frame(f - 2) },
                        heads: Vec::new(),
                    };
                    self.decide(cut);
                }
            }
        }
        self.deliver();
        // The driver runs a self-test pe-diverge asks for, once per split.
        let frame = self.peers[0].r.now;
        for p in &mut self.peers {
            let asked = p.actions.iter().rev().find_map(|a| match a {
                Action::RunSelfTest { cut } => Some(*cut),
                _ => None,
            });
            if let Some(c) = asked
                && p.verdict.is_none_or(|v| v.0 != c)
            {
                p.verdict = Some((c, !p.self_test_fails, frame));
            }
        }
        if self.reemit
            && let Some(cut) = self.pending_split.clone()
        {
            let groups = self.pending_groups.clone();
            self.emit_split(&cut, &groups);
            self.deliver();
        }
    }

    pub fn run(&mut self, frames: u64) {
        for _ in 0..frames {
            self.step();
        }
    }

    fn deliver(&mut self) {
        let now = self.now();
        let frame = self.peers[0].r.now;
        // Held-back messages due now go first, in the order they were sent.
        let (due, later): (Vec<_>, Vec<_>) = std::mem::take(&mut self.delayed).into_iter().partition(|d| d.0 <= frame);
        self.delayed = later;
        let mut held: Vec<(MemberKey, MemberKey, Vec<u8>)> = due.into_iter().map(|(_, f, t, b)| (f, t, b)).collect();
        for _ in 0..64 {
            let mut batch = std::mem::take(&mut held);
            for p in self.peers.iter_mut() {
                for o in p.d.tick(now, &Clock, &mut p.r, &mut p.src) {
                    let m = Msg::decode(&o.bytes);
                    if let (Ok(Msg::PhysicsReply { image, .. }), true) = (&m, p.physics_delay > 0) {
                        let due = frame + p.physics_delay + p.link_delay;
                        self.physics_log.push((frame, due, image.bytes.len()));
                        self.delayed.push((due, p.key, o.to, o.bytes.to_vec()));
                    } else if p.link_delay > 0 {
                        self.delayed.push((frame + p.link_delay, p.key, o.to, o.bytes.to_vec()));
                    } else {
                        batch.push((p.key, o.to, o.bytes.to_vec()));
                    }
                    if let Ok(m) = m {
                        p.sent.push(m);
                    }
                }
                p.events.extend(p.d.events());
                p.actions.extend(p.d.actions());
            }
            if batch.is_empty() {
                break;
            }
            for (from, to, b) in batch {
                let fi = self.index(&from);
                if self.peers[fi].silent {
                    continue;
                }
                let bytes = lie(self.peers[fi].lie, &b);
                let ti = self.index(&to);
                let p = &mut self.peers[ti];
                let _ = p.d.receive(from, &bytes, &mut p.r, &mut p.src, now, &Clock);
            }
        }
        for p in &mut self.peers {
            p.events.extend(p.d.events());
            p.actions.extend(p.d.actions());
        }
    }

    pub fn converged(&self) -> bool {
        for p in &self.peers {
            assert_eq!(p.r.below_floor, 0, "finalize was called below the replica's floor");
        }
        let f = self.peers[0].r.now;
        self.peers.iter().all(|p| p.r.states[&f] == self.peers[0].r.states[&f])
    }

    /// Every record `victim` imported equals `honest`'s record of that leaf at that frame.
    pub fn imported_only_truth(&self, victim: usize, honest: usize) -> bool {
        self.peers[victim].r.imported.iter().all(|(f, r)| {
            let st = &self.peers[honest].r.states[f];
            match r.key {
                LeafKey::Object(id) => st.objs.get(&id.to_u128()).is_some_and(|c| c.bytes == r.bytes[..]),
                LeafKey::Table(t) => st.tables.get(&t).is_some_and(|c| c.bytes == r.bytes[..]),
                LeafKey::Physics(_) => true,
                LeafKey::Config => r.bytes[..] == *CONFIG_BYTES,
            }
        })
    }
}

/// What a lying source sends instead.
fn lie(how: Lie, bytes: &[u8]) -> Vec<u8> {
    match (how, Msg::decode(bytes)) {
        // Neither carried nor named: the requester can't know of them.
        (Lie::NoBlobs, Ok(Msg::RecordReply { cut, root, records, large, .. })) => {
            Msg::RecordReply { cut, root, records, large, blobs: vec![], named: vec![] }.encode().unwrap().to_vec()
        }
        (Lie::JunkBlob, Ok(Msg::RecordReply { cut, root, records, large, mut blobs, named })) => {
            blobs.insert(0, Bytes::from_static(b"junk"));
            Msg::RecordReply { cut, root, records, large, blobs, named }.encode().unwrap().to_vec()
        }
        (Lie::Records, Ok(Msg::RecordReply { cut, root, mut records, large, blobs, named })) => {
            for r in &mut records {
                let mut b = r.bytes.to_vec();
                if let Some(x) = b.first_mut() {
                    *x ^= 1;
                }
                r.bytes = Bytes::from(b);
            }
            Msg::RecordReply { cut, root, records, large, blobs, named }.encode().unwrap().to_vec()
        }
        (Lie::HugeNames, Ok(Msg::RecordReply { cut, root, records, large, blobs, mut named }))
            if !records.is_empty() =>
        {
            let key = records[0].key;
            for i in 0..266u32 {
                let mut seed = format!("{key:?}").into_bytes();
                seed.extend_from_slice(&i.to_le_bytes());
                named.push(pe_diverge::msg::Named { key, hash: Hash::plain(&seed), len: pe_diverge::msg::MAX_BLOB });
            }
            Msg::RecordReply { cut, root, records, large, blobs, named }.encode().unwrap().to_vec()
        }
        (Lie::NoPulledBlobs, Ok(Msg::BlobReply { cut, root, .. })) => {
            Msg::NotHeld { cut, root }.encode().unwrap().to_vec()
        }
        (Lie::ShortPiece | Lie::BadPiece, Ok(Msg::PieceReply { cut, root, key, first, mut pieces })) => {
            for p in &mut pieces {
                let mut b = p.to_vec();
                if how == Lie::ShortPiece {
                    b.pop();
                } else {
                    b[0] ^= 1;
                }
                *p = Bytes::from(b);
            }
            Msg::PieceReply { cut, root, key, first, pieces }.encode().unwrap().to_vec()
        }
        (Lie::Nodes, Ok(Msg::NodeReply { cut, root, mut nodes })) => {
            for (_, n) in &mut nodes {
                match n {
                    Node::Inner { children, .. } => children[0].1.0[0] ^= 1,
                    Node::World { domains, .. } => domains[0].1.0[0] ^= 1,
                    Node::Domain { objects, .. } => objects.0[0] ^= 1,
                    Node::Leaf { object_hash, .. } => object_hash.0[0] ^= 1,
                    _ => {}
                }
            }
            Msg::NodeReply { cut, root, nodes }.encode().unwrap().to_vec()
        }
        (Lie::Busy(wait_us), Ok(m @ (Msg::NodeReply { .. } | Msg::RecordReply { .. } | Msg::PhysicsReply { .. }))) => {
            let (cut, root) = m.head();
            Msg::Busy { cut, root, retry_after_us: wait_us }.encode().unwrap().to_vec()
        }
        _ => bytes.to_vec(),
    }
}
