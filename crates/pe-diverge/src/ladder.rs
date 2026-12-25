//! The repair lane, and the image pulls it serves (divergence.md 4, 4.5c, 11.3), on seams S2 and S3.
//!
//! Sans-IO: [`Diverge`] takes the frame signatures' pair states, peer messages and host time, drives the replica
//! through S2, and returns repair-lane messages, trace events ([`DivergeEvent`]) and actions for the driver
//! ([`Action`]: a self-test, a world to take, a bundle to write). It owns no thread, socket, clock or randomness.
//!
//! (M2 F6) What follows a desync is [`crate::desync`]'s (design note 4.3, the user's U1 (a)). This module keeps the
//! serving side and the pull of a signed image ([`crate::image`]), which a join, a history fetch and a world taken all
//! use.
//!
//! Who checks what:
//! - the replica checks every imported record's proof against the signed root (`import_signed`, or a history job's
//!   check in `rerun_from_signed`);
//! - pe-diverge checks every node a source sends against the hash its parent named, from the signed root down
//!   (`Node::hash`), so a lying source is caught at its first lie; and it decides whom to ask, and when a source has
//!   failed.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::Duration;

use bytes::Bytes;
use pe_seams::{
    CellKey, ChainHead, Cut, CutImport, CutRef, DivergeEvent, DomainId, EntrySource, Fault, FaultKind, Frame,
    FrameClock, GroupsTaken, Hash, HostTime, ImportError, Lane, LeafKey, LineId, LinkStats, MemberKey, Near, Nibbles,
    Node, ObjectId, Outgoing, PeerId, PhysicsImage, Placed, PortionState, PullBase, Record, Replica, Rung, SignedEntry,
    StateMakings, Tree, TreePath,
};

mod place;

use self::place::{Place, is_near};
use crate::bundle::FaultBundle;
use crate::counters::Counters;
use crate::image::{ImageEvent, LostWhy};
use crate::msg::{
    Carried, Key, LARGE_SIZE, Large, MAX_ITEMS, MAX_NAMED, Msg, NAMED_SIZE, Named, PIECE, Part, R_MAX, Reach,
    blob_size, carried_size, node_size, path_size, piece_len, pieces_of, record_size,
};

/// The ladder's parameters (divergence.md 14). Every limit is a duration or a count, never a frame count.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    /// Wait for a source before trying the next. It must outlast a round trip on an internet path with jitter: 250
    /// ms timed out every request at about 240 ms of RTT (K4 R4'; coordinator).
    pub t_peer: Duration,
    /// An image pull's wait for its source (divergence.md 4.5) from the last sign of life from it: any message of its
    /// ([`Diverge::heard`]) or more of a reply on its way ([`Diverge::link_progress`]). A whole-state reply, the
    /// physics image among them, can be megabytes, and arrives only whole. Also the least time before a donor serves
    /// one peer the same image again.
    pub t_join_peer: Duration,
    /// The longest a pull waits on a source that is alive with nothing of its reply arriving, and the longest a donor
    /// holds a serve open with no request and no reply moving (4.5a): the asker may be at work on what it has.
    pub t_join: Duration,
    /// The longest a donor holds a serve open in all, from its first request: what stops a peer that asks for ever. A
    /// pull leaves a source `t_join` past that, whatever arrives. Twelve times that while the line brings 32 KB or more a
    /// second: a large world on a slow line takes that long.
    pub t_serve: Duration,
    /// Step 1 (M2 F6): the longest a recheck may run before the ladder goes on without it, and how long after a
    /// recheck that changed my state the ladder waits for the pairs to compare in step again before step 2 or 3.
    pub t_recheck: Duration,
    pub t_settle: Duration,
    /// Steps 2-3 (@fable-reviewer's item 4): how long a decision to take a world as the odd one out waits for a present
    /// member whose pair with me isn't decided yet (its signature in flight): two signature periods at the default
    /// `sig_every`.
    pub t_pairs: Duration,
    /// The longest a world being taken may run before it counts as failed (the driver's history fetch never answered):
    /// past the slowest history fetch measured (row 5's 180 s case took about 107 s).
    pub t_take: Duration,
    /// Paths per node request, and keys per record request.
    pub node_request_paths: usize,
    pub record_request_keys: usize,
    /// How many bytes of answers a pull has under way at most, each thing asked for counted as `item_guess`, a request for
    /// all below its paths as `answer_max`, and what comes along with the nodes of a repair as [`NEAR_LEAST`]: with several
    /// requests at once a pull waits for its bytes, not for a round trip
    /// each.
    pub window_bytes: usize,
    pub item_guess: usize,
    /// The bytes after which one answer stops. What it leaves open is asked for again.
    pub answer_max: usize,
    /// Bytes per reply message: a larger answer is split into several replies.
    pub reply_budget: usize,
    /// Serving, per peer: a bucket of `serve_burst_bytes`, refilled at `serve_rate` bytes per second. A request is
    /// served while the bucket is above zero, and its reply's bytes are taken from it; past that the answer is `Busy`.
    /// The burst covers a whole-state fetch of an M1 world.
    pub serve_burst_bytes: u64,
    pub serve_rate: u64,
    /// `Busy` answers in a row from one source before it is rotated, and the longest wait one of them can ask for.
    pub n_busy_max: u32,
    pub busy_wait_max: Duration,
    /// The largest replay evidence a bundle carries (6): the base's whole state, encoded. A larger state is left out,
    /// and counted (`evidence_skipped`).
    pub evidence_max_bytes: usize,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            t_peer: Duration::from_secs(1),
            t_join_peer: Duration::from_secs(5),
            t_join: Duration::from_secs(25),
            t_serve: Duration::from_secs(300),
            t_recheck: Duration::from_secs(30),
            t_settle: Duration::from_secs(10),
            t_pairs: Duration::from_secs(4),
            t_take: Duration::from_secs(300),
            node_request_paths: 512,
            record_request_keys: 512,
            window_bytes: 4 << 20,
            item_guess: 2 << 10,
            answer_max: 2 << 20,
            reply_budget: 1 << 20,
            serve_burst_bytes: 8 << 20,
            serve_rate: 4 << 20,
            n_busy_max: 4,
            busy_wait_max: Duration::from_secs(1),
            evidence_max_bytes: 64 << 20,
        }
    }
}

/// What the driver does for pe-diverge: S3, the self-test, the history fetch and the file system are the driver's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// Step 3's self-check (design note 4.3): run the physics self-test now, and tell me its verdict
    /// ([`Diverge::self_test_done`]).
    RunSelfTest { at: Frame },
    /// Take a world: fetch a signed image from the first of `from` that serves one, at or above `at_least` when set,
    /// as a history fetch (its image becomes a re-run job's base, no freeze), and tell me how it ended
    /// ([`Diverge::world_taken`]). Step 2 (the odd one out), step 3 after a failed self-check, or a player's choice.
    TakeWorld { from: Vec<MemberKey>, at_least: Option<Frame> },
    /// Complete the bundle (the build) and write it under its name (6).
    WriteBundle(Box<FaultBundle>),
}

/// Planted defects, each of which a test must catch (divergence.md 12; pe-harness DESIGN.md 6.1). Only the `mutants`
/// feature can switch one on. (ImportUnchecked and PatchNoReplay are pe-replica's: its imports check the proofs and
/// re-simulate to the present.)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mutant {
    /// Keep asking a source that failed: a bad node or proof, `NotHeld`, or silence.
    StickWithSource,
    /// Accept a node without checking it against the hash its parent named.
    UncheckedNodes,
}

/// The nodes from the root down to something's parent, all checked: shared by all that parent names.
type Above = Arc<Vec<Arc<Node>>>;

/// Something of the source's tree that is wanted: under `hash`, which the last node of `above` names for it.
#[derive(Clone, Debug)]
struct Want {
    what: Wanted,
    hash: Hash,
    above: Above,
    /// The cell of the thing that it is, or belongs to, by the way down to it.
    lies: Option<(DomainId, CellKey)>,
}

#[derive(Clone, Debug)]
enum Wanted {
    /// The node at this path, or the record where an object is all there is under it. `bare`: only ever the node, since I
    /// have objects there and may have that one too.
    Path { path: TreePath, bare: bool },
    /// The record of a leaf that I know I lack.
    Key(LeafKey),
}

/// What a request asked for and has no answer to yet, in the order asked. Each is found by its path or its record: one answer
/// has thousands of things, and most of what is still open is searched past otherwise (@engine-architect).
#[derive(Default)]
struct Wants {
    list: BTreeMap<u64, Want>,
    next: u64,
    paths: BTreeMap<TreePath, u64>,
    keys: BTreeMap<LeafKey, u64>,
    /// The places in the objects trie whose record may come instead of their node.
    objects: BTreeSet<(Nibbles, DomainId)>,
    /// The same in the tree by cell, by the leaf's hash: an id alone doesn't say there under which path it lies.
    placed: BTreeSet<(Hash, u64)>,
}

impl Wants {
    fn add(&mut self, w: Want) {
        match &w.what {
            Wanted::Path { path, bare } => {
                self.paths.entry(path.clone()).or_insert(self.next);
                match path {
                    TreePath::Objects { domain, prefix } if !bare => {
                        self.objects.insert((prefix.clone(), *domain));
                    }
                    TreePath::Placed { .. } if !bare => {
                        self.placed.insert((w.hash, self.next));
                    }
                    _ => {}
                }
            }
            Wanted::Key(k) => drop(self.keys.entry(*k).or_insert(self.next)),
        }
        self.list.insert(self.next, w);
        self.next += 1;
    }

    /// What the node at `path` answers, taken out.
    fn node(&mut self, path: &TreePath) -> Option<Want> {
        let n = self.paths.remove(path)?;
        if let TreePath::Objects { domain, prefix } = path {
            self.objects.remove(&(prefix.clone(), *domain));
        }
        let w = self.list.remove(&n)?;
        self.placed.remove(&(w.hash, n));
        Some(w)
    }

    /// What this record answers, taken out: itself, or the path under which its object is all there is. No path wanted lies
    /// under another one wanted, since an answer replaces it by those below it: so the last one at or before the id in the
    /// tree's order is the only one that can be above it. That order holds only among the objects by id. In the tree by cell
    /// the place is the one named by the record's `leaf`, wherever it lies; a false record is taken for what it says it is,
    /// and found out.
    fn record(&mut self, key: &LeafKey, leaf: Option<Hash>) -> Option<Want> {
        if let (LeafKey::Placed(_) | LeafKey::Rows { .. }, Some(leaf)) = (key, leaf) {
            let itself = self.keys.get(key).and_then(|n| self.list.get(n)).is_some_and(|w| w.hash == leaf);
            let place = self.placed.range((leaf, 0)..=(leaf, u64::MAX)).next().filter(|_| !itself);
            if let Some(Want { what: Wanted::Path { path, .. }, .. }) = place.and_then(|(_, n)| self.list.get(n)) {
                return self.node(&path.clone());
            }
        }
        if let Some(n) = self.keys.remove(key) {
            return self.list.remove(&n);
        }
        let LeafKey::Object(id) = key else { return None };
        let id = Nibbles::of_id(*id);
        let (prefix, domain) = self.objects.range(..=(id.clone(), DomainId(u64::MAX))).next_back()?.clone();
        if !id.starts_with(&prefix) {
            return None;
        }
        self.node(&TreePath::Objects { domain, prefix })
    }

    fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    fn into_list(self) -> impl DoubleEndedIterator<Item = Want> {
        self.list.into_values()
    }
}

impl Extend<Want> for Wants {
    fn extend<T: IntoIterator<Item = Want>>(&mut self, wants: T) {
        wants.into_iter().for_each(|w| self.add(w));
    }
}

/// The descent of the source's tree, and the records that come with it (4.2, steps 2 and 3).
#[derive(Default)]
struct Descent {
    paths: VecDeque<Want>,
    keys: VecDeque<Want>,
    /// The requests under way by their number. An answer to any other number changes nothing: its request was given up, with
    /// its source or its descent.
    flying: BTreeMap<u32, Flying>,
}

/// A request under way.
#[derive(Default)]
struct Flying {
    /// What is still unanswered of it.
    wants: Wants,
    /// It asked for what is below its paths too ([`Reach::Below`], [`Reach::Near`]): what a node of its answer shows to be
    /// wanted may come in the same one.
    below: bool,
    /// The objects whose things it asked for by their ids ([`Msg::ThingsRequest`]): the nodes on the way there are among what
    /// was left out.
    things: Vec<ObjectId>,
    /// What it counts for under way, in bytes.
    counts: usize,
    /// When it was asked, and the bytes that have come for it.
    asked: HostTime,
    came: usize,
    /// The answer's replies are taken in their order: the next one's place, and those that came before their turn, each with
    /// its bytes.
    next: u32,
    early: BTreeMap<u32, (Part, Msg, usize)>,
    /// What these count for, each at least [`KEPT_LEAST`].
    early_bytes: usize,
}

impl Descent {
    /// Bytes.
    fn under_way(&self) -> usize {
        self.flying.values().map(|f| f.counts).sum()
    }
    /// The bytes of the replies that wait for one before them, over all requests.
    fn early(&self) -> usize {
        self.flying.values().map(|f| f.early_bytes).sum()
    }
    fn queued(&self) -> bool {
        !self.paths.is_empty() || !self.keys.is_empty()
    }
    fn done(&self) -> bool {
        self.flying.is_empty() && !self.queued()
    }
    fn queue(&mut self, w: Want) {
        match w.what {
            Wanted::Path { .. } => self.paths.push_back(w),
            Wanted::Key(_) => self.keys.push_back(w),
        }
    }
    /// What isn't asked for yet waits, where something else goes before it.
    fn give_way(&mut self, p: &mut Place) {
        if p.turns() {
            for q in [&mut self.paths, &mut self.keys] {
                *q = std::mem::take(q).into_iter().filter_map(|w| p.put_aside(w)).collect();
            }
        }
    }
    /// What a request left open is asked for again, before anything else; or later, where the pull goes by a place.
    fn put_back(&mut self, wants: Wants, mut place: Option<&mut Place>) {
        for w in wants.into_list().rev() {
            let Some(w) = (match &mut place {
                Some(p) => p.put_back(w),
                None => Some(w),
            }) else {
                continue;
            };
            match w.what {
                Wanted::Path { .. } => self.paths.push_front(w),
                Wanted::Key(_) => self.keys.push_front(w),
            }
        }
    }
}

enum Phase {
    /// The tree and its records.
    Tree(Descent),
    /// Pulling what the record replies named but did not carry (4.2, step 3): pieces of the records too long to carry,
    /// then the blobs, each request sized to about `reply_budget` by the requester. What is in flight.
    Parts {
        asked: Pull,
    },
    Physics,
    /// (Isolation Invariance, step 18) Only the physics groups that differ from my state's: `asked`, then with the
    /// replica, which puts them into that state ([`Replica::take_groups`]).
    Groups {
        asked: bool,
    },
    /// The import is with the replica, which answered `Pending`: asked for on each tick ([`Replica::import_again`]).
    Importing,
    /// (Regions, step 2) The physics of a portion's bodies ([`place`]).
    Bodies {
        asked: bool,
    },
    /// A portion waits for the replica, or is with it ([`Replica::portion`]).
    Portion {
        given: bool,
    },
}

impl Phase {
    /// What is awaited, for the log.
    fn name(&self) -> &'static str {
        match self {
            Phase::Tree(_) => "the tree",
            Phase::Parts { .. } => "blobs or pieces",
            Phase::Physics => "the physics image",
            Phase::Groups { .. } => "the physics groups",
            Phase::Importing => "the import",
            Phase::Bodies { .. } => "the physics around the body",
            Phase::Portion { .. } => "a portion",
        }
    }
}

/// The pull request in flight in [`Phase::Parts`].
enum Pull {
    None,
    Blobs(BTreeSet<Hash>),
    Pieces { key: LeafKey, idx: BTreeSet<usize> },
}

/// A record too long to carry, being pulled in pieces. It can't be checked until whole (the leaf hash covers all of
/// it): an object's hash is compared once it is, and the import checks each against the target root.
struct Pulled {
    /// The claimed length, at most `R_MAX` (the decoder refuses more).
    len: usize,
    above: Above,
    /// An object's hash, which its verified parent names.
    object_hash: Option<Hash>,
    pieces: Vec<Option<Bytes>>,
}

impl Pulled {
    fn missing(&self) -> Option<usize> {
        self.pieces.iter().position(Option::is_none)
    }
    fn whole(&self, key: LeafKey) -> Option<Record> {
        let mut bytes = Vec::with_capacity(self.len);
        for p in &self.pieces {
            bytes.extend_from_slice(p.as_ref()?);
        }
        Some(Record { key, bytes: Bytes::from(bytes), proof: self.above.to_vec() })
    }
}

/// What a record reply brings: the records carried whole, those named as too long, the blobs carried and those named.
#[derive(Default)]
struct RecordParts {
    records: Vec<Carried>,
    large: Vec<Large>,
    blobs: Vec<Bytes>,
    named: Vec<Named>,
}

/// What a source made for one request, beside the simulation's thread where the replica can ([`Replica::with_tree`]).
struct Answer {
    msgs: Vec<Msg>,
    /// The first record too long to carry, by key: what the asker's piece requests are served from [C, 4].
    first_large: Option<(LeafKey, Bytes)>,
}

/// An answer still being made: for whom, to which request.
struct Making {
    to: MemberKey,
    at: Key,
    root: Hash,
    re: u32,
    answer: Receiver<Answer>,
}

/// The requests for nodes or records a pull has under way at most, and the answers one member may have in the making: past
/// that it is told `Busy`.
const ASKED_AT_ONCE: usize = 8;

/// How many bytes of nodes from below the paths asked for go along ([`Reach::Near`]): as many as those asked for take, and at
/// least these, which are about 100 nodes. So where little differs a few levels come at once, where much does at least one
/// more each time, and the answer never gets much longer than what was asked for.
const NEAR_LEAST: usize = 16 << 10;

/// What a reply that waits for one before it counts for at least: kept, it takes far more than a tiny one's bytes.
const KEPT_LEAST: usize = 1 << 10;

/// What a source last exported for one peer's pulls, so a record pulled in pieces, or a record's blobs pulled in
/// batches, is exported once and not once per request. Dropped with the peer's serve (`name_served`).
struct Export {
    root: Hash,
    key: LeafKey,
    record: Option<Bytes>,
    blobs: BTreeMap<Hash, Bytes>,
}

/// The pull of a signed image under way (M2 F5): its key, the heads of its set, the signed root, and the parts.
struct Repair {
    at: Key,
    heads: Vec<ChainHead>,
    target: Hash,
    /// (Isolation Invariance, step 18) What the image is compared with: a state of mine ([`Replica::pull_base`]), so that
    /// only the leaves that differ are fetched and the replica patches them onto it. `None` for a whole image.
    base: PullBase,
    sources: Vec<MemberKey>,
    src: usize,
    /// A request is ready but held back: the source would refuse it (pacing, 4.2 step 2). Not a silent source.
    due: bool,
    /// The source answered `Busy`: not asked again before this.
    retry_at: HostTime,
    /// `Busy` answers in a row from this source.
    busy: u32,
    /// Whole answers in a row from it with nothing in them that was asked for.
    barren: u32,
    /// When the pull first asked this source.
    asked_at: HostTime,
    /// When the source last answered or was asked, or more of its reply arrived.
    sent_at: HostTime,
    /// When any message of the source's last came in, on any lane ([`Diverge::heard`]).
    heard_at: HostTime,
    /// The source's `repair_in` as `sent_at` last counted it ([`Diverge::link_progress`]).
    arrived: Option<u64>,
    flow: Flow,
    phase: Phase,
    /// Object and table leaves to fetch records for.
    leaves: Vec<LeafKey>,
    absent: BTreeSet<LeafKey>,
    /// (By cell) The things of mine that aren't where they were in the source's tree, and those that were seen in it: a thing
    /// that only went to another cell is in both, and stays with its parts ([`Repair::settle_things`]).
    things: (BTreeSet<ObjectId>, BTreeSet<ObjectId>),
    /// The whole physics image is to be fetched.
    physics: Option<DomainId>,
    /// Only the physics that differ from my state's are ([`Groups`]).
    groups: Option<Groups>,
    records: Vec<Record>,
    /// The blobs (inline and carried) the sources sent with the records or after them, by hash: once each, in the
    /// order `CutImport.blobs` takes.
    blobs: BTreeMap<Hash, Bytes>,
    /// Records too long to carry, by key: pulled in pieces, and imported only once whole.
    large: BTreeMap<LeafKey, Pulled>,
    /// Blobs the replies named but did not carry, by the record that names each and its hash, with the claimed length;
    /// and their hashes. All are pulled before the import (@fable-reviewer, 4). Everything held for a pull goes with
    /// it: a restart, a new source or its end drops it.
    named: BTreeMap<(LeafKey, Hash), usize>,
    named_hashes: BTreeSet<Hash>,
    image: Option<PhysicsImage>,
    bytes: u64,
    /// (Regions, step 2) It takes the asker's surroundings first ([`place`]).
    place: Option<Box<Place>>,
}

/// The physics a pull takes by group (Isolation Invariance, step 18).
#[derive(Default)]
struct Groups {
    /// The signed root's `physics_global`, from a verified node: what the groups and the rest of mine must hash to.
    global: Hash,
    /// A body of each group, and each static body, that only one side has or that differ. A group's leaf goes by its least
    /// member, which says nothing about who else is in it, so whoever I drop with a group of mine is asked for too.
    ids: BTreeSet<ObjectId>,
    /// Requests sent.
    rounds: u32,
    /// They are in my state's physics, which hash as signed.
    taken: bool,
}

/// How often the groups may be asked for again, for bodies that mine held and the source's didn't: past that the whole image
/// is fetched. Each time names all of them again.
const GROUP_ROUNDS: u32 = 4;

impl Repair {
    /// Whether something of its source's is awaited.
    fn asks(&self) -> bool {
        let asked = match &self.phase {
            Phase::Tree(d) => !d.flying.is_empty(),
            Phase::Importing | Phase::Groups { asked: false } | Phase::Portion { .. } => false,
            _ => !self.due,
        };
        asked && self.base != PullBase::Making
    }

    /// Takes the whole physics image after all.
    fn whole_physics(&mut self, domain: DomainId) {
        self.groups = None;
        self.physics = Some(domain);
    }
    /// (By cell) The descent is done: a thing of mine that wasn't seen in the source's tree goes, with its parts. What isn't
    /// walked is the same on both sides, and a thing lies in one cell only, so a thing noted as gone from there is nowhere
    /// else in a part that was left out.
    fn settle_things(&mut self, tree: Option<&dyn Tree>, domain: DomainId) {
        let (gone, seen) = std::mem::take(&mut self.things);
        for t in gone.difference(&seen) {
            self.absent.insert(LeafKey::Placed(*t));
            gone_outside(tree, domain, Placed::Thing(*t), &[], self);
        }
    }
    /// The phase that fetches the physics, if they are still to be had.
    fn physics_phase(&self) -> Option<Phase> {
        match &self.groups {
            Some(g) if !g.taken => Some(Phase::Groups { asked: false }),
            _ => (self.physics.is_some() && self.image.is_none()).then_some(Phase::Physics),
        }
    }
    /// Only what differs from a state of mine is fetched.
    fn onto_own(&self) -> bool {
        self.base == PullBase::Ready
    }
    fn first_phase(&self) -> Phase {
        let what = Wanted::Path { path: TreePath::World, bare: false };
        let world = Want { what, hash: self.target, above: Above::default(), lies: None };
        Phase::Tree(Descent { paths: VecDeque::from([world]), ..Descent::default() })
    }
    fn parts_left(&self) -> bool {
        !self.named.is_empty() || self.large.values().any(|p| p.missing().is_some())
    }
}

/// A byte bucket, held in byte-nanoseconds so that no part of a byte earned is lost (4.2, step 2).
#[derive(Clone, Copy, Debug)]
struct Bucket {
    units: i128,
    last: HostTime,
}

const NS: i128 = 1_000_000_000;

impl Bucket {
    fn full(burst: u64, now: HostTime) -> Bucket {
        Bucket { units: i128::from(burst) * NS, last: now }
    }
    fn refill(&mut self, burst: u64, rate: u64, now: HostTime) {
        if now.0 > self.last.0 {
            let dt = i128::from(now.0 - self.last.0);
            self.units = (self.units + dt * i128::from(rate)).min(i128::from(burst) * NS);
            self.last = now;
        }
    }
    /// Nanoseconds until the bucket is above zero.
    fn wait_ns(&self, rate: u64) -> i128 {
        if self.units > 0 { 0 } else { (1 - self.units + i128::from(rate.max(1)) - 1) / i128::from(rate.max(1)) }
    }
    fn take(&mut self, bytes: usize) {
        self.units -= bytes as i128 * NS;
    }
}

/// Whether to serve a request.
enum Serve {
    Yes,
    NotHeld,
    Busy(u64),
}

/// How fast a line has to bring a world for its pull to go on past [`Config::t_serve`], in bytes a second over [`FLOW_OVER`]: what
/// asks for ever and takes little holds a state of mine for nothing.
const FLOW_LEAST: u64 = 32 << 10;
const FLOW_OVER: Duration = Duration::from_secs(10);
/// How long nothing may be asked for between two such stretches without counting: the asker is at work on what it has.
const FLOW_STILL: Duration = Duration::from_secs(60);
/// How many times [`Config::t_serve`] a pull may take at that speed: an hour.
const LONG_SERVE: u32 = 12;

/// What a link carries of the repair lane, looked at each [`FLOW_OVER`].
#[derive(Clone, Copy, Debug, Default)]
struct Flow {
    from: Option<(HostTime, u64)>,
    /// The last such stretch carried enough.
    fast: bool,
    /// When it was last looked at, and for how long nothing was owed since the last stretch that carried enough.
    seen: Option<HostTime>,
    still: Duration,
}

impl Flow {
    /// `total` bytes so far on this connection; less than before is a new one's. `owed`: something asked for is still to come.
    fn carried(&mut self, total: u64, owed: bool, now: HostTime) {
        let passed = now.0.saturating_sub(self.seen.replace(now).unwrap_or(now).0).max(0);
        if let Some((at, was)) = self.from.filter(|(_, was)| total >= *was) {
            if !owed && self.still < FLOW_STILL {
                // It says nothing of the line.
                let passed = Duration::from_nanos(passed as u64);
                self.still += passed;
                self.from = Some((at.plus(passed), was));
                return;
            }
            if now < at.plus(FLOW_OVER) {
                return;
            }
            self.fast = total - was >= FLOW_LEAST * FLOW_OVER.as_secs();
            if self.fast {
                self.still = Duration::ZERO;
            }
        }
        self.from = Some((now, total));
    }

    /// How long a pull over it may take in all.
    fn most(&self, t_serve: Duration) -> Duration {
        if self.fast { t_serve * LONG_SERVE } else { t_serve }
    }
}

/// One root's open serve to one peer (divergence.md 4.5a).
#[derive(Clone, Copy, Debug)]
struct Open {
    first: HostTime,
    /// When the image was offered, the peer last asked, or a reply owed to it last moved ([`Diverge::link_progress`]).
    moved: HostTime,
    /// Offered since the last tick: `moved` is that tick's time, not the ask's, which may be long ago.
    offered: bool,
    /// The link's `repair_out` and `repair_owed` as last seen.
    link: Option<(u64, u64)>,
    flow: Flow,
}

/// The open serves one peer may hold (divergence.md 4.2's fetch time): the newest, and the one it may still be finishing.
const SERVES_PER_PEER: usize = 2;

/// The height a signed image's key takes in the replica's [`CutImport`], whose seam type still names a cut: no cut has
/// it (a cut's height counted final cuts from genesis).
const SIGNED_HEIGHT: u64 = u64::MAX;

/// When a member whose part of my physics is still being made may ask for another.
const PART_RETRY_US: u64 = 100_000;

pub struct Diverge {
    pub(crate) cfg: Config,
    pub(crate) me: MemberKey,
    /// The pull of a signed image under way ([`crate::image`]).
    repair: Option<Repair>,
    /// (The bundle-only diff, divergence.md 6) A desync take's image frame, from its re-run job's start until the
    /// replica answers the leaves my state differed in there ([`Diverge::diff_take`]).
    take_diff: Option<Frame>,
    /// (The bundle-only diff) The frame whose state a take's pull pinned on the replica ([`Replica::keep_diff_base`]),
    /// released once neither the pull nor its diff is under way.
    pub(crate) diff_pin: Option<Frame>,
    /// The replica keeps a state of mine for a pull ([`Replica::pull_base`]): let go when the pull has ended.
    base_kept: bool,
    /// The session's present set ([`Diverge::set_members`]): asks from anyone else are refused, and pair states with
    /// anyone else are left out.
    pub(crate) members: Vec<MemberKey>,
    /// Those of them who are only joining and have no world of their own yet ([`Diverge::set_joining`]).
    pub(crate) joining: BTreeSet<MemberKey>,
    /// The line this machine's session is on ([`Diverge::set_line`]): an ask or a reply for another line is stale.
    pub(crate) line: Option<LineId>,
    /// Roots I serve: an image served at a signed frame, under its key, while a serve names it.
    pub(crate) servable: BTreeMap<Hash, Key>,
    buckets: BTreeMap<MemberKey, Bucket>,
    /// My copy of each source's bucket for me: requests are paced so that an honest pull is never refused.
    ask_buckets: BTreeMap<MemberKey, Bucket>,
    /// When each peer was last served each root's physics image.
    physics_served: BTreeMap<(MemberKey, Hash), HostTime>,
    /// Donor side: the answers from my trees that are still being made ([`Diverge::serve_answers`]).
    making: Vec<Making>,
    /// The number of the last request this machine sent for a part of a tree: counted on over all pulls, so a late answer to
    /// an earlier one never passes for this one's.
    last_re: u32,
    /// Donor side: the part of my physics that each member asked for and my replica still makes.
    parts: BTreeMap<MemberKey, (Key, Hash, Receiver<Bytes>)>,
    /// Roots this machine is serving a peer (divergence.md 4.5a): named to the replica ([`Replica::set_served`]) so
    /// their state stays held while a pull runs, within [`Diverge::name_served`]'s bounds.
    serving: BTreeMap<(MemberKey, Hash), Open>,
    /// What [`Replica::set_served`] was last told.
    served_named: Vec<Hash>,
    /// Per peer, the last export for its blob pulls (`false`) and its piece pulls (`true`).
    exports: BTreeMap<(MemberKey, bool), Export>,
    /// Blobs pulls have hashed, kept across attempts so a failed pull's next attempt asks only for the rest [C]: at
    /// most `R_MAX` bytes, dropped once a pull imports.
    blob_cache: BTreeMap<Hash, Bytes>,
    blob_cache_bytes: usize,
    pub(crate) counters: Counters,
    pub(crate) events: Vec<DivergeEvent>,
    /// Plain information for the log that is no seam event (`notes`).
    pub(crate) notes: Vec<String>,
    pub(crate) actions: Vec<Action>,
    out: Vec<Outgoing>,
    /// M2 F5's image at a signed frame ([`crate::image`]): the joiner's fetch, the donor's open asks, and the events.
    pub(crate) images: crate::image::Images,
    /// (Regions, step 3c) What is fetched cell by cell, and what is wanted of this member ([`crate::cells`]).
    pub(crate) cells: crate::cells::Cells,
    /// (Regions, step 4) How changes ended in places their players have left.
    pub ended: crate::ended::Ended,
    /// (Regions, step 4) What is fetched of a time apart, and what is wanted of this member ([`crate::apart`]).
    pub(crate) apart: crate::apart::ApartPlayers,
    /// (Regions, step S) Its messages for storing far places ([`crate::storing`]).
    pub(crate) storing: crate::storing::Storing,
    /// Who has which state of this member's, and what it asks of theirs ([`crate::exchange`]).
    pub(crate) exchange: crate::exchange::Exchange,
    /// (M3 A8, 1c-4) The members' merge reports not read by the driver yet ([`Diverge::merge_reports`]).
    pub(crate) merge_reports: Vec<(MemberKey, Vec<crate::merging::MergeRow>)>,
    /// When each sender's last one was read.
    pub(crate) merge_read: BTreeMap<MemberKey, HostTime>,
    /// (M2 F6) The desync episode under way, if any ([`crate::desync`]).
    pub(crate) episode: Option<crate::desync::Episode>,
    /// (M2 F6) Modules the embedding failed to build here ([`Diverge::module_build_failed`]): a desync while one is
    /// active is the build-asymmetry case, not a world to take.
    pub(crate) build_failed: BTreeSet<Hash>,
    /// (M2 F6) The lowest frame from which this machine knows its world lacks something it couldn't apply (a lost late
    /// action), as the replica said at the last tick: its images there are refused, and its self-check fails
    /// (@coordinator-opus's rulings, 2026-12-10).
    pub(crate) unapplied: Option<Frame>,
    /// The lowest frame whose history this machine gave up for good, no member having it to give
    /// ([`Diverge::history_given_up`]): its world lacks actions from there. A failed self-check, as `unapplied` is, until
    /// a world went in or an episode ended in step.
    pub(crate) given_up: Option<Frame>,
    /// (S1, the no-keeper serve guard) The lowest frame from which this machine's images are refused
    /// (`crate::desync::unservable`): `unapplied`, or the lowest stamp of an entry its world lacks, as the replica said
    /// at the last tick.
    pub(crate) unservable: Option<Frame>,
    #[cfg(feature = "mutants")]
    pub mutant: Option<Mutant>,
}

impl Diverge {
    pub fn new(me: MemberKey, cfg: Config) -> Self {
        Diverge {
            cfg,
            me,
            repair: None,
            take_diff: None,
            diff_pin: None,
            base_kept: false,
            members: Vec::new(),
            joining: BTreeSet::new(),
            line: None,
            servable: BTreeMap::new(),
            buckets: BTreeMap::new(),
            ask_buckets: BTreeMap::new(),
            physics_served: BTreeMap::new(),
            making: Vec::new(),
            last_re: 0,
            parts: BTreeMap::new(),
            serving: BTreeMap::new(),
            served_named: Vec::new(),
            exports: BTreeMap::new(),
            blob_cache: BTreeMap::new(),
            blob_cache_bytes: 0,
            counters: Counters::default(),
            events: Vec::new(),
            notes: Vec::new(),
            actions: Vec::new(),
            out: Vec::new(),
            images: crate::image::Images::default(),
            cells: Default::default(),
            ended: Default::default(),
            apart: Default::default(),
            storing: Default::default(),
            exchange: Default::default(),
            merge_reports: Vec::new(),
            merge_read: BTreeMap::new(),
            episode: None,
            build_failed: BTreeSet::new(),
            unapplied: None,
            given_up: None,
            unservable: None,
            #[cfg(feature = "mutants")]
            mutant: None,
        }
    }

    fn mutated(&self, m: Mutant) -> bool {
        #[cfg(feature = "mutants")]
        return self.mutant == Some(m);
        #[cfg(not(feature = "mutants"))]
        {
            let _ = m;
            false
        }
    }

    pub fn counters(&self) -> &Counters {
        &self.counters
    }

    /// The session's present set, each tick (pe-agree's `present()`): an ask from a key outside it is refused
    /// (`NotPresent`, F6 piece C), and its pairs are left out of the desync's rules.
    pub fn set_members(&mut self, members: &[MemberKey]) {
        self.members.clear();
        self.members.extend_from_slice(members);
        self.forget_asks_of_gone();
        // Nobody is present before a joiner's world has started: not known yet, and what it asked for to start with counts.
        if !members.is_empty() {
            self.cells.only_with(&self.members);
        }
        self.ended.only_with(&self.members);
        self.apart.only_with(&self.members);
        self.storing.only_with(&self.members);
        self.exchange.only_with(&self.members);
    }

    /// The members who are only joining, each tick, as the driver sees it: they take a world to begin with, not in place of
    /// theirs, so an ask of theirs waits for a take of mine instead of failing.
    pub fn set_joining(&mut self, joining: BTreeSet<MemberKey>) {
        self.joining = joining;
    }

    /// The session's line, each tick (pe-agree's `line()`): asks and replies on another line are stale.
    pub fn set_line(&mut self, line: LineId) {
        self.line = Some(line);
    }

    pub fn line(&self) -> Option<LineId> {
        self.line
    }

    /// Trace events, for the harness and pe-app's log.
    pub fn events(&mut self) -> Vec<DivergeEvent> {
        std::mem::take(&mut self.events)
    }

    /// Plain information for the log, beside [`Self::events`]: what happened but is neither a seam event nor a
    /// failure, such as a repair a root split overtook (5).
    pub fn notes(&mut self) -> Vec<String> {
        std::mem::take(&mut self.notes)
    }

    /// What the driver must do.
    pub fn actions(&mut self) -> Vec<Action> {
        std::mem::take(&mut self.actions)
    }

    /// The modules whose build failed here, as the embedding knows them now (level-triggered): one that built since
    /// leaves the set.
    pub fn set_builds_failed(&mut self, modules: &[Hash]) {
        self.build_failed = modules.iter().copied().collect();
    }

    /// The embedding's build service failed to build `module` here (logic.md 6.2b). A desync while it is active is the
    /// build-asymmetry case: no world is taken for it at any n (a taken world still activates it), the episode stands,
    /// and the notice names the module (@coordinator-opus's ruling, 2026-12-10). The member's leave is the
    /// build-asymmetry item's, not built here.
    pub fn module_build_failed(&mut self, module: Hash) {
        self.build_failed.insert(module);
    }

    /// Time out a silent source, advance the desync episode, and hand over what is to be sent.
    pub fn tick(
        &mut self,
        now: HostTime,
        clock: &dyn FrameClock,
        replica: &mut dyn Replica,
        source: &mut dyn EntrySource,
    ) -> Vec<Outgoing> {
        for s in self.serving.values_mut() {
            if std::mem::take(&mut s.offered) {
                s.moved = now;
            }
        }
        self.name_served(replica, now);
        self.unapplied = crate::desync::unapplied(replica);
        self.unservable = crate::desync::unservable(replica);
        if matches!(self.repair.as_ref().map(|r| &r.phase), Some(Phase::Importing)) {
            self.try_import(None, replica, source, now, clock);
        }
        self.diff_take(replica);
        self.pull_base_tick(replica, now);
        self.groups_tick(replica, source, now, clock);
        self.portion_tick(replica, source, now);
        self.serve_parts();
        self.serve_answers();
        if self.repair.as_ref().is_some_and(|r| r.due) {
            self.ask(now);
        }
        // What was turned away went back to the list, and nothing of it may be to be asked for by now: the body went on, or
        // something close is in hand and goes first. No answer comes that would say so.
        let still = |r: &Repair| {
            matches!(&r.phase, Phase::Tree(d) if d.done()) && !r.due && r.place.as_ref().is_some_and(|p| !p.open())
        };
        if self.repair.as_ref().is_some_and(still) && self.ring_done(replica, source, now) {
            self.descent_done(replica, source, now, clock);
        }
        // A whole image is waited for as long as its source's re-serve window (`t_join_peer`): a requester that gave
        // up sooner would ask again inside the window (F1 of the M1 redo; 4.1). Record replies wait as long: up to
        // `reply_budget` of records and their blobs, which pe-net delivers only whole.
        // (The 12-21 test's point 7) pe-net loses no reply, so one that hasn't come from a source that is alive is on its
        // way, behind the source's own entries on a busy link: it is waited for while more of it arrives, and up to
        // `t_join` when nothing does. Asking again would only queue a second copy behind the first. And whatever
        // arrives, at most until an honest donor has closed the serve, plus `t_join` for its last reply: the bytes
        // counted are all the source sends on the lane, its own requests too (@diverge-eng).
        let (wait, whole) = (self.cfg.t_join_peer, self.cfg.t_join);
        let t_serve = self.cfg.t_serve;
        let silent = |r: &Repair| {
            let waiting = r.asks();
            let quiet = now > r.sent_at.max(r.heard_at).plus(wait) || now > r.sent_at.plus(whole);
            waiting && (quiet || now > r.asked_at.plus(r.flow.most(t_serve) + whole))
        };
        if let Some(r) = self.repair.as_ref().filter(|r| silent(r)) {
            let quiet = |t: HostTime| now.0.saturating_sub(t.0) / 1_000_000;
            self.notes.push(format!(
                "an image's source was left while {} was awaited: {} ms since it was first asked, {} ms since its last \
                 answer or more of one, {} ms since any message of its",
                r.phase.name(),
                quiet(r.asked_at),
                quiet(r.sent_at),
                quiet(r.heard_at.max(r.sent_at)),
            ));
            self.source_fault(LostWhy::Silent, replica, source, now, clock);
        }
        self.step_episode(replica, source, now, clock);
        if let Some(line) = self.line {
            for (to, msg) in self
                .cells
                .tick(line, now)
                .into_iter()
                .chain(self.apart.tick(now))
                .chain(self.storing.tick(now))
                .chain(self.exchange.tick(now))
            {
                self.send(to, msg);
            }
        }
        std::mem::take(&mut self.out)
    }

    /// A message of `from`'s arrived, on any lane: it is alive. A pull from it then waits for a reply still on its way
    /// (`t_join_peer`).
    pub fn heard(&mut self, from: PeerId, now: HostTime) {
        if let Some(r) = self.repair.as_mut().filter(|r| r.sources[r.src] == from) {
            r.heard_at = now;
        }
    }

    /// The members whose link's repair traffic matters now ([`Diverge::link_progress`]): the source of the pull under
    /// way, and those this machine serves.
    pub fn link_peers(&self) -> Vec<MemberKey> {
        let mut v: Vec<MemberKey> = self.serving.keys().map(|k| k.0).collect();
        v.extend(self.repair.as_ref().map(|r| r.sources[r.src]));
        v.sort();
        v.dedup();
        v
    }

    /// `peer`'s link as pe-net reports it, each tick. More of a reply arriving (`LinkStats::repair_in`) restarts the
    /// pull's wait. A reply this machine owes the peer (`repair_owed`) keeps its serves open while it moves
    /// (`repair_out`), since the peer can't ask for the next part before this one is in.
    pub fn link_progress(&mut self, peer: MemberKey, link: &LinkStats, now: HostTime) {
        if let Some(r) = self.repair.as_mut().filter(|r| r.sources[r.src] == peer) {
            // Less than counted is a new connection's: it carries the reply again from its start.
            if r.arrived.is_some_and(|a| a != link.repair_in) {
                r.sent_at = now;
            }
            r.arrived = Some(link.repair_in);
            let asks = r.asks();
            r.flow.carried(link.repair_in, asks, now);
        }
        let seen = (link.repair_out, link.repair_owed);
        for (_, open) in self.serving.iter_mut().filter(|((k, _), _)| *k == peer) {
            if open.link.is_some_and(|l| l != seen) {
                open.moved = now;
            }
            open.link = Some(seen);
            open.flow.carried(link.repair_out, link.repair_owed > 0, now);
        }
    }

    /// A message on the repair lane.
    pub fn receive(
        &mut self,
        from: PeerId,
        bytes: &[u8],
        replica: &mut dyn Replica,
        source: &mut dyn EntrySource,
        now: HostTime,
        clock: &dyn FrameClock,
    ) -> Result<(), Fault> {
        let r = self.receive_one(from, bytes, replica, source, now, clock);
        // A serve that started here is named to the replica at once, before its next finalize could release it.
        self.name_served(replica, now);
        r
    }

    /// (M2 F6) An image is being served to `peer` (a serve open with it).
    pub(crate) fn serving_to(&self, peer: MemberKey) -> bool {
        self.serving.keys().any(|(k, _)| *k == peer)
    }

    /// Names the roots under an open serve to the replica (S2 v1.9 `set_served`, level-triggered), after dropping
    /// serves past their bounds: `t_join` since the offer, the peer's last request or the last movement of a reply to it,
    /// and `t_serve` in all, or longer on a line that carries enough ([`Flow`]). Told again only when the list changes.
    pub(crate) fn name_served(&mut self, replica: &mut dyn Replica, now: HostTime) {
        let (still, most) = (self.cfg.t_join, self.cfg.t_serve);
        self.serving.retain(|_, s| now <= s.moved.plus(still) && now <= s.first.plus(s.flow.most(most)));
        let serving = &self.serving;
        self.exports.retain(|k, e| serving.contains_key(&(k.0, e.root)));
        // An image served at a signed frame is servable only while a serve names it (@neon-reviewer's 2): nothing else
        // ages it out.
        let served: BTreeSet<Hash> = self.serving.keys().map(|k| k.1).collect();
        self.servable.retain(|r, _| served.contains(r));
        let servable = &self.servable;
        self.physics_served.retain(|(_, r), _| servable.contains_key(r));
        let mut roots: Vec<Hash> = self.serving.keys().map(|k| k.1).collect();
        roots.sort();
        roots.dedup();
        if roots != self.served_named {
            replica.set_served(&roots);
            self.served_named = roots;
        }
    }

    fn receive_one(
        &mut self,
        from: PeerId,
        bytes: &[u8],
        replica: &mut dyn Replica,
        source: &mut dyn EntrySource,
        now: HostTime,
        clock: &dyn FrameClock,
    ) -> Result<(), Fault> {
        let msg = match Msg::decode(bytes) {
            Ok(m) => m,
            Err(e) => {
                self.counters.bad_messages += 1;
                return Err(Fault { from, author: None, kind: FaultKind::Malformed, detail: format!("repair: {e:?}") });
            }
        };
        match msg {
            Msg::NodeRequest { at, root, re, paths } => {
                self.make_answer(from, (at, root, re), Asked::Paths(paths), replica, now);
            }
            Msg::NearRequest { at, root, re, most, near, paths } => {
                self.make_answer(from, (at, root, re), Asked::Near(paths, near, most as usize), replica, now);
            }
            Msg::ThingsRequest { at, root, re, ids } => {
                self.make_answer(from, (at, root, re), Asked::Things(ids), replica, now);
            }
            Msg::RecordRequest { at, root, re, keys } => {
                self.make_answer(from, (at, root, re), Asked::Keys(keys), replica, now);
            }
            Msg::BlobRequest { at: cut, root, wants } => {
                if !self.may_serve(from, cut, root, 0, now) {
                    return Ok(());
                }
                // Only a blob that the record named with it references at this root: the source is no fetch-by-hash
                // server (@fable-reviewer, 5). Any other, or one it no longer holds, is `NotHeld` (6).
                let blobs = match replica.tree(&root) {
                    None => None,
                    Some(t) => {
                        let mut got = Vec::with_capacity(wants.len());
                        for (k, h) in &wants {
                            match self.exported(from, root, *k, false, &*t).blobs.get(h) {
                                Some(b) => got.push(b.clone()),
                                None => break,
                            }
                        }
                        (got.len() == wants.len()).then_some(got)
                    }
                };
                match blobs {
                    Some(blobs) => {
                        for blobs in split_to_fit(blobs, self.cfg.reply_budget, |b| blob_size(b)) {
                            self.serve(from, Msg::BlobReply { at: cut, root, blobs });
                        }
                    }
                    None => self.not_held(from, cut, root),
                }
            }
            Msg::PieceRequest { at: cut, root, key, first, count } => {
                if !self.may_serve(from, cut, root, 0, now) {
                    return Ok(());
                }
                let record = match replica.tree(&root) {
                    None => None,
                    Some(t) => self.exported(from, root, key, true, &*t).record.clone(),
                };
                let pieces = record.and_then(|b| {
                    let (first, n) = (first as usize, pieces_of(b.len()));
                    let end = n.min(first.saturating_add(count as usize));
                    (first < end).then(|| {
                        (first..end).map(|i| (i, b.slice(i * PIECE..i * PIECE + piece_len(b.len(), i)))).collect()
                    })
                });
                match pieces {
                    Some(pieces) => {
                        for part in split_to_fit(pieces, self.cfg.reply_budget, |p: &(usize, Bytes)| blob_size(&p.1)) {
                            let first = part[0].0 as u32;
                            let pieces = part.into_iter().map(|p| p.1).collect();
                            self.serve(from, Msg::PieceReply { at: cut, root, key, first, pieces });
                        }
                    }
                    None => self.not_held(from, cut, root),
                }
            }
            Msg::PhysicsRequest { at: cut, root } => {
                if !self.may_serve(from, cut, root, 0, now) {
                    return Ok(());
                }
                // One image per peer and root, and again only after `t_join_peer`. A requester that asks sooner
                // is told `Busy` for the rest of that window, not `NotHeld`: at n = 2 this is a repair's only source,
                // and a `NotHeld` would fail the rung at every attempt (F1 of the M1 redo). A join or repair that
                // timed out a slow image and asked again past the window is served (4.1, 4.5).
                let again = self.cfg.t_join_peer;
                if let Some(t) = self.physics_served.get(&(from, root)).copied()
                    && now < t.plus(again)
                {
                    self.counters.serve_refused += 1;
                    let left = u64::try_from(t.plus(again).0.saturating_sub(now.0)).unwrap_or(0);
                    let retry_after_us = left.div_ceil(1000).max(1);
                    self.send(from, Msg::Busy { at: cut, root, re: 0, retry_after_us });
                    return Ok(());
                }
                match replica.physics_image(&root) {
                    Some(image) => {
                        // Counted as served only when it is: a `Busy` while replaying is asked again soon.
                        self.physics_served.insert((from, root), now);
                        self.notes.push(format!("served a physics image of {} bytes", image.bytes.len()));
                        self.serve(from, Msg::PhysicsReply { at: cut, root, image });
                    }
                    None => self.not_held(from, cut, root),
                }
            }
            // (Isolation Invariance, step 18) Only some of its physics: within the asker's bytes, as its records are.
            Msg::GroupsRequest { at: cut, root, ids } => {
                if !self.may_serve(from, cut, root, 0, now) {
                    return Ok(());
                }
                // One at a time for each member: each takes the replica a thread.
                if self.parts.contains_key(&from) {
                    self.send(from, Msg::Busy { at: cut, root, re: 0, retry_after_us: PART_RETRY_US });
                    return Ok(());
                }
                match replica.physics_part(&root, &ids) {
                    Some(part) => {
                        self.parts.insert(from, (cut, root, part));
                        self.serve_parts();
                    }
                    None => self.not_held(from, cut, root),
                }
            }
            // M2 F5's image at a signed frame (`crate::image`).
            Msg::ImageAsk { at, at_least, .. } => self.on_image_ask(from, at, at_least, now),
            offer @ Msg::ImageAt { .. } => self.on_image_at(from, offer),
            Msg::ImageRefused { at, why, .. } => self.on_image_refused(from, at.line, why),
            Msg::Merging { at, rows, .. } => self.on_merging(from, at.line, rows),
            // Words for the player, and nothing of a repair ([`crate::ended`]).
            Msg::EndedAsk { at, entries, .. } => {
                if self.line == Some(at.line) && self.members.contains(&from) {
                    self.ended.answering.on_ask(from, &entries);
                }
            }
            Msg::EndedTold { at, ends, .. } => {
                if self.line == Some(at.line) {
                    self.ended.on_told(now, from, &ends);
                }
            }
            Msg::CellsRequest { at, re, zone, cells, guessed, only_hashes, old, far, most, .. } => {
                if self.line == Some(at.line) && self.members.contains(&from) {
                    self.cells.on_request(from, (re, at.frame, zone), (cells, guessed), (only_hashes, old, far), most);
                } else if self.line == Some(at.line) && self.members.is_empty() {
                    // This member's world hasn't started, so it knows nobody yet: the other one may be joining as well.
                    self.cells.has_no_world(at.line, (from, re, at.frame), &cells);
                }
            }
            Msg::CellsReply { at, re, part, says, proof, bytes, .. } => {
                let of_this_line = self.line == Some(at.line);
                if !(of_this_line && self.cells.on_reply(from, (re, at.frame), part, (says, proof), &bytes, now)) {
                    self.counters.stale_replies += 1;
                }
            }
            Msg::PartsAsk { at, re, parts, .. } => {
                if self.line == Some(at.line) && self.members.contains(&from) {
                    self.cells.on_parts_asked((from, re), at, &parts, now);
                }
            }
            Msg::PartsGiven { at, re, lens, bytes, .. } => {
                if !(self.line == Some(at.line) && self.cells.on_parts((from, re), (&lens, &bytes), now)) {
                    self.counters.stale_replies += 1;
                }
            }
            Msg::StoreAsk { at, re, since, on, call, .. } => {
                if self.line == Some(at.line) && self.members.contains(&from) {
                    match call {
                        true => self.exchange.on_call(from),
                        false => self.exchange.on_ask(from, crate::storing::Asked { re, since, on }),
                    }
                }
            }
            Msg::StoreSays { at, re, all, more, cells, .. } => {
                let of_this_line = self.line == Some(at.line);
                let says = crate::storing::SaysChanged { at: at.frame, all, more, cells };
                if !(of_this_line && self.exchange.on_says(from, re, says, now)) {
                    self.counters.stale_replies += 1;
                }
            }
            Msg::QuietAsk { at, root, re, cubes, cells } => {
                if self.line == Some(at.line) && self.members.contains(&from) {
                    self.exchange.on_quiet_ask(from, crate::quiet::Asks { at: at.frame, root, re, cubes, cells });
                }
            }
            Msg::QuietSays { at, root, re, nodes, unsure } => {
                let of_this_line = self.line == Some(at.line);
                let says = crate::quiet::Says { at: at.frame, root, re, nodes, unsure };
                if !(of_this_line && self.exchange.on_quiet_says(at.line, from, says, now)) {
                    self.counters.stale_replies += 1;
                }
            }
            Msg::Stored { at, cells, .. } => {
                if self.line == Some(at.line) && self.members.contains(&from) {
                    self.storing.on_stored(from, at.frame, &cells);
                }
            }
            Msg::CellsChanged { at, cells, .. } => {
                if self.line == Some(at.line) && self.members.contains(&from) {
                    self.cells.on_changed(from, cells);
                }
            }
            Msg::ApartRequest { at, re, of, old, ask, .. } => {
                if self.line == Some(at.line) && self.members.contains(&from) {
                    self.apart.on_request(from, re, crate::apart::ApartOf { of, old, from: at.frame, ask });
                }
            }
            Msg::Went { at, went, .. } => {
                if self.line == Some(at.line) && self.members.contains(&from) {
                    self.apart.on_went(from, at.frame, went);
                }
            }
            Msg::Stays { at, kept, .. } => {
                if self.line == Some(at.line) && self.members.contains(&from) {
                    self.apart.on_stays(from, kept);
                }
            }
            Msg::Copies { at, got, copies, .. } => {
                if self.line == Some(at.line) && self.members.contains(&from) {
                    self.apart.on_copies(from, got, copies);
                }
            }
            Msg::ApartReply { at, re, part, word, bytes, .. } => {
                let of_this_line = self.line == Some(at.line);
                if !(of_this_line && self.apart.on_reply(from, (re, at.frame), part, word, &bytes, now)) {
                    self.counters.stale_replies += 1;
                }
            }
            reply => {
                let (at, root) = reply.head();
                let expected =
                    self.repair.as_ref().is_some_and(|r| r.sources[r.src] == from && r.at == at && r.target == root);
                // While the replica imports, every part is in hand: a late `NotHeld`, `Busy` or reply from the source
                // (an earlier attempt's, crossing the image it already sent) is stale, not a fault (@engine-architect,
                // F1 race (d)).
                if !expected || matches!(self.repair.as_ref().map(|r| &r.phase), Some(Phase::Importing)) {
                    self.counters.stale_replies += 1;
                    return Ok(());
                }
                if !matches!(reply, Msg::Busy { .. } | Msg::NotHeld { .. }) {
                    // Pacing: what the source took from its bucket for me, I take from my copy of it.
                    let (burst, _) = self.ask_budget();
                    self.ask_buckets.entry(from).or_insert_with(|| Bucket::full(burst, now)).take(bytes.len());
                }
                match reply {
                    Msg::Busy { re, retry_after_us, .. } => {
                        self.on_busy((re, retry_after_us), replica, source, now, clock)
                    }
                    Msg::NodeReply { re, part, .. } | Msg::RecordReply { re, part, .. } => {
                        self.on_part((re, part, bytes.len()), reply, replica, source, now, clock)
                    }
                    Msg::BlobReply { blobs, .. } => self.on_blobs(blobs, replica, source, now, clock),
                    Msg::PieceReply { key, first, pieces, .. } => {
                        self.on_pieces((key, first, pieces), replica, source, now, clock)
                    }
                    Msg::PhysicsReply { image, .. } => self.on_physics(image, replica, source, now, clock),
                    Msg::GroupsReply { part, .. } => self.on_groups(part, replica, source, now, clock),
                    _ => self.source_fault(LostWhy::NotHeld, replica, source, now, clock),
                }
            }
        }
        Ok(())
    }

    // ---- serving -------------------------------------------------------------------------------------------------

    /// Has the answer to a request for nodes or records made from the root's tree, beside this thread where the replica can
    /// ([`Replica::with_tree`]): its size follows what was asked for.
    fn make_answer(
        &mut self,
        to: MemberKey,
        head: (Key, Hash, u32),
        asked: Asked,
        replica: &mut dyn Replica,
        now: HostTime,
    ) {
        let (at, root, re) = head;
        if !self.may_serve(to, at, root, re, now) {
            return;
        }
        if self.making.iter().filter(|m| m.to == to).count() >= ASKED_AT_ONCE {
            self.counters.serve_refused += 1;
            self.send(to, Msg::Busy { at, root, re, retry_after_us: PART_RETRY_US });
            return;
        }
        let (send, answer) = std::sync::mpsc::channel();
        let (budget, most) = (self.cfg.reply_budget, self.cfg.answer_max);
        let job = Box::new(move |t: &dyn Tree| drop(send.send(answer_of(t, head, asked, budget, most))));
        if !replica.with_tree(&root, job) {
            return self.not_held(to, at, root);
        }
        self.making.push(Making { to, at, root, re, answer });
        self.serve_answers();
    }

    /// Sends the answers that are made by now.
    fn serve_answers(&mut self) {
        for m in std::mem::take(&mut self.making) {
            let answer = match m.answer.try_recv() {
                Ok(a) => a,
                Err(TryRecvError::Empty) => {
                    self.making.push(m);
                    continue;
                }
                Err(TryRecvError::Disconnected) => {
                    self.not_held(m.to, m.at, m.root);
                    continue;
                }
            };
            // The requester pulls oversize records in order of key: the first one's bytes, as exported there, are what its
            // piece requests are served from [C, 4].
            if let Some((key, bytes)) = answer.first_large {
                let e = Export { root: m.root, key, record: Some(bytes), blobs: BTreeMap::new() };
                self.exports.insert((m.to, true), e);
            }
            for msg in answer.msgs {
                if let Msg::RecordReply { records, large, .. } = &msg {
                    self.counters.records_served += (records.len() + large.len()) as u64;
                }
                let what = match &msg {
                    Msg::NodeReply { nodes, .. } => format!("{} nodes, where {MAX_ITEMS} fit", nodes.len()),
                    _ => format!("one record's blobs pass {MAX_ITEMS} names or {MAX_NAMED} bytes"),
                };
                let refused = self.counters.encode_refused;
                self.serve(m.to, msg);
                if self.counters.encode_refused > refused {
                    // One record whose blobs pass `MAX_ITEMS` names or `MAX_NAMED` bytes can't be served (4.2, step 3,
                    // limits; @design-reviewer's L1 on 8e3d7086): say why, for a field run.
                    self.notes.push(format!(
                        "a reply at {:?} to request {} broke a codec limit and was not sent: {what}",
                        m.at, m.re
                    ));
                }
            }
        }
    }

    /// Sends each part asked for that the replica has made by now ([`Replica::physics_part`]).
    fn serve_parts(&mut self) {
        for (to, (at, root, part)) in std::mem::take(&mut self.parts) {
            match part.try_recv() {
                Ok(part) => self.serve(to, Msg::GroupsReply { at, root, part }),
                Err(TryRecvError::Empty) => {
                    self.parts.insert(to, (at, root, part));
                }
                Err(TryRecvError::Disconnected) => self.not_held(to, at, root),
            }
        }
    }

    /// Opens, or refreshes, a serve of `root` to `peer` at `now`. At most `SERVES_PER_PEER` open serves per peer, its
    /// newest (@design-reviewer's L1 on fe61d5f1): a fetch only moves to a newer cut, so an honest peer loses nothing,
    /// and a flooding one can't pin a snapshot per final cut for `t_serve`.
    pub(crate) fn open_serve(&mut self, peer: MemberKey, root: Hash, now: HostTime) {
        let open = Open { first: now, moved: now, offered: false, link: None, flow: Flow::default() };
        self.serving.entry((peer, root)).and_modify(|s| s.moved = now).or_insert(open);
        loop {
            let mine: Vec<Hash> = self.serving.keys().filter(|k| k.0 == peer).map(|k| k.1).collect();
            if mine.len() <= SERVES_PER_PEER {
                break;
            }
            let frame = |r: &Hash| self.servable.get(r).map_or(0, |c| c.frame.0);
            let Some(oldest) = mine.into_iter().min_by_key(frame) else { break };
            self.serving.remove(&(peer, oldest));
        }
    }

    /// The image `peer` asked for is on its way: its serve counts from the next tick on ([`Open::offered`]).
    pub(crate) fn serve_offered(&mut self, peer: MemberKey, root: Hash) {
        if let Some(s) = self.serving.get_mut(&(peer, root)) {
            s.offered = true;
        }
    }

    /// Whether to answer `peer` a request for `root`: only a present member (F6 piece C), only servable roots, and only
    /// while the peer's byte bucket is above zero (the plan's "a flooding member's excess is refused"). Otherwise the
    /// answer is sent here: `NotHeld` for a root not served (or an asker outside the present set), `Busy` with the
    /// wait for a peer over its budget, naming the request by `re`. A refusal is counted.
    fn may_serve(&mut self, peer: MemberKey, cut: Key, root: Hash, re: u32, now: HostTime) -> bool {
        // Keyed by line: a root is served only under the line it was served on.
        let held = self.servable.get(&root).is_some_and(|c| c.line == cut.line) && self.members.contains(&peer);
        let answer = if !held {
            Serve::NotHeld
        } else {
            match self.serve_wait_us(peer, now) {
                None => Serve::Yes,
                Some(us) => Serve::Busy(us),
            }
        };
        match answer {
            Serve::Yes => {
                self.open_serve(peer, root, now);
                return true;
            }
            Serve::NotHeld => self.send(peer, Msg::NotHeld { at: cut, root }),
            Serve::Busy(retry_after_us) => self.send(peer, Msg::Busy { at: cut, root, re, retry_after_us }),
        }
        self.counters.serve_refused += 1;
        false
    }

    /// The wait, in microseconds, before `peer`'s byte bucket is above zero again; `None` when it is now.
    pub(crate) fn serve_wait_us(&mut self, peer: MemberKey, now: HostTime) -> Option<u64> {
        let (burst, rate) = (self.cfg.serve_burst_bytes, self.cfg.serve_rate);
        let b = self.buckets.entry(peer).or_insert_with(|| Bucket::full(burst, now));
        b.refill(burst, rate, now);
        match b.wait_ns(rate) {
            0 => None,
            ns => Some(u64::try_from((ns + 999) / 1000).unwrap_or(u64::MAX)),
        }
    }

    /// M2 F5: a joiner accepted an image ([`Diverge::accept_offer`]): a pull under way goes.
    pub(crate) fn drop_ladder_work(&mut self) {
        self.repair = None;
    }

    /// The answer for a root this member does not hold now.
    fn not_held(&mut self, peer: MemberKey, cut: Key, root: Hash) {
        self.send(peer, Msg::NotHeld { at: cut, root });
    }

    /// What this root's tree exports for `key`, cached for `peer`'s next pull (`pieces`: its record's bytes; else its
    /// blobs by hash).
    fn exported(&mut self, peer: MemberKey, root: Hash, key: LeafKey, pieces: bool, t: &dyn Tree) -> &Export {
        let fresh = self.exports.get(&(peer, pieces)).is_some_and(|e| e.root == root && e.key == key);
        if !fresh {
            let (record, blobs) = if pieces {
                (t.export(&[key]).into_iter().next().map(|r| r.bytes), BTreeMap::new())
            } else {
                (None, t.export_blobs(&[key]).into_iter().map(|b| (Hash::plain(&b), b)).collect())
            };
            self.exports.insert((peer, pieces), Export { root, key, record, blobs });
        }
        &self.exports[&(peer, pieces)]
    }

    /// Send a reply that serves a request, and take its bytes from the peer's bucket.
    fn serve(&mut self, to: PeerId, msg: Msg) {
        let n = self.out.len();
        self.send(to, msg);
        if let Some(o) = self.out.get(n) {
            let len = o.bytes.len();
            if let Some(b) = self.buckets.get_mut(&to) {
                b.take(len);
            }
        }
    }

    /// My copy of a source's bucket: half its burst, refilled a quarter slower, a margin for the two clocks and the
    /// network's jitter.
    fn ask_budget(&self) -> (u64, u64) {
        (self.cfg.serve_burst_bytes / 2, self.cfg.serve_rate / 4 * 3)
    }

    pub(crate) fn send(&mut self, to: PeerId, msg: Msg) {
        match msg.encode() {
            Ok(bytes) => self.out.push(Outgoing { to, lane: Lane::Repair, bytes }),
            Err(_) => self.counters.encode_refused += 1,
        }
    }

    // ---- the pull of a signed image -------------------------------------------------------------------------------

    /// Pull the whole state at `at` (its set's `heads`), whose signed root is `target`, from `sources` in turn: an
    /// accepted image's ([`crate::image`]). A joiner's is fetched whole, and the replica imports it from empty. A history
    /// fetch's (`history`) is compared with a state of mine, and only the leaves that differ are fetched: the cost follows
    /// what differs, not the world (Isolation Invariance, step 18). Its first request goes with [`Self::ask`].
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn start_pull(
        &mut self,
        at: Key,
        heads: Vec<ChainHead>,
        target: Hash,
        sources: Vec<MemberKey>,
        history: bool,
        replica: &mut dyn Replica,
        now: HostTime,
    ) {
        let sources: Vec<MemberKey> = sources.into_iter().filter(|v| *v != self.me).collect();
        if sources.is_empty() {
            self.fail(2, at.frame, "no other member holds the root");
            return;
        }
        let mut rep = Repair {
            at,
            heads,
            target,
            base: PullBase::None,
            sources,
            src: 0,
            due: false,
            retry_at: now,
            busy: 0,
            barren: 0,
            asked_at: now,
            sent_at: now,
            heard_at: now,
            arrived: None,
            flow: Flow::default(),
            phase: Phase::Physics,
            leaves: Vec::new(),
            absent: BTreeSet::new(),
            things: Default::default(),
            physics: None,
            groups: None,
            records: Vec::new(),
            blobs: BTreeMap::new(),
            large: BTreeMap::new(),
            named: BTreeMap::new(),
            named_hashes: BTreeSet::new(),
            image: None,
            bytes: 0,
            place: None,
        };
        rep.phase = rep.first_phase();
        // My state's kept hashes are taken as they are here: rehashing it would go over the whole world on this thread.
        // The replica's job checks them on its own before it patches anything onto that state.
        if history {
            let _ = replica.pull_base(None);
            rep.base = replica.pull_base(Some(at.frame));
            self.base_kept = rep.base != PullBase::None;
        }
        self.counters.pulls_onto_own += u64::from(rep.base != PullBase::None);
        self.repair = Some(rep);
    }

    /// (Isolation Invariance, step 18) The state of mine a pull compares with: its first request goes once that state's
    /// tree is built, and the state is let go when the pull ends.
    fn pull_base_tick(&mut self, replica: &mut dyn Replica, now: HostTime) {
        let Some(rep) = &mut self.repair else {
            if std::mem::take(&mut self.base_kept) {
                let _ = replica.pull_base(None);
            }
            return;
        };
        if rep.base != PullBase::Making {
            return;
        }
        rep.base = replica.pull_base(Some(rep.at.frame));
        if rep.base != PullBase::Making {
            (rep.asked_at, rep.sent_at, rep.heard_at) = (now, now, now);
            self.ask(now);
        }
    }

    /// Send the next requests of the current phase to the current source: of the tree several at once, up to
    /// `window_bytes` under way, of anything else one.
    pub(crate) fn ask(&mut self, now: HostTime) {
        let budget = self.cfg.reply_budget;
        let (burst, rate) = self.ask_budget();
        let Some(rep) = &mut self.repair else { return };
        if matches!(rep.phase, Phase::Importing | Phase::Portion { .. }) || rep.base == PullBase::Making {
            // Nothing to ask a peer: the import is with the replica, or my own tree isn't built yet.
            return;
        }
        // Pace to the source's serving budget (4.2, step 2): a request it would answer `Busy` waits here, and so does
        // one it did answer `Busy`, until the wait it asked for is over.
        let to = rep.sources[rep.src];
        let b = self.ask_buckets.entry(to).or_insert_with(|| Bucket::full(burst, now));
        b.refill(burst, rate, now);
        if matches!(rep.phase, Phase::Tree(_)) {
            return self.ask_tree(to, now);
        }
        rep.due = b.units <= 0 || now < rep.retry_at;
        if rep.due {
            return;
        }
        let (cut, root) = (rep.at, rep.target);
        let msg = match &mut rep.phase {
            Phase::Tree(_) => unreachable!("asked for above"),
            Phase::Parts { asked } => {
                // Pieces first, a record at a time; then blobs, by the record that names each, in batches of about
                // `reply_budget` by their claimed lengths (@fable-reviewer, 3).
                let piece = rep.large.iter().find_map(|(k, p)| p.missing().map(|i| (*k, i, p.pieces.len())));
                if let Some((key, first, n)) = piece {
                    let count = (budget / PIECE).clamp(1, MAX_ITEMS).min(n - first);
                    *asked = Pull::Pieces { key, idx: (first..first + count).collect() };
                    Msg::PieceRequest { at: cut, root, key, first: first as u32, count: count as u32 }
                } else {
                    let mut wants = Vec::new();
                    let mut sum = 0usize;
                    for (&(k, h), &len) in &rep.named {
                        if !wants.is_empty() && (sum + len > budget || wants.len() >= MAX_ITEMS) {
                            break;
                        }
                        wants.push((k, h));
                        sum += len;
                    }
                    *asked = Pull::Blobs(wants.iter().map(|w| w.1).collect());
                    Msg::BlobRequest { at: cut, root, wants }
                }
            }
            Phase::Physics => Msg::PhysicsRequest { at: cut, root },
            Phase::Groups { asked } => {
                // With the replica already ([`Self::groups_tick`]), or nothing to ask for: neither comes here.
                let Some(g) = rep.groups.as_mut().filter(|_| !*asked) else { return };
                *asked = true;
                g.rounds += 1;
                self.counters.group_requests += 1;
                self.counters.groups_asked += g.ids.len() as u64;
                Msg::GroupsRequest { at: cut, root, ids: g.ids.iter().copied().collect() }
            }
            Phase::Bodies { asked } => {
                let Some(p) = rep.place.as_mut().filter(|_| !*asked) else { return };
                *asked = true;
                Msg::GroupsRequest { at: cut, root, ids: p.ask_bodies(self.cfg.answer_max) }
            }
            Phase::Importing | Phase::Portion { .. } => unreachable!("returned above"),
        };
        rep.sent_at = now;
        self.send(to, msg);
    }

    /// [`Self::ask`] for the tree and its records. What is under way counts against the source's budget as if it had come:
    /// asking faster than it serves would only bring more `Busy`.
    fn ask_tree(&mut self, to: MemberKey, now: HostTime) {
        let (guess, most) = (self.cfg.item_guess.max(1), self.cfg.answer_max);
        let units = self.ask_buckets.get(&to).map_or(0, |b| b.units);
        let mut msgs = Vec::new();
        let Some(rep) = &mut self.repair else { return };
        let (at, root) = (rep.at, rep.target);
        // With no state of mine to compare with, everything is wanted: all below a path at once, level by level only where one
        // answer doesn't hold it. Else a few levels at once, since only my own tree says what of them I lack.
        let all = !rep.onto_own();
        let mut place = rep.place.as_mut();
        // By a place, an answer is as long as the line carries in about a second, and two of them are under way.
        let (most, window) = match &place {
            Some(p) => (p.most_records(most), self.cfg.window_bytes.min(2 * p.most_records(most))),
            None => (most, self.cfg.window_bytes),
        };
        let Phase::Tree(d) = &mut rep.phase else { return };
        // What isn't asked for yet waits for what has come close, or for the bodies.
        if let Some(p) = &mut place {
            d.give_way(p);
        }
        rep.due = false;
        while d.queued() || place.as_ref().is_some_and(|p| p.open()) {
            let under = d.under_way();
            if units <= under as i128 * NS || now < rep.retry_at {
                rep.due = true;
                break;
            }
            if d.flying.len() >= ASKED_AT_ONCE {
                break;
            }
            // Things by their ids go first: what is in hand rests on them.
            if let Some(p) = place.as_mut().filter(|p| !p.things.is_empty()) {
                if under > 0 && under + most > window {
                    break;
                }
                let ids: Vec<ObjectId> = p.things.iter().take(MAX_ITEMS).copied().collect();
                ids.iter().for_each(|id| {
                    p.things.remove(id);
                });
                self.last_re = self.last_re.checked_add(1).unwrap_or(1);
                let re = self.last_re;
                d.flying.insert(
                    re,
                    Flying { below: true, things: ids.clone(), counts: most, asked: now, ..Flying::default() },
                );
                msgs.push(Msg::ThingsRequest { at, root, re, ids });
                continue;
            }
            if let Some(p) = place.as_mut().filter(|_| !d.queued()) {
                p.pick().into_iter().for_each(|w| d.queue(w));
                if !d.queued() {
                    break;
                }
            }
            let below = !d.paths.is_empty();
            let (queue, items) = match d.paths.is_empty() {
                true => (&mut d.keys, self.cfg.record_request_keys),
                false => (&mut d.paths, self.cfg.node_request_paths),
            };
            // Records by their keys come however long they are.
            let items = if place.is_some() && !below { items.min(most / guess) } else { items };
            let n = queue.len().min(items.clamp(1, MAX_ITEMS));
            let counts = match below {
                true if all => most,
                true => (n * guess + NEAR_LEAST).min(most),
                false => (n * guess).min(most),
            };
            // A request goes once there is room for all of it, never in crumbs.
            if under > 0 && under + counts > window {
                break;
            }
            let asked: Vec<Want> = queue.drain(..n).collect();
            self.last_re = self.last_re.checked_add(1).unwrap_or(1);
            let re = self.last_re;
            let (mut paths, mut keys) = (Vec::new(), Vec::new());
            for w in &asked {
                match &w.what {
                    Wanted::Path { path, .. } if all => paths.push((path.clone(), Reach::Below)),
                    Wanted::Path { path, bare: true } => paths.push((path.clone(), Reach::Bare)),
                    Wanted::Path { path, .. } => paths.push((path.clone(), Reach::Near)),
                    Wanted::Key(k) => keys.push(*k),
                }
            }
            msgs.push(match (keys.is_empty(), &place) {
                (true, Some(p)) => {
                    let paths = paths.into_iter().map(|(p, _)| p).collect();
                    Msg::NearRequest { at, root, re, most: most as u32, near: p.near, paths }
                }
                (true, None) => Msg::NodeRequest { at, root, re, paths },
                (false, _) => Msg::RecordRequest { at, root, re, keys },
            });
            let mut f = Flying { below, counts, asked: now, ..Flying::default() };
            f.wants.extend(asked);
            d.flying.insert(re, f);
        }
        if !msgs.is_empty() {
            rep.sent_at = now;
        }
        for m in msgs {
            self.send(to, m);
        }
    }

    /// Start the descent again from the root, at the current source. A physics image that passed the replica's check
    /// is kept for a re-descent at the same source: it is the target's, and a source serves one image per peer and
    /// root (@shader-reviewer, re-review L3).
    fn restart(&mut self, now: HostTime, keep_image: bool) {
        self.restart_at(now, now, keep_image);
    }

    /// [`Self::restart`], with the first request held back until `at`.
    fn restart_at(&mut self, now: HostTime, at: HostTime, keep_image: bool) {
        if let Some(rep) = &mut self.repair {
            rep.phase = rep.first_phase();
            rep.leaves.clear();
            rep.absent.clear();
            rep.things = Default::default();
            rep.physics = None;
            rep.groups = None;
            rep.records.clear();
            rep.blobs.clear();
            rep.large.clear();
            rep.named.clear();
            rep.named_hashes.clear();
            rep.busy = 0;
            rep.barren = 0;
            rep.retry_at = at;
            if !keep_image {
                rep.image = None;
            }
        }
        self.ask(now);
    }

    /// A source did not hold the root, went silent, sent a node that does not hash to what its parent named, or sent
    /// records that failed their proofs: ask the next one.
    fn source_fault(
        &mut self,
        why: LostWhy,
        replica: &mut dyn Replica,
        source: &mut dyn EntrySource,
        now: HostTime,
        clock: &dyn FrameClock,
    ) {
        self.counters.source_faults += 1;
        self.next_source(why, replica, source, now, clock);
    }

    /// Move the pull to the next source, or end it when none is left: an image's, which has one source, as `Lost` for
    /// `why`.
    fn next_source(
        &mut self,
        why: LostWhy,
        replica: &mut dyn Replica,
        source: &mut dyn EntrySource,
        now: HostTime,
        clock: &dyn FrameClock,
    ) {
        let _ = (replica, source, clock);
        let stick = self.mutated(Mutant::StickWithSource);
        let Some(rep) = &mut self.repair else { return };
        if !stick {
            rep.src += 1;
            rep.asked_at = now;
            rep.arrived = None;
        }
        if rep.src >= rep.sources.len() {
            let at = rep.at.frame;
            self.repair = None;
            if self.imaging() {
                return self.image_ended(|donor| ImageEvent::Lost { donor, why });
            }
            self.fail(2, at, "no source served the image (each was faulty or stayed busy)");
            return;
        }
        self.restart(now, false);
    }

    /// The source is over its serving budget for me: ask it the same again once the wait it named is over, at most
    /// `busy_wait_max`. A source that answers `Busy` `n_busy_max` times in a row is rotated, so it cannot hold a repair.
    fn on_busy(
        &mut self,
        (re, retry_after_us): (u32, u64),
        replica: &mut dyn Replica,
        source: &mut dyn EntrySource,
        now: HostTime,
        clock: &dyn FrameClock,
    ) {
        let max = self.cfg.n_busy_max;
        let wait_max = self.cfg.busy_wait_max;
        let Some(rep) = &mut self.repair else { return };
        match &mut rep.phase {
            Phase::Importing | Phase::Portion { .. } => {
                self.counters.stale_replies += 1;
                return;
            }
            Phase::Tree(d) => match d.flying.remove(&re) {
                // The others under way may still be answered.
                Some(f) => {
                    if let Some(p) = &mut rep.place {
                        p.things.extend(f.things);
                    }
                    d.put_back(f.wants, rep.place.as_deref_mut());
                }
                None => {
                    self.counters.stale_replies += 1;
                    return;
                }
            },
            Phase::Parts { asked } => *asked = Pull::None,
            Phase::Physics => {}
            Phase::Groups { asked } | Phase::Bodies { asked } => *asked = false,
        }
        // Several requests refused at once are one refusal: the wait the first one named isn't over yet.
        rep.busy += u32::from(now >= rep.retry_at);
        if rep.busy >= max {
            self.counters.busy_rotations += 1;
            self.next_source(LostWhy::Busy, replica, source, now, clock);
            return;
        }
        // A physics `Busy` names the rest of the source's re-serve window (`t_join_peer`): it is waited out.
        let cap = if matches!(rep.phase, Phase::Physics) { wait_max.max(self.cfg.t_join_peer) } else { wait_max };
        let wait = Duration::from_micros(retry_after_us).min(cap);
        rep.retry_at = rep.retry_at.max(now.plus(wait));
        rep.due = true;
    }

    /// A reply of an answer from the tree. The replies of one come in any order on the lane, and a later one may hold what
    /// only an earlier one shows to be wanted, so each is taken in its turn.
    fn on_part(
        &mut self,
        (re, part, len): (u32, Part, usize),
        reply: Msg,
        replica: &mut dyn Replica,
        source: &mut dyn EntrySource,
        now: HostTime,
        clock: &dyn FrameClock,
    ) {
        // Every answer there can be at once, each at its longest: it stops with the reply that takes it past `answer_max`, and
        // a reply is a budget of records and blobs with what carries them. No honest source's replies in waiting pass this.
        let most = ASKED_AT_ONCE * (self.cfg.answer_max + 2 * self.cfg.reply_budget);
        let len = len.max(KEPT_LEAST);
        let d = match self.repair.as_mut().map(|r| &mut r.phase) {
            Some(Phase::Tree(d)) => Some(d),
            _ => None,
        };
        let f = d.as_ref().and_then(|d| d.flying.get(&re));
        let turn = f.filter(|f| part.i >= f.next && !f.early.contains_key(&part.i)).map(|f| f.next);
        let (Some(d), Some(turn)) = (d, turn) else {
            self.counters.stale_replies += 1;
            return;
        };
        if part.i != turn && d.early() + len > most {
            return self.source_fault(LostWhy::BadParts, replica, source, now, clock);
        }
        if let Some(f) = d.flying.get_mut(&re) {
            f.early.insert(part.i, (part, reply, len));
            f.early_bytes += len;
            f.came += len;
        }
        loop {
            let next = match self.repair.as_mut().map(|r| &mut r.phase) {
                Some(Phase::Tree(d)) => d.flying.get_mut(&re).and_then(|f| {
                    let kept = f.early.remove(&f.next)?;
                    f.early_bytes -= kept.2;
                    Some(kept)
                }),
                _ => None,
            };
            let Some((part, reply, _)) = next else { return };
            let last = part.i + 1 == part.of;
            match reply {
                Msg::NodeReply { nodes, .. } => self.on_nodes((re, last), nodes, replica, source, now, clock),
                Msg::RecordReply { records, large, blobs, named, .. } => {
                    let got = RecordParts { records, large, blobs, named };
                    self.on_records((re, last), got, replica, source, now, clock)
                }
                _ => return,
            }
        }
    }

    /// The nodes of an answer. Every one must hash to what its verified parent named, from the target root down (S2 v1's
    /// `Node::hash`): a lying source is caught at its first lie (@design-reviewer, Medium 3).
    fn on_nodes(
        &mut self,
        (re, last): (u32, bool),
        nodes: Vec<(TreePath, Node)>,
        replica: &mut dyn Replica,
        source: &mut dyn EntrySource,
        now: HostTime,
        clock: &dyn FrameClock,
    ) {
        let unchecked = self.mutated(Mutant::UncheckedNodes);
        let Some((mut rep, mut d, mut f)) = self.answered(re) else { return };
        let tree = replica.pull_base_tree().filter(|_| rep.onto_own());
        let (mut ok, mut got) = (true, false);
        // An answer may come in several replies: take the nodes asked for, wait for the rest. A node not asked for is
        // ignored.
        for (path, node) in &nodes {
            let mut left = rep.place.as_mut().filter(|_| !f.things.is_empty());
            let named = f.wants.node(path).or_else(|| left.as_mut().and_then(|p| p.left.remove(path)));
            let Some(w) = named else { continue };
            got = true;
            // This node was here before, and only its record was still wanted: that comes in the same answer.
            if let Wanted::Key(_) = w.what {
                f.wants.add(w);
                continue;
            }
            // The source has these physics only as a whole ([`node_of`]).
            if let (TreePath::Physics(domain), Node::Empty) = (path, node) {
                rep.whole_physics(*domain);
                self.counters.groups_to_whole += 1;
                continue;
            }
            if !unchecked && (node.hash() != Some(w.hash) || !extends(path, node)) {
                ok = false;
                break;
            }
            // What this node shows to be wanted may come in the same answer, where what is below was asked for.
            let mut below = descend(&mut rep, tree, path, node, &w);
            if let Some(p) = &mut rep.place {
                let by_id = !f.things.is_empty();
                let later = |w: Want| if by_id { p.put_back(w) } else { p.sort(w) };
                below = below.into_iter().filter_map(later).collect();
            }
            if f.below {
                f.wants.extend(below);
            } else {
                below.into_iter().for_each(|w| d.queue(w));
            }
        }
        self.went_on(rep, d, (re, last, f), ok, got, replica, source, now, clock);
    }

    /// The pull under way with its descent and the request `re`, taken out of it. `None`, and the
    /// answer counted as stale, where that request was given up or the pull is past its descent.
    fn answered(&mut self, re: u32) -> Option<(Repair, Descent, Flying)> {
        let flying = match self.repair.as_mut().map(|r| &mut r.phase) {
            Some(Phase::Tree(d)) => d.flying.remove(&re),
            _ => None,
        };
        let Some(flying) = flying else {
            self.counters.stale_replies += 1;
            return None;
        };
        let mut rep = self.repair.take()?;
        let Phase::Tree(d) = std::mem::replace(&mut rep.phase, Phase::Physics) else { unreachable!("matched above") };
        Some((rep, d, flying))
    }

    /// After a reply to the request `re` was taken in: `ok` unless something in it was false, `got` if it held anything
    /// that was asked for.
    #[allow(clippy::too_many_arguments)]
    fn went_on(
        &mut self,
        mut rep: Repair,
        mut d: Descent,
        (re, last, mut f): (u32, bool, Flying),
        ok: bool,
        got: bool,
        replica: &mut dyn Replica,
        source: &mut dyn EntrySource,
        now: HostTime,
        clock: &dyn FrameClock,
    ) {
        // Only an answer with something I asked for shows that the source is working: an empty one doesn't hold the
        // repair off its timeout (@shader-reviewer, re-review L2).
        if got {
            (rep.sent_at, rep.busy, rep.barren) = (now, 0, 0);
        }
        if !last {
            f.next += 1;
            d.flying.insert(re, f);
        } else {
            rep.barren += u32::from(!got && !f.wants.is_empty());
            if let Some(p) = &mut rep.place {
                p.measure(f.came, f.asked, now);
            }
            d.put_back(f.wants, rep.place.as_deref_mut());
        }
        let barren = rep.barren >= BARREN_MOST;
        if let Some(p) = &mut rep.place {
            p.look_close(now, || replica.portion(source) == PortionState::Idle);
            d.give_way(p);
        }
        let done = d.done() && !rep.place.as_ref().is_some_and(|p| p.open());
        rep.phase = Phase::Tree(d);
        self.repair = Some(rep);
        if !ok || barren {
            let why = if ok { LostWhy::NotHeld } else { LostWhy::BadParts };
            return self.source_fault(why, replica, source, now, clock);
        }
        if !done {
            return self.ask(now);
        }
        if self.ring_done(replica, source, now) {
            self.descent_done(replica, source, now, clock);
        }
    }

    /// The descent is done, and nothing of the image is left to ask the tree for.
    fn descent_done(
        &mut self,
        replica: &mut dyn Replica,
        source: &mut dyn EntrySource,
        now: HostTime,
        clock: &dyn FrameClock,
    ) {
        // A leaf the source has is fetched, not removed, even if my side listed it as absent.
        let tree = replica.pull_base_tree();
        let Some(rep) = &mut self.repair else { return };
        rep.settle_things(tree.filter(|_| rep.onto_own()), replica.domain());
        let fetched: BTreeSet<LeafKey> = rep.leaves.iter().copied().collect();
        rep.absent.retain(|k| !fetched.contains(k));
        let domain = replica.domain();
        // Where mine can't be had by group, the job builds its physics from the image alone, so one is needed even where
        // mine is the same.
        let by_group = || replica.pull_base_tree().is_some_and(|t| t.node(&TreePath::Physics(domain)).is_some());
        if rep.onto_own() && rep.physics.is_none() && rep.groups.is_none() && !by_group() {
            rep.physics = Some(domain);
        }
        if rep.groups.as_ref().is_some_and(|g| g.ids.len() > MAX_ITEMS) {
            rep.whole_physics(domain);
            self.counters.groups_to_whole += 1;
        }
        self.after_records(replica, source, now, clock);
    }

    /// The records of an answer, with the blobs they need. An object's must hash to what its verified parent named, here
    /// already: one false record ends the pull from this source. The import checks every record again, up to the signed
    /// root.
    fn on_records(
        &mut self,
        (re, last): (u32, bool),
        got: RecordParts,
        replica: &mut dyn Replica,
        source: &mut dyn EntrySource,
        now: HostTime,
        clock: &dyn FrameClock,
    ) {
        let RecordParts { records, large, blobs, named } = got;
        let Some((mut rep, d, mut f)) = self.answered(re) else { return };
        let tree = replica.pull_base_tree().filter(|_| rep.onto_own());
        let mut ok = true;
        let mut answered = BTreeSet::new();
        for r in records {
            let leaf = pe_seams::placed::leaf_of(&r.key, &r.bytes);
            let Some(w) = f.wants.record(&r.key, leaf.as_ref().and_then(Node::hash)) else { continue };
            answered.insert(r.key);
            if let LeafKey::Object(_) | LeafKey::Placed(_) | LeafKey::Rows { .. } = r.key {
                let Some(leaf) = leaf.filter(|l| l.hash() == Some(w.hash)) else {
                    ok = false;
                    break;
                };
                if !lacks(&mut rep, tree, &w, &leaf) {
                    continue;
                }
            }
            self.counters.records_asked += 1;
            rep.bytes += r.bytes.len() as u64;
            rep.records.push(Record { key: r.key, bytes: r.bytes, proof: w.above.to_vec() });
        }
        // A record too long to carry is named with its length (at most `R_MAX`, which the decoder checks) and pulled in
        // pieces once the descent is done (4.2, step 3).
        // In all, the oversize records one repair holds claim at most `R_MAX`: a piece can't be checked until its
        // record is whole, so this bounds what a lying source can make the requester buffer [C, 3]. So
        // do the blobs it holds and the ones named to it, which are checked against rows only at the import
        // (@design-reviewer's L2 on 8e3d7086). A reply past either is its source's fault.
        let mut over = false;
        let mut blob_bytes =
            rep.blobs.values().map(Bytes::len).sum::<usize>() + rep.named.values().copied().sum::<usize>();
        for l in large {
            let leaf = match l.key {
                LeafKey::Object(id) | LeafKey::Placed(id) | LeafKey::Rows { id, .. } => {
                    Some(Node::Leaf { id, object_hash: l.hash })
                }
                _ => None,
            };
            let hash = leaf.as_ref().and_then(Node::hash);
            let Some(w) = f.wants.record(&l.key, hash).filter(|_| ok) else { continue };
            answered.insert(l.key);
            let mut object_hash = None;
            if let Some(leaf) = leaf {
                ok = leaf.hash() == Some(w.hash);
                object_hash = Some(l.hash);
                if !ok || !lacks(&mut rep, tree, &w, &leaf) {
                    continue;
                }
            }
            self.counters.records_asked += 1;
            let claimed = rep.large.values().map(|p| p.len).sum::<usize>() + l.len;
            over |= claimed > R_MAX;
            let pieces = vec![None; pieces_of(l.len)];
            rep.large.insert(l.key, Pulled { pieces, len: l.len, above: w.above, object_hash });
        }
        // The blobs of a reply that answered something asked. Unchecked here: the replica refuses one no imported row
        // references (`BadBlob`), and a source that sent it is left (`try_import`). The blobs it named, for records it
        // answered, are pulled before the import.
        if !answered.is_empty() && ok {
            for b in blobs {
                let h = Hash::plain(&b);
                if !rep.blobs.contains_key(&h) {
                    if rep.named_hashes.remove(&h) {
                        let was: usize = rep.named.iter().filter(|(k, _)| k.1 == h).map(|(_, l)| *l).sum();
                        blob_bytes -= was;
                        rep.named.retain(|k, _| k.1 != h);
                    }
                    blob_bytes += b.len();
                    rep.bytes += b.len() as u64;
                    cache_blob(&mut self.blob_cache, &mut self.blob_cache_bytes, h, &b);
                    rep.blobs.insert(h, b);
                }
            }
            // A named blob an earlier attempt already hashed is taken from the cache, not pulled again.
            for n in named {
                if !answered.contains(&n.key) || rep.blobs.contains_key(&n.hash) {
                    continue;
                }
                if let Some(b) = self.blob_cache.get(&n.hash) {
                    blob_bytes += b.len();
                    rep.blobs.insert(n.hash, b.clone());
                    self.counters.blobs_reused += 1;
                } else if rep.named_hashes.insert(n.hash) {
                    blob_bytes += n.len;
                    rep.named.insert((n.key, n.hash), n.len);
                }
            }
            over |= blob_bytes > R_MAX;
        }
        let got = !answered.is_empty();
        self.went_on(rep, d, (re, last, f), ok && !over, got, replica, source, now, clock);
    }

    /// Every record asked is in hand or named: pull what was named, then the physics image if it is needed, then
    /// import.
    fn after_records(
        &mut self,
        replica: &mut dyn Replica,
        source: &mut dyn EntrySource,
        now: HostTime,
        clock: &dyn FrameClock,
    ) {
        let Some(rep) = &mut self.repair else { return };
        if rep.place.is_some() {
            self.portion_parts(replica, source, now);
        } else if rep.parts_left() {
            rep.phase = Phase::Parts { asked: Pull::None };
            self.ask(now);
        } else if let Some(phase) = rep.physics_phase() {
            rep.phase = phase;
            self.ask(now);
        } else {
            self.import(replica, source, now, clock);
        }
    }

    /// Blobs pulled: each one asked for is checked on its own, by its hash. One not asked for is ignored.
    fn on_blobs(
        &mut self,
        blobs: Vec<Bytes>,
        replica: &mut dyn Replica,
        source: &mut dyn EntrySource,
        now: HostTime,
        clock: &dyn FrameClock,
    ) {
        let Some(rep) = &mut self.repair else { return };
        let Phase::Parts { asked: Pull::Blobs(want) } = &mut rep.phase else {
            self.counters.stale_replies += 1;
            return;
        };
        let mut got = 0;
        for b in blobs {
            let h = Hash::plain(&b);
            if want.remove(&h) {
                rep.named.retain(|k, _| k.1 != h);
                rep.named_hashes.remove(&h);
                rep.bytes += b.len() as u64;
                cache_blob(&mut self.blob_cache, &mut self.blob_cache_bytes, h, &b);
                rep.blobs.insert(h, b);
                got += 1;
            }
        }
        if got > 0 {
            rep.sent_at = now;
            rep.busy = 0;
            self.counters.blobs_pulled += got;
        }
        if !want.is_empty() {
            return;
        }
        self.after_records(replica, source, now, clock);
    }

    /// Pieces of a record pulled: kept by index, each the length its index gives. A wrong length is the source's
    /// fault; the record is checked when whole, by the import.
    fn on_pieces(
        &mut self,
        got: (LeafKey, u32, Vec<Bytes>),
        replica: &mut dyn Replica,
        source: &mut dyn EntrySource,
        now: HostTime,
        clock: &dyn FrameClock,
    ) {
        let (key, first, pieces) = got;
        let Some(rep) = &mut self.repair else { return };
        let (Phase::Parts { asked: Pull::Pieces { key: k, idx } }, Some(p)) = (&mut rep.phase, rep.large.get_mut(&key))
        else {
            self.counters.stale_replies += 1;
            return;
        };
        if *k != key {
            self.counters.stale_replies += 1;
            return;
        }
        let (mut got, mut ok) = (0, true);
        for (j, b) in pieces.into_iter().enumerate() {
            let i = first as usize + j;
            if !idx.remove(&i) {
                continue;
            }
            if b.len() != piece_len(p.len, i) {
                ok = false;
                break;
            }
            rep.bytes += b.len() as u64;
            p.pieces[i] = Some(b);
            got += 1;
        }
        if got > 0 {
            rep.sent_at = now;
            rep.busy = 0;
            self.counters.pieces_pulled += got;
        }
        // Whole now: an object's hash is compared at once, as a carried one's is.
        if ok && p.missing().is_none() && p.object_hash.is_some() {
            let hash = match key {
                LeafKey::Object(_) => {
                    let mut h = pe_seams::Hasher::new(pe_seams::OBJECT_CONTEXT);
                    for b in p.pieces.iter().flatten() {
                        h.write(b);
                    }
                    Some(h.finish())
                }
                _ => p.whole(key).and_then(|r| match pe_seams::placed::leaf_of(&key, &r.bytes)? {
                    Node::Leaf { object_hash, .. } => Some(object_hash),
                    _ => None,
                }),
            };
            ok = hash == p.object_hash;
        }
        if !ok {
            self.source_fault(LostWhy::BadParts, replica, source, now, clock);
            return;
        }
        if !idx.is_empty() {
            return;
        }
        self.after_records(replica, source, now, clock);
    }

    fn on_physics(
        &mut self,
        image: PhysicsImage,
        replica: &mut dyn Replica,
        source: &mut dyn EntrySource,
        now: HostTime,
        clock: &dyn FrameClock,
    ) {
        let Some(rep) = &mut self.repair else { return };
        if !matches!(rep.phase, Phase::Physics) {
            self.counters.stale_replies += 1;
            return;
        }
        rep.bytes += image.bytes.len() as u64;
        rep.image = Some(image);
        self.import(replica, source, now, clock);
    }

    /// The groups asked for: the replica puts them into my state's physics, beside this thread where it can.
    fn on_groups(
        &mut self,
        part: Bytes,
        replica: &mut dyn Replica,
        source: &mut dyn EntrySource,
        now: HostTime,
        clock: &dyn FrameClock,
    ) {
        let Some(rep) = &mut self.repair else { return };
        if matches!(rep.phase, Phase::Bodies { .. }) {
            return self.on_bodies(part, replica, source, now);
        }
        let (Phase::Groups { asked: asked @ true }, Some(g)) = (&mut rep.phase, &rep.groups) else {
            self.counters.stale_replies += 1;
            return;
        };
        *asked = false;
        rep.bytes += part.len() as u64;
        rep.sent_at = now;
        rep.busy = 0;
        replica.take_groups(g.global, part);
        self.groups_tick(replica, source, now, clock);
    }

    /// What came of the groups the replica was given. The whole image is fetched when mine and theirs don't make the signed
    /// physics: a damaged group of mine may read as the same.
    fn groups_tick(
        &mut self,
        replica: &mut dyn Replica,
        source: &mut dyn EntrySource,
        now: HostTime,
        clock: &dyn FrameClock,
    ) {
        let Some(rep) = &mut self.repair else { return };
        // `due` holds a request back that isn't sent yet: nothing is with the replica.
        let (Phase::Groups { asked: false }, false, Some(g)) = (&rep.phase, rep.due, &mut rep.groups) else { return };
        let more = match replica.groups_taken() {
            GroupsTaken::Making => return,
            GroupsTaken::Ready => {
                g.taken = true;
                return self.import(replica, source, now, clock);
            }
            GroupsTaken::More(ids) => {
                let before = g.ids.len();
                g.ids.extend(ids);
                g.ids.len() > before && g.ids.len() <= MAX_ITEMS && g.rounds < GROUP_ROUNDS
            }
            GroupsTaken::None | GroupsTaken::Refused => false,
        };
        if !more {
            self.counters.groups_to_whole += 1;
            rep.whole_physics(replica.domain());
            rep.phase = Phase::Physics;
        }
        self.ask(now);
    }

    /// Hand the pulled parts to the replica, which checks each against the signed root.
    fn import(
        &mut self,
        replica: &mut dyn Replica,
        source: &mut dyn EntrySource,
        now: HostTime,
        clock: &dyn FrameClock,
    ) {
        let Some(rep) = &mut self.repair else { return };
        // Wanted again only where the physics image comes after them (`NeedsPhysicsImage`): with it here they may be a whole
        // world's, not to be copied on the game's thread. Another source starts from none.
        let mut records = if rep.image.is_some() { std::mem::take(&mut rep.records) } else { rep.records.clone() };
        records.extend(rep.large.iter().filter_map(|(k, p)| p.whole(*k)));
        let at = CutRef { line: rep.at.line, height: SIGNED_HEIGHT, frame: rep.at.frame };
        let import = CutImport {
            blobs: rep.blobs.values().cloned().collect(),
            cut: Cut { at, heads: rep.heads.clone() },
            target_root: rep.target,
            records,
            absent: rep.absent.iter().copied().collect(),
            physics: rep.image.clone(),
        };
        rep.phase = Phase::Importing;
        self.try_import(Some(import), replica, source, now, clock);
    }

    /// Give the replica the import, or ask what came of the one it has (`None`, while it answers `Pending`: a copy of the
    /// import on each of those ticks would go over the whole world), and act on its answer: a joiner's
    /// import at the signed frame (`import_signed`), or a history fetch's re-run base (`rerun_from_signed`).
    fn try_import(
        &mut self,
        import: Option<CutImport>,
        replica: &mut dyn Replica,
        source: &mut dyn EntrySource,
        now: HostTime,
        clock: &dyn FrameClock,
    ) {
        let history = self.imaging_history();
        let ahead = self.images.joiner.as_ref().is_some_and(|f| f.importing && f.ahead);
        let Some(rep) = &mut self.repair else { return };
        if !matches!(rep.phase, Phase::Importing) {
            return;
        }
        let (frame, target, has_image) = (rep.at.frame, rep.target, rep.image.is_some());
        // (The slow member's jump) An import accepted only ahead of the live frame is dropped once the live frame has
        // reached the image's: it would put the live line back.
        if ahead && replica.frame() >= frame {
            self.repair = None;
            return self.image_ended(|donor| ImageEvent::Overtaken { donor, frame });
        }
        let result = match import {
            None => replica.import_again(frame, target, source),
            // M2 A4: a history fetch's image becomes a re-run job's base; its root is checked on the job's thread, so
            // `Ok` here means the job is based (`Imported`), and the live world stays the replica's.
            Some(import) if history && rep.onto_own() => replica.rerun_onto_own(frame, target, import, source),
            Some(import) if history => replica.rerun_from_signed(frame, target, import, source),
            // M2 F5: an image at a signed frame, checked against the signed root.
            Some(import) => replica.import_signed(frame, target, import, source),
        };
        // Its root matched or didn't (the donor's fault: nothing was mine to trust), or a local error: the fetch ends.
        // The source's faults go to the next source, which ends it as `Lost` (`fail`) when none is left; `Pending` and
        // a physics image still to fetch go on below.
        let end = match &result {
            Ok(root) if *root == target => Some(Ok(*root)),
            Ok(got) | Err(ImportError::RootMismatch { got }) => Some(Err(ImportError::RootMismatch { got: *got })),
            Err(
                ImportError::Pending
                | ImportError::BadProof(_)
                | ImportError::PhysicsCheck
                | ImportError::BadBlob(_)
                | ImportError::MissingBlob(_),
            ) => None,
            Err(ImportError::NeedsPhysicsImage(_)) if !has_image => None,
            Err(e) => Some(Err(e.clone())),
        };
        if let Some(end) = end {
            let taking = self.episode.as_ref().is_some_and(|ep| matches!(ep.step, crate::desync::Step::Taking { .. }));
            if history && taking && end.is_ok() {
                self.take_diff = Some(frame);
            }
            self.repair = None;
            if end.is_ok() {
                self.drop_blob_cache();
            }
            return self.image_ended(|donor| match end {
                Ok(root) => ImageEvent::Imported { donor, frame, root },
                Err(error) => ImageEvent::ImportFailed { donor, error },
            });
        }
        match result {
            Err(ImportError::NeedsPhysicsImage(_)) => {
                rep.physics = Some(replica.domain());
                rep.phase = Phase::Physics;
                self.ask(now);
            }
            Err(ImportError::Pending) => {}
            // A blob no imported row references, or a small simulation blob the source did not send and this machine
            // lacks: the source's fault, so the next one is asked (inline blobs phase 3b; @world-model).
            _ => self.source_fault(LostWhy::BadParts, replica, source, now, clock),
        }
    }

    /// (The bundle-only diff, divergence.md 6) The leaves my own state differed in from a desync take's image at its
    /// frame, which the replica takes just before the take's job swaps in ([`Replica::differing_at`]). They go to the
    /// episode for rung 2's bundle; when the replica answers `Gone` (no keyframe of mine kept there as it stepped, or
    /// the job ended without its swap), they stay unknown. Asked once a tick while the episode stands; it costs
    /// nothing here.
    fn diff_take(&mut self, replica: &mut dyn Replica) {
        if self.diff_pin.is_some() && self.take_diff.is_none() && self.repair.is_none() {
            self.diff_pin = None;
            replica.keep_diff_base(None);
        }
        let Some(frame) = self.take_diff else { return };
        let answer = if self.episode.is_some() { replica.differing_at(frame) } else { pe_seams::DiffAt::Gone };
        match answer {
            pe_seams::DiffAt::NotYet => {}
            pe_seams::DiffAt::Gone => self.take_diff = None,
            answer @ (pe_seams::DiffAt::Leaves(_) | pe_seams::DiffAt::SetsDiffer) => {
                self.take_diff = None;
                if let Some(ep) = self.episode.as_mut() {
                    ep.differing = Some(answer);
                }
            }
        }
    }

    fn drop_blob_cache(&mut self) {
        self.blob_cache.clear();
        self.blob_cache_bytes = 0;
    }

    /// A rung failed. An image's pull dropped with it (rung 2's pull) ends its fetch as `Lost`, and nothing else is
    /// counted (`true`).
    pub(crate) fn fail(&mut self, rung: u8, at: Frame, why: &str) -> bool {
        if rung == 2 && self.imaging() {
            self.image_ended(|donor| ImageEvent::Lost { donor, why: LostWhy::Dropped });
            return true;
        }
        self.counters.rung_failures += 1;
        self.events.push(DivergeEvent::RungFailed { at, rung: Rung(rung), why: why.to_string() });
        false
    }

    /// (D7, divergence.md 6) The makings of the replay evidence of `b`, an episode's first bundle (rung 0, written when
    /// the episode decides, before a world taken replaces my state): my whole state at the newest state I hold at or
    /// below the last frame in step ([`Replica::state_makings`]; at or below `at` with none), the entries I hold from it
    /// up to `at`, my heads at `at` when I hold that state, and the script runner's identity with the world's modules.
    /// `rate_hz` is the world's rate. Cheap here, however large the world: [`EvidenceMakings::fill`] puts the evidence
    /// together and into the bundle, on the thread that writes it. `None`, counted in `evidence_skipped`, when no such
    /// state is held or an entry frame isn't kept.
    pub fn evidence_makings(
        &mut self,
        b: &FaultBundle,
        replica: &mut dyn Replica,
        source: &dyn EntrySource,
        rate_hz: u32,
    ) -> Option<EvidenceMakings> {
        let makings = self.makings(b, replica, source, rate_hz);
        self.counters.evidence_skipped += u64::from(makings.is_none());
        makings
    }

    fn makings(
        &self,
        b: &FaultBundle,
        replica: &mut dyn Replica,
        source: &dyn EntrySource,
        rate_hz: u32,
    ) -> Option<EvidenceMakings> {
        let at = b.at;
        let state = replica.state_makings(b.last_in_step.map_or(at, |j| j.min(at)), source)?;
        let mut entries = Vec::new();
        for f in state.frame.0..at.0 {
            entries.extend_from_slice(source.entries_at(Frame(f))?);
        }
        // My heads at `at`, from the state I hold there; without them a replay steps every carried entry.
        let at_heads = replica.state_makings(at, source).filter(|m| m.frame == at).map_or(Vec::new(), |m| m.heads);
        // What was held here for the makings goes at once, the serves' roots named again (@neon-reviewer's Low).
        replica.set_served(&self.served_named);
        let modules = replica.module_sources().into_iter().map(|(h, _)| (h, replica.module(&h))).collect();
        Some(EvidenceMakings {
            state,
            domain: replica.domain(),
            rate_hz,
            entries,
            at_heads,
            runner: replica.runner_identity().map(|r| r.0),
            modules,
            max: self.cfg.evidence_max_bytes,
        })
    }

    pub(crate) fn bundle(&mut self, b: FaultBundle) {
        self.counters.bundles_written += 1;
        self.events.push(DivergeEvent::BundleWritten { at: b.at, name: b.name() });
        self.actions.push(Action::WriteBundle(Box::new(b)));
    }
}

/// A fault bundle's replay evidence before it is put together ([`Diverge::evidence_makings`]).
pub struct EvidenceMakings {
    state: StateMakings,
    domain: DomainId,
    rate_hz: u32,
    entries: Vec<SignedEntry>,
    at_heads: Vec<ChainHead>,
    runner: Option<Bytes>,
    modules: Vec<(Hash, Option<Bytes>)>,
    max: usize,
}

impl EvidenceMakings {
    /// Puts the evidence together and into `b`, going over the whole world: never on the simulation thread. `false`, with
    /// `b` as it was, when the state can't be had after all or the whole is over [`Config::evidence_max_bytes`].
    pub fn fill(self, b: &mut FaultBundle) -> bool {
        self.fill_in(b).is_some()
    }

    fn fill_in(self, b: &mut FaultBundle) -> Option<()> {
        let EvidenceMakings { state, domain, rate_hz, entries, at_heads, runner, modules, max } = self;
        let (base, heads) = (state.frame, state.heads);
        let made = (state.make)()?;
        let root = made.tree.root();
        let records = {
            let keys = crate::evidence::all_keys(&*made.tree)?;
            let records = made.tree.export(&keys);
            (records.len() == keys.len()).then_some(records)?
        };
        // Over the bound: bail before encoding, from the sizes in hand (@design-reviewer, Low 2).
        let size = records.iter().map(record_size).sum::<usize>() + made.physics.bytes.len() + heads.len() * 104;
        (size <= max).then_some(())?;
        let physics = Some(made.physics);
        let state = crate::evidence::BaseState { frame: base, heads, root, domain, rate_hz, records, physics };
        let state = state.encode().ok().filter(|s| s.len() <= max)?;
        let mut room = max - state.len();
        let mut encoded = Vec::with_capacity(entries.len());
        for e in entries {
            let e = Bytes::from(e.encode());
            room = room.checked_sub(e.len())?;
            encoded.push(e);
        }
        b.base = Some((base, root));
        b.state_at_base = state;
        b.entries = encoded;
        b.heads = at_heads;
        b.runner = runner;
        b.modules = fitting(modules, room);
        Some(())
    }
}

/// The modules the world names, by hash (`Replica::module_sources`), each with its metered bytes (`Replica::module`)
/// while they fit in `room`, the evidence's bytes left under `B_evidence`; past it, and for a module this machine lacks,
/// the hash alone. In hash order, so two machines' bundles for one fault carry the same modules.
fn fitting(modules: Vec<(Hash, Option<Bytes>)>, mut room: usize) -> Vec<(Hash, Option<Bytes>)> {
    let mut full = false;
    let fit = |(h, bytes): (Hash, Option<Bytes>)| {
        let held = bytes.is_some();
        let bytes = bytes.filter(|b| !full && b.len() <= room);
        full |= held && bytes.is_none();
        room -= bytes.as_ref().map_or(0, Bytes::len);
        (h, bytes)
    };
    modules.into_iter().map(fit).collect()
}

/// Keep a hashed blob for a later attempt, while the cache holds at most `R_MAX` bytes.
fn cache_blob(cache: &mut BTreeMap<Hash, Bytes>, bytes: &mut usize, h: Hash, b: &Bytes) {
    if *bytes + b.len() <= R_MAX && !cache.contains_key(&h) {
        *bytes += b.len();
        cache.insert(h, b.clone());
    }
}

/// The blobs these records' rows reference, once each in ascending order of hash: carried while they fit in `room`
/// bytes of the reply, the rest named with the record that references each.
fn pack_blobs(t: &dyn Tree, keys: &[LeafKey], mut room: usize) -> (Vec<Bytes>, Vec<Named>) {
    let mut all: BTreeMap<Hash, (LeafKey, Bytes)> = BTreeMap::new();
    for k in keys {
        for b in t.export_blobs(std::slice::from_ref(k)) {
            all.entry(Hash::plain(&b)).or_insert((*k, b));
        }
    }
    let (mut blobs, mut named) = (Vec::new(), Vec::new());
    for (hash, (key, b)) in all {
        let size = blob_size(&b);
        if size + NAMED_SIZE <= room && blobs.len() < MAX_ITEMS {
            room -= size;
            blobs.push(b);
        } else {
            room = room.saturating_sub(NAMED_SIZE);
            named.push(Named { key, hash, len: b.len() });
        }
    }
    (blobs, named)
}

/// Split `items` into groups whose encoded size stays within `budget`, at least one item per group, and no more than one
/// message may hold: a reply with more than [`MAX_ITEMS`] is never sent, and its pull ends (@design-reviewer).
fn split_to_fit<T>(items: Vec<T>, budget: usize, size: impl Fn(&T) -> usize) -> Vec<Vec<T>> {
    let mut groups: Vec<Vec<T>> = Vec::new();
    let mut used = 0;
    for item in items {
        let s = size(&item);
        match groups.last_mut() {
            Some(g) if used + s <= budget && g.len() < MAX_ITEMS => {
                used += s;
                g.push(item);
            }
            _ => {
                used = s;
                groups.push(vec![item]);
            }
        }
    }
    if groups.is_empty() {
        groups.push(Vec::new());
    }
    groups
}

/// Where `node`, found at `path`, is in the tree by cell, if it is in one. The root of a domain's objects says itself which of
/// the two they go by.
fn placed(path: &TreePath, node: &Node) -> Option<(DomainId, Placed)> {
    match (path, node) {
        (TreePath::Placed { domain, at }, _) => Some((*domain, at.clone())),
        (TreePath::Objects { domain, prefix }, Node::Placed { .. }) if prefix.is_empty() => {
            Some((*domain, Placed::Root))
        }
        _ => None,
    }
}

/// The record that `node`, found at `path`, says there is, if it says so itself.
fn record_at(path: &TreePath, node: &Node) -> Option<LeafKey> {
    match (path, node) {
        (TreePath::Objects { .. }, Node::Leaf { id, .. }) => Some(LeafKey::Object(*id)),
        _ => placed(path, node).and_then(|(_, at)| at.record_at(node)),
    }
}

/// The children of a node, as (path, the hash its parent names for it). Leaves and `Empty` have none.
fn children(path: &TreePath, node: &Node) -> Vec<(TreePath, Hash)> {
    if let Some((domain, at)) = placed(path, node) {
        let below = at.below(node).into_iter();
        return below.map(|(at, h)| (TreePath::Placed { domain, at }, h)).collect();
    }
    match node {
        Node::World { tables, domains, .. } => {
            let mut c = vec![(TreePath::Tables, *tables)];
            c.extend(domains.iter().map(|(d, h)| (TreePath::Domain(*d), *h)));
            c
        }
        // Its physics are compared apart ([`compare`]): only where mine can be had by group.
        Node::Domain { domain, objects, .. } => {
            vec![(TreePath::Objects { domain: *domain, prefix: Nibbles::default() }, *objects)]
        }
        // `world` has no node below it: what the world steps by comes with any part ([`Msg::GroupsRequest`]).
        Node::Physics { statics, groups, .. } => {
            let TreePath::Physics(domain) = *path else { return Vec::new() };
            let prefix = Nibbles::default();
            vec![
                (TreePath::Statics { domain, prefix: prefix.clone() }, *statics),
                (TreePath::Groups { domain, prefix }, *groups),
            ]
        }
        Node::Inner { prefix, children } => {
            if prefix_of(path).is_none() {
                return Vec::new();
            }
            children.iter().filter_map(|(n, h)| prefix.child(*n).map(|p| (with_prefix(path, p), *h))).collect()
        }
        // By cell only under [`TreePath::Placed`].
        Node::Placed { .. } | Node::Cube(_) | Node::Cell { .. } | Node::Thing { .. } => Vec::new(),
        Node::Tables(_) | Node::Leaf { .. } | Node::Empty => Vec::new(),
    }
}

/// How many whole answers in a row with nothing in them end a pull from a source.
const BARREN_MOST: u32 = 3;

/// Compares a checked node of the source's with mine: what is wanted below it. `w` is what it answered.
fn descend(rep: &mut Repair, tree: Option<&dyn Tree>, path: &TreePath, node: &Node, w: &Want) -> Vec<Want> {
    let mine = tree.and_then(|t| t.node(path));
    let (mut below, before) = (Vec::new(), rep.leaves.len());
    compare(rep, tree, path, node, mine.as_ref(), &mut below);
    let mut wants = Vec::new();
    if below.is_empty() && rep.leaves.len() == before {
        return wants;
    }
    let above = match node {
        // A thing's leaf in its cell is above the thing.
        Node::Leaf { .. } if below.is_empty() => w.above.clone(),
        _ => Arc::new(w.above.iter().cloned().chain([Arc::new(node.clone())]).collect()),
    };
    let lies = place::lies(path, w);
    for (path, hash) in below {
        // Where I have objects there, one alone in the source's tree may be among mine: its leaf says so.
        let objects = match &path {
            TreePath::Objects { .. } => true,
            TreePath::Placed { at, .. } => {
                matches!(at, Placed::Parts { .. } | Placed::Nowhere(_) | Placed::Left { .. } | Placed::Gone { .. })
            }
            _ => false,
        };
        let bare = objects && tree.is_some_and(|t| matches!(t.node(&path), Some(Node::Inner { .. })));
        wants.push(Want { what: Wanted::Path { path, bare }, hash, above: above.clone(), lies });
    }
    for key in &rep.leaves[before..] {
        let hash = match (key, node) {
            (LeafKey::Table(i), Node::Tables(hs)) => hs.get(*i as usize).copied(),
            (LeafKey::Config, Node::World { config, .. }) => Some(*config),
            (LeafKey::Placed(id), Node::Thing { own, .. }) => Node::Leaf { id: *id, object_hash: *own }.hash(),
            _ => Some(w.hash),
        };
        let hash = hash.unwrap_or(w.hash);
        wants.push(Want { what: Wanted::Key(*key), hash, above: above.clone(), lies });
    }
    wants
}

/// Whether the object of this checked leaf, which came for `w`, is one I lack, noting it as fetched.
fn lacks(rep: &mut Repair, tree: Option<&dyn Tree>, w: &Want, leaf: &Node) -> bool {
    let Wanted::Path { path, .. } = &w.what else { return true };
    let mine = tree.and_then(|t| t.node(path));
    let before = rep.leaves.len();
    compare(rep, tree, path, leaf, mine.as_ref(), &mut Vec::new());
    rep.leaves.len() > before
}

/// Compare one of the source's (verified) nodes with mine at the same path, and note what to fetch, what to remove
/// and where to descend. Two trie nodes with different prefixes are a structural difference: each of their children is
/// compared with what I have there, and what I have beside them goes.
fn compare(
    rep: &mut Repair,
    tree: Option<&dyn Tree>,
    path: &TreePath,
    node: &Node,
    mine: Option<&Node>,
    queued: &mut Vec<(TreePath, Hash)>,
) {
    let same = |a: Option<Hash>, b: Option<Hash>| a.is_some() && a == b;
    if let Some((domain, at)) = placed(path, node) {
        return compare_placed(rep, tree, domain, &at, node, queued);
    }
    match node {
        Node::World { .. } | Node::Domain { .. } | Node::Physics { .. } => {
            // The world's config bytes are a leaf of the world node (S2 v1.3): fetched like a table when they differ,
            // and always on a whole-state fetch.
            if let Node::World { config, .. } = node {
                let my_config = match mine {
                    Some(Node::World { config: c, .. }) => Some(*c),
                    _ => None,
                };
                if !same(Some(*config), my_config) {
                    rep.leaves.push(LeafKey::Config);
                }
            }
            if let Node::Domain { domain, physics, .. } = node {
                let my_physics = match mine {
                    Some(Node::Domain { physics: p, .. }) => Some(*p),
                    _ => None,
                };
                // Where the pull goes by a place, each body's come with its object ([`place`]).
                if !same(Some(*physics), my_physics) && rep.place.is_none() {
                    let below = TreePath::Physics(*domain);
                    if tree.is_some_and(|t| t.node(&below).is_some()) {
                        rep.groups = Some(Groups { global: *physics, ..Groups::default() });
                        queued.push((below, *physics));
                    } else {
                        rep.physics = Some(*domain);
                    }
                }
            }
            let mine_children: BTreeMap<TreePath, Hash> =
                mine.map(|m| children(path, m).into_iter().collect()).unwrap_or_default();
            for (p, h) in children(path, node) {
                if !same(Some(h), mine_children.get(&p).copied()) {
                    queued.push((p, h));
                }
            }
            for p in mine_children.keys() {
                if !children(path, node).iter().any(|c| &c.0 == p) {
                    leaves_under(tree, p, rep);
                }
            }
        }
        Node::Tables(hs) => {
            let my_hs: &[Hash] = match mine {
                Some(Node::Tables(m)) => m,
                _ => &[],
            };
            for (i, h) in hs.iter().enumerate() {
                // One that is all zeros goes with the objects its rows name.
                if *h != Hash::ZERO && !same(Some(*h), my_hs.get(i).copied()) {
                    rep.leaves.push(LeafKey::Table(i as u8));
                }
            }
            for i in hs.len()..my_hs.len() {
                rep.absent.insert(LeafKey::Table(i as u8));
            }
        }
        Node::Inner { prefix, children: theirs } => {
            match mine {
                Some(Node::Inner { prefix: mp, children: mc }) if mp == prefix => {
                    for (n, h) in theirs {
                        let my_h = mc.iter().find(|c| c.0 == *n).map(|c| c.1);
                        if !same(Some(*h), my_h)
                            && let Some(p) = prefix.child(*n)
                        {
                            queued.push((with_prefix(path, p), *h));
                        }
                    }
                    for (n, _) in mc {
                        if !theirs.iter().any(|c| c.0 == *n)
                            && let Some(p) = prefix.child(*n)
                        {
                            leaves_under(tree, &with_prefix(path, p), rep);
                        }
                    }
                }
                _ => {
                    // Structural: the tries differ in shape here. What of mine lies under one of theirs is compared
                    // there, or is the same; the rest goes.
                    let below: Vec<(Nibbles, Hash)> =
                        theirs.iter().filter_map(|(n, h)| prefix.child(*n).map(|p| (p, *h))).collect();
                    leaves_outside(tree, path, &below, rep);
                    for (p, h) in below {
                        let at = with_prefix(path, p);
                        if !same(Some(h), tree.and_then(|t| t.node(&at)).and_then(|m| m.hash())) {
                            queued.push((at, h));
                        }
                    }
                }
            }
        }
        Node::Leaf { id, .. } => {
            let hash = node.hash();
            if same(hash, mine.and_then(|m| m.hash())) {
                return;
            }
            // Alone in the source's tree, it may be one of several of mine: then it stays, and only the others go.
            let own = Nibbles::of_id(*id);
            let at = with_prefix(path, own.clone());
            let kept = hash.filter(|_| same(hash, tree.and_then(|t| t.node(&at)).and_then(|m| m.hash())));
            if let Some(h) = kept {
                leaves_outside(tree, path, &[(own, h)], rep);
            } else {
                leaves_under(tree, path, rep);
                match (path, &mut rep.groups) {
                    (TreePath::Objects { .. }, _) => rep.leaves.push(LeafKey::Object(*id)),
                    (_, Some(g)) => drop(g.ids.insert(*id)),
                    _ => {}
                }
            }
        }
        Node::Empty => leaves_under(tree, path, rep),
        // By cell only under [`TreePath::Placed`].
        Node::Placed { .. } | Node::Cube(_) | Node::Cell { .. } | Node::Thing { .. } => {}
    }
}

/// [`compare`] in the tree by cell. What of mine lies under one of the nodes below `node` is compared there, or is the same;
/// the rest isn't there in the source's tree. Of a thing that only says that it isn't here any more ([`Repair::things`]).
fn compare_placed(
    rep: &mut Repair,
    tree: Option<&dyn Tree>,
    domain: DomainId,
    at: &Placed,
    node: &Node,
    queued: &mut Vec<(TreePath, Hash)>,
) {
    let mine = |at: &Placed| tree.and_then(|t| t.node(&TreePath::Placed { domain, at: at.clone() }));
    let own = |n: &Node| if let Node::Thing { own, .. } = n { Some(*own) } else { None };
    if let (Placed::Things { .. }, Node::Leaf { id, .. }) = (at, node) {
        rep.things.1.insert(*id);
    }
    if let Some(key) = at.record_at(node) {
        // A thing's record is compared apart from its parts.
        let same = match own(node) {
            Some(theirs) => mine(at).as_ref().and_then(own) == Some(theirs),
            None => mine(at).and_then(|m| m.hash()) == node.hash(),
        };
        if !same {
            rep.leaves.push(key);
        }
    }
    let below = at.below(node);
    gone_outside(tree, domain, at.clone(), &below, rep);
    for (at, h) in below {
        if mine(&at).and_then(|m| m.hash()) != Some(h) {
            queued.push((TreePath::Placed { domain, at }, h));
        }
    }
}

/// Notes what is in my tree by cell at `at` and not under one of `but` as gone. It costs what goes, and the way there.
fn gone_outside(tree: Option<&dyn Tree>, domain: DomainId, at: Placed, but: &[(Placed, Hash)], rep: &mut Repair) {
    let Some(t) = tree else { return };
    let mut stack = vec![at];
    while let Some(at) = stack.pop() {
        let Some(node) = t.node(&TreePath::Placed { domain, at: at.clone() }) else { continue };
        let at = at.exactly(&node);
        if but.iter().any(|(b, _)| at.lies_in(b)) {
            continue;
        }
        match (&at, &node) {
            (Placed::Things { .. }, Node::Leaf { id, .. }) => drop(rep.things.0.insert(*id)),
            (Placed::Thing(_), _) => stack.extend(at.below(&node).into_iter().map(|(b, _)| b)),
            _ => match at.record_at(&node) {
                Some(key) => drop(rep.absent.insert(key)),
                None => stack.extend(at.below(&node).into_iter().map(|(b, _)| b)),
            },
        }
    }
}

/// The node a source answers with. Of physics it doesn't have by group, [`Node::Empty`]: no such node hashes to what was
/// asked for, and whoever asks then takes the whole image.
fn node_of(tree: &dyn Tree, path: &TreePath) -> Option<Node> {
    tree.node(path).or_else(|| matches!(path, TreePath::Physics(_)).then_some(Node::Empty))
}

/// An objects-trie node returned for a prefix must lie under it: its own prefix, or a leaf's id, extends the prefix
/// asked for. Redundant with the hash check, but a clearer fault (@design-reviewer's Low on S2 v1).
fn extends(path: &TreePath, node: &Node) -> bool {
    if let Some((_, at)) = placed(path, node) {
        return at.takes(node);
    }
    let Some(asked) = prefix_of(path) else { return true };
    match node {
        Node::Inner { prefix, .. } => prefix.starts_with(asked),
        Node::Leaf { id, .. } => Nibbles::of_id(*id).starts_with(asked),
        Node::Empty => true,
        _ => false,
    }
}

fn with_prefix(path: &TreePath, prefix: Nibbles) -> TreePath {
    match path {
        TreePath::Objects { domain, .. } => TreePath::Objects { domain: *domain, prefix },
        TreePath::Statics { domain, .. } => TreePath::Statics { domain: *domain, prefix },
        TreePath::Groups { domain, .. } => TreePath::Groups { domain: *domain, prefix },
        TreePath::Placed { domain, at } => match at.with_prefix(prefix) {
            Some(at) => TreePath::Placed { domain: *domain, at },
            None => path.clone(),
        },
        TreePath::World | TreePath::Tables | TreePath::Domain(_) | TreePath::Physics(_) => path.clone(),
    }
}

/// The place in its trie, of a path into one.
fn prefix_of(path: &TreePath) -> Option<&Nibbles> {
    match path {
        TreePath::Objects { prefix, .. } | TreePath::Statics { prefix, .. } | TreePath::Groups { prefix, .. } => {
            Some(prefix)
        }
        TreePath::Placed { at, .. } => at.prefix(),
        TreePath::World | TreePath::Tables | TreePath::Domain(_) | TreePath::Physics(_) => None,
    }
}

/// Every leaf of my tree under `path`: what removing that subtree removes. A body of mine is asked for by name: the source
/// says that it has none, or what group it is in now.
fn leaves_under(tree: Option<&dyn Tree>, path: &TreePath, rep: &mut Repair) {
    leaves_outside(tree, path, &[], rep);
}

/// [`leaves_under`] but for what lies under one of `but`: it costs what goes, and the way there.
fn leaves_outside(tree: Option<&dyn Tree>, path: &TreePath, but: &[(Nibbles, Hash)], rep: &mut Repair) {
    let Some(t) = tree else { return };
    let mut stack = vec![path.clone()];
    while let Some(p) = stack.pop() {
        let Some(node) = t.node(&p) else { continue };
        let at = match &node {
            Node::Inner { prefix, .. } => Some(prefix.clone()),
            Node::Leaf { id, .. } => Some(Nibbles::of_id(*id)),
            _ => None,
        };
        if at.is_some_and(|at| but.iter().any(|(b, _)| at.starts_with(b))) {
            continue;
        }
        match &node {
            Node::Leaf { id, .. } => match (&p, &mut rep.groups) {
                (TreePath::Objects { .. }, _) => drop(rep.absent.insert(LeafKey::Object(*id))),
                (_, Some(g)) => drop(g.ids.insert(*id)),
                _ => {}
            },
            Node::Tables(hs) => {
                rep.absent.extend((0..hs.len()).map(|i| LeafKey::Table(i as u8)));
            }
            _ => stack.extend(children(&p, &node).into_iter().map(|c| c.0)),
        }
    }
}

/// What a member asked of my tree.
enum Asked {
    Paths(Vec<(TreePath, Reach)>),
    /// All below these paths that is near, in about so many bytes.
    Near(Vec<TreePath>, Near, usize),
    /// These objects' things, with the nodes on the way.
    Things(Vec<ObjectId>),
    Keys(Vec<LeafKey>),
}

/// The nodes from the root of the objects down to the thing that `id` is or belongs to, each at the path the one above names
/// it by; none where the tree doesn't have it, or not by place.
fn way_to(t: &dyn Tree, id: ObjectId) -> Vec<(TreePath, Node)> {
    let Some(record) = t.export(&[LeafKey::Placed(id)]).pop() else { return Vec::new() };
    let (mut way, mut at) = (Vec::new(), TreePath::World);
    for (n, node) in record.proof.iter().enumerate() {
        way.push((at.clone(), (**node).clone()));
        // What is below a thing comes with it.
        let Some(next) =
            record.proof.get(n + 1).filter(|_| !matches!(&at, TreePath::Placed { at: Placed::Thing(_), .. }))
        else {
            break;
        };
        let Some((path, _)) = children(&at, node).into_iter().find(|(_, h)| Some(*h) == next.hash()) else { break };
        at = path;
    }
    // Those above the objects are every asker's first.
    way.split_off(2.min(way.len()))
}

/// The records looked up at a time, each at most a reply long: what an answer that stops may have looked up for nothing.
const LOT: usize = 16;

/// The answer to one request: the nodes at its paths, with all below them or some ([`NEAR_LEAST`]), and the records it named or
/// that are all there is under a path asked for. It stops with the reply that takes it past `most` bytes. Every node comes before what is below it, and the nodes before
/// the records.
fn answer_of(t: &dyn Tree, (at, root, re): (Key, Hash, u32), asked: Asked, budget: usize, mut most: usize) -> Answer {
    let (mut nodes, mut keys, mut used) = (Vec::new(), Vec::new(), 0);
    let size = |(p, n): &(TreePath, Node)| path_size(p) + node_size(n);
    let mut near = None;
    let paths = match asked {
        Asked::Keys(k) => {
            keys = k;
            Vec::new()
        }
        Asked::Paths(paths) => paths,
        Asked::Near(paths, n, m) => {
            (near, most) = (Some(n), most.min(m));
            paths.into_iter().map(|p| (p, Reach::Below)).collect()
        }
        Asked::Things(ids) => {
            let mut seen = BTreeSet::new();
            let mut things = Vec::new();
            for id in ids {
                if used >= most {
                    break;
                }
                for (path, node) in way_to(t, id) {
                    if !seen.insert(path.clone()) {
                        continue;
                    }
                    match path {
                        TreePath::Placed { at: Placed::Thing(_), .. } => things.push((path, Reach::Below)),
                        _ => {
                            nodes.push((path, node));
                            used += nodes.last().map_or(0, size);
                        }
                    }
                }
            }
            things
        }
    };
    // Those asked for come first, and take `first` bytes.
    let (asked, mut first, mut n) = (paths.len(), 0, 0);
    let mut paths = VecDeque::from(paths);
    while let Some((path, reach)) = paths.pop_front().filter(|_| used < most) {
        n += 1;
        let along = n > asked && reach == Reach::Near;
        if along && used - first >= first.max(NEAR_LEAST) {
            break;
        }
        let Some(node) = node_of(t, &path) else { continue };
        if let (Node::Leaf { .. }, Some(key)) = (&node, record_at(&path, &node))
            && reach != Reach::Bare
            && !along
        {
            keys.push(key);
            continue;
        }
        if matches!(reach, Reach::Below | Reach::Near) {
            let below = children(&path, &node).into_iter().map(|(p, _)| p);
            paths.extend(below.filter(|p| near.is_none_or(|n| is_near(p, &n))).map(|p| (p, reach)));
        }
        if reach == Reach::Below {
            match &node {
                Node::World { .. } => keys.push(LeafKey::Config),
                Node::Tables(hs) => {
                    let own = (0..).zip(hs).filter(|(_, h)| **h != Hash::ZERO);
                    keys.extend(own.map(|(i, _)| LeafKey::Table(i)));
                }
                Node::Thing { .. } => keys.extend(record_at(&path, &node)),
                _ => {}
            }
        }
        nodes.push((path, node));
        used += nodes.last().map_or(0, size);
        if n <= asked {
            first = used;
        }
    }
    // Each record once, however often it was named.
    let mut named = BTreeSet::new();
    keys.retain(|k| named.insert(*k));
    let (mut msgs, mut first_large) = (Vec::new(), None);
    let part = Part::ONLY;
    if !nodes.is_empty() || keys.is_empty() {
        let some = split_to_fit(nodes, budget, size).into_iter();
        msgs.extend(some.map(|nodes| Msg::NodeReply { at, root, re, part, nodes }));
    }
    'lots: for lot in keys.chunks(LOT) {
        if used >= most && !msgs.is_empty() {
            break;
        }
        for (RecordParts { records, large, blobs, named }, long) in record_replies(t, lot, budget) {
            if used >= most && !msgs.is_empty() {
                break 'lots;
            }
            // It isn't carried, but it was put together.
            used += long.iter().map(|l| l.1.len()).sum::<usize>();
            for l in long {
                if first_large.as_ref().is_none_or(|f: &(LeafKey, Bytes)| l.0 < f.0) {
                    first_large = Some(l);
                }
            }
            used += records.iter().map(carried_size).sum::<usize>() + blobs.iter().map(|b| blob_size(b)).sum::<usize>();
            msgs.push(Msg::RecordReply { at, root, re, part, records, large, blobs, named });
        }
    }
    let of = msgs.len() as u32;
    for (i, m) in (0..).zip(&mut msgs) {
        if let Msg::NodeReply { part, .. } | Msg::RecordReply { part, .. } = m {
            *part = Part { i, of };
        }
    }
    Answer { msgs, first_large }
}

/// A record request's replies (4.2, step 3). Records within `budget` are carried whole, split by bytes; a longer one
/// is named ([`Large`]) with its length and proof, alone in its reply, and pulled in pieces. With each reply go the
/// blobs its records' rows reference (S2 v1.8): carried while the reply stays within `budget`, named past that, and
/// pulled. A reply whose names pass `MAX_ITEMS` or `MAX_NAMED` in all is halved again; a single record's go as they
/// are, and a reply over a codec limit is refused at encode (`encode_refused`). Each comes with the long records it names.
fn record_replies(t: &dyn Tree, keys: &[LeafKey], budget: usize) -> Vec<(RecordParts, Vec<(LeafKey, Bytes)>)> {
    let carried = |r: Record| Carried { key: r.key, bytes: r.bytes };
    let (whole, long): (Vec<Carried>, Vec<Carried>) =
        t.export(keys).into_iter().map(carried).partition(|r| r.bytes.len() <= budget);
    let mut todo: Vec<Vec<Carried>> =
        if whole.is_empty() && !long.is_empty() { Vec::new() } else { split_to_fit(whole, budget, carried_size) };
    todo.extend(long.into_iter().map(|r| vec![r]));
    todo.reverse();
    let mut out = Vec::new();
    while let Some(mut part) = todo.pop() {
        let used =
            part.iter().map(|r| if r.bytes.len() > budget { LARGE_SIZE } else { carried_size(r) }).sum::<usize>();
        let (blobs, named) =
            pack_blobs(t, &part.iter().map(|r| r.key).collect::<Vec<_>>(), budget.saturating_sub(used));
        let claimed = named.iter().map(|n| n.len).sum::<usize>();
        if part.len() > 1 && (named.len() > MAX_ITEMS || claimed > MAX_NAMED) {
            let back = part.split_off(part.len() / 2);
            todo.push(back);
            todo.push(part);
            continue;
        }
        let (records, large): (Vec<Carried>, Vec<Carried>) = part.into_iter().partition(|r| r.bytes.len() <= budget);
        let long = large.iter().map(|r| (r.key, r.bytes.clone())).collect();
        let hash = |r: &Carried| match pe_seams::placed::leaf_of(&r.key, &r.bytes) {
            Some(Node::Leaf { object_hash, .. }) => object_hash,
            _ => Hash::ZERO,
        };
        let large = large.into_iter().map(|r| Large { key: r.key, len: r.bytes.len(), hash: hash(&r) }).collect();
        out.push((RecordParts { records, large, blobs, named }, long));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each thing wanted is found once: a node by its path, a record by its own key or by the place it is alone under, and
    /// not where only the node will do (`bare`) or where nothing above it is wanted. The rest stays, in its order.
    #[test]
    fn what_an_answer_is_for_is_found_by_its_path_or_its_record() {
        let id = |hex: &str| ObjectId::from_u128(u128::from_str_radix(&format!("{hex:0<32}"), 16).expect("an id"));
        let place = |hex: &str| {
            let prefix = Nibbles::new(hex.bytes().map(|b| b - b'0').collect()).expect("a prefix");
            TreePath::Objects { domain: DomainId(0), prefix }
        };
        let path = |hex: &str, bare| Wanted::Path { path: place(hex), bare };
        let mut wants = Wants::default();
        // A hash that says which one it is.
        for (n, what) in [
            path("2", false),
            path("11", false),
            path("13", true),
            Wanted::Key(LeafKey::Object(id("4"))),
            Wanted::Key(LeafKey::Config),
            path("121", false),
            path("3", false),
        ]
        .into_iter()
        .enumerate()
        {
            wants.add(Want { what, hash: Hash([n as u8; 32]), above: Above::default(), lies: None });
        }
        let which = |w: Option<Want>| w.map(|w| w.hash.0[0]);
        assert_eq!(which(wants.record(&LeafKey::Object(id("122")), None)), None, "121 is before it and not above it");
        assert_eq!(which(wants.record(&LeafKey::Object(id("131")), None)), None, "only its node is wanted");
        assert_eq!(which(wants.record(&LeafKey::Object(id("0")), None)), None);
        assert_eq!(which(wants.record(&LeafKey::Object(id("1217")), None)), Some(5));
        assert_eq!(which(wants.record(&LeafKey::Object(id("1217")), None)), None, "once");
        assert_eq!(which(wants.record(&LeafKey::Object(id("4")), None)), Some(3));
        assert_eq!(which(wants.record(&LeafKey::Config, None)), Some(4));
        assert_eq!(which(wants.record(&LeafKey::Table(0), None)), None);
        assert_eq!(which(wants.node(&place("2"))), Some(0));
        assert_eq!(which(wants.record(&LeafKey::Object(id("21")), None)), None, "its place was answered by a node");
        assert_eq!(which(wants.node(&place("13"))), Some(2));
        assert_eq!(wants.into_list().map(|w| w.hash.0[0]).collect::<Vec<_>>(), [1, 6]);
    }
}

#[cfg(test)]
mod by_cell_tests {
    use super::*;
    use pe_seams::{Offset, Pos};
    use pe_world::components::{Collider, Folder, Protection, RigidBody, body_kind, shape_kind};
    use pe_world::{BlobStore, GENESIS, World};

    const D: DomainId = DomainId(0);
    const ME: MemberKey = MemberKey([1; 32]);

    fn oid(n: u128) -> ObjectId {
        ObjectId::from_u128(n)
    }

    fn at(x: f64, z: f64) -> pe_sim::Transform {
        pe_sim::Transform::at(Pos::ORIGIN.checked_add(Offset([x, 0.0, z])).expect("in range"))
    }

    fn pull_of(at: Key, target: Hash) -> Repair {
        let now = HostTime(0);
        Repair {
            at,
            heads: Vec::new(),
            target,
            base: PullBase::None,
            sources: Vec::new(),
            src: 0,
            due: false,
            retry_at: now,
            busy: 0,
            barren: 0,
            asked_at: now,
            sent_at: now,
            heard_at: now,
            arrived: None,
            flow: Flow::default(),
            phase: Phase::Importing,
            leaves: Vec::new(),
            absent: BTreeSet::new(),
            things: Default::default(),
            physics: None,
            groups: None,
            records: Vec::new(),
            blobs: BTreeMap::new(),
            large: BTreeMap::new(),
            named: BTreeMap::new(),
            named_hashes: BTreeSet::new(),
            image: None,
            bytes: 0,
            place: None,
        }
    }

    fn world(objects: u128) -> World {
        let mut w = World::new(1, BlobStore::default());
        w.register_folders();
        w.go_by_cell(true);
        for id in 1..=objects {
            w.create(oid(id), None, ME, GENESIS).expect("made");
            w.insert(oid(id), at(id as f64 * 7.0, 0.0)).expect("placed");
        }
        w
    }

    /// A pull from `theirs` onto `mine` with nothing between the two: the import it ends in, and how many nodes and records it
    /// asked for. `below`: all below the root at once, as a joiner asks.
    fn pulled(theirs: &World, mine: Option<&World>, below: bool) -> (CutImport, usize, usize) {
        let (from, onto) = (theirs.tree(D), mine.map(|m| m.tree(D)));
        let tree = onto.as_ref().map(|t| t as &dyn Tree);
        let at = CutRef { line: theirs.line(), height: SIGNED_HEIGHT, frame: theirs.frame() };
        let key = Key { line: at.line, frame: at.frame };
        let mut rep = pull_of(key, from.root());
        let mut nodes = 0;
        let first = Wanted::Path { path: TreePath::World, bare: false };
        let mut queue = VecDeque::from([Want { what: first, hash: from.root(), above: Above::default(), lies: None }]);
        while let Some(w) = queue.pop_front() {
            let first = format!("{:?}", w.what);
            let asked = match &w.what {
                Wanted::Key(k) => Asked::Keys(vec![*k]),
                Wanted::Path { path, bare } => {
                    let reach = if *bare {
                        Reach::Bare
                    } else if below {
                        Reach::Below
                    } else {
                        Reach::Node
                    };
                    Asked::Paths(vec![(path.clone(), reach)])
                }
            };
            let mut wants = Wants::default();
            wants.add(w);
            let answer = answer_of(&from, (key, from.root(), 0), asked, 1 << 20, usize::MAX);
            for m in answer.msgs {
                match m {
                    Msg::NodeReply { nodes: got, .. } => {
                        for (path, node) in got {
                            let Some(w) = wants.node(&path) else { continue };
                            assert!(node.hash() == Some(w.hash) && extends(&path, &node), "{path:?}");
                            nodes += 1;
                            wants.extend(descend(&mut rep, tree, &path, &node, &w));
                        }
                    }
                    Msg::RecordReply { records, .. } => {
                        for r in records {
                            let leaf = pe_seams::placed::leaf_of(&r.key, &r.bytes);
                            let hash = leaf.as_ref().and_then(Node::hash);
                            let Some(w) = wants.record(&r.key, hash) else { continue };
                            if let Some(leaf) = leaf {
                                assert_eq!(hash, Some(w.hash), "{:?}", r.key);
                                if !lacks(&mut rep, tree, &w, &leaf) {
                                    continue;
                                }
                            }
                            rep.records.push(Record { key: r.key, bytes: r.bytes, proof: w.above.to_vec() });
                        }
                    }
                    _ => unreachable!("an answer from the tree"),
                }
            }
            let left: Vec<Want> = wants.into_list().collect();
            assert!(left.iter().all(|w| format!("{:?}", w.what) != first), "not answered");
            left.into_iter().rev().for_each(|w| queue.push_front(w));
        }
        rep.settle_things(tree, D);
        let fetched: BTreeSet<LeafKey> = rep.leaves.iter().copied().collect();
        rep.absent.retain(|k| !fetched.contains(k));
        let keys: Vec<LeafKey> = rep.records.iter().map(|r| r.key).collect();
        let records = rep.records.len();
        let physics = PhysicsImage { domain: D, frame: at.frame, global: theirs.physics_global(), bytes: Bytes::new() };
        let import = CutImport {
            cut: Cut { at, heads: Vec::new() },
            target_root: from.root(),
            blobs: from.export_blobs(&keys),
            records: rep.records,
            absent: rep.absent.into_iter().collect(),
            physics: Some(physics),
        };
        (import, nodes, records)
    }

    /// How many round trips `mine` waits for until it has all it lacks of `theirs`, if it asks for everything it knows of at
    /// once, and the bytes of all nodes that come.
    fn round_trips(theirs: &World, mine: &World) -> (usize, usize) {
        let (from, onto) = (theirs.tree(D), mine.tree(D));
        let key = Key { line: theirs.line(), frame: theirs.frame() };
        let mut rep = pull_of(key, from.root());
        let first = Wanted::Path { path: TreePath::World, bare: false };
        let mut left = vec![Want { what: first, hash: from.root(), above: Above::default(), lies: None }];
        let (mut trips, mut bytes) = (0, 0);
        while !left.is_empty() {
            trips += 1;
            let (mut paths, mut keys, mut wants) = (Vec::new(), Vec::new(), Wants::default());
            for w in &left {
                match &w.what {
                    Wanted::Path { path, bare } => {
                        paths.push((path.clone(), if *bare { Reach::Bare } else { Reach::Near }));
                    }
                    Wanted::Key(k) => keys.push(*k),
                }
            }
            wants.extend(left);
            for asked in [Asked::Paths(paths), Asked::Keys(keys)] {
                for m in answer_of(&from, (key, from.root(), 0), asked, 1 << 20, 2 << 20).msgs {
                    match m {
                        Msg::NodeReply { nodes, .. } => {
                            for (path, node) in nodes {
                                bytes += path_size(&path) + node_size(&node);
                                let Some(w) = wants.node(&path) else { continue };
                                assert!(node.hash() == Some(w.hash) && extends(&path, &node), "{path:?}");
                                wants.extend(descend(&mut rep, Some(&onto), &path, &node, &w));
                            }
                        }
                        Msg::RecordReply { records, .. } => {
                            for r in records {
                                let leaf = pe_seams::placed::leaf_of(&r.key, &r.bytes).and_then(|l| l.hash());
                                wants.record(&r.key, leaf);
                            }
                        }
                        _ => unreachable!("an answer from the tree"),
                    }
                }
            }
            left = wants.into_list().collect();
            assert!(trips < 100, "{} are still open", left.len());
        }
        (trips, bytes)
    }

    /// By cell a tree has many levels: 400 things in a row, 3 km long, lie eight cubes deep. One of them moved by half a metre,
    /// or all of them did: a repair has them after a few round trips, not one for each level. Where one did, few nodes come
    /// that it has already. Red with one level for each round trip, and the second with only 16 KiB for the whole answer.
    #[test]
    fn a_repair_by_cell_takes_few_round_trips() {
        let mine = world(400);
        let after = |moved: std::ops::RangeInclusive<u128>| {
            let mut theirs = mine.clone();
            for id in moved {
                theirs.insert(oid(id), at(id as f64 * 7.0 + 0.5, 0.0)).expect("moved");
            }
            let (trips, bytes) = round_trips(&theirs, &mine);
            println!("{trips} round trips, {bytes} bytes of nodes");
            (trips, bytes)
        };
        let ((one, bytes), (all, _)) = (after(200..=200), after(1..=400));
        assert!(one <= 3, "{one} round trips for one");
        assert!(bytes <= 3 * NEAR_LEAST, "{bytes} bytes");
        assert!(all <= 5, "{all} round trips for all");
    }

    /// By cell a record is found by its leaf's hash: a thing's own first where that is wanted, else the place it is alone
    /// under, once; not one of which only the node will do, and not one answered by its node meanwhile. A false record is
    /// taken for the one it says it is, so that it is found out. Red with a hash left behind when a node answers its place:
    /// it hides the other place with the same content, 8; and with `bare` not looked at: the place of 3 is taken.
    #[test]
    fn a_record_by_cell_is_found_by_its_hash() {
        let place = |cell_of: u128| {
            let at = Placed::Parts { thing: oid(cell_of), prefix: Nibbles::new(vec![1]).expect("a prefix") };
            TreePath::Placed { domain: D, at }
        };
        let hash = |n: u8| Hash([n; 32]);
        let mut wants = Wants::default();
        for (what, n) in [
            (Wanted::Path { path: place(1), bare: false }, 1),
            (Wanted::Path { path: place(2), bare: false }, 2),
            (Wanted::Path { path: place(3), bare: true }, 3),
            (Wanted::Key(LeafKey::Placed(oid(4))), 4),
            // Two places with the same content: each is answered once.
            (Wanted::Path { path: place(5), bare: false }, 5),
            (Wanted::Path { path: place(6), bare: false }, 5),
            (Wanted::Key(LeafKey::Placed(oid(7))), 7),
            (Wanted::Path { path: place(8), bare: false }, 2),
        ] {
            wants.add(Want { what, hash: hash(n), above: Above::default(), lies: None });
        }
        let placed = |id: u128| LeafKey::Placed(oid(id));
        let which = |w: Option<Want>| w.map(|w| format!("{:?}", w.what));
        let path = |of: u128, bare| Some(format!("{:?}", Wanted::Path { path: place(of), bare }));
        let key = |of: u128| Some(format!("{:?}", Wanted::Key(placed(of))));
        // Whatever its id, and a row's as well as a thing's.
        assert_eq!(which(wants.record(&placed(90), Some(hash(1)))), path(1, false));
        assert_eq!(which(wants.record(&placed(90), Some(hash(1)))), None, "once");
        assert_eq!(which(wants.record(&placed(90), Some(hash(3)))), None, "only its node is wanted");
        assert_eq!(which(wants.record(&placed(4), Some(hash(4)))), key(4));
        let row = LeafKey::Rows { table: pe_world::tree::table::COOLDOWNS, id: oid(90) };
        assert_eq!(which(wants.record(&row, Some(hash(5)))), path(5, false));
        assert_eq!(which(wants.record(&row, Some(hash(5)))), path(6, false));
        assert_eq!(which(wants.node(&place(2))), path(2, false));
        assert_eq!(which(wants.record(&placed(90), Some(hash(2)))), path(8, false), "a node answered 2 already");
        assert_eq!(which(wants.record(&placed(7), Some(hash(8)))), key(7), "a false one");
        assert_eq!(wants.into_list().map(|w| w.hash).collect::<Vec<_>>(), [hash(3)]);
    }

    /// Between any two states of a world that is edited at random, and onto none at all: a pull by cell takes one to the other,
    /// to the same root, whichever way it asks.
    #[test]
    fn a_pull_by_cell_takes_any_state_to_any_other() {
        let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
        let mut next = move |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        let (mut gone, mut kept) = (0, 0);
        for round in 0..4 {
            let mut w = world(25);
            let mut states = vec![w.clone()];
            for step in 0..150u64 {
                for _ in 0..1 + next(6) {
                    edit(&mut w, &mut next);
                }
                let mine = &states[next(states.len() as u64) as usize];
                for below in [false, true] {
                    let (import, _, records) = pulled(&w, Some(mine), below);
                    gone += import.absent.len();
                    kept += w.store().objects().count().saturating_sub(records);
                    let got = mine.import(D, &import).unwrap_or_else(|e| panic!("round {round}, step {step}: {e:?}"));
                    assert_eq!(got.root_hash(D), w.root_hash(D), "round {round}, step {step}, all below: {below}");
                }
                if step % 10 == 0 {
                    let mut bare = World::new(1, BlobStore::default());
                    bare.go_by_cell(true);
                    let got = bare.import(D, &pulled(&w, None, true).0).expect("a whole world");
                    assert_eq!(got.root_hash(D), w.root_hash(D), "round {round}, step {step}: onto none");
                }
                states.push(w.clone());
            }
        }
        assert!(gone > 1_000 && kept > 1_000, "{gone} went, {kept} weren't fetched");
    }

    fn edit(w: &mut World, next: &mut impl FnMut(u64) -> u64) {
        let id = oid(1 + u128::from(next(30)));
        let there = w.store().exists(id);
        if !there {
            if next(3) > 0 {
                w.create(id, None, ME, GENESIS).expect("made");
            }
            return;
        }
        match next(12) {
            // Its bodies' hashes: who takes the state over has to have the same.
            10 => {
                let mut some = |n| {
                    let of = |x| (oid(x), Hash([next(3) as u8; 32]));
                    pe_seams::Trie::new((1..=30).filter(|x| x % 4 == n).map(of).collect::<Vec<_>>())
                };
                let (statics, groups) = (some(0), some(1));
                w.set_bodies(statics, groups);
            }
            0 | 1 => {
                let kind = [body_kind::STATIC, body_kind::KINEMATIC, body_kind::DYNAMIC][next(3) as usize];
                w.insert(id, RigidBody { kind, ..RigidBody::default() }).expect("a body");
            }
            2 => {
                let size = [[0.5f32, 4.0, 60.0][next(3) as usize]; 3];
                w.insert(id, Collider { kind: shape_kind::BOX, size, ..Collider::default() }).expect("a shape");
            }
            3 | 4 => {
                let to = oid(1 + u128::from(next(30)));
                // Refused below itself: then nothing changes.
                let _ = w.reparent_for_test(id, (next(4) > 0).then_some(to));
            }
            5 => w.insert(id, Folder::default()).expect("a folder"),
            6 => w.insert(id, Protection { owner: ME }).expect("protected"),
            7 if next(3) == 0 => w.destroy_for_test(id),
            7 => w.delete_for_test(id, Frame(next(3))),
            8 => w.cooldown_for_test(MemberKey([next(2) as u8; 32]), oid(1 + u128::from(next(30))), Frame(next(3))),
            _ => {
                let (x, z) = (next(9) as f64 * 11.0, next(9) as f64 * 11.0);
                let framed = w.store().frame_of(id).is_some();
                // Refused where something below it would be left without a frame: then nothing changes.
                let _ = w.insert(id, if framed { pe_sim::Transform::local([x, 0.0, z]) } else { at(x, z) });
            }
        }
    }

    /// A machine with many parts that went to another cell is compared with itself: its own record is fetched, and none of its
    /// parts; none of them goes either. Red when what isn't in its old cell any more is taken for gone, and when whatever turns up
    /// is only struck off what is noted by then.
    #[test]
    fn a_thing_that_went_to_another_cell_keeps_its_parts() {
        let mut w = world(0);
        for (id, x) in [(1, 0.0), (2, 9_000.0)] {
            w.create(oid(id), None, ME, GENESIS).expect("made");
            w.insert(oid(id), at(x, 0.0)).expect("placed");
            w.insert(oid(id), RigidBody { kind: body_kind::DYNAMIC, ..RigidBody::default() }).expect("a body");
            for part in 0..200 {
                w.create(oid(id * 1_000 + part), Some(oid(id)), ME, GENESIS).expect("a part");
            }
        }
        let mut moved = w.clone();
        moved.insert(oid(1), at(70_000.0, 0.0)).expect("moved");
        let (import, nodes, records) = pulled(&moved, Some(&w), false);
        let keys: Vec<LeafKey> = import.records.iter().map(|r| r.key).collect();
        assert_eq!((keys, records), (vec![LeafKey::Placed(oid(1))], 1));
        assert!(import.absent.is_empty(), "{:?}", import.absent);
        assert!(nodes < 15, "{nodes} nodes");
        assert_eq!(w.import(D, &import).expect("taken").root_hash(D), moved.root_hash(D));
        // And back. With other things on both sides of each of its places, a cube around either is there with it and without. So the
        // two are compared one after the other, and one of the two ways the new one comes first.
        let beside = |w: &World| {
            let mut w = w.clone();
            for (id, x) in [(3, 3_000.0), (4, 66_000.0), (5, 79_000.0)] {
                w.create(oid(id), None, ME, GENESIS).expect("made");
                w.insert(oid(id), at(x, 0.0)).expect("placed");
            }
            w
        };
        for (w, moved) in [(w.clone(), moved.clone()), (beside(&w), beside(&moved))] {
            for below in [false, true] {
                for (theirs, mine) in [(&moved, &w), (&w, &moved)] {
                    let (import, ..) = pulled(theirs, Some(mine), below);
                    assert!(import.absent.is_empty(), "{:?}", import.absent);
                    assert_eq!(mine.import(D, &import).expect("taken").root_hash(D), theirs.root_hash(D));
                }
            }
        }
        // One that is gone goes with all its parts.
        let mut without = w.clone();
        without.destroy_for_test(oid(1));
        let (import, ..) = pulled(&without, Some(&w), false);
        assert_eq!((import.records.len(), import.absent.len()), (0, 201));
        assert_eq!(w.import(D, &import).expect("taken").root_hash(D), without.root_hash(D));
    }

    /// A cooldown on an object that is as it was is fetched with it, and one on an object that is gone by itself.
    #[test]
    fn a_row_comes_with_its_object_or_alone() {
        let w = world(20);
        for (x, key) in [
            (7, LeafKey::Placed(oid(7))),
            (500, LeafKey::Rows { table: pe_world::tree::table::COOLDOWNS, id: oid(500) }),
        ] {
            let mut later = w.clone();
            later.cooldown_for_test(ME, oid(x), Frame(9));
            for (theirs, mine) in [(&later, &w), (&w, &later)] {
                let (import, ..) = pulled(theirs, Some(mine), false);
                let keys: Vec<LeafKey> = import.records.iter().map(|r| r.key).chain(import.absent.clone()).collect();
                assert_eq!(keys, vec![key], "of {x}");
                assert_eq!(mine.import(D, &import).expect("taken").root_hash(D), theirs.root_hash(D));
            }
        }
    }

    /// One that went leaves its mark in its cell, which is fetched by itself: in place of the thing, and away again with it.
    #[test]
    fn a_mark_comes_in_place_of_its_thing() {
        let w = world(20);
        let mut later = w.clone();
        later.delete_for_test(oid(7), Frame(9));
        let mark = LeafKey::Rows { table: pe_world::tree::table::TOMBSTONES, id: oid(7) };
        for (theirs, mine, comes, goes) in
            [(&later, &w, mark, LeafKey::Placed(oid(7))), (&w, &later, LeafKey::Placed(oid(7)), mark)]
        {
            let (import, ..) = pulled(theirs, Some(mine), false);
            let keys: Vec<LeafKey> = import.records.iter().map(|r| r.key).collect();
            assert_eq!((keys, &import.absent), (vec![comes], &vec![goes]));
            assert_eq!(mine.import(D, &import).expect("taken").root_hash(D), theirs.root_hash(D));
        }
    }
}
