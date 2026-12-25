//! Blob transport, W7 (blobs.md; world-model.md 3.4): a machine fetches by hash the blobs its world names
//! and its store lacks, from the other members, over pe-net's Bulk lane.
//!
//! Pull, not push (@coordinator-opus): each machine keeps a *wanted* set, the references its world
//! holds whose bytes its store lacks, and asks a member for them: the entry's author first, then any member whose
//! link is up. The answer is checked against its reference on the way in ([`BlobStore::put_checked`]), and the store
//! sits outside the hashed state, so the order bytes arrive in changes no root. A member serves only blobs its own
//! world has named ([`Fetcher::note`]), since the store is the machine's and may hold another world's, and at most
//! [`Params::serve_rate`] to each asker.
//!
//! The wanted set is bounded (blobs.md 4): a want the world no longer names is retired at the next
//! [`Fetcher::recheck`], one every member has lacked for [`Params::park_rounds`] rounds is parked until it is named
//! again or a new member's link comes up, and each author, and the machine, has a cap on wants and on bytes.
//!
//! [`Fetcher`] is sans-IO: pe-app gives it every Bulk message, the links' ups and downs and the references its world
//! names, and sends what [`Fetcher::poll`] returns on the Bulk lane. [`refs`] finds the references in a transaction
//! or a whole snapshot, [`names`] keeps a world's from state to state. [`Fetcher::missing`] is the "hold until held"
//! seam: a caller that must not go on without certain blobs (a joiner, before it steps past the cut, with a script's
//! archive) notes them and waits until none is missing.

pub mod names;
pub mod refs;
pub mod wire;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ops::Bound;
use std::time::Duration;

use bytes::Bytes;
use pe_seams::{HostTime, PeerId};
use pe_world::BlobRef;
use pe_world::BlobStore;

pub use pe_world::file;
pub use wire::{Msg, WireError};

/// The largest Bulk message (transport.md 10, `L_bulk`).
pub const L_BULK: u64 = 64 * 1024 * 1024;

/// The largest blob fetched for now (blobs.md 4): a `Have` of 16 MiB, its 42-byte header included, so that checking
/// one on arrival, or copying one to serve it, stays near a frame on the simulation thread (@engine-architect). pe-api writes no longer blob (`pe_api::edit::BLOB_MAX`).
pub const MAX_BLOB: u64 = 16 * 1024 * 1024 - wire::HAVE_HEADER as u64;

/// The limits, each a starting value to measure against [I].
#[derive(Clone, Debug)]
pub struct Params {
    /// References in one `Want`; more is the asker's fault.
    pub max_want: usize,
    /// The largest blob fetched. A reference longer than this is never asked for, and is counted
    /// ([`Stats::too_large`]).
    pub max_blob: u64,
    /// Blobs asked of one member and not yet answered.
    pub ask_blobs_per_peer: usize,
    /// Their bytes. One blob larger than this still goes, alone. Small enough that a link at [`Params::ask_rate`]
    /// delivers it all within [`Params::ask_max`], and that a member full of asks sends the rest to the others, who may
    /// hold them by now.
    pub ask_bytes_per_peer: u64,
    /// How long an ask may go unanswered: this, plus everything asked of that member and unanswered at
    /// [`Params::ask_rate`] (its answers share the link, so a batch's blobs all arrive near its end), at most
    /// [`Params::ask_max`]. Asks made of it later put an earlier one off, to at most twice `ask_max` in all. Then the
    /// next member. An answer arriving later is still taken.
    pub ask_base: Duration,
    /// Bytes a second an answer is expected to arrive at, at the least.
    pub ask_rate: u64,
    pub ask_max: Duration,
    /// When every member whose link is up has lacked a blob, the wait before asking them all again: one round. Within a
    /// round, a member that lacked it is asked again after as long, since by then another may have served it.
    pub retry: Duration,
    /// After this many rounds the blob is parked: not asked again until it is named again or a new member's link
    /// comes up.
    pub park_rounds: u32,
    /// After a busy answer, the wait before asking for that blob again.
    pub busy_retry: Duration,
    /// Bytes a second this machine serves one asker, on average: at most this, and at most an even share of
    /// [`Params::serve_total_rate`] among those asking now, so no asker can use up what the others wait for.
    pub serve_rate: u64,
    /// And the most it serves one asker at once, above that. The answer that spends the last token may overshoot
    /// it by one blob.
    pub serve_burst: u64,
    /// The same for every asker together. It bounds the work, and what a changed client can draw. It is more than many
    /// home uplinks carry, so it doesn't keep one free: pe-net's delay guard does, on each link by itself.
    pub serve_total_rate: u64,
    pub serve_total_burst: u64,
    /// Bytes served, and bytes checked on arrival, between two polls (one tick of pe-app's loop): past it a `Want`
    /// is answered busy and a `Have` waits for the next poll. One blob larger than this still goes, alone. At most
    /// twice this waits; a `Have` past that is dropped and counted ([`Stats::over`]), and its ask runs out and goes
    /// again.
    pub tick_bytes: u64,
    /// The most blobs wanted at once; more are dropped and counted ([`Stats::over`]).
    pub max_wanted: usize,
    /// The most blobs wanted at once that one member's entries named.
    pub max_wanted_per_author: usize,
    /// The most bytes one member's entries may make this machine fetch and store: those wanted plus those fetched.
    pub author_bytes: u64,
    /// The same for the whole machine, whoever named them.
    pub machine_bytes: u64,
}

impl Default for Params {
    fn default() -> Self {
        Params {
            max_want: 64,
            max_blob: MAX_BLOB,
            ask_blobs_per_peer: 32,
            ask_bytes_per_peer: 6 * 1024 * 1024,
            ask_base: Duration::from_secs(5),
            ask_rate: 128 * 1024,
            ask_max: Duration::from_secs(60),
            retry: Duration::from_secs(10),
            park_rounds: 3,
            busy_retry: Duration::from_secs(2),
            serve_rate: 8 * 1024 * 1024,
            serve_burst: 16 * 1024 * 1024,
            serve_total_rate: 8 * 1024 * 1024,
            serve_total_burst: 64 * 1024 * 1024,
            tick_bytes: 8 * 1024 * 1024,
            max_wanted: 65_536,
            max_wanted_per_author: 8_192,
            author_bytes: 1 << 30,
            machine_bytes: 4 << 30,
        }
    }
}

/// A Bulk message that is the sender's fault. pe-app counts it and drops it, never fatal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    Wire(WireError),
    /// A `Want` naming more than [`Params::max_want`] blobs.
    TooMany,
    /// A `Have` whose bytes don't hash to its reference.
    WrongBytes,
    /// A `Have` for a blob this machine neither wants nor holds.
    Unasked,
}

/// Counters, for pe-app's end line and the tests.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    /// Blobs that arrived and were stored, and their bytes.
    pub fetched: u64,
    pub fetched_bytes: u64,
    /// Blobs served, and their bytes.
    pub served: u64,
    pub served_bytes: u64,
    /// Answers "lack" and "busy" sent.
    pub lacked: u64,
    pub busy: u64,
    /// Asks that went unanswered past their time.
    pub timeouts: u64,
    /// A `Have` for a blob already stored (a late answer).
    pub duplicates: u64,
    /// References too long to fetch, and notes dropped at a cap (wants or bytes, the author's or the machine's), and
    /// `Have`s dropped with twice [`Params::tick_bytes`] already waiting.
    pub too_large: u64,
    pub over: u64,
    /// Wants retired because the world no longer names them, and wants parked after every member lacked them.
    pub retired: u64,
    pub parked: u64,
    /// `Have`s held to the next poll by [`Params::tick_bytes`].
    pub deferred: u64,
    /// Faults, by the sender.
    pub faults: u64,
    /// Files noted whose manifest isn't one ([`file::Manifest::decode`]): nothing more of them is fetched.
    pub bad_files: u64,
}

/// Who to ask first: whoever's entry named the blob, whose caps are charged, or whoever gave the place it is in, who had only to
/// hand it on ([`Fetcher::note_given`]).
#[derive(Clone, Copy, Debug)]
struct First {
    who: PeerId,
    named_it: bool,
}

impl First {
    fn charged(first: Option<First>) -> Option<PeerId> {
        first.filter(|f| f.named_it).map(|f| f.who)
    }
}

#[derive(Clone, Debug)]
struct Want {
    r: BlobRef,
    first: Option<First>,
    /// Members that lacked it, or let an ask run out, since the last round, each with when it may be asked again while
    /// another member still may hold the blob ([`Params::retry`] after a lack; not this round after wrong bytes or an
    /// ask that ran out).
    lacked: BTreeMap<PeerId, HostTime>,
    /// Asked of this member, answer due by then.
    asked: Option<(PeerId, HostTime)>,
    /// The latest that due time is put off to, whatever else that member is asked for.
    latest: HostTime,
    not_before: HostTime,
    /// Full rounds in which every member lacked it.
    rounds: u32,
    parked: bool,
}

/// A file this machine's world names, by its manifest's hash.
#[derive(Clone, Debug)]
struct FileNote {
    r: BlobRef,
    first: Option<First>,
    /// Its chunks, once the manifest is here; empty for one that isn't a manifest.
    chunks: Option<Vec<BlobRef>>,
}

#[derive(Clone, Copy, Debug, Default)]
struct Asked {
    blobs: usize,
    bytes: u64,
}

impl Want {
    /// No longer parked, and asked of everyone from the start.
    fn ask_again(&mut self) {
        self.parked = false;
        self.rounds = 0;
        self.lacked.clear();
        self.not_before = HostTime(i64::MIN);
    }
}

/// One author's charge: blobs its entries named that are wanted, and bytes wanted plus fetched.
#[derive(Clone, Copy, Debug, Default)]
struct Load {
    wants: usize,
    bytes: u64,
}

#[derive(Clone, Copy, Debug)]
struct Bucket {
    tokens: i128,
    /// When it was last refilled: for an asker's, its last `Want`.
    at: HostTime,
}

/// Not again this round ([`Want::lacked`]).
const NOT_THIS_ROUND: HostTime = HostTime(i64::MAX);

impl Bucket {
    /// Refilled at `rate` bytes a second since it was last looked at, up to `burst`.
    fn refill(&mut self, rate: u64, burst: u64, now: HostTime) {
        let dt = (now.0 - self.at.0).max(0) as i128;
        self.tokens = (self.tokens + rate as i128 * dt / 1_000_000_000).min(burst as i128);
        self.at = now;
    }
}

/// One machine's fetcher and server (module docs).
#[derive(Debug, Default)]
pub struct Fetcher {
    p: Params,
    /// Members whose link is up.
    up: BTreeSet<PeerId>,
    /// Every blob this machine's world has named: the ones it serves.
    known: BTreeSet<[u8; 32]>,
    /// Those of them named since the last [`Fetcher::recheck`], again or for the first time: it may be no more.
    unsure: BTreeSet<[u8; 32]>,
    wanted: BTreeMap<[u8; 32], Want>,
    /// The files among them ([`Fetcher::note_file`]).
    files: BTreeMap<[u8; 32], FileNote>,
    /// How many times the files' manifests name each chunk.
    chunks: BTreeMap<[u8; 32], usize>,
    /// Bytes of the wanted set.
    wanted_bytes: u64,
    load: BTreeMap<PeerId, Load>,
    asked: BTreeMap<PeerId, Asked>,
    buckets: BTreeMap<PeerId, Bucket>,
    /// The budget all askers share, from the first serve on.
    total: Option<Bucket>,
    /// Where in the hashes this machine starts asking ([`Fetcher::start_from`]).
    start: [u8; 32],
    /// `Have`s past this tick's budget, checked at the next poll, each blob once, and their bytes.
    later: VecDeque<(PeerId, BlobRef, Bytes, BlobStore)>,
    later_bytes: u64,
    /// Bytes served and checked since the last poll.
    tick_served: u64,
    tick_checked: u64,
    out: Vec<(PeerId, Bytes)>,
    arrived: Vec<BlobRef>,
    /// Whether `poll` must look at the wanted set before `next_due`.
    dirty: bool,
    next_due: Option<HostTime>,
    /// Whether a want went a full round (or was parked) since the last recheck, and when that was.
    recheck: bool,
    last_recheck: Option<HostTime>,
    stats: Stats,
}

impl Fetcher {
    pub fn new(p: Params) -> Self {
        Fetcher { p, ..Default::default() }
    }

    /// Ask for wanted blobs from `start` up in the order of their hashes, then around: each member passes something of its
    /// own (its key), so members that want the same blobs at the same time ask for different ones first, and can then
    /// serve each other. All from the lowest hash, every member would pull every blob from its author.
    pub fn start_from(&mut self, start: [u8; 32]) {
        self.start = start;
    }

    /// A reference this machine's world names, whose bytes it doesn't ask for: served if it holds them, fetched only
    /// once it is noted ([`Fetcher::note`]), as when this machine had no room for it at first.
    pub fn know(&mut self, r: BlobRef) {
        if !r.is_none() && r.len > 0 {
            self.known.insert(r.hash);
            // Known already, it may be named as something else now: a file's chunk as a file.
            self.unsure.insert(r.hash);
        }
    }

    /// A reference this machine's world names (an applied entry wrote it, an import holds it, a script's archive):
    /// it may be served from now on, and is wanted if the store lacks it. `hint` is the member whose entry named it.
    /// A parked want is asked again.
    pub fn note(&mut self, r: BlobRef, hint: Option<PeerId>, store: &BlobStore) {
        self.note_inner(r, hint.map(|who| First { who, named_it: true }), store, true);
    }

    /// [`Fetcher::note`] for a blob, or a file's manifest, that is named in a place which `giver` gave: they are asked first, also if it is
    /// wanted already, since they may be the only one who has it. Nothing is charged to them.
    pub fn note_given(&mut self, r: BlobRef, file: bool, giver: PeerId, store: &BlobStore) {
        let first = Some(First { who: giver, named_it: false });
        match file {
            true => self.note_file_inner(r, first, store),
            false => self.note_inner(r, first, store, true),
        }
    }

    /// [`Fetcher::note`] for a file's manifest ([`file`]): it, and once it is here, each of its chunks, with the same
    /// `hint`. One that turns out not to be a manifest, or of a file over [`file::MAX_FILE`], brings nothing more.
    pub fn note_file(&mut self, r: BlobRef, hint: Option<PeerId>, store: &BlobStore) {
        self.note_file_inner(r, hint.map(|who| First { who, named_it: true }), store);
    }

    fn note_file_inner(&mut self, r: BlobRef, first: Option<First>, store: &BlobStore) {
        if r.is_none() || r.len == 0 {
            return;
        }
        self.note_inner(r, first, store, true);
        let f = self.files.entry(r.hash).or_insert(FileNote { r, first, chunks: None });
        if f.chunks.is_none() && first.is_some_and(|f| !f.named_it) {
            f.first = first;
        }
        match f.chunks.clone() {
            // Named again: its parked chunks are asked again, as a blob's would be.
            Some(chunks) => chunks.into_iter().for_each(|c| self.note_inner(c, first, store, true)),
            None => self.open_file(&r.hash, store),
        }
    }

    /// Notes the chunks of the file whose manifest's hash is `hash`, if it is one and its manifest is here.
    fn open_file(&mut self, hash: &[u8; 32], store: &BlobStore) {
        let Some(f) = self.files.get_mut(hash).filter(|f| f.chunks.is_none()) else { return };
        let Some(bytes) = store.get(&f.r) else { return };
        let manifest = file::Manifest::decode(&bytes, file::MAX_FILE);
        self.stats.bad_files += u64::from(manifest.is_none());
        let chunks: Vec<BlobRef> = manifest.iter().flat_map(|m| m.chunks()).collect();
        f.chunks = Some(chunks.clone());
        chunks.iter().for_each(|c| *self.chunks.entry(c.hash).or_default() += 1);
        let first = f.first;
        chunks.into_iter().for_each(|c| self.note_inner(c, first, store, true));
    }

    fn note_inner(&mut self, r: BlobRef, first: Option<First>, store: &BlobStore, rearm: bool) {
        if r.is_none() || r.len == 0 {
            return;
        }
        self.know(r);
        if let Some(w) = self.wanted.get_mut(&r.hash) {
            if rearm && w.parked {
                w.ask_again();
                self.dirty = true;
            }
            if let Some(f) = first.filter(|f| !f.named_it) {
                // The author's charge stays the author's, who is asked first if they are here. Whoever gave the place may have it by now.
                if w.first.is_none_or(|was| !was.named_it) {
                    w.first = first;
                }
                self.dirty |= w.lacked.remove(&f.who).is_some();
            }
            return;
        }
        if store.get(&r).is_some() {
            return;
        }
        if r.len > self.p.max_blob {
            self.stats.too_large += 1;
            return;
        }
        let hint = First::charged(first);
        let load = hint.and_then(|h| self.load.get(&h)).copied().unwrap_or_default();
        let over = self.wanted.len() >= self.p.max_wanted
            || self.wanted_bytes + self.stats.fetched_bytes + r.len > self.p.machine_bytes
            || hint.is_some()
                && (load.wants >= self.p.max_wanted_per_author || load.bytes + r.len > self.p.author_bytes);
        if over {
            self.stats.over += 1;
            return;
        }
        if let Some(h) = hint {
            let l = self.load.entry(h).or_default();
            l.wants += 1;
            l.bytes += r.len;
        }
        self.wanted_bytes += r.len;
        let w = Want {
            r,
            first,
            lacked: BTreeMap::new(),
            asked: None,
            latest: HostTime(i64::MIN),
            not_before: HostTime(i64::MIN),
            rounds: 0,
            parked: false,
        };
        self.wanted.insert(r.hash, w);
        self.dirty = true;
    }

    /// Takes a want out of the set: fetched (its bytes stay charged to its author, since the store keeps them) or
    /// retired.
    fn unwant(&mut self, hash: &[u8; 32], fetched: bool) -> Option<Want> {
        let w = self.wanted.remove(hash)?;
        self.wanted_bytes -= w.r.len;
        if let Some(l) = First::charged(w.first).and_then(|h| self.load.get_mut(&h)) {
            l.wants = l.wants.saturating_sub(1);
            if !fetched {
                l.bytes = l.bytes.saturating_sub(w.r.len);
            }
        }
        if let Some((p, _)) = w.asked {
            self.unask(p, w.r.len);
        }
        self.dirty = true;
        Some(w)
    }

    /// Each parked want is asked again, as if it were named anew: after an import, whose members may hold what those
    /// asked before lacked.
    pub fn ask_parked_again(&mut self) {
        for w in self.wanted.values_mut().filter(|w| w.parked) {
            w.ask_again();
            self.dirty = true;
        }
    }

    /// Of `refs`, those the store lacks: empty means the caller may go on (the hold-until-held seam). Notes each one
    /// first, so a caller needs no other call. Calling it each tick doesn't re-arm a parked want.
    pub fn missing(&mut self, refs: &[BlobRef], store: &BlobStore) -> Vec<BlobRef> {
        refs.iter().for_each(|r| self.note_inner(*r, None, store, false));
        refs.iter().filter(|r| !r.is_none() && store.get(r).is_none()).copied().collect()
    }

    /// Whether this blob is wanted and not yet held.
    pub fn is_wanted(&self, r: &BlobRef) -> bool {
        self.wanted.get(&r.hash).is_some_and(|w| w.r == *r)
    }

    /// Whether this machine serves this blob: its world has named it (the store may still lack it).
    pub fn serves(&self, r: &BlobRef) -> bool {
        self.known.contains(&r.hash)
    }

    /// Whether this blob is wanted and parked.
    pub fn is_parked(&self, r: &BlobRef) -> bool {
        self.wanted.get(&r.hash).is_some_and(|w| w.r == *r && w.parked)
    }

    /// How many blobs are wanted, and their bytes.
    pub fn wanted(&self) -> (usize, u64) {
        (self.wanted.len(), self.wanted_bytes)
    }

    /// Whether the wanted set should be checked against the world now: a want went a full round, or was parked,
    /// since the last check, and that was at least [`Params::retry`] ago.
    pub fn recheck_due(&self, now: HostTime) -> bool {
        self.recheck && self.last_recheck.is_none_or(|t| now >= t.plus(self.p.retry))
    }

    /// The world names exactly the blobs whose hash `named` holds for, and with a file it names that file's chunks:
    /// every want it no longer names is retired, and every blob it no longer names is no longer served. Of those it
    /// named at the last recheck, `gone` has every one it names no more ([`names::Names::take_gone`]), so this looks at
    /// those and at what was noted since, not at every blob of the world.
    pub fn recheck(
        &mut self,
        gone: impl IntoIterator<Item = [u8; 32]>,
        named: impl Fn(&[u8; 32]) -> bool,
        now: HostTime,
    ) {
        self.recheck = false;
        self.last_recheck = Some(now);
        let mut look = std::mem::take(&mut self.unsure);
        look.extend(gone);
        look.retain(|h| !named(h));
        // The files first: a chunk stays for as long as one of its files does.
        let files: Vec<FileNote> = look.iter().filter_map(|h| self.files.remove(h)).collect();
        for c in files.iter().flat_map(|f| f.chunks.iter().flatten()) {
            let held = self.chunks.get_mut(&c.hash).expect("a file's chunks are counted");
            *held -= 1;
            if *held == 0 {
                self.chunks.remove(&c.hash);
                if !named(&c.hash) {
                    look.insert(c.hash);
                }
            }
        }
        for h in look.into_iter().filter(|h| !self.chunks.contains_key(h)).collect::<Vec<_>>() {
            self.known.remove(&h);
            if self.unwant(&h, false).is_some() {
                self.stats.retired += 1;
            }
        }
    }

    /// The members that may be asked now: those whose link is up. Any member leaving the set is
    /// [`Fetcher::link_down`]; any joining it, [`Fetcher::link_up`].
    pub fn set_up(&mut self, peers: &BTreeSet<PeerId>) {
        let gone: Vec<PeerId> = self.up.difference(peers).copied().collect();
        gone.into_iter().for_each(|p| self.link_down(p));
        peers.iter().for_each(|p| self.link_up(*p));
    }

    /// A member's link came up. A new member may hold what everyone else lacked: each parked want is asked of it,
    /// once, and parked again if it lacks it too.
    pub fn link_up(&mut self, peer: PeerId) {
        if !self.up.insert(peer) {
            return;
        }
        self.dirty = true;
        let others: BTreeSet<PeerId> = self.up.iter().filter(|m| **m != peer).copied().collect();
        let last = self.p.park_rounds.saturating_sub(1);
        for w in self.wanted.values_mut().filter(|w| w.parked) {
            w.parked = false;
            w.rounds = last;
            w.lacked = others.iter().map(|m| (*m, NOT_THIS_ROUND)).collect();
            w.not_before = HostTime(i64::MIN);
        }
    }

    /// The link went down: what was asked of it is asked of another member.
    pub fn link_down(&mut self, peer: PeerId) {
        self.up.remove(&peer);
        self.buckets.remove(&peer);
        self.asked.remove(&peer);
        for w in self.wanted.values_mut() {
            if w.asked.is_some_and(|(p, _)| p == peer) {
                w.asked = None;
            }
        }
        self.dirty = true;
    }

    /// One Bulk message from `from`. Answers go out with the next [`Fetcher::poll`].
    pub fn receive(&mut self, from: PeerId, bytes: &Bytes, store: &BlobStore, now: HostTime) -> Result<(), Fault> {
        let r = self.receive_inner(from, bytes, store, now);
        if r.is_err() {
            self.stats.faults += 1;
        }
        r
    }

    fn receive_inner(&mut self, from: PeerId, bytes: &Bytes, store: &BlobStore, now: HostTime) -> Result<(), Fault> {
        match Msg::decode(bytes).map_err(Fault::Wire)? {
            Msg::Want(refs) => {
                if refs.len() > self.p.max_want {
                    return Err(Fault::TooMany);
                }
                self.serve(from, &refs, store, now);
                Ok(())
            }
            Msg::Have { r, bytes } => {
                if !self.wanted.get(&r.hash).is_some_and(|w| w.r == r) {
                    if store.get(&r).is_some() || self.later.iter().any(|(_, l, _, _)| *l == r) {
                        self.stats.duplicates += 1;
                        return Ok(());
                    }
                    return Err(Fault::Unasked);
                }
                if self.tick_checked > 0 && self.tick_checked + r.len > self.p.tick_bytes {
                    if self.later.iter().any(|(_, l, _, _)| *l == r) {
                        self.stats.duplicates += 1;
                        return Ok(());
                    }
                    if !self.later.is_empty() && self.later_bytes + r.len > 2 * self.p.tick_bytes {
                        self.stats.over += 1;
                        return Ok(());
                    }
                    self.stats.deferred += 1;
                    self.later_bytes += r.len;
                    self.later.push_back((from, r, bytes, store.clone()));
                    return Ok(());
                }
                self.take_have(from, r, &bytes, store)
            }
            Msg::Lack { busy, refs } => {
                for r in refs {
                    let Some(w) = self.wanted.get_mut(&r.hash).filter(|w| w.r == r) else { continue };
                    if !w.asked.is_some_and(|(p, _)| p == from) {
                        continue; // a late answer to an ask that already ran out
                    }
                    w.asked = None;
                    // Busy: it holds the blob, so it may be asked again once the wait is over.
                    if busy {
                        w.not_before = now.plus(self.p.busy_retry);
                    } else {
                        w.lacked.insert(from, now.plus(self.p.retry));
                    }
                    self.unask(from, r.len);
                }
                self.dirty = true;
                Ok(())
            }
        }
    }

    /// A `Have` for a wanted blob, within this tick's budget: checked, and stored if right.
    fn take_have(&mut self, from: PeerId, r: BlobRef, bytes: &[u8], store: &BlobStore) -> Result<(), Fault> {
        let Some(w) = self.wanted.get_mut(&r.hash).filter(|w| w.r == r) else {
            self.stats.duplicates += 1; // fetched from another member while this one waited
            return Ok(());
        };
        self.tick_checked += r.len;
        if !store.put_checked(&r, bytes) {
            w.lacked.insert(from, NOT_THIS_ROUND);
            if w.asked.is_some_and(|(p, _)| p == from) {
                w.asked = None;
                self.unask(from, r.len);
            }
            self.dirty = true;
            return Err(Fault::WrongBytes);
        }
        self.unwant(&r.hash, true);
        self.stats.fetched += 1;
        self.stats.fetched_bytes += r.len;
        self.arrived.push(r);
        self.open_file(&r.hash, store);
        Ok(())
    }

    fn unask(&mut self, peer: PeerId, len: u64) {
        if let Some(a) = self.asked.get_mut(&peer) {
            a.blobs = a.blobs.saturating_sub(1);
            a.bytes = a.bytes.saturating_sub(len);
        }
    }

    /// Answers a `Want`: the bytes of each blob this world named and the store holds, while the asker's budget, all
    /// askers' and this tick's last; "busy" for the rest of those; "lack" for the others.
    fn serve(&mut self, to: PeerId, refs: &[BlobRef], store: &BlobStore, now: HostTime) {
        // Asking now: this member, and each whose last `Want` is at most two busy waits old.
        let since = now.0.saturating_sub(2 * self.p.busy_retry.as_nanos() as i64);
        let asking = 1 + self.buckets.iter().filter(|(k, b)| **k != to && b.at.0 >= since).count() as u64;
        let b = self.buckets.entry(to).or_insert(Bucket { tokens: self.p.serve_burst as i128, at: now });
        b.refill(self.p.serve_rate.min(self.p.serve_total_rate / asking), self.p.serve_burst, now);
        let all = self.total.get_or_insert(Bucket { tokens: self.p.serve_total_burst as i128, at: now });
        all.refill(self.p.serve_total_rate, self.p.serve_total_burst, now);
        let (mut lack, mut busy) = (Vec::new(), Vec::new());
        for r in refs {
            let held = self.known.contains(&r.hash).then(|| store.get(r)).flatten();
            let tick = self.tick_served == 0 || self.tick_served + r.len <= self.p.tick_bytes;
            match held {
                Some(bytes) if b.tokens > 0 && all.tokens > 0 && tick => {
                    b.tokens -= r.len as i128;
                    all.tokens -= r.len as i128;
                    self.tick_served += r.len;
                    self.stats.served += 1;
                    self.stats.served_bytes += r.len;
                    self.out.push((to, wire::encode_have(r, &bytes)));
                }
                Some(_) => busy.push(*r),
                None => lack.push(*r),
            }
        }
        self.stats.lacked += lack.len() as u64;
        self.stats.busy += busy.len() as u64;
        if !busy.is_empty() {
            self.out.push((to, Msg::Lack { busy: true, refs: busy }.encode()));
        }
        if !lack.is_empty() {
            self.out.push((to, Msg::Lack { busy: false, refs: lack }.encode()));
        }
    }

    /// The Bulk messages to send now: answers to what arrived, and asks for what is wanted. A new tick's budget
    /// starts here, and the `Have`s held from the last one are checked first.
    pub fn poll(&mut self, now: HostTime) -> Vec<(PeerId, Bytes)> {
        self.tick_served = 0;
        self.tick_checked = 0;
        while let Some((_, r, _, _)) = self.later.front() {
            if self.tick_checked > 0 && self.tick_checked + r.len > self.p.tick_bytes {
                break;
            }
            let (from, r, bytes, store) = self.later.pop_front().expect("present");
            self.later_bytes -= r.len;
            if self.take_have(from, r, &bytes, &store).is_err() {
                self.stats.faults += 1;
            }
        }
        if self.dirty || self.next_due.is_some_and(|d| d <= now) {
            self.dirty = false;
            self.ask(now);
        }
        std::mem::take(&mut self.out)
    }

    fn ask(&mut self, now: HostTime) {
        let mut next: Option<HostTime> = None;
        let mut soon = |t: HostTime| next = Some(next.map_or(t, |n| n.min(t)));
        let mut batches: BTreeMap<PeerId, Vec<BlobRef>> = BTreeMap::new();
        let (p, up) = (&self.p, &self.up);
        // From this machine's own place in the hashes up, then around.
        let ranges = [(Bound::Included(self.start), Bound::Unbounded), (Bound::Unbounded, Bound::Excluded(self.start))];
        for range in ranges {
            for w in self.wanted.range_mut::<[u8; 32], _>(range).map(|(_, w)| w).filter(|w| !w.parked) {
                if let Some((peer, due)) = w.asked {
                    if due > now {
                        soon(due);
                        continue;
                    }
                    self.stats.timeouts += 1;
                    w.asked = None;
                    w.lacked.insert(peer, NOT_THIS_ROUND);
                    if let Some(a) = self.asked.get_mut(&peer) {
                        a.blobs = a.blobs.saturating_sub(1);
                        a.bytes = a.bytes.saturating_sub(w.r.len);
                    }
                }
                if w.not_before > now {
                    soon(w.not_before);
                    continue;
                }
                if up.is_empty() {
                    continue; // link_up marks dirty
                }
                if up.iter().all(|m| w.lacked.contains_key(m)) {
                    // A full round: the world may no longer name it (a recheck retires it), or nobody has it yet.
                    w.lacked.clear();
                    w.rounds += 1;
                    self.recheck = true;
                    if w.rounds >= p.park_rounds {
                        w.parked = true;
                        self.stats.parked += 1;
                        continue;
                    }
                    w.not_before = now.plus(p.retry);
                    soon(w.not_before);
                    continue;
                }
                let room = |m: &PeerId| {
                    let a = self.asked.get(m).copied().unwrap_or_default();
                    a.blobs < p.ask_blobs_per_peer && (a.blobs == 0 || a.bytes + w.r.len <= p.ask_bytes_per_peer)
                };
                // The author first, then those not asked this round, then those whose lack is `retry` old: while the
                // author is full, they may have it by now, from it or from each other.
                let least = |again: bool| {
                    up.iter()
                        .filter(|m| w.lacked.get(*m).map_or(!again, |t| again && *t <= now))
                        .filter(|m| room(m))
                        .min_by_key(|m| self.asked.get(*m).map_or(0, |a| a.blobs))
                        .copied()
                };
                let hint = w.first.map(|f| f.who).filter(|h| up.contains(h) && !w.lacked.contains_key(h) && room(h));
                let Some(m) = hint.or_else(|| least(false)).or_else(|| least(true)) else {
                    // Every member it may ask is full: an answer marks dirty. The others, once their lack is old enough.
                    if let Some(t) =
                        w.lacked.iter().filter(|(m, t)| up.contains(*m) && **t > now).map(|(_, t)| *t).min()
                        && t < NOT_THIS_ROUND
                    {
                        soon(t);
                    }
                    continue;
                };
                // Its due time is set below, once all that this member is asked for now is known.
                w.asked = Some((m, now));
                w.latest = now.plus(p.ask_max.saturating_mul(2));
                let a = self.asked.entry(m).or_default();
                a.blobs += 1;
                a.bytes += w.r.len;
                batches.entry(m).or_default().push(w.r);
            }
        }
        // The members asked now: every ask unanswered there is due once all of them could have arrived.
        for w in self.wanted.values_mut() {
            let Some((m, due)) = &mut w.asked else { continue };
            if batches.contains_key(m) {
                let queued = self.asked.get(m).map_or(0, |a| a.bytes);
                let wait = p.ask_base + Duration::from_secs_f64(queued as f64 / p.ask_rate.max(1) as f64);
                *due = (*due).max(now.plus(wait.min(p.ask_max))).min(w.latest);
            }
            soon(*due);
        }
        self.next_due = next;
        for (m, refs) in batches {
            for chunk in refs.chunks(self.p.max_want) {
                self.out.push((m, Msg::Want(chunk.to_vec()).encode()));
            }
        }
    }

    /// The blobs that arrived since the last call, in arrival order: pe-app tells pe-render and the hold.
    pub fn take_arrived(&mut self) -> Vec<BlobRef> {
        std::mem::take(&mut self.arrived)
    }

    pub fn stats(&self) -> Stats {
        self.stats
    }
}
