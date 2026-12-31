//! The change log: what became of each entry, from the change record beside S5 and agreement's final cuts (api.md
//! 5.3.2, 9.1, 9.2 steps 6-7).
//!
//! pe-app feeds it every publication's `FrameView.changes` (the entries stepped since the last one, with their
//! outcomes; a re-stepped entry appears again and the newest verdict wins), and every final cut with the entries
//! that cut voided (`confirm_cut`). For the changes this machine submitted (`track`: their chain, seq and stamp),
//! a final cut whose frame is above the stamp decides (S3 v1.1; engine-architect):
//! - voided by that cut (late, or back-stamped) is `dropped`: no replica applies it, so its local effect is undone;
//! - included and not voided is `final` (or a final refusal), once the view's `final_frame` has also passed the frame
//!   it was stepped at here: only then is this machine's verdict for it the quorum's (S5 v1.5; coordinator). While a repair is under way `final_frame` waits, so a verdict stepped on a diverged state is
//!   never called final;
//! - neither stays as it was: pending, until a later cut includes it or voids it.
//!
//! The replica's own records end an entry too: `dropped` (an entry it stepped that the final order leaves out) and
//! `unknown` (after a rung-2 import: in the final order, stepped on a wrong state; coordinator). Each resolves once: a later record or cut saying the same is not reported again.
//!
//! Finality never comes from the frame alone: a dropped change is never stepped again on its author's machine, so a
//! frame test would call it final (@chunks-reviewer's Medium). `apply` waits here, on its own thread. Kept
//! bounded, each kind of entry by itself ([`Pool`]): settled entries are evicted first, oldest first, without scanning.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Instant;

use pe_core::{ChainId, EntryRef, Frame as CoreFrame, LineId, MemberKey, ObjectId};
use pe_seams::world_api::{Frame, HeldBatch, SessionEvent, SessionHealth, Status, TxId, Wait};
use pe_seams::{Activation, ActivationKey, Class, Cut, Health, Outcome as WorldOutcome, StepRecord, VoidReason};
use pe_world::WorldSnapshot;
use pe_world::edit::Transaction;

use crate::children::Marks;
use crate::left::End;
use crate::queue::Submission;
use crate::resend::{self, BOUND, Carrier, Later, Map, Slots, backoff};
use crate::stream::{Retention, Stream};

/// The most entries remembered of each [`Pool`] [I].
pub const CAPACITY: usize = 10_000;

/// What an entry is remembered as. Each pool has room for [`CAPACITY`] entries of its own, so what one kind brings
/// never costs another its fates: two players' hands alone make about 120 entries a second, which would push out an
/// edit made 80 s ago, final or not.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pool {
    /// This machine's own changes, from their receipt on: an outage can keep one unsettled for minutes.
    Own,
    /// Everybody else's changes, once stepped here.
    Others,
    /// Players' inputs, this machine's included. Nobody asks for their fates: they only keep a re-step that changed
    /// nothing from being told again.
    Inputs,
}

impl Pool {
    const ALL: [Pool; 3] = [Pool::Own, Pool::Others, Pool::Inputs];

    /// The pool of an entry stepped here that this machine didn't submit as a change.
    fn of(class: Class) -> Pool {
        match class {
            Class::Input => Pool::Inputs,
            Class::Edit | Class::Governance | Class::Protocol => Pool::Others,
        }
    }
}

/// One [`Pool`]'s entries, for eviction without a scan. Both queues are cleaned lazily: an id in them counts only
/// while [`Inner::pool`] has it in this pool.
#[derive(Default)]
struct Members {
    /// How many entries [`Inner::pool`] has in this pool.
    count: usize,
    /// In the order they came.
    order: VecDeque<TxId>,
    /// The settled ones, in the order they settled.
    settled: VecDeque<TxId>,
}
/// The most bytes of this machine's own transactions kept for the re-send backstop, and separately of held
/// batches (api.md 9.4) [I].
pub const KEPT_BYTES: usize = 64 << 20;
/// The most held batches kept (api.md 9.4) [I].
pub const HELD_BATCHES: usize = 64;

/// What pe-api keeps of one of its own changes, to re-send it (api.md 9.4). Shared, not copied.
#[derive(Clone, Debug)]
pub struct Kept {
    pub tx: Arc<Transaction>,
    /// Its `ObjectRef`s and fields, from the schema at submission.
    pub slots: Arc<Slots>,
    /// The line and author its created ids derive from.
    pub line: LineId,
    pub author: MemberKey,
    /// When `apply` first submitted it: the one-minute bound counts from here.
    pub first: Instant,
}

/// Why a change of this machine's ended `dropped`, beyond a void (api.md 9.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DropNote {
    /// The author's later changes had replaced all of it, so nothing was re-sent.
    Superseded,
    /// Re-sending stopped at the one-minute bound; it is in this held batch.
    Held(u64),
}

/// A held batch's handle, as the API shows it: opaque, `"h:"` and 16 hex digits.
pub fn handle(b: u64) -> String {
    format!("h:{b:016x}")
}

fn parse_handle(h: &str) -> Option<u64> {
    let x = h.strip_prefix("h:")?;
    let ok = x.len() == 16 && x.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c));
    if ok { u64::from_str_radix(x, 16).ok() } else { None }
}

/// What the simulation thread takes from the backstop ahead of a fresh change (api.md 9.4).
#[derive(Clone, Debug)]
pub enum Taken {
    /// A re-send of change `origin`, prepared; `op_back`: each op's index in the original.
    Resend { origin: TxId, sub: Submission, op_back: Arc<[u32]> },
    /// A re-point follow-up: tracked for its cut, reported nowhere in `mine`.
    FollowUp(Submission),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// Its newest carrier is in agreement, or settled.
    Live,
    /// To be re-sent from this instant.
    Due(Instant),
    /// Taken by the simulation thread; its receipt is on the way.
    Taken,
    /// In a held batch.
    Held(u64),
    /// Discarded, or let go.
    Gone,
}

/// One of this machine's own changes, while kept.
struct Own {
    kept: Kept,
    owner: Owner,
    /// Submission order on this machine (the chain's seq order).
    n: u64,
    /// The entries that carried it, oldest first: the original, then each re-send.
    carriers: Vec<Carrier>,
    phase: Phase,
    /// The backstop has it: `mine` hears nothing until its one final notice.
    open: bool,
    /// Re-sends taken so far.
    tries: u32,
    /// Each carrier's ops back to the original's, beside `carriers` (`None` for the original).
    backs: Vec<Option<Arc<[u32]>>>,
    /// Its final notice, once the backstop gave it.
    closed: Option<Fate>,
    /// An accepted dependent already given its re-point follow-up.
    repointed: bool,
    bytes: usize,
}

impl Own {
    /// The owner, with the newest carrier's ops mapped back to the API's.
    fn owner_now(&self) -> Owner {
        match self.backs.last().and_then(|b| b.as_ref()) {
            None => self.owner.clone(),
            Some(back) => Owner {
                op_of: back.iter().map(|&i| self.owner.op_of.get(i as usize).copied().unwrap_or(i)).collect(),
                ..self.owner.clone()
            },
        }
    }

    fn last(&self) -> TxId {
        TxId::from(self.carriers.last().expect("a carrier").entry)
    }

    /// Re-sent at least once, or in the backstop's hands: its notices go under its original id.
    fn aliased(&self) -> bool {
        self.open || self.carriers.len() > 1 || matches!(self.phase, Phase::Held(_) | Phase::Gone)
    }
}

/// Who submitted one of this machine's changes through the API, for `watch`'s `mine` (api.md 5.4).
#[derive(Clone, Debug, PartialEq)]
pub struct Owner {
    /// The caller's principal: a caller's own changes are those submitted under it, from any connection.
    pub principal: Arc<str>,
    /// For each pe-world op, the API op it came from, to name it in a refusal.
    pub op_of: Arc<[u32]>,
    /// The caller's `$names` for the objects it creates, with their new indices.
    pub refs: Arc<[(String, u32)]>,
}

/// One item of the change stream behind `watch` (api.md 5.4, 9.1). Raw and cheap to push: `watch` describes it on
/// the caller's thread.
#[derive(Clone, Debug, PartialEq)]
pub enum FeedItem {
    /// One of this machine's changes reached agreement as `change`, stamped `frame`.
    Submitted { change: TxId, frame: Frame, owner: Option<Owner> },
    /// An entry was stepped here, or re-stepped with another result (a re-step that changes nothing is not
    /// reported again). `undid`: the earlier step that applied it, when this one doesn't (a retraction).
    /// `status`/`is_final`: its fate as of this step.
    Stepped { step: StepRecord, undid: Option<StepRecord>, status: Status, is_final: bool, owner: Option<Owner> },
    /// An entry known here was settled: `final`, `dropped` or a final refusal, by a final cut, or once the view's
    /// `final_frame` passed the step of an entry a cut had included. `step`: its newest step here.
    /// `resent_as`: the entry now carrying a change the backstop re-sent (api.md 9.4); `note`: why it is dropped.
    Settled {
        change: TxId,
        status: Status,
        is_final: bool,
        step: Option<StepRecord>,
        owner: Option<Owner>,
        resent_as: Option<TxId>,
        note: Option<DropNote>,
    },
    /// The newest final frame moved.
    Final { frame: Frame },
    /// A code change's version activated or was voided, and a final frame has passed it (api.md 7; S5 v1.8's
    /// `FrameView.activations`). `change`: the commit's entry.
    /// `corrected`: it replaces an activation told earlier for this change (a late change re-run in below the final
    /// frame, S5 v1.13).
    Activation { change: TxId, owner: Option<Owner>, activation: Activation, corrected: bool },
    /// Session news: from pe-app, membership taking effect, catching up and caught up; from the view, its health
    /// changing (api.md 5.4 `session`).
    Session(pe_seams::world_api::SessionEvent),
    /// Objects that came into the player's range and that left it (api.md 5.4): not changes, and nobody's.
    Range { came: Arc<[ObjectId]>, went: Arc<[ObjectId]> },
    /// The place a change was made in was left before it settled there, or whoever is there has told how it ended
    /// ([`crate::left`]; `told` says which, [`ChangeLog::left`] what).
    Left { change: TxId, owner: Option<Owner>, told: bool },
    /// The size limit let a held batch go: to each principal with changes in it, its `held_discarded` with
    /// `count` being theirs (api.md 9.4).
    HeldDiscarded { handle: String, counts: Vec<(Arc<str>, u32)> },
}

/// An entry's newest verdict.
#[derive(Clone, Debug, PartialEq)]
pub struct Fate {
    pub change: TxId,
    /// The frame it was (re-)stepped at; `None` if it was settled without being stepped here.
    pub frame: Option<Frame>,
    pub status: Status,
    /// For `refused` (and `dropped`, `unknown`): whether that is final.
    pub is_final: bool,
    /// pe-world's outcome at its newest step, if it was stepped here.
    pub outcome: Option<WorldOutcome>,
    /// Its newest step here.
    pub step: Option<StepRecord>,
    /// Who submitted it, if it was submitted through this machine's API.
    pub owner: Option<Owner>,
    /// The entry now carrying it, when the backstop re-sent it (api.md 9.4).
    pub resent_as: Option<TxId>,
    /// Why it is dropped, beyond a void.
    pub note: Option<DropNote>,
}

#[derive(Clone)]
struct Coords {
    chain: ChainId,
    seq: u64,
    stamp: Frame,
    owner: Option<Owner>,
}

struct Inner {
    fates: HashMap<TxId, Fate>,
    /// The pool of each entry remembered: those with a fate, and this machine's own changes from their receipt on.
    pool: HashMap<TxId, Pool>,
    /// The pools, in [`Pool::ALL`]'s order.
    members: [Members; Pool::ALL.len()],
    final_frame: Option<Frame>,
    /// In a world of cells: up to which frame everything has settled ([`ChangeLog::settled_upto`]).
    settled_upto: Option<Frame>,
    /// Entries a final cut has settled: included (true) or voided (false). A later re-step can't unsettle them.
    settled: HashMap<TxId, bool>,
    /// This machine's submissions no cut has decided yet, for `Cut::includes`: all in [`Pool::Own`].
    coords: HashMap<TxId, Coords>,
    /// Entries a cut included whose step `final_frame` hasn't passed yet, by step frame. Stale pairs are skipped.
    awaiting: BTreeSet<(Frame, TxId)>,
    /// The view's health, as of the newest publication.
    health: Health,
    /// This machine's own changes, kept for the backstop (api.md 9.4), by their original id.
    own: HashMap<TxId, Own>,
    /// The same, in submission order.
    own_order: BTreeMap<u64, TxId>,
    /// Every carrier of a kept change, the original included, to its original id.
    carrier_of: HashMap<TxId, TxId>,
    next_n: u64,
    kept_bytes: usize,
    /// Held batches, by handle: their changes in order.
    batches: BTreeMap<u64, Vec<TxId>>,
    held_bytes: usize,
    /// The batch an outage's changes join while the backstop has re-sends waiting.
    open_batch: Option<u64>,
    next_batch: u64,
    /// Accepted dependents waiting for their re-point follow-up.
    follow_ups: VecDeque<TxId>,
    /// Kept changes the backstop has open.
    open_count: usize,
    /// Activations and voids published but not yet passed by a final frame, by key; a later record supersedes,
    /// a retraction removes (S5 v1.8).
    activations: BTreeMap<ActivationKey, Activation>,
    /// Those told, by the commit's entry, for `history` and `get`; bounded like the fates.
    told: HashMap<TxId, Activation>,
    told_order: VecDeque<TxId>,
    /// This machine's changes whose place it left before they settled there: how each ended and by whose word, once told.
    left: HashMap<TxId, Option<(End, Option<MemberKey>)>>,
    /// The world is one of cells ([`ChangeLog::in_cells`]): what settles there [`ChangeLog::settled_in_cells`] says, and the
    /// final frame doesn't.
    in_cells: bool,
    /// This machine's changes that may still settle there. Stale ones are dropped when it is read.
    waiting: BTreeSet<TxId>,
    /// Up to which frame its cells were settled when each was told as settled there.
    told_settled: HashMap<TxId, Frame>,
    /// This machine's own changes that applied and whose marks aren't worked out yet ([`ChangeLog::place`]), and the marks of
    /// the others, each with the frame it was stepped at.
    unplaced: BTreeSet<TxId>,
    marks: HashMap<TxId, (CoreFrame, Marks)>,
    /// [`ChangeLog::close`]d.
    closed: bool,
}

pub struct ChangeLog {
    /// The newest published snapshot, for preparing a re-send (set by `Api::new`).
    latest: OnceLock<Box<dyn Fn() -> Arc<WorldSnapshot> + Send + Sync>>,
    inner: Mutex<Inner>,
    changed: Condvar,
    /// The change stream behind `watch`, appended under the log's lock, so its order is the log's (the push is an
    /// append and a notify; nothing takes the log's lock while holding the stream's).
    feed: Stream<Arc<FeedItem>>,
    pub(crate) followed: crate::follow::Followed,
    /// When the objects that callers read or follow were last here.
    pub(crate) seen: Arc<crate::seen::Seen>,
    /// What callers read or follow whose newest state only others have, for pe-app.
    pub looked: crate::looked::Looked,
}

/// A stream epoch unlikely to repeat across runs, so an old cursor is refused, never misread.
fn epoch() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64);
    (t ^ N.fetch_add(1, Ordering::Relaxed).rotate_left(40)) & 0xffff_ffff_ffff
}

/// An entry's status from its newest outcome here, a final cut's decision (included or voided), and whether the
/// view's `final_frame` has passed its step (`passed`).
fn status(outcome: Option<&WorldOutcome>, settled: Option<bool>, passed: bool) -> (Status, bool) {
    match (outcome, settled) {
        (_, Some(false)) | (Some(WorldOutcome::Dropped { .. }), _) => (Status::Dropped, true),
        (Some(WorldOutcome::Unknown { .. }), _) => (Status::Unknown, true),
        (Some(WorldOutcome::NotHere { .. }), _) => (Status::Unknown, false),
        (Some(WorldOutcome::Refused { .. }), s) => (Status::Refused, s == Some(true) && passed),
        (Some(WorldOutcome::Applied { .. }), Some(true)) if passed => (Status::Settled, false),
        (Some(WorldOutcome::Applied { .. }), _) => (Status::Accepted, false),
        // Included, but not stepped here (yet): its verdict is not known here.
        (None, _) => (Status::Queued, false),
    }
}

/// Whether `final_frame` is past `frame`: a cut at frame `f` covers the entries stamped below `f` (S3, S5 v1.5).
fn passed(final_frame: Option<Frame>, frame: Option<Frame>) -> bool {
    matches!((final_frame, frame), (Some(ff), Some(f)) if f < ff)
}

/// S5's health as WorldApi's session shows it.
pub fn session_health(h: Health) -> SessionHealth {
    match h {
        Health::Agreed => SessionHealth::Agreed,
        Health::Repairing { since } => SessionHealth::Repairing { since: since.0 },
    }
}

impl Default for ChangeLog {
    fn default() -> Self {
        Self::new()
    }
}

impl ChangeLog {
    pub fn new() -> Self {
        Self::with_retention(Retention::DEFAULT)
    }

    /// A log whose change stream keeps `r` (spec 9.1).
    pub fn with_retention(r: Retention) -> Self {
        ChangeLog {
            feed: Stream::new(epoch(), r),
            followed: Default::default(),
            seen: Default::default(),
            looked: Default::default(),
            inner: Mutex::new(Inner {
                fates: HashMap::new(),
                pool: HashMap::new(),
                members: Default::default(),
                final_frame: None,
                settled_upto: None,
                settled: HashMap::new(),
                coords: HashMap::new(),
                awaiting: BTreeSet::new(),
                health: Health::Agreed,
                own: HashMap::new(),
                own_order: BTreeMap::new(),
                carrier_of: HashMap::new(),
                next_n: 0,
                kept_bytes: 0,
                batches: BTreeMap::new(),
                held_bytes: 0,
                open_batch: None,
                next_batch: epoch() << 16,
                follow_ups: VecDeque::new(),
                open_count: 0,
                activations: BTreeMap::new(),
                told: HashMap::new(),
                told_order: VecDeque::new(),
                left: HashMap::new(),
                in_cells: false,
                waiting: BTreeSet::new(),
                told_settled: HashMap::new(),
                unplaced: BTreeSet::new(),
                marks: HashMap::new(),
                closed: false,
            }),
            latest: OnceLock::new(),
            changed: Condvar::new(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// pe-api, on a receipt: where this machine's change sits in agreement, for deciding it against final cuts.
    pub fn track(&self, change: TxId, chain: ChainId, seq: u64, stamp: Frame, owner: Option<Owner>) {
        let mut g = self.lock();
        g.remember(change, Pool::Own);
        g.coords.insert(change, Coords { chain, seq, stamp, owner: owner.clone() });
        if g.in_cells {
            g.waiting.insert(change);
        }
        g.evict();
        self.feed.push(Arc::new(FeedItem::Submitted { change, frame: stamp, owner }), Instant::now());
        drop(g);
    }

    /// pe-app, on the simulation thread: a session event for `watch` (who joined or left, once settled; this machine behind
    /// and back; the scripts that don't run here changed). `Settled` and `HealthChanged` come from `record`.
    pub fn session_event(&self, e: pe_seams::world_api::SessionEvent) {
        // Under the log's lock, like every other push, so the feed keeps one order (@chunks-reviewer's nit).
        let g = self.lock();
        self.feed.push(Arc::new(FeedItem::Session(e)), Instant::now());
        drop(g);
    }

    /// pe-app, on the simulation thread: what came into the player's range and what left it. In a world that is whole
    /// nothing ever does.
    pub fn range(&self, came: Vec<ObjectId>, went: Vec<ObjectId>) {
        let g = self.lock();
        self.feed.push(Arc::new(FeedItem::Range { came: came.into(), went: went.into() }), Instant::now());
        drop(g);
    }

    /// This machine's own changes that haven't settled, by their entries as they are now: pe-app looks which of them lie in
    /// a place it drops.
    pub fn unsettled(&self) -> Vec<EntryRef> {
        let g = self.lock();
        let open =
            |f: &&Fate| f.owner.is_some() && !f.is_final && matches!(f.status, Status::Accepted | Status::Refused);
        let mut open: Vec<_> = (g.fates.values().filter(open)).filter_map(|f| f.step.as_ref()).collect();
        open.sort_by_key(|s| (s.frame, s.entry));
        open.into_iter().map(|s| s.entry).collect()
    }

    /// pe-app, when it drops a place: these changes of [`ChangeLog::unsettled`] lie in it. Each keeps its status, and nothing
    /// that settles here settles them any more.
    pub fn leave(&self, entries: &[EntryRef]) {
        self.mark_left(entries.iter().map(|e| (*e, None)));
    }

    /// How a change left behind ended, by the word of `by`; [`End::Unknown`] from nobody if nobody can say.
    pub fn told_of_left(&self, entry: EntryRef, end: End, by: Option<MemberKey>) {
        self.mark_left([(entry, Some((end, by)))].into_iter());
    }

    /// The place is here again: this machine sees for itself how the change ends, as if it had never left. What it was told
    /// before stays until its own step says something else.
    pub fn back(&self, entry: EntryRef) {
        self.lock().left.remove(&TxId::from(entry));
    }

    fn mark_left(&self, entries: impl Iterator<Item = (EntryRef, Option<(End, Option<MemberKey>)>)>) {
        let mut g = self.lock();
        let mut items = Vec::new();
        for (e, told) in entries {
            let t = TxId::from(e);
            // Told only of what was left, and once.
            if told.is_some() && g.left.get(&t) != Some(&None) || told.is_none() && g.left.contains_key(&t) {
                continue;
            }
            let Some(f) = g.fates.get_mut(&t) else { continue };
            match told {
                None => {}
                Some((End::Counted { .. }, _)) => (f.status, f.is_final) = (Status::Settled, false),
                Some((End::Refused { .. }, _)) => (f.status, f.is_final) = (Status::Refused, true),
                Some((End::Unknown, _)) => (f.status, f.is_final) = (Status::Unknown, true),
            }
            let owner = f.owner.clone();
            let is_told = told.is_some();
            g.left.insert(t, told);
            // Under the id its author knows, if it was re-sent since.
            items.push(FeedItem::Left { change: g.origin(t).unwrap_or(t), owner, told: is_told });
        }
        self.push_all(items);
        drop(g);
        self.changed.notify_all();
    }

    /// Whether the place of `change` was left before it settled there, and what has been told since.
    pub fn left(&self, change: TxId) -> Option<Option<(End, Option<MemberKey>)>> {
        let g = self.lock();
        let now = g.own.get(&change).map_or(change, Own::last);
        g.left.get(&now).or_else(|| g.left.get(&change)).copied()
    }

    /// Ends every wait on this log now and from now on (the session ended, app.md 4.1): a change's fate wait gives
    /// what it has, and `watch`'s long poll returns what is there.
    pub fn close(&self) {
        self.lock().closed = true;
        self.changed.notify_all();
        self.feed.close();
    }

    /// The change stream behind `watch`.
    pub fn feed(&self) -> &Stream<Arc<FeedItem>> {
        &self.feed
    }

    fn push_all(&self, items: Vec<FeedItem>) {
        let now = Instant::now();
        for it in items {
            self.feed.push(Arc::new(it), now);
        }
    }

    /// pe-app, per publication, before [`ChangeLog::publish`]: the view's `activations` and
    /// `activations_retracted` (S5 v1.8). Each is told to the commit's principal once a final frame passes it, so
    /// every machine says the same (api.md 7); a record a re-simulation retracts before then is never told.
    pub fn activations(&self, records: &[Activation], retracted: &[ActivationKey]) {
        if records.is_empty() && retracted.is_empty() {
            return;
        }
        let mut g = self.lock();
        for k in retracted {
            g.activations.remove(k);
            // Retracted after it was told (a late change re-run in below the final frame, S5 v1.13): the version's
            // fate is no longer known here. The commit's own step reports what became of it.
            let change = TxId::from(k.version.entry);
            if g.told.get(&change).is_some_and(|a| a.key == *k) {
                g.told.remove(&change);
            }
        }
        for a in records {
            g.activations.insert(a.key, a.clone());
        }
        let mut items = vec![];
        g.tell_activations(&mut items);
        self.push_all(items);
        drop(g);
        self.changed.notify_all();
    }

    /// What became of a code change's version, once told (api.md 7).
    pub fn activation_of(&self, change: TxId) -> Option<Activation> {
        self.lock().told.get(&change).cloned()
    }

    /// pe-app, per publication, in order and without a gap (S5's completeness): the view's `changes` (the entries
    /// stepped since the last one), its `final_frame` and its `health`. A health change is reported on `watch`'s
    /// session stream, and `session` reads it here.
    pub fn publish(&self, steps: &[StepRecord], final_frame: Option<Frame>, health: Health) {
        self.record_inner(steps, final_frame, Some(health));
    }

    /// pe-app, per publication, before [`ChangeLog::publish`], when the view carries one: a repair re-stepped frames
    /// below the replica's outcome floor (its `unlisted_corrections`), where it no longer compares the verdicts it
    /// told, so it lists none of them (the coordinator's 12-16 ruling, @engine-architect's revision). Told
    /// coarsely, never silently: one `session` item naming the span, then every change still tracked here with a step
    /// in `[from, to)` resolves as `unknown` with `repaired_at`, through the same path as a step, so `watch`'s `mine`
    /// and `changes`, `history` and a change's outcome all say it (api.md 5.4, 9.1). One already `dropped` or
    /// `unknown` says nothing new.
    pub fn unlisted(&self, u: &pe_seams::UnlistedCorrections) {
        let (from, to) = (u.from.0, u.to.0);
        let steps: Vec<StepRecord> = {
            let g = self.lock();
            let mut s: Vec<StepRecord> = g
                .fates
                .values()
                .filter(|f| f.frame.is_some_and(|fr| (from..to).contains(&fr)))
                .filter_map(|f| f.step.clone())
                .map(|st| StepRecord { outcome: WorldOutcome::Unknown { repaired_at: u.repaired_at }, ..st })
                .collect();
            s.sort_by_key(|st| (st.frame, TxId::from(st.entry)));
            s
        };
        let item = SessionEvent::CorrectionsUnlisted { from, to, repaired_at: u.repaired_at.frame.0 };
        self.push_all(vec![FeedItem::Session(item)]);
        self.record_inner(&steps, None, None);
    }

    /// [`ChangeLog::publish`] with the health unchanged.
    pub fn record(&self, steps: &[StepRecord], final_frame: Option<Frame>) {
        self.record_inner(steps, final_frame, None);
    }

    /// pe-app, before each [`ChangeLog::publish`]: whether the world is one of cells, of which everybody has a part.
    pub fn in_cells(&self, on: bool) {
        let mut g = self.lock();
        if g.in_cells == on {
            return;
        }
        g.in_cells = on;
        g.waiting = if on { g.fates.keys().copied().collect() } else { BTreeSet::new() };
        // What waits for the final frame, which in a world of cells nothing does.
        let settled = |t: &TxId| g.settled.get(t) == Some(&true);
        let open = |(t, f): (&TxId, &Fate)| (!f.is_final && settled(t)).then_some(()).and(f.frame).map(|at| (at, *t));
        g.awaiting = if on { BTreeSet::new() } else { g.fates.iter().filter_map(open).collect() };
    }

    /// This machine's changes that wait for their cells to settle, each by its newest step; none in a world everybody has whole.
    pub fn waiting(&self) -> Vec<StepRecord> {
        let mut g = self.lock();
        let g = &mut *g;
        let steps = |t: &TxId| {
            let f = g.fates.get(t).filter(|_| !g.left.contains_key(t) && !g.told_settled.contains_key(t))?;
            let ours = f.owner.is_some() || g.carrier_of.contains_key(t);
            let open = !f.is_final && matches!(f.status, Status::Accepted | Status::Refused);
            f.step.clone().filter(|_| ours && open)
        };
        let steps: Vec<StepRecord> = g.waiting.iter().filter_map(steps).collect();
        if steps.len() < g.waiting.len() {
            g.waiting = steps.iter().map(|s| TxId::from(s.entry)).collect();
        }
        steps
    }

    /// The newest step of each of `entries` that this machine has stepped, whoever made them: for those who ask how they ended.
    pub fn steps_of<'a>(&self, entries: impl IntoIterator<Item = &'a EntryRef>) -> Vec<StepRecord> {
        let g = self.lock();
        entries.into_iter().filter_map(|e| g.fates.get(&TxId::from(*e))?.step.clone()).collect()
    }

    /// The step of `entry` and up to where it was settled, if this machine has its end as final: for those who ask about one
    /// whose frame isn't kept here any more.
    pub fn ended(&self, entry: &EntryRef) -> Option<(StepRecord, Frame)> {
        let g = self.lock();
        let t = TxId::from(*entry);
        let f = g.fates.get(&t).filter(|f| f.is_final && !g.left.contains_key(&t))?;
        let step = f.step.clone()?;
        let to = g.told_settled.get(&t).copied().or(g.final_frame).unwrap_or(step.frame.0);
        Some((step, to))
    }

    /// pe-app: every cell of these changes of [`ChangeLog::waiting`] is settled past it, up to the frame named. From here on
    /// another verdict on one of them is a correction, whatever the final frame is: somebody who was away came back.
    pub fn settled_in_cells(&self, settled: &[(EntryRef, Frame)]) {
        let mut g = self.lock();
        let mut items = Vec::new();
        for (e, to) in settled {
            let t = TxId::from(*e);
            let owner = g.fates.get(&t).and_then(|f| f.owner.clone());
            let owner = g.loud(t, owner);
            if g.left.contains_key(&t) || g.told_settled.contains_key(&t) {
                continue;
            }
            let Some(f) = g.fates.get_mut(&t) else { continue };
            let (s, fin) = status(f.outcome.as_ref(), Some(true), true);
            if (s, fin) == (f.status, f.is_final) {
                continue;
            }
            (f.status, f.is_final) = (s, fin);
            let step = f.step.clone();
            g.told_settled.insert(t, *to);
            g.waiting.remove(&t);
            items.push(FeedItem::Settled {
                change: t,
                status: s,
                is_final: fin,
                step,
                owner,
                resent_as: None,
                note: None,
            });
        }
        g.sweep(Instant::now(), &mut items);
        self.push_all(items);
        drop(g);
        self.changed.notify_all();
    }

    /// pe-app: in a world of cells everything has settled up to `frame`. The final frame stands still for as long as somebody is silent who hasn't left, and what has settled doesn't: so whether a script
    /// is active is told by whichever is further.
    pub fn settled_upto(&self, frame: Frame) {
        let mut g = self.lock();
        if g.settled_upto >= Some(frame) {
            return;
        }
        g.settled_upto = Some(frame);
        let mut items = Vec::new();
        g.tell_activations(&mut items);
        if items.is_empty() {
            return;
        }
        self.push_all(items);
        drop(g);
        self.changed.notify_all();
    }

    /// Up to which frame the cells of `change` were settled when it was told as settled there.
    pub fn settled_to(&self, change: TxId) -> Option<Frame> {
        let g = self.lock();
        let now = g.own.get(&change).map_or(change, Own::last);
        g.told_settled.get(&now).copied()
    }

    /// pe-app, after each publication's snapshot is kept: notes what this machine's own changes in it have put under which objects
    /// and taken out ([`crate::children`]). `edit` gives a change's transaction. One whose transaction isn't there yet, or whose
    /// step `snap` doesn't have, waits for the next call.
    pub fn place(&self, snap: &WorldSnapshot, edit: &dyn Fn(EntryRef) -> Option<Arc<Transaction>>) {
        let due: Vec<StepRecord> = {
            let g = self.lock();
            let steps = g.unplaced.iter().filter_map(|t| g.fates.get(t)?.step.as_ref());
            steps.filter(|s| s.frame < snap.frame()).cloned().collect()
        };
        for s in due {
            let Some(tx) = edit(s.entry) else { continue };
            let marks = crate::children::marks_of(&tx, &s.outcome, snap);
            let mut g = self.lock();
            let t = TxId::from(s.entry);
            // Stepped again meanwhile: the new step's are still due.
            if g.fates.get(&t).is_some_and(|f| f.step.as_ref() == Some(&s)) && g.unplaced.remove(&t) {
                g.marks.insert(t, (s.frame, marks));
            }
        }
    }

    /// What `principal`'s own changes have added to the mark of the children of each object in `seen`, from the frame on that it
    /// was seen at. The whole log is gone over once, for however many objects.
    pub fn marks_since(&self, principal: &str, seen: &HashMap<ObjectId, CoreFrame>) -> HashMap<ObjectId, u128> {
        let mut out = HashMap::new();
        if seen.is_empty() {
            return out;
        }
        let g = self.lock();
        for (t, (frame, marks)) in &g.marks {
            let fate = g.fates.get(t);
            let owner = fate.and_then(|f| f.owner.as_ref());
            let owner = owner.or_else(|| Some(&g.own.get(g.carrier_of.get(t)?)?.owner));
            // One that a cut left out never happened.
            let undone = fate.is_none_or(|f| f.status == Status::Dropped);
            if undone || owner.is_none_or(|o| *o.principal != *principal) {
                continue;
            }
            for (parent, by) in marks {
                // A snapshot of frame F is the state before F's step.
                if seen.get(parent).is_some_and(|at| frame >= at) {
                    let m: &mut u128 = out.entry(*parent).or_default();
                    *m = m.wrapping_add(*by);
                }
            }
        }
        out
    }

    /// The view's health, as of the newest publication.
    pub fn health(&self) -> Health {
        self.lock().health
    }

    fn record_inner(&self, steps: &[StepRecord], final_frame: Option<Frame>, health: Option<Health>) {
        let now = Instant::now();
        let mut g = self.lock();
        let mut items = Vec::with_capacity(steps.len() + 2);
        // The record's late voids first, so a dependent it refuses joins its re-send before `mine` could report it
        // (api.md 9.4; @design-reviewer's L3).
        for s in steps {
            if let WorldOutcome::Dropped { reason: VoidReason::Late } = s.outcome {
                g.void(TxId::from(s.entry), now, &mut items);
            }
        }
        let mut names: Option<Map> = None;
        let applied = |o: &WorldOutcome| matches!(o, WorldOutcome::Applied { .. });
        // A view's records and its final frame belong together: its records with the views before hold the final
        // verdict of every entry stamped below its final frame (S5). The final frame never goes backwards.
        let ff = final_frame.max(g.final_frame);
        // Repairing is told before the steps it explains; agreed again after the repair's records.
        let health_news = health.filter(|h| *h != g.health);
        if let Some(h) = health_news {
            g.health = h;
        }
        if let Some(h @ Health::Repairing { .. }) = health_news {
            items.push(FeedItem::Session(SessionEvent::HealthChanged { health: session_health(h) }));
        }
        let ended = |st: Status| matches!(st, Status::Dropped | Status::Unknown);
        for s in steps {
            let change = TxId::from(s.entry);
            let settled = g.settled.get(&change).copied();
            // Told as settled in its cells, a change never waits again.
            let told = g.told_settled.contains_key(&change);
            // Its place has gone since: what was told of it stands.
            if told && matches!(s.outcome, WorldOutcome::NotHere { .. }) {
                continue;
            }
            let mut step = s.clone();
            step.corrected |= told;
            let passes = if g.in_cells || told { told } else { passed(ff, Some(s.frame.0)) };
            let settled = settled.or(told.then_some(true));
            let (status, is_final) = status(Some(&s.outcome), settled, passes);
            let (status, is_final) = g.unless_left(&change, (status, is_final));
            if settled == Some(true) && !passes && !g.in_cells {
                g.awaiting.insert((s.frame.0, change));
            }
            if g.in_cells && !told && (g.coords.contains_key(&change) || g.carrier_of.contains_key(&change)) {
                g.waiting.insert(change);
            }
            let prev = g.fates.get(&change);
            let before = prev.and_then(|f| f.step.as_ref());
            // A re-step with the same result changed nothing a watcher saw (spec 5.4: reported only when a re-step
            // changes what a frame did). An entry already dropped or unknown has resolved: the replica's record
            // after a cut voided it (or the reverse) says nothing new.
            let same = before.is_some_and(|p| p.frame == s.frame && p.outcome == s.outcome)
                || prev.is_some_and(|f| ended(f.status) && f.status == status);
            let undid = before.filter(|p| applied(&p.outcome) && !applied(&s.outcome)).cloned();
            let owner =
                g.coords.get(&change).and_then(|c| c.owner.clone()).or_else(|| prev.and_then(|f| f.owner.clone()));
            // A change of this machine's refused because it names what the backstop re-sends joins it (9.4).
            let backstop = g.open_count > 0 || !g.batches.is_empty();
            if matches!(s.outcome, WorldOutcome::Refused { .. }) && backstop && g.may_join(change) {
                let m = names.get_or_insert_with(|| g.old_names(None, false));
                let w = &g.own[&change];
                if resend::names(&w.kept.tx, &w.kept.slots, m).is_some() {
                    g.join(change, now, &mut items);
                    let w = &g.own[&change];
                    for c in &w.carriers {
                        m.name(w.kept.line, w.kept.author, &w.kept.tx, c);
                    }
                }
            }
            let f = Fate {
                change,
                frame: Some(s.frame.0),
                status,
                is_final,
                outcome: Some(s.outcome.clone()),
                step: Some(step.clone()),
                owner: owner.clone(),
                resent_as: None,
                note: None,
            };
            if !same || !g.marks.contains_key(&change) {
                g.marks.remove(&change);
                let ours = f.owner.is_some() || g.carrier_of.contains_key(&change);
                if ours && applied(&s.outcome) {
                    g.unplaced.insert(change);
                } else {
                    g.unplaced.remove(&change);
                }
            }
            g.fates.insert(change, f);
            if !g.pool.contains_key(&change) {
                g.remember(change, Pool::of(s.class));
            }
            if !same {
                let owner = g.loud(change, owner);
                items.push(FeedItem::Stepped { step, undid, status, is_final, owner });
            }
        }
        if let Some(h @ Health::Agreed) = health_news {
            items.push(FeedItem::Session(SessionEvent::HealthChanged { health: session_health(h) }));
        }
        if ff > g.final_frame {
            g.final_frame = ff;
            // The included entries whose step the final frame now passes are final.
            while let Some(&(frame, t)) = g.awaiting.first() {
                if g.in_cells || !passed(ff, Some(frame)) {
                    break;
                }
                g.awaiting.pop_first();
                let settled = g.settled.get(&t).copied();
                let left = g.left.contains_key(&t);
                if let Some(f) = g.fates.get_mut(&t)
                    && f.frame == Some(frame)
                    && !left
                {
                    let (s, fin) = status(f.outcome.as_ref(), settled, true);
                    if (s, fin) != (f.status, f.is_final) {
                        f.status = s;
                        f.is_final = fin;
                        let (step, owner) = (f.step.clone(), f.owner.clone());
                        let owner = g.loud(t, owner);
                        items.push(FeedItem::Settled {
                            change: t,
                            status: s,
                            is_final: fin,
                            step,
                            owner,
                            resent_as: None,
                            note: None,
                        });
                    }
                }
            }
            if let Some(frame) = ff {
                items.push(FeedItem::Final { frame });
            }
            g.tell_activations(&mut items);
        }
        g.sweep(now, &mut items);
        g.evict();
        self.push_all(items);
        drop(g);
        self.changed.notify_all();
    }

    /// Records a final cut's decision; the feed item for it, if the entry is known here (stepped or tracked) and
    /// its fate changed.
    fn settle(g: &mut Inner, t: TxId, included: bool) -> Option<FeedItem> {
        if g.settled.insert(t, included).is_none() {
            // One not remembered (voided, and never stepped here) is let go with the others' changes.
            let p = g.pool.get(&t).copied().unwrap_or(Pool::Others);
            g.members[p as usize].settled.push_back(t);
        }
        let known = g.coords.contains_key(&t);
        let quiet = g.quiet(t);
        let tracked = g.coords.get(&t).and_then(|c| c.owner.clone()).filter(|_| !quiet);
        let ff = g.final_frame;
        if g.left.contains_key(&t) {
            return None;
        }
        let (in_cells, told) = (g.in_cells, g.told_settled.contains_key(&t));
        let passes = |frame| if in_cells || told { told } else { passed(ff, frame) };
        match g.fates.get_mut(&t) {
            Some(f) => {
                let (s, fin) = status(f.outcome.as_ref(), Some(included), passes(f.frame));
                let wait_at = f.frame.filter(|_| included && !passes(f.frame));
                let item = ((s, fin) != (f.status, f.is_final)).then(|| {
                    f.status = s;
                    f.is_final = fin;
                    let owner = f.owner.clone().filter(|_| !quiet).or(tracked);
                    FeedItem::Settled {
                        change: t,
                        status: s,
                        is_final: fin,
                        step: f.step.clone(),
                        owner,
                        resent_as: None,
                        note: None,
                    }
                });
                if let Some(frame) = wait_at.filter(|_| !g.in_cells) {
                    g.awaiting.insert((frame, t));
                }
                item
            }
            // Included but not stepped here: nothing to tell until its step comes.
            None if known && !included => {
                let (s, fin) = status(None, Some(included), false);
                Some(FeedItem::Settled {
                    change: t,
                    status: s,
                    is_final: fin,
                    step: None,
                    owner: tracked,
                    resent_as: None,
                    note: None,
                })
            }
            None => None,
        }
    }

    /// pe-app, every time a cut becomes final: the cut, and the entries it voided with their reasons (agreement's
    /// `Voided` events naming this cut). One call, so an entry the cut includes and voids is never shown final. A
    /// change of this machine's API void as late goes to the re-send backstop (api.md 9.4).
    pub fn confirm_cut(&self, cut: &Cut, voided: &[(EntryRef, VoidReason)]) {
        let now = Instant::now();
        let mut g = self.lock();
        let mut items = vec![];
        for (e, why) in voided {
            if *why == VoidReason::Late {
                g.void(TxId::from(*e), now, &mut items);
            }
        }
        for (e, _) in voided {
            items.extend(Self::settle(&mut g, TxId::from(*e), false));
        }
        let voided: HashSet<TxId> = voided.iter().map(|(e, _)| TxId::from(*e)).collect();
        let decided: Vec<TxId> = g
            .coords
            .iter()
            .filter(|(t, c)| c.stamp < cut.at.frame.0 && !voided.contains(t) && cut.includes(&c.chain, c.seq))
            .map(|(t, _)| *t)
            .collect();
        for t in decided {
            if !g.settled.contains_key(&t) {
                items.extend(Self::settle(&mut g, t, true));
            }
            g.coords.remove(&t);
        }
        for t in &voided {
            g.coords.remove(t);
        }
        g.sweep(now, &mut items);
        g.evict();
        self.push_all(items);
        drop(g);
        self.changed.notify_all();
    }

    /// Every change stepped here that the log still holds, with its newest step (for `history`). A player's input is
    /// no change: what hands do isn't an edit (api.md 5.5). A change the backstop re-sent is listed once, under its
    /// original id, with its newest carrier's status (api.md 9.4).
    pub fn stepped(&self) -> Vec<Fate> {
        let g = self.lock();
        g.fates
            .values()
            .filter(|f| f.step.as_ref().is_some_and(|s| s.class != Class::Input))
            .filter_map(|f| match g.carrier_of.get(&f.change) {
                Some(o) if *o != f.change => None,
                Some(o) if g.own.get(o).is_some_and(Own::aliased) => {
                    let mut a = Self::fate(&g, *o)?;
                    if a.step.is_none() {
                        a.step = f.step.clone();
                        a.frame = f.frame;
                    }
                    Some(a)
                }
                _ => Some(f.clone()),
            })
            .collect()
    }

    pub fn get(&self, change: TxId) -> Option<Fate> {
        let g = self.lock();
        Self::fate(&g, change)
    }

    /// Its fate, or, if a final cut settled it without its being stepped here, that settlement. A change the
    /// backstop has answers for its newest carrier, under its own id (api.md 9.4).
    fn fate(g: &Inner, change: TxId) -> Option<Fate> {
        if let Some(w) = g.own.get(&change)
            && w.aliased()
        {
            if !w.open
                && let Some(f) = &w.closed
            {
                return Some(f.clone());
            }
            let last = w.last();
            let resent_as = (last != change).then_some(last);
            let owner = Some(w.owner_now());
            if w.phase == Phase::Live
                && last != change
                && let Some(f) = g.fates.get(&last)
            {
                return Some(Fate { change, resent_as, owner, note: None, ..f.clone() });
            }
            return Some(Fate {
                change,
                frame: None,
                status: Status::Queued,
                is_final: false,
                outcome: None,
                step: None,
                owner,
                resent_as,
                note: None,
            });
        }
        g.fates.get(&change).cloned().or_else(|| {
            g.settled.get(&change).map(|inc| {
                let (status, is_final) = status(None, Some(*inc), false);
                Fate {
                    change,
                    frame: None,
                    status,
                    is_final,
                    outcome: None,
                    step: None,
                    owner: None,
                    resent_as: None,
                    note: None,
                }
            })
        })
    }

    /// Waits until `change` reaches `until` (`Local`: stepped here, accepted or refused; `Final`: final, dropped,
    /// unknown, or a final refusal), or `deadline`. Returns its newest fate, if it has one by then.
    pub fn wait(&self, change: TxId, until: Wait, deadline: Instant) -> Option<Fate> {
        let mut g = self.lock();
        loop {
            let f = Self::fate(&g, change);
            let done = match (&f, until) {
                (None, _) => false,
                (Some(f), Wait::None) | (Some(f), Wait::Local) => {
                    f.frame.is_some() || f.is_final || f.status == Status::Settled
                }
                (Some(f), Wait::Settled) => {
                    matches!(f.status, Status::Settled | Status::Dropped | Status::Unknown)
                        || (f.status == Status::Refused && f.is_final)
                }
            };
            let now = Instant::now();
            if done || now >= deadline || g.closed {
                return f;
            }
            g = self.changed.wait_timeout(g, deadline - now).unwrap_or_else(|e| e.into_inner()).0;
        }
    }
}

// ---- the re-send backstop (api.md 9.4) ------------------------------------------------------------------------------

impl Inner {
    /// An entry's verdict from what is stepped here, but for one whose place was left: that one settles by what is told.
    fn unless_left(&self, t: &TxId, here: (Status, bool)) -> (Status, bool) {
        match (self.left.get(t), here) {
            (None, _) => here,
            (Some(Some(_)), _) => self.fates.get(t).map_or(here, |f| (f.status, f.is_final)),
            (Some(None), (Status::Settled, _)) => (Status::Accepted, false),
            (Some(None), (s, _)) => (s, false),
        }
    }

    /// Puts entry `t` in pool `p`, out of the one it was in.
    fn remember(&mut self, t: TxId, p: Pool) {
        let was = self.pool.insert(t, p);
        if was == Some(p) {
            return;
        }
        if let Some(was) = was {
            self.members[was as usize].count -= 1;
        }
        let settled = self.settled.contains_key(&t);
        let m = &mut self.members[p as usize];
        m.count += 1;
        m.order.push_back(t);
        if settled {
            m.settled.push_back(t);
        }
    }

    /// The entry pool `p` lets go next: the first of its settled ones, else its oldest.
    fn victim(&mut self, p: Pool) -> Option<TxId> {
        while let Some(t) = self.members[p as usize].settled.pop_front() {
            match self.pool.get(&t) {
                Some(q) if *q == p => return Some(t),
                Some(_) => {}
                None => {
                    self.settled.remove(&t);
                }
            }
        }
        while let Some(t) = self.members[p as usize].order.pop_front() {
            if self.pool.get(&t) == Some(&p) {
                return Some(t);
            }
        }
        None
    }

    /// Each pool over capacity: settled entries go first, in the order they settled; only then the oldest
    /// unsettled. No scan: the queues are cleaned lazily.
    fn evict(&mut self) {
        for p in Pool::ALL {
            while self.members[p as usize].count > CAPACITY {
                let Some(t) = self.victim(p) else { break };
                self.members[p as usize].count -= 1;
                self.pool.remove(&t);
                self.fates.remove(&t);
                self.unplaced.remove(&t);
                self.marks.remove(&t);
                self.settled.remove(&t);
                self.coords.remove(&t);
                self.left.remove(&t);
                self.waiting.remove(&t);
                self.told_settled.remove(&t);
            }
            let (pool, m) = (&self.pool, &mut self.members[p as usize]);
            if m.order.len() > 2 * CAPACITY {
                m.order.retain(|t| pool.get(t) == Some(&p));
            }
            // Settlements of entries never stepped here stay bounded too.
            if m.settled.len() > 2 * CAPACITY {
                let old = m.settled.len() - CAPACITY;
                for t in m.settled.drain(..old) {
                    if !pool.contains_key(&t) {
                        self.settled.remove(&t);
                    }
                }
            }
        }
        while self.told_order.len() > CAPACITY {
            if let Some(t) = self.told_order.pop_front() {
                self.told.remove(&t);
            }
        }
        // At most one pair of each fate counts.
        if self.awaiting.len() > 2 * Pool::ALL.len() * CAPACITY {
            let fates = &self.fates;
            self.awaiting.retain(|(fr, t)| fates.get(t).is_some_and(|f| f.frame == Some(*fr)));
        }
    }

    /// The original id of a kept change's carrier.
    fn origin(&self, t: TxId) -> Option<TxId> {
        self.carrier_of.get(&t).copied()
    }

    /// Whether `mine` hears nothing of entry `t` itself: a re-send's carrier, or a change the backstop has, whose
    /// one notice goes under its original id.
    fn quiet(&self, t: TxId) -> bool {
        self.origin(t).and_then(|o| self.own.get(&o).map(|w| t != o || w.aliased())).unwrap_or(false)
    }

    /// `owner`, unless `t` is quiet.
    fn loud(&self, t: TxId, owner: Option<Owner>) -> Option<Owner> {
        if self.quiet(t) { None } else { owner }
    }

    fn set_open(&mut self, t: TxId, open: bool) {
        if let Some(w) = self.own.get_mut(&t)
            && w.open != open
        {
            w.open = open;
            if open {
                self.open_count += 1;
            } else {
                self.open_count -= 1;
            }
        }
    }

    /// A kept change that could join a re-send: not the backstop's already, still live, not code.
    fn may_join(&self, t: TxId) -> bool {
        self.own.get(&t).is_some_and(|w| !w.aliased() && w.phase == Phase::Live && !resend::is_code(&w.kept.tx))
    }

    /// A late void of entry `t`. If it carries a change of this machine's API, the backstop takes it: re-sent after
    /// its back-off, or held past the bound. Returns whether it did.
    fn void(&mut self, t: TxId, now: Instant, items: &mut Vec<FeedItem>) -> bool {
        let Some(o) = self.origin(t) else { return false };
        let Some(w) = self.own.get(&o) else { return false };
        if w.last() != t || w.phase != Phase::Live || resend::is_code(&w.kept.tx) {
            return false;
        }
        let past = now >= w.kept.first + BOUND;
        let wait = backoff(w.tries + 1);
        self.set_open(o, true);
        let w = self.own.get_mut(&o).expect("kept");
        w.closed = None;
        w.phase = Phase::Due(now + wait);
        if past {
            self.hold(o, items);
        }
        true
    }

    /// A refused dependent joins the re-sends, after the ones before it; one of a held change goes into its
    /// batch (coordinator (c)).
    fn join(&mut self, t: TxId, now: Instant, items: &mut Vec<FeedItem>) {
        let Some(w) = self.own.get(&t) else { return };
        let past = now >= w.kept.first + BOUND;
        let batch = self.held_batch_named(t);
        self.set_open(t, true);
        let w = self.own.get_mut(&t).expect("kept");
        w.closed = None;
        w.phase = Phase::Due(now);
        if batch.is_some() || past {
            self.hold_in(t, batch, items);
        }
    }

    /// The batch of a held change before `t` that `t` names, if any.
    fn held_batch_named(&self, t: TxId) -> Option<u64> {
        let w = self.own.get(&t)?;
        self.own_order.range(..w.n).find_map(|(_, p)| {
            let p = &self.own[p];
            let Phase::Held(b) = p.phase else { return None };
            let mut m = Map::default();
            for c in &p.carriers {
                m.name(p.kept.line, p.kept.author, &p.kept.tx, c);
            }
            resend::names(&w.kept.tx, &w.kept.slots, &m).map(|_| b)
        })
    }

    /// Re-sending `o` stops: it, and the re-sends waiting behind it, go into the open held batch, each with its one
    /// notice (api.md 9.4; coordinator (c)).
    fn hold(&mut self, o: TxId, items: &mut Vec<FeedItem>) {
        self.hold_in(o, None, items);
    }

    /// [`Inner::hold`], into batch `into` if given (a dependent joining its held predecessor).
    fn hold_in(&mut self, o: TxId, into: Option<u64>, items: &mut Vec<FeedItem>) {
        let Some(n) = self.own.get(&o).map(|w| w.n) else { return };
        let b = match into.filter(|b| self.batches.contains_key(b)).or(self.open_batch) {
            Some(b) if self.batches.contains_key(&b) => b,
            _ => {
                let b = self.next_batch;
                self.next_batch = self.next_batch.wrapping_add(1);
                self.batches.insert(b, vec![]);
                self.open_batch = Some(b);
                b
            }
        };
        // A dependent joining its held predecessor goes alone; a change that stops at the bound takes with it the
        // re-sends waiting behind it.
        let held: Vec<TxId> = if into.is_some() {
            vec![o]
        } else {
            self.own_order
                .range(n..)
                .map(|(_, t)| *t)
                .filter(|t| *t == o || self.own.get(t).is_some_and(|w| matches!(w.phase, Phase::Due(_))))
                .collect()
        };
        for t in held {
            self.set_open(t, false);
            let w = self.own.get_mut(&t).expect("kept");
            w.phase = Phase::Held(b);
            self.kept_bytes -= w.bytes;
            self.held_bytes += w.bytes;
            let last = w.last();
            let fate = Fate {
                change: t,
                frame: None,
                status: Status::Dropped,
                is_final: true,
                outcome: None,
                step: None,
                owner: Some(w.owner_now()),
                resent_as: (last != t).then_some(last),
                note: Some(DropNote::Held(b)),
            };
            w.closed = Some(fate.clone());
            items.push(FeedItem::Settled {
                change: t,
                status: Status::Dropped,
                is_final: true,
                step: None,
                owner: fate.owner,
                resent_as: fate.resent_as,
                note: fate.note,
            });
            self.batches.get_mut(&b).expect("open batch").push(t);
        }
        // Past the size limit the oldest batch goes, with a session event.
        while self.held_bytes > KEPT_BYTES || self.batches.len() > HELD_BATCHES {
            let Some((&b, _)) = self.batches.iter().next() else { break };
            let members = self.batches.remove(&b).unwrap_or_default();
            if self.open_batch == Some(b) {
                self.open_batch = None;
            }
            let mut counts: Vec<(Arc<str>, u32)> = vec![];
            for t in members {
                if let Some(w) = self.own.get(&t) {
                    match counts.iter_mut().find(|(p, _)| *p == w.owner.principal) {
                        Some((_, n)) => *n += 1,
                        None => counts.push((w.owner.principal.clone(), 1)),
                    }
                }
                self.let_go(t);
            }
            items.push(FeedItem::HeldDiscarded { handle: handle(b), counts });
        }
    }

    /// A held change discarded: its `dropped` stands, with no batch to act on.
    fn let_go(&mut self, t: TxId) {
        if let Some(w) = self.own.get_mut(&t)
            && let Phase::Held(_) = w.phase
        {
            self.held_bytes -= w.bytes;
            w.phase = Phase::Gone;
            if let Some(f) = &mut w.closed {
                f.note = None;
            }
        }
    }

    /// The backstop's change `o` ends with its newest carrier's fate `f`: its one notice (api.md 9.4).
    fn close(&mut self, o: TxId, f: Fate, items: &mut Vec<FeedItem>) {
        self.set_open(o, false);
        let Some(w) = self.own.get_mut(&o) else { return };
        let last = w.last();
        // A dropped carrier's retraction was reported with it; this notice is the change's status only.
        let step = f.step.filter(|_| f.status != Status::Dropped);
        let fate = Fate {
            change: o,
            step,
            owner: Some(w.owner_now()),
            resent_as: (last != o).then_some(last),
            note: f.note,
            ..f
        };
        w.closed = Some(fate.clone());
        items.push(FeedItem::Settled {
            change: o,
            status: fate.status,
            is_final: fate.is_final,
            step: fate.step,
            owner: fate.owner,
            resent_as: fate.resent_as,
            note: fate.note,
        });
    }

    /// The names of kept changes the backstop re-sent or has: from each carrier no longer current to the current
    /// one (`carry`), or to itself while it waits (`name`; only with `!carry_only`). Only changes before `before`,
    /// in submission order, if given.
    fn old_names(&self, before: Option<u64>, carry_only: bool) -> Map {
        let mut m = Map::default();
        let end = before.unwrap_or(u64::MAX);
        for t in self.own_order.range(..end).map(|(_, t)| *t) {
            let w = &self.own[&t];
            if !w.aliased() {
                continue;
            }
            let (k, line, author) = (&w.kept, w.kept.line, w.kept.author);
            if w.phase == Phase::Live {
                let last = w.carriers.len() - 1;
                let (now, to_back) = (&w.carriers[last], w.backs[last].as_deref());
                for (c, back) in w.carriers[..last].iter().zip(&w.backs) {
                    m.carry((line, author, &k.tx), c, back.as_deref(), now, to_back);
                }
            } else if !carry_only {
                for c in &w.carriers {
                    m.name(line, author, &k.tx, c);
                }
            }
        }
        m
    }

    /// The activations and voids a final frame, or what has settled, now passes, told once each to the commit's principal (api.md 7).
    fn tell_activations(&mut self, items: &mut Vec<FeedItem>) {
        let ff = self.final_frame.max(self.settled_upto);
        let due: Vec<ActivationKey> =
            self.activations.iter().filter(|(_, a)| passed(ff, Some(a.frame.0))).map(|(k, _)| *k).collect();
        for k in due {
            let Some(a) = self.activations.remove(&k) else { continue };
            let change = TxId::from(k.version.entry);
            let owner = self
                .coords
                .get(&change)
                .and_then(|c| c.owner.clone())
                .or_else(|| self.fates.get(&change).and_then(|f| f.owner.clone()));
            // A record told already is told again only if it changed: a re-run's records restate the frames they
            // cover, and a correction replaces the version's fate.
            let before = self.told.insert(change, a.clone());
            if before.as_ref() == Some(&a) {
                continue;
            }
            if before.is_none() && !self.told_order.contains(&change) {
                self.told_order.push_back(change);
            }
            items.push(FeedItem::Activation { change, owner, activation: a, corrected: before.is_some() });
        }
    }

    /// Whether kept change `o` names one before it that waits to be re-sent or is held; with `strong`, only in a
    /// target, a precondition, an `Undelete` or a script's base.
    fn names_waiting(&self, o: TxId, strong: bool) -> bool {
        let Some(w) = self.own.get(&o) else { return false };
        let mut m = Map::default();
        for t in self.own_order.range(..w.n).map(|(_, t)| *t) {
            let p = &self.own[&t];
            if matches!(p.phase, Phase::Due(_) | Phase::Taken | Phase::Held(_)) {
                for c in &p.carriers {
                    m.name(p.kept.line, p.kept.author, &p.kept.tx, c);
                }
            }
        }
        !m.is_empty() && resend::names(&w.kept.tx, &w.kept.slots, &m).is_some_and(|s| s || !strong)
    }

    /// After every record and cut: dependents found by content join, accepted ones that stored a reference get
    /// their follow-up, and a change whose newest carrier reached its end gets its one notice.
    fn sweep(&mut self, now: Instant, items: &mut Vec<FeedItem>) {
        if self.open_count == 0 {
            self.open_batch = None;
            if self.batches.is_empty() {
                return;
            }
        }
        let mut m = self.old_names(None, false);
        let first = self
            .own
            .values()
            .filter(|w| w.open || matches!(w.phase, Phase::Held(_)))
            .map(|w| w.n)
            .min()
            .unwrap_or(u64::MAX);
        let later: Vec<TxId> = self.own_order.range(first..).map(|(_, t)| *t).collect();
        for t in later {
            if !self.may_join(t) {
                continue;
            }
            let w = &self.own[&t];
            let Some(strong) = resend::names(&w.kept.tx, &w.kept.slots, &m) else { continue };
            match self.fates.get(&t).map(|f| (&f.outcome, f.status)) {
                Some((Some(WorldOutcome::Refused { .. }), _)) => {
                    self.join(t, now, items);
                    let w = &self.own[&t];
                    for c in &w.carriers {
                        m.name(w.kept.line, w.kept.author, &w.kept.tx, c);
                    }
                }
                Some((Some(WorldOutcome::Applied { .. }), Status::Accepted | Status::Settled)) if !strong => {
                    let w = self.own.get_mut(&t).expect("kept");
                    if !w.repointed {
                        w.repointed = true;
                        self.follow_ups.push_back(t);
                    }
                }
                _ => {}
            }
        }
        let open: Vec<TxId> = self
            .own_order
            .values()
            .copied()
            .filter(|t| self.own.get(t).is_some_and(|w| w.open && w.phase == Phase::Live))
            .collect();
        for o in open {
            let last = self.own[&o].last();
            let Some(f) = ChangeLog::fate_raw(self, last) else { continue };
            // Refused because a change before it went back to waiting: it goes again after that one. Before the
            // refusal is final, only if it names that change where a refusal can't be undone (the void that sent
            // the change back is final, so what its entry made never exists): an `ObjectRef` alone doesn't refuse.
            if f.status == Status::Refused && self.names_waiting(o, !f.is_final) {
                self.own.get_mut(&o).expect("kept").phase = Phase::Due(now);
                continue;
            }
            let end = matches!(f.status, Status::Settled | Status::Unknown | Status::Dropped)
                || f.status == Status::Refused && f.is_final;
            if !end {
                continue;
            }
            self.close(o, f, items);
        }
        if !self.own.values().any(|w| w.open) {
            self.open_batch = None;
        }
    }

    /// The oldest kept changes the backstop doesn't have go first, past the count or the memory cap.
    fn trim_own(&mut self) {
        while self.kept_bytes > KEPT_BYTES || self.own.len() > CAPACITY {
            let victim = self
                .own_order
                .values()
                .copied()
                .find(|t| self.own.get(t).is_some_and(|w| !w.open && matches!(w.phase, Phase::Live | Phase::Gone)));
            let Some(t) = victim else { break };
            let w = self.own.remove(&t).expect("kept");
            self.own_order.remove(&w.n);
            for c in &w.carriers {
                self.carrier_of.remove(&TxId::from(c.entry));
            }
            match w.phase {
                Phase::Held(b) => {
                    self.held_bytes -= w.bytes;
                    if let Some(v) = self.batches.get_mut(&b) {
                        v.retain(|x| *x != t);
                    }
                }
                Phase::Gone => {}
                _ => self.kept_bytes -= w.bytes,
            }
            if w.open {
                self.open_count -= 1;
            }
        }
    }

    /// The first kept change that waits to be re-sent, and whether it may go now; a re-point follow-up first when
    /// every change before it has its carrier.
    fn take(&mut self, now: Instant, snap: Option<&WorldSnapshot>, items: &mut Vec<FeedItem>) -> Option<Taken> {
        // The bound: a change still waiting past it is held, with what waits behind it.
        while let Some(t) =
            self.own_order.values().copied().find(|t| {
                self.own.get(t).is_some_and(|w| matches!(w.phase, Phase::Due(_)) && now >= w.kept.first + BOUND)
            })
        {
            self.hold(t, items);
        }
        let first = self
            .own_order
            .values()
            .copied()
            .find(|t| self.own.get(t).is_some_and(|w| matches!(w.phase, Phase::Due(_) | Phase::Taken)));
        let first_n = first.map_or(u64::MAX, |t| self.own[&t].n);
        while let Some(&d) = self.follow_ups.front() {
            match self.own.get(&d) {
                None => {
                    self.follow_ups.pop_front();
                }
                Some(w) if w.n < first_n => {
                    self.follow_ups.pop_front();
                    if let Some(sub) = self.follow_up(d, snap) {
                        return Some(Taken::FollowUp(sub));
                    }
                }
                Some(_) => break,
            }
        }
        let o = first?;
        match self.own[&o].phase {
            Phase::Due(at) if at <= now => {}
            _ => return None,
        }
        let w = &self.own[&o];
        let m = self.old_names(Some(w.n), true);
        let tx = resend::rewrite(&w.kept.tx, &w.kept.slots, &m);
        let (later, mine) = self.later_than(w.n, &m);
        match resend::supersede(&tx, &later) {
            None => {
                // The author's later changes replaced all of it: nothing to send.
                let f = Fate {
                    change: o,
                    frame: None,
                    status: Status::Dropped,
                    is_final: true,
                    outcome: None,
                    step: None,
                    owner: None,
                    resent_as: None,
                    note: Some(DropNote::Superseded),
                };
                self.own.get_mut(&o).expect("kept").phase = Phase::Gone;
                self.kept_bytes -= self.own[&o].bytes;
                self.close(o, f, items);
                None
            }
            Some((mut tx, back)) => {
                if let Some(snap) = snap {
                    resend::move_preconditions(&mut tx, |id| snap.info(id).map(|i| i.version), &mine);
                }
                let w = self.own.get_mut(&o).expect("kept");
                w.phase = Phase::Taken;
                w.tries += 1;
                let base = snap.map_or(0, |s| s.frame().0);
                Some(Taken::Resend { origin: o, sub: Submission { tx, base }, op_back: back.into() })
            }
        }
    }

    /// What this machine's accepted API changes after submission `n` wrote, through `m`, and their entries.
    fn later_than(&self, n: u64, m: &Map) -> (Later, HashSet<EntryRef>) {
        let mut later = Later::default();
        let mut mine = HashSet::new();
        for t in self.own_order.range(n + 1..).map(|(_, t)| *t) {
            let d = &self.own[&t];
            if d.phase != Phase::Live || d.open {
                continue;
            }
            let last = d.last();
            if !self.fates.get(&last).is_some_and(|f| matches!(f.status, Status::Accepted | Status::Settled)) {
                continue;
            }
            let (line, author) = (d.kept.line, d.kept.author);
            let at = d.carriers.last().expect("a kept change has a carrier");
            let created = |k| pe_core::ObjectId::created(line, author, at.chain, at.seq, k);
            later.add(&resend::rewrite(&d.kept.tx, &d.kept.slots, m), &d.kept.slots, created);
            mine.insert(EntryRef::from(last));
        }
        (later, mine)
    }

    /// The re-point follow-up for accepted dependent `d`, if it still has something to re-point.
    fn follow_up(&self, d: TxId, snap: Option<&WorldSnapshot>) -> Option<Submission> {
        let w = self.own.get(&d)?;
        let m = self.old_names(Some(w.n), true);
        let at = *w.carriers.last()?;
        let (line, author) = (w.kept.line, w.kept.author);
        let created = |k| pe_core::ObjectId::created(line, author, at.chain, at.seq, k);
        let (later, _) = self.later_than(w.n, &m);
        let tx = resend::follow_up(&w.kept.tx, &w.kept.slots, &m, created, &later)?;
        Some(Submission { tx, base: snap.map_or(0, |s| s.frame().0) })
    }
}

impl ChangeLog {
    /// `Api::new`: where the backstop reads the newest snapshot when it prepares a re-send (the first given wins).
    pub fn read_with(&self, latest: impl Fn() -> Arc<WorldSnapshot> + Send + Sync + 'static) {
        let _ = self.latest.set(Box::new(latest));
    }

    /// [`ChangeLog::fate`] without the backstop's alias: an entry's own fate.
    fn fate_raw(g: &Inner, change: TxId) -> Option<Fate> {
        g.fates.get(&change).cloned().or_else(|| {
            g.settled.get(&change).map(|inc| {
                let (status, is_final) = status(None, Some(*inc), false);
                Fate {
                    change,
                    frame: None,
                    status,
                    is_final,
                    outcome: None,
                    step: None,
                    owner: None,
                    resent_as: None,
                    note: None,
                }
            })
        })
    }

    /// pe-api, on the receipt of a change `apply` submitted: as [`ChangeLog::track`], and kept for the re-send
    /// backstop (api.md 9.4).
    pub fn track_own(&self, change: TxId, chain: ChainId, seq: u64, stamp: Frame, owner: Owner, kept: Kept) {
        {
            let mut g = self.lock();
            let bytes = resend::bytes(&kept.tx) + kept.slots.bytes();
            let n = g.next_n;
            g.next_n += 1;
            g.own.insert(
                change,
                Own {
                    kept,
                    owner: owner.clone(),
                    n,
                    carriers: vec![Carrier { entry: change.into(), chain, seq }],
                    phase: Phase::Live,
                    open: false,
                    tries: 0,
                    backs: vec![None],
                    closed: None,
                    repointed: false,
                    bytes,
                },
            );
            g.own_order.insert(n, change);
            g.carrier_of.insert(change, change);
            g.kept_bytes += bytes;
            g.trim_own();
        }
        self.track(change, chain, seq, stamp, Some(owner));
    }

    /// pe-api, on the receipt of a re-send: `carrier`, stamped `stamp`, now carries change `origin`.
    pub fn carried(&self, origin: TxId, carrier: Carrier, stamp: Frame, op_back: Arc<[u32]>) {
        let mut g = self.lock();
        let t = TxId::from(carrier.entry);
        g.remember(t, Pool::Own);
        g.coords.insert(t, Coords { chain: carrier.chain, seq: carrier.seq, stamp, owner: None });
        g.evict();
        let Some(w) = g.own.get_mut(&origin) else { return };
        w.carriers.push(carrier);
        w.backs.push(Some(op_back));
        w.phase = Phase::Live;
        g.carrier_of.insert(t, origin);
        drop(g);
        self.changed.notify_all();
    }

    /// pe-api, when agreement refused a re-send at submission: try again after the back-off.
    pub fn resend_refused(&self, origin: TxId) {
        let now = Instant::now();
        let mut g = self.lock();
        if let Some(w) = g.own.get_mut(&origin)
            && w.phase == Phase::Taken
        {
            w.phase = Phase::Due(now + backoff(w.tries + 1));
        }
    }

    /// The simulation thread, through the queue's `drain`: a prepared re-send or follow-up, ahead of fresh changes.
    pub fn take(&self, now: Instant) -> Option<Taken> {
        {
            let g = self.lock();
            if g.open_count == 0 && g.follow_ups.is_empty() {
                return None;
            }
        }
        // Read before taking the log's lock: pe-app's snapshot lock is never taken inside it.
        let snap = self.latest.get().map(|f| f());
        let mut g = self.lock();
        let mut items = vec![];
        let r = g.take(now, snap.as_deref(), &mut items);
        self.push_all(items);
        drop(g);
        self.changed.notify_all();
        r
    }

    /// `WorldApi::held`: the caller's own changes in held batch `h`, applied (queued again in order, with a fresh
    /// bound) or discarded. Their original ids, or `None` if the batch holds none of the caller's.
    pub fn held(&self, principal: &str, h: &str, apply: bool) -> Option<Vec<TxId>> {
        let now = Instant::now();
        let mut g = self.lock();
        let b = parse_handle(h)?;
        let members = g.batches.get(&b)?;
        let mine: Vec<TxId> = members
            .iter()
            .copied()
            .filter(|t| g.own.get(t).is_some_and(|w| *w.owner.principal == *principal))
            .collect();
        if mine.is_empty() {
            return None;
        }
        let left = g.batches.get_mut(&b).expect("batch");
        left.retain(|t| !mine.contains(t));
        if left.is_empty() {
            g.batches.remove(&b);
            if g.open_batch == Some(b) {
                g.open_batch = None;
            }
        }
        for t in &mine {
            if apply {
                let w = g.own.get_mut(t).expect("kept");
                w.phase = Phase::Due(now);
                w.tries = 0;
                w.kept.first = now;
                w.closed = None;
                let bytes = w.bytes;
                g.held_bytes -= bytes;
                g.kept_bytes += bytes;
                g.set_open(*t, true);
            } else {
                g.let_go(*t);
            }
        }
        drop(g);
        self.changed.notify_all();
        Some(mine)
    }

    /// The held batches with changes of `principal`'s, for `session`.
    pub fn held_for(&self, principal: &str) -> Vec<HeldBatch> {
        let g = self.lock();
        g.batches
            .iter()
            .filter_map(|(b, members)| {
                let labels: Vec<String> = members
                    .iter()
                    .filter_map(|t| g.own.get(t))
                    .filter(|w| *w.owner.principal == *principal)
                    .map(|w| w.kept.tx.label.clone().unwrap_or_default())
                    .collect();
                (!labels.is_empty()).then(|| HeldBatch { handle: handle(*b), count: labels.len() as u32, labels })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pe_core::{Hash, LineId, MemberKey};
    use pe_seams::world_api::Cursor;
    use pe_seams::{ChainHead, CutRef, Reason};
    use std::sync::Arc;
    use std::time::Duration;

    /// A session's end (app.md 4.1): a caller waiting for a change's fate is let go at once when the log closes.
    #[test]
    fn a_closed_log_ends_a_fate_wait_at_once() {
        let log = Arc::new(ChangeLog::new());
        let change = TxId::from(pe_seams::EntryRef(Hash([7; 32])));
        let l = log.clone();
        let waiter = std::thread::spawn(move || {
            l.wait(change, pe_seams::world_api::Wait::Settled, Instant::now() + Duration::from_secs(30))
        });
        std::thread::sleep(Duration::from_millis(50));
        let asked = Instant::now();
        log.close();
        assert!(waiter.join().unwrap().is_none(), "no fate: the change was never seen");
        assert!(asked.elapsed() < Duration::from_secs(1), "at once: {:?}", asked.elapsed());
    }

    const CHAIN: ChainId = ChainId(Hash([5; 32]));

    fn entry(e: u8) -> EntryRef {
        EntryRef(Hash([e; 32]))
    }
    fn step(e: u8, frame: u64, applied: bool) -> StepRecord {
        StepRecord {
            entry: entry(e),
            author: MemberKey([1; 32]),
            class: Class::Edit,
            frame: CoreFrame(frame),
            outcome: if applied {
                WorldOutcome::Applied { created: vec![], overwrote: vec![], notes: vec![], inverse: None }
            } else {
                WorldOutcome::Refused { op: Some(0), reason: Reason::NoPermission }
            },
            corrected: false,
        }
    }
    fn tx(e: u8) -> TxId {
        TxId::from(entry(e))
    }
    /// A final cut closing `frame` that includes this chain up to `seq`.
    fn cut(frame: u64, seq: Option<u64>) -> Cut {
        let heads = seq
            .map(|s| vec![ChainHead { chain: CHAIN, author: MemberKey([1; 32]), seq: s, entry: entry(0) }])
            .unwrap_or_default();
        Cut { at: CutRef { line: LineId(Hash([0; 32])), height: 1, frame: CoreFrame(frame) }, heads }
    }

    #[test]
    fn a_final_cut_decides_final_pending_and_dropped() {
        let log = ChangeLog::new();
        log.record(&[step(1, 10, true), step(2, 10, true), step(3, 10, false)], Some(5));
        for (e, seq) in [(1, 1), (2, 2), (3, 3)] {
            log.track(tx(e), CHAIN, seq, 10, None);
        }
        // The final frame passing them decides nothing.
        log.record(&[], Some(20));
        assert_eq!(log.get(tx(1)).unwrap().status, Status::Accepted);
        // A cut above their stamp that includes seq 1 and 3, and voids 2.
        log.confirm_cut(&cut(12, Some(3)), &[(entry(2), VoidReason::Late)]);
        // The final frame (20) is past their step (10), so the cut's inclusion is final.
        assert_eq!(log.get(tx(1)).unwrap().status, Status::Settled);
        let d = log.get(tx(2)).unwrap();
        assert_eq!((d.status, d.is_final), (Status::Dropped, true));
        let r = log.get(tx(3)).unwrap();
        assert_eq!((r.status, r.is_final), (Status::Refused, true));
        // Settled stays settled across a later record.
        log.record(&[step(1, 10, true)], None);
        assert_eq!(log.get(tx(1)).unwrap().status, Status::Settled);
    }

    #[test]
    fn not_included_is_pending_and_a_cut_below_the_stamp_decides_nothing() {
        let log = ChangeLog::new();
        log.record(&[step(4, 10, true)], Some(5));
        log.track(tx(4), CHAIN, 7, 10, None);
        // A cut below its stamp: not for this change.
        log.confirm_cut(&cut(10, Some(9)), &[]);
        assert_eq!(log.get(tx(4)).unwrap().status, Status::Accepted);
        // A cut above it that doesn't include it: pending, still accepted.
        log.confirm_cut(&cut(11, Some(6)), &[]);
        assert_eq!(log.get(tx(4)).unwrap().status, Status::Accepted);
        // A later cut voids it as late.
        log.confirm_cut(&cut(12, Some(7)), &[(entry(4), VoidReason::Late)]);
        assert_eq!(log.get(tx(4)).unwrap().status, Status::Dropped);
    }

    // chunks-reviewer's Low 1: a change settled without being stepped here answers its waiter at once.
    #[test]
    fn a_waiter_learns_a_settlement_of_a_change_never_stepped_here() {
        let log = ChangeLog::new();
        log.confirm_cut(&cut(12, None), &[(entry(8), VoidReason::Late)]);
        let f = log.wait(tx(8), Wait::Settled, Instant::now() + Duration::from_secs(5)).unwrap();
        assert_eq!((f.status, f.frame, f.outcome), (Status::Dropped, None, None));
    }

    #[test]
    fn waiting_for_local_and_final() {
        let log = Arc::new(ChangeLog::new());
        log.track(tx(7), CHAIN, 1, 3, None);
        let l = log.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            l.record(&[step(7, 3, true)], Some(1));
            std::thread::sleep(Duration::from_millis(20));
            l.confirm_cut(&cut(4, Some(1)), &[]);
            l.record(&[], Some(4));
        });
        let local = log.wait(tx(7), Wait::Local, Instant::now() + Duration::from_secs(5)).unwrap();
        // Final already, if this thread was slower than the other's 20 ms (a loaded machine): local is then answered too.
        assert!(matches!(local.status, Status::Accepted | Status::Settled), "{:?}", local.status);
        let fin = log.wait(tx(7), Wait::Settled, Instant::now() + Duration::from_secs(5)).unwrap();
        assert_eq!(fin.status, Status::Settled);
        t.join().unwrap();
        assert_eq!(log.wait(tx(9), Wait::Local, Instant::now() + Duration::from_millis(10)), None);
    }

    fn repaired(e: u8, frame: u64, at: u64) -> StepRecord {
        let repaired_at = CutRef { line: LineId(Hash([0; 32])), height: 2, frame: CoreFrame(at) };
        StepRecord { outcome: WorldOutcome::Unknown { repaired_at }, ..step(e, frame, true) }
    }
    fn st(log: &ChangeLog, e: u8) -> (Status, bool) {
        let f = log.get(tx(e)).unwrap();
        (f.status, f.is_final)
    }

    // A cut's inclusion is final only once the view's final frame passes the step: before that, this machine's
    // verdict may be one stepped on a diverged state (S5 v1.5; coordinator).
    /// In a world of cells a change settles when its cells have, though a silent player holds the final frame up; and the final
    /// frame alone settles nothing there. Somebody comes back and it turns out otherwise: that is told once, as a correction,
    /// also below no final frame, and it never waits again. Red with the final frame deciding, and without the memory of what
    /// was told.
    #[test]
    fn in_a_world_of_cells_a_change_settles_with_its_cells() {
        let log = ChangeLog::new();
        log.in_cells(true);
        log.track(tx(1), CHAIN, 1, 10, Some(owner()));
        log.track(tx(2), CHAIN, 2, 10, Some(owner()));
        log.track(tx(3), CHAIN, 3, 10, None);
        let waits = |log: &ChangeLog| log.waiting().iter().map(|s| TxId::from(s.entry)).collect::<Vec<_>>();
        assert!(waits(&log).is_empty(), "not stepped yet");
        log.record(&[step(1, 10, true), step(2, 10, false), step(3, 10, true)], Some(5));
        assert_eq!(waits(&log), [tx(1), tx(2)]);
        // Everybody's actions are here, and nobody has compared what came of them.
        log.record(&[], Some(20));
        log.confirm_cut(&cut(20, Some(2)), &[]);
        assert_eq!((st(&log, 1), st(&log, 2)), ((Status::Accepted, false), (Status::Refused, false)));

        let said = |log: &ChangeLog, c: &Cursor| {
            let say = |i: &Arc<FeedItem>| match i.as_ref() {
                FeedItem::Settled { change, status, .. } => Some((*change, *status, false)),
                FeedItem::Stepped { step, status, .. } => Some((TxId::from(step.entry), *status, step.corrected)),
                _ => None,
            };
            log.feed().read(Some(c), say, usize::MAX, std::time::Duration::ZERO).unwrap().items
        };
        let from = log.feed().now_cursor();
        log.settled_in_cells(&[(entry(1), 30), (entry(2), 32)]);
        log.settled_in_cells(&[(entry(1), 40)]);
        assert_eq!((st(&log, 1), st(&log, 2)), ((Status::Settled, false), (Status::Refused, true)));
        assert_eq!(said(&log, &from), [(tx(1), Status::Settled, false), (tx(2), Status::Refused, false)]);
        assert_eq!((log.settled_to(tx(1)), log.settled_to(tx(3))), (Some(30), None));
        assert!(waits(&log).is_empty());

        // The same again is no news, nor that its place has gone. Another verdict is, once.
        let from = log.feed().now_cursor();
        let gone = StepRecord { outcome: WorldOutcome::NotHere { needs: vec![] }, ..step(1, 10, true) };
        log.record(&[step(1, 10, true), gone, step(1, 10, false), step(1, 10, false), step(2, 10, true)], None);
        assert_eq!(said(&log, &from), [(tx(1), Status::Refused, true), (tx(2), Status::Settled, true)]);
        assert_eq!((st(&log, 1), st(&log, 2)), ((Status::Refused, true), (Status::Settled, false)));
        log.confirm_cut(&cut(21, Some(2)), &[]);
        assert_eq!(st(&log, 2), (Status::Settled, false));
        assert!(waits(&log).is_empty());

        // In a world everybody has whole nothing waits here, and the final frame decides as ever.
        log.track(tx(4), CHAIN, 4, 20, Some(owner()));
        log.record(&[step(4, 20, true)], None);
        assert_eq!(waits(&log), [tx(4)]);
        log.in_cells(false);
        assert!(waits(&log).is_empty());
        log.confirm_cut(&cut(22, Some(4)), &[]);
        log.record(&[], Some(22));
        assert_eq!(st(&log, 4), (Status::Settled, false));
    }

    #[test]
    fn final_waits_for_the_final_frame_to_pass_the_step() {
        let log = ChangeLog::new();
        log.track(tx(1), CHAIN, 1, 10, None);
        log.track(tx(2), CHAIN, 2, 10, None);
        log.record(&[step(1, 10, true), step(2, 10, false)], Some(5));
        log.confirm_cut(&cut(11, Some(2)), &[]);
        assert_eq!((st(&log, 1), st(&log, 2)), ((Status::Accepted, false), (Status::Refused, false)));
        // A final frame at the step's own frame doesn't pass it: a cut at f covers the entries stamped below f.
        log.record(&[], Some(10));
        assert_eq!((st(&log, 1), st(&log, 2)), ((Status::Accepted, false), (Status::Refused, false)));
        log.record(&[], Some(11));
        assert_eq!((st(&log, 1), st(&log, 2)), ((Status::Settled, false), (Status::Refused, true)));
        let g = log.lock();
        assert!(g.awaiting.is_empty());
    }

    #[test]
    fn a_repaired_entry_is_unknown_for_good_and_ends_a_wait() {
        let log = ChangeLog::new();
        log.track(tx(3), CHAIN, 1, 10, None);
        log.publish(&[step(3, 10, true)], Some(5), Health::Agreed);
        let since = Health::Repairing { since: CoreFrame(8) };
        log.publish(&[], Some(5), since);
        assert_eq!(log.health(), since);
        // The quorum includes it, but this machine's final frame waits at its last agreed cut.
        log.confirm_cut(&cut(11, Some(1)), &[]);
        assert_eq!(st(&log, 3), (Status::Accepted, false));
        log.publish(&[repaired(3, 10, 12)], Some(12), Health::Agreed);
        let f = log.wait(tx(3), Wait::Settled, Instant::now() + Duration::from_secs(5)).unwrap();
        assert_eq!((f.status, f.is_final), (Status::Unknown, true));
        assert_eq!(log.health(), Health::Agreed);
        log.record(&[], Some(20));
        assert_eq!(st(&log, 3), (Status::Unknown, true));
    }

    // chunks-reviewer's Low 2: with nothing settled, eviction takes the oldest without scanning, and stays bounded.
    #[test]
    fn eviction_is_bounded_with_nothing_settled() {
        let log = ChangeLog::new();
        for i in 0..(CAPACITY + 50) as u32 {
            log.record(&[many(i, Class::Edit)], None);
        }
        let g = log.lock();
        assert_eq!((g.fates.len(), g.pool.len()), (CAPACITY, CAPACITY));
        assert!(g.members.iter().all(|m| m.order.len() <= 2 * CAPACITY));
    }

    /// One of many entries of others, by number, stepped at frame 1 (`tx(e)` is none of them).
    fn many(i: u32, class: Class) -> StepRecord {
        let mut h = [0xee; 32];
        h[..4].copy_from_slice(&i.to_le_bytes());
        StepRecord { entry: EntryRef(Hash(h)), class, ..step(0, 1, true) }
    }

    /// An outage keeps this machine's change unsettled while everybody's inputs and edits go on. Its author still
    /// learns that it was applied, or that it wasn't, however many entries came in between.
    #[test]
    fn an_unsettled_change_of_ones_own_outlasts_any_number_of_others_entries() {
        let log = ChangeLog::new();
        // 1 is applied, 2 is refused, 3 is voided without a step here, and 4's step comes late.
        for e in 1..=4 {
            log.track(tx(e), CHAIN, e.into(), 10, (e == 1).then(owner));
        }
        log.record(&[step(1, 10, true), step(2, 10, false)], Some(5));
        for i in 0..(2 * CAPACITY + 50) as u32 {
            log.record(&[many(2 * i, Class::Input), many(2 * i + 1, Class::Edit)], None);
        }
        assert_eq!((st(&log, 1), st(&log, 2)), ((Status::Accepted, false), (Status::Refused, false)));
        log.record(&[step(4, 10, true)], None);
        log.confirm_cut(&cut(11, Some(4)), &[(entry(3), VoidReason::BackStamped)]);
        log.record(&[], Some(11));
        let f = log.wait(tx(1), Wait::Settled, Instant::now()).expect("its author's fate");
        assert_eq!((f.status, f.owner), (Status::Settled, Some(owner())));
        assert_eq!(st(&log, 2), (Status::Refused, true));
        assert_eq!(st(&log, 3), (Status::Dropped, true));
        assert_eq!(st(&log, 4), (Status::Settled, false));
        // Settled, they still stay.
        for i in 0..(CAPACITY + 50) as u32 {
            log.record(&[many(i, Class::Edit)], None);
        }
        assert_eq!(st(&log, 1), (Status::Settled, false));
        assert_eq!(st(&log, 3), (Status::Dropped, true));
    }

    /// Other players' changes stay for `history`, however long hands move.
    #[test]
    fn inputs_push_out_nobodys_changes() {
        let log = ChangeLog::new();
        log.record(&[step(1, 1, true)], None);
        for i in 0..(2 * CAPACITY + 50) as u32 {
            log.record(&[many(i, Class::Input)], None);
        }
        assert_eq!(st(&log, 1), (Status::Accepted, false));
        assert_eq!(log.lock().members[Pool::Inputs as usize].count, CAPACITY);
    }

    /// One's own changes have a limit too: the settled ones go first, then the oldest, with all that is kept of them.
    #[test]
    fn ones_own_changes_are_bounded_by_themselves() {
        let log = ChangeLog::new();
        let id = |i: u32| TxId::from(many(i, Class::Edit).entry);
        let n = CAPACITY as u32;
        for i in 0..n {
            log.track(id(i), CHAIN, u64::from(i) + 1, 1, None);
        }
        // Half of them stepped, and one in the middle settled.
        for i in 0..n / 2 {
            log.record(&[many(i, Class::Edit)], None);
        }
        log.confirm_cut(&cut(2, None), &[(EntryRef::from(id(700)), VoidReason::BackStamped)]);
        for i in n..n + 3 {
            log.track(id(i), CHAIN, u64::from(i) + 1, 1, None);
        }
        let g = log.lock();
        let kept = |i: u32| (g.pool.contains_key(&id(i)), g.fates.contains_key(&id(i)), g.coords.contains_key(&id(i)));
        assert_eq!((kept(700), g.settled.len()), ((false, false, false), 0), "the settled one went first");
        assert_eq!((kept(0), kept(1)), ((false, false, false), (false, false, false)), "then the oldest");
        assert_eq!((kept(2), kept(n + 2)), ((true, true, true), (true, false, true)));
        assert_eq!((g.members[Pool::Own as usize].count, g.pool.len(), g.coords.len()), (CAPACITY, CAPACITY, CAPACITY));
    }

    /// A change stepped before its receipt came moves to one's own: counted once, and settled as it was.
    #[test]
    fn a_change_stepped_before_its_receipt_is_ones_own_from_then_on() {
        let log = ChangeLog::new();
        log.record(&[step(1, 1, true)], None);
        log.track(tx(1), CHAIN, 1, 1, None);
        let g = log.lock();
        assert_eq!(g.pool[&tx(1)], Pool::Own);
        assert_eq!([0, 1, 2].map(|p| g.members[p].count), [1, 0, 0]);
    }

    // ---- the re-send backstop (api.md 9.4) ----

    use crate::resend::{RefSlot, VALUE};
    use pe_core::ObjectId as Oid;
    use pe_sim::ComponentId;
    use pe_world::edit::{Actor, Op, Precondition, Target};

    const LINE: LineId = LineId(Hash([7; 32]));
    const ME: MemberKey = MemberKey([1; 32]);
    const TABLE: Oid = Oid::from_u128(10);
    const LAMP: Oid = Oid::from_u128(11);
    const COLOR: ComponentId = ComponentId(77);

    fn owner() -> Owner {
        Owner { principal: "claude".into(), op_of: Arc::from(vec![0u32, 1, 2]), refs: Arc::from(vec![]) }
    }
    fn txn(ops: Vec<Op>, pre: Vec<Precondition>) -> Transaction {
        Transaction {
            inline: vec![],
            actor: Actor::Person,
            label: Some("t".into()),
            preconditions: pre,
            ops,
            blobs: vec![],
        }
    }
    fn kept_at(t: Transaction, slots: Slots, first: Instant) -> Kept {
        Kept { tx: Arc::new(t), slots: Arc::new(slots), line: LINE, author: ME, first }
    }
    fn created(seq: u64, k: u32) -> Oid {
        Oid::created(LINE, ME, CHAIN, seq, k)
    }
    fn set(id: Oid, field: u16, v: u8) -> Op {
        Op::SetField { id: Target::Existing(id), component: COLOR, instance: 0, field, value: vec![v; 4] }
    }
    fn make_cup() -> Op {
        Op::Create { new: 0, parent: Target::Existing(TABLE), index: None, rows: vec![] }
    }
    /// Submits `t` as this machine's own change `e` at `seq`, stepped at frame `seq` with `outcome`.
    fn own(log: &ChangeLog, e: u8, seq: u64, k: Kept, outcome: WorldOutcome) {
        log.track_own(tx(e), CHAIN, seq, seq, owner(), k);
        log.record(&[StepRecord { outcome, ..step(e, seq, true) }], None);
    }
    fn ok(created: Vec<Oid>) -> WorldOutcome {
        WorldOutcome::Applied { created, overwrote: vec![], notes: vec![], inverse: None }
    }
    fn resend(log: &ChangeLog, now: Instant) -> (TxId, Transaction, Arc<[u32]>) {
        match log.take(now) {
            Some(Taken::Resend { origin, sub, op_back }) => (origin, sub.tx, op_back),
            other => panic!("expected a re-send, got {other:?}"),
        }
    }
    fn carried(log: &ChangeLog, origin: TxId, e: u8, seq: u64, back: Arc<[u32]>) {
        log.carried(origin, Carrier { entry: entry(e), chain: CHAIN, seq }, seq, back);
    }
    /// A cursor at the stream's start, for [`mine_items`].
    fn start(log: &ChangeLog) -> pe_seams::world_api::Cursor {
        log.feed().read(None, |_: &Arc<FeedItem>| None::<()>, 1, Duration::ZERO).unwrap().cursor
    }
    /// What `mine` hears, from `from`: (change, status, resent_as, note).
    fn mine_items(
        log: &ChangeLog,
        from: &pe_seams::world_api::Cursor,
    ) -> Vec<(TxId, Status, Option<TxId>, Option<DropNote>)> {
        let pick = |it: &Arc<FeedItem>| match it.as_ref() {
            FeedItem::Stepped { step, status, owner: Some(_), .. } => {
                Some((TxId::from(step.entry), *status, None, None))
            }
            FeedItem::Settled { change, status, owner: Some(_), resent_as, note, .. } => {
                Some((*change, *status, *resent_as, *note))
            }
            FeedItem::Submitted { change, owner: Some(_), .. } => Some((*change, Status::Queued, None, None)),
            _ => None,
        };
        log.feed().read(Some(from), pick, 1000, Duration::ZERO).unwrap().items
    }

    #[test]
    fn a_late_void_is_re_sent_and_told_once_under_its_own_id() {
        let log = ChangeLog::new();
        let c0 = start(&log);
        let now = Instant::now();
        own(&log, 1, 1, kept_at(txn(vec![make_cup()], vec![]), Slots::default(), now), ok(vec![created(1, 0)]));
        // Nothing waits: the simulation thread takes nothing.
        assert!(log.take(Instant::now()).is_none());
        log.confirm_cut(&cut(5, Some(0)), &[(entry(1), VoidReason::Late)]);
        // Not dropped: waiting, as queued.
        let f = log.get(tx(1)).unwrap();
        assert_eq!((f.status, f.is_final, f.resent_as), (Status::Queued, false, None));
        let (o, t, back) = resend(&log, Instant::now());
        assert_eq!((o, t.ops.len(), &back[..]), (tx(1), 1, &[0u32][..]));
        // Taken, its receipt on the way: nothing more.
        assert!(log.take(Instant::now()).is_none());
        carried(&log, tx(1), 2, 2, back);
        log.record(&[StepRecord { outcome: ok(vec![created(2, 0)]), ..step(2, 6, true) }], None);
        let f = log.get(tx(1)).unwrap();
        assert_eq!((f.status, f.resent_as), (Status::Accepted, Some(tx(2))));
        log.confirm_cut(&cut(7, Some(2)), &[]);
        log.record(&[], Some(7));
        let f = log.get(tx(1)).unwrap();
        assert_eq!((f.status, f.resent_as, f.frame), (Status::Settled, Some(tx(2)), Some(6)));
        // `mine`: queued, accepted, then the one final notice; nothing for the void or the re-sent entry.
        let m = mine_items(&log, &c0);
        assert_eq!(
            m,
            vec![
                (tx(1), Status::Queued, None, None),
                (tx(1), Status::Accepted, None, None),
                (tx(1), Status::Settled, Some(tx(2)), None)
            ]
        );
        // History lists it once, under its own id.
        let h: Vec<_> = log.stepped().into_iter().map(|f| (f.change, f.status)).collect();
        assert_eq!(h, vec![(tx(1), Status::Settled)]);
    }

    #[test]
    fn back_stamped_voids_and_others_changes_are_not_re_sent() {
        let log = ChangeLog::new();
        let now = Instant::now();
        own(&log, 1, 1, kept_at(txn(vec![make_cup()], vec![]), Slots::default(), now), ok(vec![created(1, 0)]));
        log.track(tx(3), CHAIN, 2, 2, None);
        log.confirm_cut(&cut(5, Some(0)), &[(entry(1), VoidReason::BackStamped), (entry(3), VoidReason::Late)]);
        assert!(log.take(Instant::now()).is_none());
        assert_eq!(log.get(tx(1)).unwrap().status, Status::Dropped);
    }

    #[test]
    fn a_dependent_is_re_sent_after_it_rewritten_to_the_re_sent_ids() {
        let log = ChangeLog::new();
        let c0 = start(&log);
        let now = Instant::now();
        let x = created(1, 0);
        own(&log, 1, 1, kept_at(txn(vec![make_cup()], vec![]), Slots::default(), now), ok(vec![x]));
        let v = pe_seams::Version { entry: entry(1), op: 0 };
        let b = txn(vec![set(x, 0, 9)], vec![Precondition::ObjectVersion { id: x, is: v }]);
        own(&log, 2, 2, kept_at(b, Slots::default(), now), ok(vec![]));
        // The void, then the record that refuses B because the cup is gone: B joins before `mine` hears of it.
        log.confirm_cut(&cut(5, Some(0)), &[(entry(1), VoidReason::Late)]);
        let gone = WorldOutcome::Refused { op: Some(0), reason: pe_seams::Reason::Unknown(x) };
        log.record(&[StepRecord { outcome: gone, ..step(2, 2, false) }], None);
        let (o, _, back) = resend(&log, Instant::now());
        assert_eq!(o, tx(1));
        // B waits until A's re-send has its seq.
        assert!(log.take(Instant::now()).is_none());
        carried(&log, tx(1), 5, 3, back);
        let (o, t, _) = resend(&log, Instant::now());
        assert_eq!(o, tx(2));
        let x2 = created(3, 0);
        assert_eq!(t.ops, vec![set(x2, 0, 9)]);
        assert_eq!(
            t.preconditions,
            vec![Precondition::ObjectVersion { id: x2, is: pe_seams::Version { entry: entry(5), op: 0 } }]
        );
        // `mine` heard B accepted, but not its refusal.
        let m = mine_items(&log, &c0);
        assert!(m.iter().all(|(c, s, ..)| !(*c == tx(2) && *s == Status::Refused)), "{m:?}");
    }

    #[test]
    fn a_re_sent_dependent_refused_when_its_predecessor_is_void_again_goes_again() {
        let log = ChangeLog::new();
        let now = Instant::now();
        let x = created(1, 0);
        own(&log, 1, 1, kept_at(txn(vec![make_cup()], vec![]), Slots::default(), now), ok(vec![x]));
        own(&log, 2, 2, kept_at(txn(vec![set(x, 0, 9)], vec![]), Slots::default(), now), ok(vec![]));
        log.confirm_cut(&cut(5, Some(0)), &[(entry(1), VoidReason::Late)]);
        let refused = |o| WorldOutcome::Refused { op: Some(0), reason: pe_seams::Reason::Unknown(o) };
        log.record(&[StepRecord { outcome: refused(x), ..step(2, 2, false) }], None);
        // A goes as entry 5, B after it as entry 6; both apply.
        let (_, _, back) = resend(&log, Instant::now());
        carried(&log, tx(1), 5, 3, back);
        let (o, _, back) = resend(&log, Instant::now());
        assert_eq!(o, tx(2));
        carried(&log, tx(2), 6, 4, back);
        let x2 = created(3, 0);
        log.record(&[StepRecord { outcome: ok(vec![x2]), ..step(5, 3, true) }], None);
        log.record(&[StepRecord { outcome: ok(vec![]), ..step(6, 4, true) }], None);
        // A's re-send is void as late too, and B's re-send is refused for it, not yet finally.
        log.confirm_cut(&cut(9, Some(0)), &[(entry(5), VoidReason::Late)]);
        log.record(&[StepRecord { outcome: refused(x2), ..step(6, 4, false) }], None);
        let later = Instant::now() + Duration::from_millis(600);
        let (o, _, back) = resend(&log, later);
        assert_eq!(o, tx(1));
        carried(&log, tx(1), 7, 5, back);
        // B goes again, after A's second re-send and rewritten to it, instead of closing refused.
        let (o, t, _) = resend(&log, later);
        assert_eq!((o, t.ops), (tx(2), vec![set(created(5, 0), 0, 9)]));
        assert_ne!(log.get(tx(2)).map(|f| f.status), Some(Status::Refused));
    }

    #[test]
    fn the_authors_later_word_wins() {
        let log = ChangeLog::new();
        let now = Instant::now();
        // A sets the lamp's fields 0 and 1; B, later and accepted, sets field 0 again.
        own(
            &log,
            1,
            1,
            kept_at(txn(vec![set(LAMP, 0, 1), set(LAMP, 1, 1)], vec![]), Slots::default(), now),
            ok(vec![]),
        );
        own(&log, 2, 2, kept_at(txn(vec![set(LAMP, 0, 2)], vec![]), Slots::default(), now), ok(vec![]));
        log.confirm_cut(&cut(5, Some(0)), &[(entry(1), VoidReason::Late)]);
        let (_, t, back) = resend(&log, Instant::now());
        assert_eq!((t.ops, &back[..]), (vec![set(LAMP, 1, 1)], &[1u32][..]));
    }

    #[test]
    fn a_version_of_an_op_after_a_dropped_one_moves_to_its_new_place() {
        let log = ChangeLog::new();
        let now = Instant::now();
        // X sets the lamp's field 0 and the table's field 1; Z, later and accepted, sets the lamp's field 0 again;
        // Y names the version X's second op gave the table, and is refused when X is voided.
        own(
            &log,
            1,
            1,
            kept_at(txn(vec![set(LAMP, 0, 1), set(TABLE, 1, 1)], vec![]), Slots::default(), now),
            ok(vec![]),
        );
        own(&log, 2, 2, kept_at(txn(vec![set(LAMP, 0, 2)], vec![]), Slots::default(), now), ok(vec![]));
        let named = |e, op| Precondition::ObjectVersion { id: TABLE, is: pe_seams::Version { entry: entry(e), op } };
        let y = txn(vec![set(TABLE, 1, 3)], vec![named(1, 1)]);
        own(
            &log,
            3,
            3,
            kept_at(y, Slots::default(), now),
            WorldOutcome::Refused { op: None, reason: Reason::Unknown(TABLE) },
        );
        log.confirm_cut(&cut(5, Some(0)), &[(entry(1), VoidReason::Late)]);
        // X is re-sent without its first op, so its second is now op 0 of X's new carrier.
        let (_, t, back) = resend(&log, Instant::now());
        assert_eq!((t.ops, &back[..]), (vec![set(TABLE, 1, 1)], &[1u32][..]));
        carried(&log, tx(1), 5, 4, back);
        let (o, t, _) = resend(&log, Instant::now());
        assert_eq!((o, t.preconditions), (tx(3), vec![named(5, 0)]));
    }

    #[test]
    fn a_version_of_a_dropped_op_is_left_to_refuse_as_stale() {
        let mut m = crate::resend::Map::default();
        let c = |e, seq| Carrier { entry: entry(e), chain: CHAIN, seq };
        let x = txn(vec![set(LAMP, 0, 1), set(TABLE, 1, 1), set(TABLE, 2, 1)], vec![]);
        // The second hop dropped op 0 of the original; the first carried all three.
        m.carry((LINE, ME, &x), &c(1, 1), None, &c(7, 7), Some(&[1, 2]));
        m.carry((LINE, ME, &x), &c(5, 4), Some(&[0, 1, 2]), &c(7, 7), Some(&[1, 2]));
        let named = |e, op| Precondition::ObjectVersion { id: TABLE, is: pe_seams::Version { entry: entry(e), op } };
        let y = txn(vec![], vec![named(1, 0), named(1, 2), named(5, 1)]);
        let out = crate::resend::rewrite(&y, &Slots::default(), &m);
        assert_eq!(out.preconditions, vec![named(1, 0), named(7, 1), named(7, 0)]);
    }

    #[test]
    fn a_change_its_author_replaced_entirely_is_dropped_saying_so() {
        let log = ChangeLog::new();
        let c0 = start(&log);
        let now = Instant::now();
        own(&log, 1, 1, kept_at(txn(vec![set(LAMP, 0, 1)], vec![]), Slots::default(), now), ok(vec![]));
        own(
            &log,
            2,
            2,
            kept_at(txn(vec![Op::Delete { id: Target::Existing(LAMP) }], vec![]), Slots::default(), now),
            ok(vec![]),
        );
        log.confirm_cut(&cut(5, Some(0)), &[(entry(1), VoidReason::Late)]);
        assert!(log.take(Instant::now()).is_none());
        let f = log.get(tx(1)).unwrap();
        assert_eq!((f.status, f.is_final, f.note), (Status::Dropped, true, Some(DropNote::Superseded)));
        assert_eq!(mine_items(&log, &c0).last().map(|m| m.3), Some(Some(DropNote::Superseded)));
    }

    #[test]
    fn a_re_send_void_again_backs_off() {
        let log = ChangeLog::new();
        let now = Instant::now();
        own(&log, 1, 1, kept_at(txn(vec![make_cup()], vec![]), Slots::default(), now), ok(vec![created(1, 0)]));
        log.confirm_cut(&cut(5, Some(0)), &[(entry(1), VoidReason::Late)]);
        let (_, _, back) = resend(&log, Instant::now());
        carried(&log, tx(1), 2, 2, back);
        log.confirm_cut(&cut(8, Some(1)), &[(entry(2), VoidReason::Late)]);
        // The second re-send waits 0.5 s.
        assert!(log.take(now + Duration::from_millis(400)).is_none());
        let (o, ..) = resend(&log, now + Duration::from_millis(600));
        assert_eq!(o, tx(1));
        // Refused at submission: waits 1 s more.
        log.resend_refused(tx(1));
        assert!(log.take(Instant::now() + Duration::from_millis(900)).is_none());
        assert!(log.take(Instant::now() + Duration::from_millis(1_100)).is_some());
        assert_eq!(crate::resend::backoff(9), Duration::from_secs(16));
    }

    #[test]
    fn past_the_bound_a_change_and_what_waits_behind_it_are_held() {
        let log = ChangeLog::new();
        let long_ago = Instant::now() - Duration::from_secs(61);
        let now = Instant::now();
        let x = created(1, 0);
        own(&log, 1, 1, kept_at(txn(vec![make_cup()], vec![]), Slots::default(), long_ago), ok(vec![x]));
        own(&log, 2, 2, kept_at(txn(vec![set(x, 0, 9)], vec![]), Slots::default(), now), ok(vec![]));
        log.confirm_cut(&cut(5, Some(0)), &[(entry(1), VoidReason::Late)]);
        let gone = WorldOutcome::Refused { op: Some(0), reason: pe_seams::Reason::Unknown(x) };
        log.record(&[StepRecord { outcome: gone, ..step(2, 2, false) }], None);
        // A is held at once; B, waiting behind it, is held with it on the next take.
        assert!(log.take(Instant::now()).is_none());
        let (a, b) = (log.get(tx(1)).unwrap(), log.get(tx(2)).unwrap());
        assert_eq!((a.status, a.is_final), (Status::Dropped, true));
        let Some(DropNote::Held(h)) = a.note else { panic!("held: {a:?}") };
        assert_eq!(b.note, Some(DropNote::Held(h)));
        let listed = log.held_for("claude");
        assert_eq!((listed.len(), listed[0].count, listed[0].handle.clone()), (1, 2, handle(h)));
        assert!(log.held_for("someone-else").is_empty());
        assert!(log.held("someone-else", &handle(h), true).is_none(), "only the caller's own changes");
        // Apply: queued again in order, with a fresh bound.
        assert_eq!(log.held("claude", &handle(h), true), Some(vec![tx(1), tx(2)]));
        assert!(log.held_for("claude").is_empty());
        let (o, ..) = resend(&log, Instant::now());
        assert_eq!(o, tx(1));
        assert!(log.held("claude", &handle(h), false).is_none(), "the batch is gone");
    }

    #[test]
    fn past_the_batch_limit_each_principal_hears_of_its_own_changes_let_go() {
        let log = ChangeLog::new();
        let c0 = start(&log);
        let long_ago = Instant::now() - Duration::from_secs(61);
        let by = |p: &str| Owner { principal: p.into(), ..owner() };
        let held = |e: u8, p: &str| {
            let k = kept_at(txn(vec![make_cup()], vec![]), Slots::default(), long_ago);
            log.track_own(tx(e), CHAIN, e as u64, e as u64, by(p), k);
            log.record(&[StepRecord { outcome: ok(vec![created(e as u64, 0)]), ..step(e, e as u64, true) }], None);
        };
        // The oldest batch holds one change of a person's and one of an agent's.
        held(1, "ann");
        held(2, "claude");
        log.confirm_cut(&cut(100, Some(0)), &[(entry(1), VoidReason::Late), (entry(2), VoidReason::Late)]);
        let first = log.held_for("ann");
        assert_eq!(first.len(), 1);
        assert_eq!(log.held_for("claude")[0].handle, first[0].handle, "one batch");
        // 64 more batches of the agent's: the oldest goes.
        for e in 3..=66u8 {
            held(e, "claude");
            log.confirm_cut(&cut(100 + e as u64, Some(0)), &[(entry(e), VoidReason::Late)]);
            assert!(log.take(Instant::now()).is_none());
        }
        assert!(log.held_for("ann").is_empty());
        let pick = |it: &Arc<FeedItem>| match it.as_ref() {
            FeedItem::HeldDiscarded { handle, counts } => Some((handle.clone(), counts.clone())),
            _ => None,
        };
        let gone = log.feed().read(Some(&c0), pick, 1000, Duration::ZERO).unwrap().items;
        let want: Vec<(Arc<str>, u32)> = vec![("ann".into(), 1), ("claude".into(), 1)];
        assert_eq!(gone, vec![(first[0].handle.clone(), want)]);
    }

    #[test]
    fn an_activation_is_told_to_its_author_once_a_final_frame_passes_it() {
        use pe_seams::{Activation, ActivationKey, ActivationOutcome, VoidedWhy};
        let log = ChangeLog::new();
        let c0 = start(&log);
        own(&log, 1, 1, kept_at(txn(vec![], vec![]), Slots::default(), Instant::now()), ok(vec![]));
        let key = |e| ActivationKey { asset: [e; 32], version: pe_seams::Version { entry: entry(e), op: 0 } };
        let on =
            Activation { key: key(1), frame: CoreFrame(5), outcome: ActivationOutcome::Activated { rekeyed: vec![] } };
        let off = Activation {
            key: key(2),
            frame: CoreFrame(5),
            outcome: ActivationOutcome::Voided { why: VoidedWhy::Unattested, objects: vec![], more: 0, failed: vec![] },
        };
        let told = || {
            let pick = |it: &Arc<FeedItem>| match it.as_ref() {
                FeedItem::Activation { change, owner, activation, .. } => {
                    Some((*change, owner.as_ref().map(|o| o.principal.to_string()), activation.key))
                }
                _ => None,
            };
            log.feed().read(Some(&c0), pick, 100, Duration::ZERO).unwrap().items
        };
        log.activations(&[on.clone(), off], &[]);
        // Not before a final frame is past frame 5; a re-simulation retracts the void meanwhile.
        log.record(&[], Some(5));
        assert!(told().is_empty());
        log.activations(&[], &[key(2)]);
        log.record(&[], Some(6));
        assert_eq!(told(), vec![(tx(1), Some("claude".to_string()), key(1))]);
        assert_eq!(log.activation_of(tx(1)), Some(on));
        // Once only.
        log.record(&[], Some(9));
        assert_eq!(told().len(), 1);
    }

    /// In a world of cells the final frame stands still while somebody is silent, and all settles without them: then a script is active for good once that has passed it. Told once, whichever of the
    /// two comes first. Red with the final frame alone: whoever put the script in waited for good (round 178).
    #[test]
    fn an_activation_is_told_once_all_has_settled_past_it_though_the_final_frame_stands_still() {
        use pe_seams::{Activation, ActivationKey, ActivationOutcome};
        let log = ChangeLog::new();
        let c0 = start(&log);
        own(&log, 1, 1, kept_at(txn(vec![], vec![]), Slots::default(), Instant::now()), ok(vec![]));
        let version = pe_seams::Version { entry: entry(1), op: 0 };
        let (key, outcome) =
            (ActivationKey { asset: [1; 32], version }, ActivationOutcome::Activated { rekeyed: vec![] });
        log.in_cells(true);
        log.activations(&[Activation { key, frame: CoreFrame(5), outcome }], &[]);
        let told = || {
            let pick = |it: &Arc<FeedItem>| matches!(it.as_ref(), FeedItem::Activation { .. }).then_some(());
            log.feed().read(Some(&c0), pick, 100, Duration::ZERO).unwrap().items.len()
        };
        log.record(&[], Some(3));
        log.settled_upto(5);
        assert_eq!(told(), 0, "not past it yet");
        log.settled_upto(6);
        assert_eq!(told(), 1);
        log.settled_upto(4);
        log.record(&[], Some(9));
        assert_eq!(told(), 1, "once only");
    }

    /// v0.1.3 (S5 v1.13): a re-run swapped in below the final frame restates or corrects activations already told.
    /// An identical record is not told again; a different one is told again, `corrected`; a retraction of a told key
    /// forgets it, so `activation_of` no longer names a fate that didn't happen.
    #[test]
    fn a_told_activation_is_corrected_once_and_forgotten_when_retracted() {
        use pe_seams::{Activation, ActivationKey, ActivationOutcome, VoidedWhy};
        let log = ChangeLog::new();
        let c0 = start(&log);
        own(&log, 1, 1, kept_at(txn(vec![], vec![]), Slots::default(), Instant::now()), ok(vec![]));
        let key = ActivationKey { asset: [1; 32], version: pe_seams::Version { entry: entry(1), op: 0 } };
        let on = Activation { key, frame: CoreFrame(5), outcome: ActivationOutcome::Activated { rekeyed: vec![] } };
        let off = Activation {
            key,
            frame: CoreFrame(5),
            outcome: ActivationOutcome::Voided { why: VoidedWhy::Unattested, objects: vec![], more: 0, failed: vec![] },
        };
        let told = |from: &pe_seams::world_api::Cursor| {
            let pick = |it: &Arc<FeedItem>| match it.as_ref() {
                FeedItem::Activation { activation, corrected, .. } => Some((activation.outcome.clone(), *corrected)),
                _ => None,
            };
            log.feed().read(Some(from), pick, 100, Duration::ZERO).unwrap()
        };
        log.activations(std::slice::from_ref(&on), &[]);
        log.record(&[], Some(6));
        let first = told(&c0);
        assert_eq!(first.items, vec![(on.outcome.clone(), false)]);
        // The re-run restates it: not told again.
        log.activations(std::slice::from_ref(&on), &[]);
        log.record(&[], Some(8));
        let again = told(&first.cursor);
        assert!(again.items.is_empty(), "{:?}", again.items);
        // The re-run corrects it: told again, marked.
        log.activations(std::slice::from_ref(&off), &[]);
        log.record(&[], Some(9));
        let fixed = told(&again.cursor);
        assert_eq!(fixed.items, vec![(off.outcome.clone(), true)]);
        assert_eq!(log.activation_of(tx(1)), Some(off));
        // A re-run that no longer produces it at all: forgotten, nothing told.
        log.activations(&[], &[key]);
        log.record(&[], Some(10));
        assert!(told(&fixed.cursor).items.is_empty());
        assert_eq!(log.activation_of(tx(1)), None);
        // Produced again later: told as new, once.
        log.activations(std::slice::from_ref(&on), &[]);
        log.record(&[], Some(11));
        let back = told(&fixed.cursor);
        assert_eq!(back.items, vec![(on.outcome, false)]);
    }

    #[test]
    fn a_discarded_batch_stays_dropped() {
        let log = ChangeLog::new();
        let long_ago = Instant::now() - Duration::from_secs(61);
        own(&log, 1, 1, kept_at(txn(vec![make_cup()], vec![]), Slots::default(), long_ago), ok(vec![created(1, 0)]));
        log.confirm_cut(&cut(5, Some(0)), &[(entry(1), VoidReason::Late)]);
        let Some(DropNote::Held(h)) = log.get(tx(1)).unwrap().note else { panic!("held") };
        assert_eq!(log.held("claude", &handle(h), false), Some(vec![tx(1)]));
        let f = log.get(tx(1)).unwrap();
        assert_eq!((f.status, f.note), (Status::Dropped, None));
        assert!(log.take(Instant::now()).is_none());
    }

    #[test]
    fn an_accepted_reference_to_a_re_sent_object_is_re_pointed() {
        let log = ChangeLog::new();
        let now = Instant::now();
        let x = created(1, 0);
        own(&log, 1, 1, kept_at(txn(vec![make_cup()], vec![]), Slots::default(), now), ok(vec![x]));
        // D stores a reference to the cup in the lamp's field (an ObjectRef value), and is accepted.
        let r = Op::SetField {
            id: Target::Existing(LAMP),
            component: COLOR,
            instance: 0,
            field: 3,
            value: {
                let v = x.to_u128();
                [((v >> 64) as u64).to_le_bytes(), (v as u64).to_le_bytes()].concat()
            },
        };
        let slots = Slots {
            refs: vec![RefSlot { op: 0, row: VALUE, at: 0, field: 3, element: 0 }],
            field_at: vec![Some((32, 16))],
            ..Default::default()
        };
        own(&log, 2, 2, kept_at(txn(vec![r], vec![]), slots, now), ok(vec![]));
        log.confirm_cut(&cut(5, Some(0)), &[(entry(1), VoidReason::Late)]);
        let (_, _, back) = resend(&log, Instant::now());
        carried(&log, tx(1), 5, 3, back);
        let Some(Taken::FollowUp(sub)) = log.take(Instant::now()) else { panic!("a follow-up") };
        let want = Target::Existing(created(3, 0));
        assert!(
            matches!(&sub.tx.ops[..], [Op::SetLink { to, field: 3, element: 0, .. }] if *to == want),
            "{:?}",
            sub.tx.ops
        );
        assert!(sub.tx.preconditions.is_empty());
        // D itself is not re-sent, and its own outcome stands.
        assert!(log.take(Instant::now()).is_none());
        assert_eq!(log.get(tx(2)).unwrap().status, Status::Accepted);
    }
}
