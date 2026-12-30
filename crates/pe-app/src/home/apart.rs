//! (Regions, step 4; `102-no-wait-without-a-limit.md`, 5) What a player's own version is merged from later, in a file beside it: everything that a return is worked out from today, which until now was
//! in memory alone and gone with the game.
//!
//! - **All of it by replay** (the user, 2026-11-28): the last state that both sides had, whole, and every action since as it was signed. What this side came to is worked out from those once more
//!   (@diverge-eng), and so the merge comes to what the return would have come to.
//! - **Which places this side began without their real state** goes along, for that can't be worked out. The rest of what a return is told ([`pe_seams::noted::Noted`]) can, and to put that together took longer than a frame.
//! - **Late actions are in it too:** those that are here and that this player's world didn't hold yet. [`Holds`] says which, and that and the notes are signed as in a return
//!   ([`pe_diverge::apart::signed_bytes`]).
//! - **What was counted** is said twice, as of the common state and as of the version ([`Holds`]): some of the actions that are here never had an effect, and a replay must leave out the same ones.
//! - **The exact build is named,** and the session's record goes along ([`crate::genesis::Genesis`]): only the same stepping comes to the same world, and whoever merges it later brings that along. A
//!   script's module is here as it was built, since a later game may build the same source otherwise: each that the common state or an action since then names, of both sides, if this machine ever had it. Those that
//!   it never had are named, with what they were built with ([`Unbuilt`]): then the others' file is needed as well, and nobody takes another one for them.
//! - **Packed** ([`super::packed`]): one signature a second stands for all that somebody did in it.
//! - **In parts, each with its length,** and some kinds of them many times. A game that doesn't know one passes over it. What an older game can't do without has another [`FORMAT`].
//!
//! **Files** that the version uses are in the version itself. Those that only an action or the last common state names, as of something that was deleted since, are here. A script's source is one of them;
//! what it is built with is named in the action or the state that has it.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bytes::Bytes;
use pe_diverge::apart::signed_bytes;
use pe_diverge::{ApartAsk, ApartOf};
use pe_seams::agree::ChainHead;
use pe_seams::holding::{HeldRun, Holds, HoldsBack};
use pe_seams::returning::{Common, OldIs, OldPlace};
use pe_seams::{
    Agreement, CellKey, ChainId, Entry, EntryRef, Frame, Hash, LineId, MemberKey, Replica, Signature, SignedEntry,
};
use pe_world::WorldSnapshot;

use super::kept::{Newest, OnDisk};
use super::packed::Run;

/// The file's name, in the folder of the version.
pub const FILE: &str = "apart.bin";
const MAGIC: [u8; 4] = *b"PEAP";
/// Another one only if whoever knows this one alone would merge it wrongly.
const FORMAT: u32 = 1;

const ABOUT: u8 = 1;
const HOLDS: u8 = 2;
const NOTED: u8 = 3;
pub(super) const BASE: u8 = 4;
pub(super) const ACTS: u8 = 5;
pub(super) const FILE_BYTES: u8 = 6;
const LACKS: u8 = 7;
const MISSING: u8 = 8;
pub(super) const BEGAN: u8 = 9;
pub(super) const MODULE: u8 = 10;
/// How many parts the log beside it has ([`super::kept`]).
const PARTS: u8 = 11;
const SHARED: u8 = 12;
pub(super) const OLD: u8 = 13;
const BEFORE: u8 = 14;
pub(super) const REAL: u8 = 15;
const COMING: u8 = 16;
const SAID: u8 = 17;
/// The only part of its file: there is nothing to merge it from ([`Own::came_after`]).
const CAME_AFTER: u8 = 18;
const UNBUILT: u8 = 19;

/// How many frames are gone through in a tick, and how many held back actions of each chain: this side's come one frame after the other, and somebody's who comes back all at once. An
/// older frame is read from the disk, which takes about a tenth of a millisecond, and with an older start all of them are gone through again.
const FRAMES: u64 = 20;
const HELD: usize = 128;
/// How far behind the present that stays, in seconds: what comes over the net a moment late is in effect at once, whoever it is of, and nothing says up to where all of it is here.
const BEHIND_S: u64 = 10;
/// How much is put together before the next piece begins.
const PIECE: usize = 1 << 20;
/// How long somebody is apart before what is done is kept on the disk ([`super::kept`]), in seconds. It begins with the whole common state, packed, which takes seconds on a thread: a line that is gone for a moment
/// isn't worth that. Nothing goes there before it is so old anyway ([`BEHIND_S`]).
pub const KEPT_AFTER_S: u64 = 10;
/// The newest seconds are gone through in about one second and written anew one second later.
const NEWEST_IN_S: u64 = 1;
/// What is no older than this is taken at once at the end of that, in seconds: something comes late in nearly every tick.
const AT_ONCE_S: u64 = 2;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Apart {
    /// Which game wrote it, and exactly which build ([`crate::net::build_id`]).
    pub game: String,
    pub build: Vec<u8>,
    /// The session's record, as [`crate::genesis::Genesis::encode`] has it. Empty in a world without one.
    pub record: Vec<u8>,
    pub line: LineId,
    /// Whose version it is, and who signed.
    pub who: MemberKey,
    /// Everybody on this side, by key, this player among them.
    pub side: Vec<MemberKey>,
    /// The first frame that the two sides don't share, and the one that the version is of.
    pub parted: Frame,
    pub to: Frame,
    /// How many steps a second.
    pub hz: u32,
    pub holds: Holds,
    /// What this world held as of [`Self::base`]: which actions from before that had an effect, and which came too late or were held back.
    pub began: Holds,
    /// The places that this side began without their real state from [`Self::base`]'s frame on, as `pe_seams::noted::Noted` with nothing else in it.
    pub noted: Vec<u8>,
    /// Over [`Self::holds`] and that, as [`signed_bytes`] has it for notes up to [`Self::to`].
    pub sig: Signature,
    /// The last state that both had ([`Common`]), of the start of that frame: what every part has, with its length, and all things with their physics.
    pub base: (Frame, Vec<u8>),
    /// The places in it that may have been otherwise at that frame: whoever steps from it would go wrong there. All others are right.
    pub old: Vec<OldPlace>,
    /// Whose chains may lack something from before [`Self::base`] that is needed for those of them that stood still ([`OldIs::Stood`]).
    pub before: Vec<super::far::Key>,
    /// How some of those places really were, from somebody who was there ([`super::real`]). Of the others nobody had it, and they keep their mark.
    pub real: Vec<Real>,
    /// The places that were on their way to this player as of [`Self::to`]: the version has nothing in them, which doesn't say that nothing was there. A replay has it.
    pub coming: Vec<CellKey>,
    /// By that and the numbers of the actions it can be told which may be missing ([`Self::not_there`]).
    pub said: super::far::Said,
    /// All actions from that frame on, those that are here and held back too. In no order that counts, and one may be in it twice.
    pub runs: Vec<Run>,
    /// The scripts' modules as they were built, by their hash ([`Replica::module`]).
    pub modules: Vec<(Hash, Bytes)>,
    /// Those that this machine never had. Their sources are here. Some may never have run, for want of votes.
    pub unbuilt: Vec<Unbuilt>,
    /// The contents of the files that the version itself doesn't use.
    pub files: Vec<Arc<[u8]>>,
    /// The hashes of those that weren't here.
    pub lacks: Vec<[u8; 32]>,
    /// From this frame on some actions may be missing, since they weren't kept any more as they were gathered. `None`: it has all of them.
    pub missing_from: Option<Frame>,
    /// Of a log ([`super::kept`]): whose it is besides. `None` in the file beside a version.
    pub shared: Option<Shared>,
}

/// A module that a commit names and that isn't here: whichever has this hash is the right one, wherever it comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unbuilt {
    pub module: Hash,
    /// What it was built with, as the commit says ([`pe_world::script::ModuleRow`]).
    pub toolchain: Hash,
    pub sdk: Hash,
}

pub(super) fn unbuilt_bytes(all: &[Unbuilt]) -> Vec<u8> {
    all.iter().flat_map(|u| [u.module.0, u.toolchain.0, u.sdk.0]).flatten().collect()
}

/// Places as they were at the start of a frame, from somebody who had them for certain.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Real {
    /// Each with whether all that is smaller in it is there too, and with the hash of what lies in it ([`Says::Here`](pe_seams::presence::walking::Says::Here)).
    pub cells: Vec<(CellKey, bool, Hash)>,
    /// That of the base, or a later one.
    pub at: Frame,
    pub from: MemberKey,
    /// Over what comes along and lies in none of them ([`pe_seams::presence::walking::Gave::rest`]).
    pub rest: Hash,
    /// What they gave ([`pe_seams::presence::walking::Gave::bytes`]).
    pub bytes: Vec<u8>,
}

pub(super) fn real_bytes(r: &Real) -> Vec<u8> {
    let mut b = Vec::with_capacity(r.bytes.len() + 128 + 85 * r.cells.len());
    put_list(&mut b, &r.cells, |b, (cell, within, hash)| {
        put_cell(b, cell);
        b.push(u8::from(*within));
        b.extend(hash.0);
    });
    b.extend(r.at.0.to_le_bytes());
    b.extend(r.from.0);
    b.extend(r.rest.0);
    b.extend(&r.bytes);
    b
}

/// What a log says of the others: whoever it is kept for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Shared {
    /// Whether whoever writes it is an admin. Others keep it only while they are in the domain, or if it is their own work and no admin has it.
    pub admin: bool,
    /// Whether an admin besides them is on their side, who keeps the same.
    pub with_admin: bool,
    /// Whether that time apart is over for whoever writes it, so that this is the side of the world that went on without somebody.
    pub over: bool,
    /// Whoever was apart and hasn't come back with what they did.
    pub out: Vec<MemberKey>,
}

/// Whole pieces of it, packed. Somebody may be away for hours, and unpacked that is a hundred megabytes an hour and more: so they go to the disk ([`super::kept`]), or stay in memory, as they came, where
/// no folder was named for that. A copy has those that were there as it was made.
#[derive(Clone, Default)]
struct Pieces {
    /// The number of each on the disk.
    of: Vec<u64>,
    bytes: u64,
    on_disk: Option<Arc<OnDisk>>,
    here: Vec<Arc<Vec<u8>>>,
    /// There is no folder for them, and it isn't tried again.
    none: bool,
    /// The data folder. Without one they stay in memory.
    data: Option<PathBuf>,
}

impl Pieces {
    /// The folder that they are in, if there is one. The first who needs it makes it.
    fn disk(&mut self) -> Option<&Arc<OnDisk>> {
        if self.on_disk.is_none() && self.of.is_empty() && !self.none {
            let made = self.data.as_ref().map(|data| super::kept::folder(data).and_then(OnDisk::new));
            self.on_disk = match made {
                Some(Ok(d)) => Some(Arc::new(d)),
                Some(Err(e)) => {
                    crate::err!(
                        "regions: what is done since the parting stays in memory, since its file can't be made: {e}"
                    );
                    None
                }
                None => None,
            };
            self.none = self.on_disk.is_none();
        }
        self.on_disk.as_ref()
    }

    fn push(&mut self, piece: Vec<u8>, now: Option<Arc<WorldSnapshot>>) {
        self.bytes += piece.len() as u64;
        let n = match self.disk() {
            Some(d) => d.put(piece, now),
            None => {
                self.here.push(Arc::new(piece));
                0
            }
        };
        self.of.push(n);
    }

    /// Each in turn, packed. Not in the tick.
    fn each(&self) -> impl Iterator<Item = io::Result<Vec<u8>>> {
        self.of.iter().enumerate().map(move |(i, n)| match &self.on_disk {
            Some(d) => d.get(*n),
            None => Ok(super::packed::pack(&self.here[i])),
        })
    }
}

/// What has an effect in that frame, from memory or the disk. Whether it is kept still.
pub fn at_frame(agree: &mut dyn Agreement, f: Frame, put: &mut dyn FnMut(&SignedEntry)) -> bool {
    if let Some(all) = agree.entries_at(f) {
        all.iter().for_each(put);
        return true;
    }
    let of = agree.holds_back().and_then(|log| log.both_sides(f, f.next(), &[]));
    of.iter().flat_map(|of| of.values().flatten()).for_each(put);
    of.is_some()
}

/// All actions since the last common state. They are gathered while somebody is apart, some in each tick: ten minutes of four players are a hundred thousand and more, and
/// what is older than some seconds lies on the disk.
#[derive(Clone, Default)]
pub struct Gathered {
    /// The next frame to go through.
    next: Option<Frame>,
    /// Of what is held back, by whose it is.
    held: BTreeMap<MemberKey, OfHeld>,
    /// The first frame that wasn't kept any more.
    missing_from: Option<Frame>,
    whole: Pieces,
    last: Vec<u8>,
    n: u64,
    /// The longest that a tick's part of it took, and how long each step of that one did.
    slowest: (std::time::Duration, Vec<(&'static str, std::time::Duration)>),
    /// The domain as it is now, for the files that a piece names.
    now: Option<Arc<WorldSnapshot>>,
    keeps: Keeps,
    /// What an admin's log lacks of what was done far away.
    far: super::far::Asks,
    /// Which places aren't right in the common state and are still to be had as they really were.
    real: super::real::Asks,
    had: Reals,
}

/// What was looked at of what came as real places: the number of the look, how many places, and what is written of them or why it doesn't fit. A copy of [`Gathered`] has the same: only one of the two goes on.
type Looked = Arc<std::sync::Mutex<Vec<(u64, usize, Result<Vec<u8>, &'static str>)>>>;

/// How some places really were, as they are written: in memory, or on the disk under these numbers once there is a log.
#[derive(Clone, Default)]
struct Reals {
    looked: Looked,
    here: Vec<Arc<Vec<u8>>>,
    of: Vec<u64>,
    /// How many places.
    n: usize,
}

/// Makes what looks at an answer with real places ([`pe_seams::presence::walking::Walks::for_the_disk`]).
pub type Looks<'a> = &'a mut dyn FnMut(&super::real::Came) -> Option<pe_seams::presence::walking::ForTheDisk>;

/// What a crash would cost is written again and again ([`super::kept`]).
#[derive(Clone, Default)]
struct Keeps {
    /// What a replay starts from is there.
    begun: bool,
    /// Its thread has these, and writes those that something names.
    modules: BTreeSet<Hash>,
    /// The next frame to go through for that, if it is under way, and what came so far.
    next: Option<Frame>,
    acts: Vec<u8>,
    /// When it was done last.
    last: Frame,
}

/// How long each step of a tick's part takes.
struct Steps {
    began: std::time::Instant,
    last: std::time::Instant,
    all: Vec<(&'static str, std::time::Duration)>,
}

impl Steps {
    fn new() -> Steps {
        let now = std::time::Instant::now();
        Steps { began: now, last: now, all: Vec::new() }
    }

    fn done(&mut self, what: &'static str) {
        let now = std::time::Instant::now();
        self.all.push((what, now - self.last));
        self.last = now;
    }

    fn into(self, slowest: &mut (std::time::Duration, Vec<(&'static str, std::time::Duration)>)) {
        let took = self.last - self.began;
        if took > slowest.0 {
            *slowest = (took, self.all);
        }
    }
}

/// Whose log it is and what it is of: the line, this player, and how many steps a second.
pub type Of = (LineId, MemberKey, u32);

/// What is gathered of somebody's actions that are held back.
#[derive(Clone, Default)]
struct OfHeld {
    /// The last place of each chain.
    last: BTreeMap<ChainId, u64>,
    n: u64,
    /// It was gone through from the beginning with so many held, and not all of them could be had.
    again: Option<u64>,
}

impl Gathered {
    /// Nothing yet. `data`: the data folder, for what goes to the disk.
    pub fn new(data: Option<PathBuf>) -> Gathered {
        Gathered { whole: Pieces { data, ..Pieces::default() }, ..Gathered::default() }
    }

    fn put(&mut self, e: &SignedEntry) {
        super::packed::put(&mut self.last, e);
        self.far.has(&e.entry);
        self.n += 1;
        if self.last.len() >= PIECE {
            self.whole.push(std::mem::take(&mut self.last), self.now.clone());
        }
    }

    /// What has an effect here up to `to`, not with it.
    fn effects(&mut self, from: Frame, to: Frame, agree: &mut dyn Agreement) {
        let kept = agree.kept_from();
        self.effects_of(from, to, kept, &mut |f, put| at_frame(agree, f, put));
    }

    /// The same of what `each` puts for a frame, or says that it isn't kept any more. From `kept` on all are.
    #[allow(clippy::type_complexity, reason = "it is only written here")]
    fn effects_of(
        &mut self,
        from: Frame,
        to: Frame,
        kept: Frame,
        each: &mut dyn FnMut(Frame, &mut dyn FnMut(&SignedEntry)) -> bool,
    ) {
        // Whatever changes before the common state is in that, or never gets into it: here it would count twice.
        let begins = self.next.unwrap_or(from).max(from);
        let mut f = begins;
        while f < to {
            if each(f, &mut |e| self.put(e)) {
                f = f.next();
            } else {
                // Not once more in each tick: it won't come back. What there still is goes on being gathered.
                self.missing_from = Some(self.missing_from.map_or(f, |m| m.min(f)));
                f = kept.max(f.next());
            }
        }
        self.next = Some(f.min(to).max(begins));
    }

    /// What is held back, `most` of each chain at most. One can still be filled in further back than what was gathered: then there are more than that, and it's gone through from the beginning. Whether all
    /// of it is gathered now.
    fn held(&mut self, most: usize, log: &dyn HoldsBack) -> bool {
        let mut whole = true;
        for h in log.held_back() {
            // With fewer than were gathered, some went in: one more that is filled in wouldn't show by their number.
            let mut of = self.held.remove(&h.who).filter(|of| h.count >= of.n).unwrap_or_default();
            let mut is_through = true;
            for (chain, _) in log.chains_of(&h.who) {
                let all = log.held_after(&h.who, &chain, of.last.get(&chain).copied(), most);
                is_through &= all.len() < most;
                for e in all {
                    of.last.insert(chain, e.entry.seq);
                    of.n += 1;
                    self.put(&e);
                }
            }
            if is_through && h.count > of.n && of.again != Some(h.count) {
                of = OfHeld { again: Some(h.count), ..OfHeld::default() };
                is_through = false;
            }
            whole &= is_through;
            self.held.insert(h.who, of);
        }
        whole
    }

    /// One tick's part of it.
    pub fn tick(&mut self, common: &Common, present: Frame, hz: u32, agree: &mut dyn Agreement) {
        let next = self.next.unwrap_or(common.at);
        let to = present.0.saturating_sub(BEHIND_S * u64::from(hz)).min(next.0.saturating_add(FRAMES));
        let mut steps = Steps::new();
        self.effects(common.at, Frame(to), agree);
        steps.done("in effect");
        if let Some(log) = agree.holds_back() {
            self.held(HELD, &*log);
        }
        steps.done("held back");
        steps.into(&mut self.slowest);
    }

    /// One tick's part of keeping it on the disk, once this has lasted for [`KEPT_AFTER_S`].
    pub fn keep(
        &mut self,
        of: Of,
        (common, began_with, record): (&Common, &Holds, &[u8]),
        shared: &Shared,
        replica: &mut dyn Replica,
        agree: &mut dyn Agreement,
    ) {
        let (hz, present) = (u64::from(of.2), replica.frame());
        if !shared.over && present.0.saturating_sub(common.at.0) < KEPT_AFTER_S * hz {
            return;
        }
        let Some(disk) = self.whole.disk().map(Arc::clone) else { return };
        let mut steps = Steps::new();
        self.now = crate::api::snapshot_of(&*replica);
        steps.done("the world");
        if !std::mem::replace(&mut self.keeps.begun, true) {
            disk.head(common, began_with);
            self.stores_real();
            steps.done("the start");
        }
        if self.keeps.next.is_none() && present.0 < self.keeps.last.0.saturating_add(NEWEST_IN_S * hz) {
            return;
        }
        let through = self.goes_through(common.at, present, hz, &mut |f, put| {
            agree.entries_at(f).unwrap_or_default().iter().for_each(put);
        });
        steps.done("the newest");
        if let Some(mut acts) = through {
            self.keeps.last = present;
            for (h, m) in replica.modules() {
                if self.keeps.modules.insert(h) {
                    disk.module(h, m);
                }
            }
            steps.done("modules");
            let about = says(of, common, began_with, record, replica, agree);
            steps.done("what it says of itself");
            if let (Some(about), Some(world)) = (about, self.now.clone()) {
                acts.extend(&self.last);
                let before = self.far.lacks_before((common.at, common.old_from), began_with);
                if let Some(log) = agree.holds_back() {
                    self.far.hears(log.said_ends());
                }
                let (missing_from, said) = (self.missing_from, self.far.said());
                let about = Apart { missing_from, before, said, shared: Some(shared.clone()), ..about };
                disk.newest(Newest { about, acts, world });
            }
            steps.done("handing it over");
        }
        steps.into(&mut self.slowest);
    }

    /// Goes on through what isn't gathered yet, up to `present` and with it. All of that, if it got there.
    #[allow(clippy::type_complexity, reason = "it is only written here")]
    fn goes_through(
        &mut self,
        from: Frame,
        present: Frame,
        hz: u64,
        each: &mut dyn FnMut(Frame, &mut dyn FnMut(&SignedEntry)),
    ) -> Option<Vec<u8>> {
        let gathered = self.next.unwrap_or(from).max(from);
        let k = &mut self.keeps;
        let begins = k.next.unwrap_or(gathered).max(from);
        // Ten seconds in one, and what came late in between is gone through again.
        let end = present.next();
        let is_there = end.0.saturating_sub(begins.0) <= AT_ONCE_S * hz;
        let to = if is_there { end } else { Frame(begins.0 + (BEHIND_S / NEWEST_IN_S).max(1)) };
        let mut f = begins;
        while f < to {
            each(f, &mut |e| super::packed::put(&mut k.acts, e));
            f = f.next();
        }
        k.next = (!is_there).then_some(f);
        is_there.then(|| std::mem::take(&mut k.acts))
    }

    /// What is to be asked for now of what was done far away from this player, and of whom ([`super::far`]). Only once there is a log on the disk for it.
    pub fn fetches(
        &mut self,
        (_, me, hz): Of,
        (common, began_with): (&Common, &Holds),
        linked: &[MemberKey],
        ends: &mut dyn FnMut() -> Vec<super::far::End>,
        present: Frame,
    ) -> Vec<(MemberKey, super::far::Ask)> {
        if !self.keeps.begun || self.whole.on_disk.is_none() {
            return Vec::new();
        }
        self.far.begin((common.at, common.old_from), began_with);
        for (n, bytes) in self.far.came() {
            self.whole.of.push(n);
            self.whole.bytes += bytes;
        }
        self.far.next(me, linked, ends, present, u64::from(hz))
    }

    /// An answer to that, or the last of what somebody did who leaves.
    pub fn far_came(&mut self, from: MemberKey, answer: super::far::Answer, by: (LineId, Arc<dyn pe_seams::Verifier>)) {
        if let (true, Some(disk)) = (self.keeps.begun, &self.whole.on_disk)
            && let Some(what) = self.far.takes(from, answer, by)
        {
            disk.far(what, self.now.clone());
        }
    }

    /// Which places are to be asked for now, since they aren't right in the common state ([`super::real`]). `near`: whether somebody is in one.
    pub fn wants_real(
        &mut self,
        common: &Common,
        linked: &[MemberKey],
        near: super::real::Near<'_>,
        now: (Frame, u64),
    ) -> Vec<super::real::Ask> {
        self.real.begin(common.at, &common.old, now.0, now.1);
        self.real_checked();
        self.real.next((common.at, &common.old), linked, near, now)
    }

    /// An answer to that. Whether it was asked for here. `look`: what looks at it, on whatever thread; `None` if it can't be looked at now.
    pub fn real_came(&mut self, came: &super::real::Came, look: Looks<'_>, now: (Frame, u64)) -> bool {
        let Some(super::real::Took { look: nr, cells }) = self.real.takes(came, now) else { return false };
        if cells.is_empty() {
            return true;
        }
        let Some(look) = look(came) else {
            self.real.checked(nr, false);
            return true;
        };
        let (n, to) = (cells.len(), Arc::clone(&self.had.looked));
        let real = Real { cells, at: came.at, from: came.from, rest: came.rest, bytes: came.bytes.to_vec() };
        let run = move || {
            let looked = look().map(|_| real_bytes(&real));
            to.lock().unwrap_or_else(|e| e.into_inner()).push((nr, n, looked));
        };
        if cfg!(test) {
            // On scripted time nobody waits for a thread.
            run();
        } else if let Err(e) = std::thread::Builder::new().name("real-places".into()).spawn(run) {
            crate::err!("regions: how some places really were can't be looked at: {e}");
            self.real.checked(nr, false);
        }
        true
    }

    /// Of what was looked at meanwhile only what fits is kept, and only for the state that it was asked for (@chunks-reviewer).
    fn real_checked(&mut self) {
        let all = std::mem::take(&mut *self.had.looked.lock().unwrap_or_else(|e| e.into_inner()));
        for (nr, n, looked) in all {
            if !self.real.checked(nr, looked.is_ok()) {
                continue;
            }
            match looked {
                Ok(real) => {
                    self.had.n += n;
                    self.had.here.push(Arc::new(real));
                }
                Err(why) => crate::err!(
                    "regions: what somebody sent of how {n} places really were isn't what they say it is, so somebody else is asked: {why}"
                ),
            }
        }
        self.stores_real();
    }

    /// Those in memory go to the disk once there is a log.
    fn stores_real(&mut self) {
        if let (true, Some(disk)) = (self.keeps.begun, &self.whole.on_disk) {
            let all = std::mem::take(&mut self.had.here);
            self.had.of.extend(all.into_iter().map(|r| disk.real(Arc::unwrap_or_clone(r))));
        }
    }

    /// Each answer with some in turn. Not in the tick.
    fn each_real(&self) -> impl Iterator<Item = io::Result<Vec<u8>>> {
        let on_disk = self.had.of.iter().filter_map(|n| Some(self.whole.on_disk.as_ref()?.get(*n)));
        on_disk.chain(self.had.here.iter().map(|r| Ok(r.to_vec())))
    }

    /// Whether it lasted for so long that it is on the disk.
    pub fn is_kept(&self) -> bool {
        self.keeps.begun
    }

    /// Whether some of it waits in memory, since the drive is full or doesn't work.
    pub fn waits_for_room(&self) -> bool {
        self.whole.on_disk.as_ref().is_some_and(|d| d.waits())
    }

    /// The state that it starts from turned out to be another one than what this world comes from, and there is no older one: nothing can be put together with it.
    pub fn starts_wrong(&mut self, at: Frame) {
        self.missing_from = Some(at);
    }

    #[cfg(test)]
    pub fn missing_from(&self) -> Option<Frame> {
        self.missing_from
    }

    /// Nobody needs it any more: what is on the disk of it goes.
    pub fn is_over(&mut self) {
        if let Some(d) = &self.whole.on_disk {
            d.is_over();
        }
        *self = Gathered::new(self.whole.data.take());
    }

    /// All of it up to `to`, not with it, as a copy. The next tick goes on from where nothing comes late any more.
    fn until(&mut self, common: &Common, to: Frame, hz: u32, agree: &mut dyn Agreement) -> Gathered {
        self.effects(common.at, to, agree);
        self.all_held(agree);
        let all = self.clone();
        self.has_changed(Frame(to.0.saturating_sub(BEHIND_S * u64::from(hz)).max(common.at.0)));
        all
    }

    /// What has an effect at `from` or later is another now.
    pub fn has_changed(&mut self, from: Frame) {
        self.next = self.next.map(|f| f.min(from));
        self.keeps.next = self.keeps.next.map(|f| f.min(from));
    }

    /// The rest of what is held back. It is gone through twice at most: from the beginning only once for as many as there are.
    pub fn all_held(&mut self, agree: &mut dyn Agreement) {
        let Some(log) = agree.holds_back() else { return };
        while !self.held(usize::MAX, &*log) {}
    }

    /// What was held back is about to go in, all of which was gathered: whatever is held back from now on is gone through from the beginning.
    pub fn takes_in(&mut self) {
        self.held.clear();
    }

    /// For the log.
    pub fn told(&self) -> String {
        let bytes = self.last.len() as u64 + self.whole.bytes;
        let ms = |d: std::time::Duration| d.as_secs_f64() * 1e3;
        let steps: Vec<_> = self.slowest.1.iter().map(|(what, d)| format!("{what} {:.1}", ms(*d))).collect();
        format!(
            "{} actions in {bytes} bytes, before they are packed, were gathered before, at most {:.1} ms in a tick: {}; {} places are there as they really were, and {} more are lacking",
            self.n,
            ms(self.slowest.0),
            steps.join(", "),
            self.had.n,
            self.real.lacks()
        )
    }
}

/// What of that is taken in the tick. The rest takes long, and is done where it is written ([`Parts::whole`]).
pub struct Parts {
    apart: Apart,
    /// All that is held here ([`Replica::modules`]). Which of them something names is only known once the actions are read.
    modules: Vec<(Hash, Bytes)>,
    base: Common,
    acts: Gathered,
}

/// A version of this player's own that may be saved, with what it is merged from later if there is that.
#[derive(Clone)]
pub struct Own {
    pub state: crate::api::ToSave,
    pub parts: Option<Arc<Parts>>,
    /// There was a common state, so there is something to put together later.
    pub merges: bool,
    /// There was none, since they had come in after the others had parted.
    pub came_after: bool,
}

/// What it says of itself as of now, without the actions, the common state and the modules.
fn says(
    (line, me, hz): Of,
    held: &Common,
    began_with: &Holds,
    record: &[u8],
    replica: &mut dyn Replica,
    agree: &mut dyn Agreement,
) -> Option<Apart> {
    let members: BTreeSet<MemberKey> = agree.present_table().members().keys().copied().collect();
    let r = replica.returns()?;
    let (to, parted) = (r.reached(), r.apart().unwrap_or(held.at));
    let log = agree.holds_back()?;
    let held_back = log.held_back();
    let away: BTreeSet<MemberKey> = held_back.iter().filter(|h| h.again.is_some()).map(|h| h.who).collect();
    let side: BTreeSet<MemberKey> = members.difference(&away).copied().chain([me]).collect();
    // With nobody apart any more it names all there is, also what is stamped later than the version.
    let holds = log.holds().filter(|h| h.until.is_some()).unwrap_or_else(|| log.holds_below(to.next()));
    let noted = r.began_without(held.at).to_bytes()?;
    let of = ApartOf { of: me, old: None, from: held.at, ask: ApartAsk::Noted { upto: to } };
    let sig = agree.carries()?.sign_given(&signed_bytes(line, &of, &holds, &noted))?;
    Some(Apart {
        game: env!("CARGO_PKG_VERSION").to_string(),
        build: crate::net::build_id().to_vec(),
        record: record.to_vec(),
        line,
        who: me,
        side: side.into_iter().collect(),
        parted,
        to,
        hz,
        holds,
        began: began_with.clone(),
        noted,
        sig,
        base: (held.at, Vec::new()),
        old: held.old.to_vec(),
        before: Vec::new(),
        real: Vec::new(),
        coming: crate::api::snapshot_of(&*replica).map_or_else(Vec::new, |w| w.here().coming().to_vec()),
        said: Default::default(),
        runs: Vec::new(),
        modules: Vec::new(),
        unbuilt: Vec::new(),
        files: Vec::new(),
        lacks: Vec::new(),
        missing_from: None,
        shared: None,
    })
}

/// What this side has done since `held`, the last state that both had, as of now. `None` if some of it isn't kept any more, or can't be signed.
pub fn parts(
    of: Of,
    (held, began_with, gathered): (&Common, &Holds, &mut Gathered),
    record: &[u8],
    replica: &mut dyn Replica,
    agree: &mut dyn Agreement,
) -> Option<Parts> {
    let began = std::time::Instant::now();
    let mut apart = says(of, held, began_with, record, replica, agree)?;
    let of_holds = began.elapsed();
    let (before, began) = (gathered.n, std::time::Instant::now());
    if let Some(log) = agree.holds_back() {
        gathered.far.hears(log.said_ends());
    }
    let acts = gathered.until(held, apart.to.next(), of.2, agree);
    let ms = |d: std::time::Duration| d.as_secs_f64() * 1e3;
    crate::out!(
        "regions: gathered for this player's version: what their world holds in {:.1} ms, the last {} actions in {:.1} ms",
        ms(of_holds),
        acts.n - before,
        ms(began.elapsed())
    );
    apart.missing_from = acts.missing_from;
    apart.before = acts.far.lacks_before((held.at, held.old_from), began_with);
    apart.said = acts.far.said();
    Some(Parts { apart, modules: replica.modules(), base: held.clone(), acts })
}

impl Parts {
    /// Whether all actions are in it.
    pub fn is_whole(&self) -> bool {
        self.apart.missing_from.is_none()
    }

    /// Writes the file, beside a version of `now`. It has one piece of the actions in memory at a time. An error of kind `Other` says that there is something that can't be put together, any other one is the
    /// disk's.
    pub fn write(&self, path: &Path, now: &WorldSnapshot) -> io::Result<()> {
        let none = |what: &'static str| move || io::Error::other(what);
        let base = (self.base.pack)().ok_or_else(none("the last common state can't be packed"))?;
        let then =
            Arc::clone(&self.base.world).downcast::<WorldSnapshot>().map_err(|_| none("another kind of world")())?;
        let last = || std::iter::once_with(|| Ok(super::packed::pack(&self.acts.last)));
        let mut files = Files::of(&then, now);
        for piece in self.acts.whole.each().chain(last()) {
            let runs = super::packed::read(&piece?).ok_or_else(none("an action that can't be read"))?;
            runs.iter().flat_map(|r| &r.entries).for_each(|e| files.named_by(e));
        }
        let mut file = io::BufWriter::new(std::fs::File::create(path)?);
        let mut out = Sealed::begin(&mut file)?;
        let modules: BTreeMap<Hash, Bytes> = self.modules.iter().cloned().collect();
        let named: Vec<(Hash, Bytes)> =
            files.modules.keys().filter_map(|h| Some((*h, modules.get(h)?.clone()))).collect();
        let unbuilt = files.unbuilt(|h| modules.contains_key(h));
        if !unbuilt.is_empty() {
            crate::out!(
                "regions: {} scripts that something since the parting names were never built here: to merge this version later takes the others' world too",
                unbuilt.len()
            );
        }
        self.apart.but_acts(&base, (&named, &unbuilt), &mut out)?;
        for real in self.acts.each_real() {
            out.part(REAL, &[&real?])?;
        }
        for piece in self.acts.whole.each().chain(last()) {
            out.part(ACTS, &[&piece?])?;
        }
        let lacks = files.each(|bytes| out.part(FILE_BYTES, &[bytes]))?;
        if !lacks.is_empty() {
            crate::err!(
                "regions: {} files that something since the parting names weren't here to be saved",
                lacks.len()
            );
        }
        out.part(LACKS, &[&lacks.concat()])?;
        out.end()?;
        file.into_inner().map_err(io::IntoInnerError::into_error)?.sync_all()
    }
}

/// Writes the parts one after the other, and at the end the hash of all of them.
struct Sealed<'a> {
    to: &'a mut dyn Write,
    hash: blake3::Hasher,
}

impl<'a> Sealed<'a> {
    fn begin(to: &'a mut dyn Write) -> io::Result<Sealed<'a>> {
        let mut out = Sealed { to, hash: blake3::Hasher::new() };
        out.put(&MAGIC)?;
        out.put(&FORMAT.to_le_bytes())?;
        Ok(out)
    }

    fn put(&mut self, b: &[u8]) -> io::Result<()> {
        self.hash.update(b);
        self.to.write_all(b)
    }

    fn part(&mut self, kind: u8, of: &[&[u8]]) -> io::Result<()> {
        self.put(&[kind])?;
        self.put(&of.iter().map(|b| b.len() as u64).sum::<u64>().to_le_bytes())?;
        of.iter().try_for_each(|b| self.put(b))
    }

    fn end(self) -> io::Result<()> {
        self.to.write_all(self.hash.finalize().as_bytes())
    }
}

/// The files that something since the parting names and the version doesn't.
pub(super) struct Files<'a> {
    then: &'a WorldSnapshot,
    now: &'a WorldSnapshot,
    used: BTreeMap<[u8; 32], pe_world::BlobRef>,
    named: BTreeMap<[u8; 32], pe_world::BlobRef>,
    /// The scripts' modules that are named, which are no files, each with what it was built with.
    pub(super) modules: Modules,
}

pub(super) type Modules = BTreeMap<Hash, Unbuilt>;

impl<'a> Files<'a> {
    pub(super) fn of(then: &'a WorldSnapshot, now: &'a WorldSnapshot) -> Files<'a> {
        let mut out = Files { then, now, used: BTreeMap::new(), named: BTreeMap::new(), modules: BTreeMap::new() };
        out.used = out.with_all(pe_blobs::refs::of_snapshot(now));
        out.named = out.with_all(pe_blobs::refs::of_snapshot(then));
        // A script of each player's own never runs in the shared step, so nobody needs its module.
        for w in [then, now] {
            let rows = w.modules().values().filter(|m| !m.local).map(|m| (m.author_module, m.toolchain, m.sdk));
            let pending = w.pending().values().map(|p| (p.author_module, p.toolchain, p.sdk));
            rows.chain(pending).for_each(|m| out.names(m));
        }
        out
    }

    fn names(&mut self, (module, toolchain, sdk): (Hash, Hash, Hash)) {
        self.modules.entry(module).or_insert(Unbuilt { module, toolchain, sdk });
    }

    /// Those that are named and not here.
    pub(super) fn unbuilt(&self, is_here: impl Fn(&Hash) -> bool) -> Vec<Unbuilt> {
        self.modules.values().filter(|u| !is_here(&u.module)).copied().collect()
    }

    /// Goes on with those that were used and named before.
    pub(super) fn going_on(
        then: &'a WorldSnapshot,
        now: &'a WorldSnapshot,
        used: BTreeMap<[u8; 32], pe_world::BlobRef>,
        named: BTreeMap<[u8; 32], pe_world::BlobRef>,
        modules: Modules,
    ) -> Files<'a> {
        Files { then, now, used, named, modules }
    }

    /// Those that are used, those that are named, and the modules that are.
    #[allow(clippy::type_complexity)]
    pub(super) fn done(
        self,
    ) -> (BTreeMap<[u8; 32], pe_world::BlobRef>, BTreeMap<[u8; 32], pe_world::BlobRef>, Modules) {
        (self.used, self.named, self.modules)
    }

    /// Those that are named and not used.
    pub(super) fn are_new(&self) -> impl Iterator<Item = (&[u8; 32], &pe_world::BlobRef)> {
        self.named.iter().filter(move |(h, _)| !self.used.contains_key(*h))
    }

    /// A file's first bytes name the rest of it.
    fn with_all(&self, named: Vec<pe_blobs::refs::Named>) -> BTreeMap<[u8; 32], pe_world::BlobRef> {
        use pe_world::file::{MAX_FILE, Manifest};
        let mut out = BTreeMap::new();
        for n in named.into_iter().filter(|n| !n.r.is_none()) {
            let first = self.now.blob_store().get(&n.r).filter(|_| n.file);
            let of = first.and_then(|b| Manifest::decode(&b, MAX_FILE));
            out.extend(of.iter().flat_map(|m| m.chunks()).map(|c| (c.hash, c)));
            out.insert(n.r.hash, n.r);
        }
        out
    }

    pub(super) fn named_by(&mut self, e: &Entry) {
        use pe_blobs::refs::{Named, of_transaction};
        if e.class != pe_seams::Class::Edit {
            return;
        }
        // Only what it says is looked at.
        let e = SignedEntry { entry: e.clone(), sig: Signature([0; 64]) };
        let Some((tx, _)) = pe_world::branch::decode_edit(&e) else { return };
        for op in &tx.ops {
            if let pe_world::edit::Op::CommitScript { author_module, toolchain, sdk, local: false, .. } = op {
                self.names((*author_module, *toolchain, *sdk));
            }
        }
        // What a component is may be known in only one of the two.
        let mut all = of_transaction(self.then, &tx);
        all.extend(of_transaction(self.now, &tx));
        all.extend(tx.blobs.iter().map(|b| Named { r: *b, file: false }));
        let all = self.with_all(all);
        self.named.extend(all);
    }

    /// The contents of each, and the hashes of those that aren't here.
    fn each(&self, mut to: impl FnMut(&[u8]) -> io::Result<()>) -> io::Result<Vec<[u8; 32]>> {
        let mut lacks = Vec::new();
        for (hash, r) in self.are_new() {
            match self.now.blob_store().get(r) {
                Some(bytes) => to(&bytes)?,
                None => lacks.push(*hash),
            }
        }
        Ok(lacks)
    }
}

/// The file beside a version of somebody who had come in after the others had parted.
pub(super) fn says_came_after() -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut to = Sealed::begin(&mut out)?;
    to.part(CAME_AFTER, &[])?;
    to.end()?;
    Ok(out)
}

/// Whether a version with this file can be merged later: what is in it, for the console, or what is wrong with it.
pub fn readable(bytes: &[u8], by: &dyn pe_seams::Verifier) -> Result<String, String> {
    if says_came_after().is_ok_and(|b| b == bytes) {
        return Err("its player had joined after the others were cut off from each other".into());
    }
    let a = Apart::from_bytes(bytes).map_err(|e| match e {
        Unread::Damaged => "its file is damaged".to_string(),
        Unread::Newer(n) => format!("a newer game wrote its file (format {n})"),
    })?;
    if !a.is_signed(by) {
        return Err("something in it isn't signed by whom it names".into());
    }
    if let Some(f) = a.missing_from {
        return Err(format!("some actions from frame {} on are missing", f.0));
    }
    let who: BTreeSet<MemberKey> = a.acts().map(|e| e.author).collect();
    let (n, s) = (who.len(), if who.len() == 1 { "" } else { "s" });
    // The game stepped without those too.
    let lacks = if a.lacks.is_empty() {
        String::new()
    } else {
        format!("; {} files that they name weren't here", a.lacks.len())
    };
    let unbuilt: Vec<String> = a.unbuilt.iter().map(|u| u.module.to_string()).collect();
    let lacks = match &unbuilt[..] {
        [] => lacks,
        all => format!(
            "{lacks}; the others' world is needed too, for scripts that were never built here: {}",
            all.join(", ")
        ),
    };
    Ok(format!(
        "common state of frame {}, {} signed actions of {n} player{s}, all readable{lacks}",
        a.base.0.0,
        a.acts().count()
    ))
}

/// What the file beside a version says of itself, without the rest: that may be long, and nothing looks at its hash.
pub(super) fn about_of(path: &Path) -> Option<Gets> {
    use std::io::Read as _;
    let mut f = std::fs::File::open(path).ok()?;
    let mut head = [0; 17];
    f.read_exact(&mut head).ok()?;
    let len = u64::from_le_bytes(head[9..].try_into().ok()?);
    if head[..4] != MAGIC || head[4..8] != FORMAT.to_le_bytes() || head[8] != ABOUT || len > 1 << 20 {
        return None;
    }
    let mut b = vec![0; usize::try_from(len).ok()?];
    f.read_exact(&mut b).ok()?;
    let mut gets = Gets::default();
    gets.part(ABOUT, &b)?;
    Some(gets)
}

/// Whether a version can be merged later, as its file says at its beginning. That is all a list reads of it: what is damaged further back shows when it is opened ([`readable`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Later {
    /// It has no such file: there was nothing to put together, or an older game saved it.
    #[default]
    Unsaid,
    Can,
    /// Together with the others' world as an admin there keeps it: some of their scripts were never built here ([`Unbuilt`]).
    WithTheirs,
    /// Some of what was done is missing in it.
    Lacks,
    /// Its player had come in after the others had parted, so there is no state that both sides had.
    CameAfter,
    /// A newer game wrote the file.
    Newer,
    Unreadable,
}

pub fn later(dir: &Path) -> Later {
    use std::io::{Read as _, Seek as _};
    let look = || -> io::Result<Later> {
        let mut f = std::fs::File::open(dir.join(FILE))?;
        let mut head = [0; 8];
        f.read_exact(&mut head)?;
        let format = u32::from_le_bytes(head[4..].try_into().expect("4 of 8"));
        if head[..4] != MAGIC || format < FORMAT {
            return Ok(Later::Unreadable);
        }
        if format > FORMAT {
            return Ok(Later::Newer);
        }
        // What says so is in front of the common state, which every one has.
        loop {
            let mut part = [0; 9];
            f.read_exact(&mut part)?;
            match part[0] {
                MISSING => return Ok(Later::Lacks),
                CAME_AFTER => return Ok(Later::CameAfter),
                UNBUILT => return Ok(Later::WithTheirs),
                BASE => return Ok(Later::Can),
                _ => {}
            }
            let len = i64::from_le_bytes(part[1..].try_into().expect("8 of 9"));
            if len < 0 {
                return Ok(Later::Unreadable);
            }
            f.seek(io::SeekFrom::Current(len))?;
        }
    };
    look().unwrap_or_else(|e| match e.kind() {
        io::ErrorKind::NotFound => Later::Unsaid,
        _ => Later::Unreadable,
    })
}

/// Why it can't be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unread {
    /// It is no such file, or damaged.
    Damaged,
    /// A newer game wrote it, and this one would merge it wrongly.
    Newer(u32),
}

fn put_bytes(out: &mut Vec<u8>, b: &[u8]) {
    out.extend((b.len() as u64).to_le_bytes());
    out.extend(b);
}

/// Reads on from where it is; nothing is made room for before it is there.
struct Read<'a>(&'a [u8]);

impl<'a> Read<'a> {
    fn arr<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (a, rest) = self.0.split_first_chunk::<N>()?;
        self.0 = rest;
        Some(*a)
    }

    fn u64(&mut self) -> Option<u64> {
        self.arr().map(u64::from_le_bytes)
    }

    fn frame(&mut self) -> Option<Frame> {
        self.u64().map(Frame)
    }

    fn bytes(&mut self) -> Option<&'a [u8]> {
        let n = usize::try_from(self.u64()?).ok()?;
        let (a, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(a)
    }

    fn list<T>(&mut self, mut one: impl FnMut(&mut Self) -> Option<T>) -> Option<Vec<T>> {
        let n = self.u64()?;
        // Each takes a byte at least, so a wrong number ends soon.
        let mut out = Vec::new();
        for _ in 0..n {
            out.push(one(self)?);
        }
        Some(out)
    }

    fn end(&self) -> Option<()> {
        self.0.is_empty().then_some(())
    }
}

fn put_list<T>(out: &mut Vec<u8>, all: &[T], mut one: impl FnMut(&mut Vec<u8>, &T)) {
    out.extend((all.len() as u64).to_le_bytes());
    all.iter().for_each(|x| one(out, x));
}

fn put_holds(out: &mut Vec<u8>, h: &Holds) {
    out.push(u8::from(h.until.is_some()));
    out.extend(h.until.unwrap_or_default().0.to_le_bytes());
    out.push(u8::from(h.stopped));
    put_list(out, &h.heads, |out, h| {
        out.extend(h.chain.0.0);
        out.extend(h.author.0);
        out.extend(h.seq.to_le_bytes());
        out.extend(h.entry.0.0);
    });
    put_list(out, &h.but, |out, b| {
        out.extend(b.chain.0.0);
        [b.from, b.to, b.stamp.0].iter().for_each(|n| out.extend(n.to_le_bytes()));
    });
    put_list(out, &h.passed, |out, (c, n)| {
        out.extend(c.0.0);
        out.extend(n.to_le_bytes());
    });
}

pub(super) fn holds_bytes(h: &Holds) -> Vec<u8> {
    let mut b = Vec::new();
    put_holds(&mut b, h);
    b
}

/// Its level and its three numbers.
fn put_cell(out: &mut Vec<u8>, c: &CellKey) {
    out.extend(c.level.to_le_bytes());
    c.c.iter().for_each(|n| out.extend(n.to_le_bytes()));
}

fn read_cell(r: &mut Read<'_>) -> Option<CellKey> {
    let level = i32::from_le_bytes(r.arr()?);
    let mut n = || r.arr().map(i128::from_le_bytes);
    Some(CellKey { level, c: [n()?, n()?, n()?] })
}

fn read_flag(r: &mut Read<'_>) -> Option<bool> {
    match r.arr::<1>()? {
        [0] => Some(false),
        [1] => Some(true),
        _ => None,
    }
}

/// The places that may be otherwise in the common state.
pub(super) fn old_bytes(old: &[OldPlace]) -> Vec<u8> {
    let mut b = Vec::new();
    put_list(&mut b, old, |b, p| {
        put_cell(b, &p.cell);
        b.push(u8::from(p.within));
        b.extend(p.upto.0.to_le_bytes());
        b.push(match p.is {
            OldIs::Stood => 0,
            OldIs::Unsure => 1,
            OldIs::NoFrame => 2,
        });
    });
    b
}

/// The last common state, of the start of that frame.
pub(super) fn base_bytes(at: Frame, state: &[u8]) -> Vec<u8> {
    let mut b = at.0.to_le_bytes().to_vec();
    put_bytes(&mut b, state);
    b
}

/// What is beside a log ([`super::kept`]): what `about` says as of now, the actions that aren't in the log yet, the files that weren't here, the scripts that were never built here, and how many parts the log has.
pub(super) fn newest_bytes(
    about: &Apart,
    acts: &[u8],
    (lacks, unbuilt): (&[[u8; 32]], &[Unbuilt]),
    parts: u64,
) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut to = Sealed::begin(&mut out)?;
    about.of_now(&mut to)?;
    to.part(ACTS, &[acts])?;
    to.part(LACKS, &[&lacks.concat()])?;
    to.part(UNBUILT, &[&unbuilt_bytes(unbuilt)])?;
    to.part(PARTS, &[&parts.to_le_bytes()])?;
    to.end()?;
    Ok(out)
}

fn read_holds(r: &mut Read<'_>) -> Option<Holds> {
    let chain = |r: &mut Read<'_>| r.arr().map(|a| ChainId(Hash(a)));
    let is = read_flag(r)?;
    let until = r.frame()?;
    let until = is.then_some(until);
    let stopped = read_flag(r)?;
    let heads = r.list(|r| {
        Some(ChainHead {
            chain: chain(r)?,
            author: MemberKey(r.arr()?),
            seq: r.u64()?,
            entry: EntryRef(Hash(r.arr()?)),
        })
    })?;
    let but = r.list(|r| Some(HeldRun { chain: chain(r)?, from: r.u64()?, to: r.u64()?, stamp: r.frame()? }))?;
    let passed = r.list(|r| Some((chain(r)?, r.u64()?)))?;
    Some(Holds { until, stopped, heads, but, passed })
}

impl Apart {
    /// `MAGIC ‖ format u32 ‖ the parts, each kind u8 ‖ length u64 ‖ its bytes ‖ the hash of all that 32`.
    #[cfg(test)]
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        let mut to = Sealed::begin(&mut out).expect("in memory");
        self.but_acts(&self.base.1, (&self.modules, &self.unbuilt), &mut to).expect("in memory");
        to.part(ACTS, &[&super::packed::of_runs(&self.runs)]).expect("in memory");
        self.files.iter().for_each(|f| to.part(FILE_BYTES, &[f]).expect("in memory"));
        to.part(LACKS, &[&self.lacks.concat()]).expect("in memory");
        to.end().expect("in memory");
        out
    }

    /// Everything but the actions and the files, with this state, these modules and those that aren't here.
    fn but_acts(
        &self,
        state: &[u8],
        (modules, unbuilt): (&[(Hash, Bytes)], &[Unbuilt]),
        out: &mut Sealed<'_>,
    ) -> io::Result<()> {
        self.of_now(out)?;
        out.part(BEGAN, &[&holds_bytes(&self.began)])?;
        modules.iter().try_for_each(|(h, m)| out.part(MODULE, &[&h.0, m]))?;
        // In front of the state: a list says so ([`later`]).
        if !unbuilt.is_empty() {
            out.part(UNBUILT, &[&unbuilt_bytes(unbuilt)])?;
        }
        out.part(OLD, &[&old_bytes(&self.old)])?;
        self.real.iter().try_for_each(|r| out.part(REAL, &[&real_bytes(r)]))?;
        out.part(BASE, &[&base_bytes(self.base.0, state)])
    }

    /// What is another in each moment.
    fn of_now(&self, out: &mut Sealed<'_>) -> io::Result<()> {
        let mut b = Vec::new();
        put_bytes(&mut b, self.game.as_bytes());
        put_bytes(&mut b, &self.build);
        put_bytes(&mut b, &self.record);
        b.extend(self.line.0.0);
        b.extend(self.who.0);
        put_list(&mut b, &self.side, |b, m| b.extend(m.0));
        b.extend(self.parted.0.to_le_bytes());
        b.extend(self.to.0.to_le_bytes());
        b.extend(self.hz.to_le_bytes());
        out.part(ABOUT, &[&b])?;
        out.part(HOLDS, &[&holds_bytes(&self.holds)])?;
        if let Some(f) = self.missing_from {
            out.part(MISSING, &[&f.0.to_le_bytes()])?;
        }
        if !self.before.is_empty() {
            b.clear();
            put_list(&mut b, &self.before, |b, (who, chain)| {
                b.extend(who.0);
                b.extend(chain.0.0);
            });
            out.part(BEFORE, &[&b])?;
        }
        if !self.coming.is_empty() {
            b.clear();
            put_list(&mut b, &self.coming, put_cell);
            out.part(COMING, &[&b])?;
        }
        if self.said != Default::default() {
            b.clear();
            put_list(&mut b, &self.said.ends, |b, (who, chain, to, next)| {
                for x in [&who.0[..], &chain.0.0, &to.to_le_bytes(), &next.0.to_le_bytes()] {
                    b.extend(x);
                }
            });
            put_list(&mut b, &self.said.all_of, |b, ((who, chain), from, to)| {
                for x in [&who.0[..], &chain.0.0, &from.to_le_bytes(), &to.to_le_bytes()] {
                    b.extend(x);
                }
            });
            out.part(SAID, &[&b])?;
        }
        if let Some(s) = &self.shared {
            b.clear();
            b.extend([u8::from(s.admin), u8::from(s.over), u8::from(s.with_admin)]);
            put_list(&mut b, &s.out, |b, m| b.extend(m.0));
            out.part(SHARED, &[&b])?;
        }
        out.part(NOTED, &[&self.sig.0, &(self.noted.len() as u64).to_le_bytes(), &self.noted])
    }

    /// Whether the player signed what their world held and what was noted, and each action has its author's signature.
    pub fn is_signed(&self, by: &dyn pe_seams::Verifier) -> bool {
        let of = ApartOf { of: self.who, old: None, from: self.base.0, ask: ApartAsk::Noted { upto: self.to } };
        by.verify(&self.who, &signed_bytes(self.line, &of, &self.holds, &self.noted), &self.sig)
            && self.runs.iter().all(|r| r.is_signed(by))
    }

    /// The actions that had an effect in this player's world from the common state on, by frame and as every game orders them: what is stepped to come to the version again. What was held back, or came
    /// only after it, isn't among them. Their signatures aren't theirs alone ([`Run::sig`]), and nobody looks at them any more.
    pub fn counted(&self) -> BTreeMap<Frame, Vec<SignedEntry>> {
        let heads: BTreeMap<ChainId, u64> = self.holds.heads.iter().map(|h| (h.chain, h.seq)).collect();
        let counts = |e: &Entry| {
            let held = |b: &HeldRun| b.chain == e.chain && (b.from..=b.to).contains(&e.seq);
            // The last of each chain is named only up to where the others were heard again. What came after that counts whoever it is of.
            let is_later = self.holds.until.is_some_and(|f| e.stamp >= f);
            (self.base.0..=self.to).contains(&e.stamp)
                && (is_later || heads.get(&e.chain).is_some_and(|last| e.seq <= *last))
                && !self.holds.but.iter().any(held)
        };
        let mut out: BTreeMap<Frame, BTreeMap<_, SignedEntry>> = BTreeMap::new();
        for r in &self.runs {
            for e in r.entries.iter().filter(|e| counts(e)) {
                let rank = pe_seams::tie_rank(self.line, e.stamp, &e.author);
                let all = out.entry(e.stamp).or_default();
                all.insert((rank, e.author, e.chain, e.seq), SignedEntry { entry: e.clone(), sig: r.sig });
            }
        }
        out.into_iter().map(|(f, all)| (f, all.into_values().collect())).collect()
    }

    /// Starts `replica`, which is empty and of the session's rate, with the common state, as somebody starts who gets the domain from another player.
    pub fn start(&self, replica: &mut dyn Replica, source: &mut dyn pe_seams::EntrySource) -> Result<(), String> {
        use pe_seams::presence::walking::{Came, CellAsk, Says, Zone};
        let mut b = Read(&self.base.1);
        let (word, set, rest) =
            (|| Some((Hash(b.arr()?), Hash(b.arr()?), Hash(b.arr()?))))().ok_or("a state that can't be read")?;
        // Nothing of what came goes by it.
        let centres =
            pe_seams::presence::Centres::of(pe_seams::Pos::ORIGIN, pe_seams::presence::ORDINARY).ok_or("no place")?;
        let (cells, zone) = ([(CellAsk::ALL, Says::Here(word))], Zone { centres, cells: 0 });
        let came = Came { at: self.base.0, cells: &cells, zone: &zone, rest, bytes: b.0 };
        replica.start_in_part(&came, (self.line, set), source).map(drop).map_err(|e| format!("{e:?}"))
    }

    /// Which numbers of whose chain aren't in it and may be needed, each from the first to the last: a replay leaves them out ([`super::far::not_there`]).
    pub fn not_there(&self) -> Vec<(super::far::Key, u64, u64)> {
        super::far::not_there(self.who, &self.began, &self.runs, &self.said)
    }

    /// All actions, as they are in it. A log ([`super::kept`]) may also have some from before the common state, from when that was an earlier one: [`Self::counted`] leaves them out.
    pub fn acts(&self) -> impl Iterator<Item = &Entry> {
        self.runs.iter().flat_map(|r| &r.entries)
    }

    /// Whether the signatures are right isn't looked at here ([`Self::is_signed`]).
    pub fn from_bytes(bytes: &[u8]) -> Result<Apart, Unread> {
        let mut gets = Gets::default();
        gets.all_of(bytes)?;
        gets.done().ok_or(Unread::Damaged)
    }
}

/// What the parts say that were read so far, from one file or several ([`super::kept`]).
#[derive(Default)]
pub(super) struct Gets {
    about: Option<About>,
    holds: Option<Holds>,
    began: Option<Holds>,
    noted: Option<(Signature, Vec<u8>)>,
    base: Option<(Frame, Vec<u8>)>,
    old: Option<Vec<OldPlace>>,
    before: Vec<super::far::Key>,
    real: Vec<Real>,
    coming: Vec<CellKey>,
    said: super::far::Said,
    runs: Vec<Run>,
    modules: Vec<(Hash, Bytes)>,
    unbuilt: Vec<Unbuilt>,
    files: Vec<Arc<[u8]>>,
    lacks: Option<Vec<[u8; 32]>>,
    missing_from: Option<Frame>,
    parts: Option<u64>,
    shared: Option<Shared>,
}

/// [`ABOUT`].
struct About {
    game: String,
    build: Vec<u8>,
    record: Vec<u8>,
    line: LineId,
    who: MemberKey,
    side: Vec<MemberKey>,
    parted: Frame,
    to: Frame,
    hz: u32,
}

impl Gets {
    /// All parts of a file that is sealed with its hash. How many the log beside it has, if it says so.
    pub(super) fn all_of(&mut self, bytes: &[u8]) -> Result<Option<u64>, Unread> {
        let (all, hash) = bytes.split_last_chunk::<32>().ok_or(Unread::Damaged)?;
        let mut r = Read(all);
        if r.arr() != Some(MAGIC) || Hash::plain(all).0 != *hash {
            return Err(Unread::Damaged);
        }
        match r.arr().map(u32::from_le_bytes) {
            Some(FORMAT) => {}
            Some(newer) if newer > FORMAT => return Err(Unread::Newer(newer)),
            _ => return Err(Unread::Damaged),
        }
        while r.end().is_none() {
            let one = r.arr().and_then(|[kind]| self.part(kind, r.bytes()?));
            one.ok_or(Unread::Damaged)?;
        }
        Ok(self.parts)
    }

    /// One more. `None` if it can't be read.
    pub(super) fn part(&mut self, kind: u8, of: &[u8]) -> Option<()> {
        let mut p = Read(of);
        match kind {
            ABOUT => {
                self.about = Some(About {
                    game: std::str::from_utf8(p.bytes()?).ok()?.to_string(),
                    build: p.bytes()?.to_vec(),
                    record: p.bytes()?.to_vec(),
                    line: LineId(Hash(p.arr()?)),
                    who: MemberKey(p.arr()?),
                    side: p.list(|p| p.arr().map(MemberKey))?,
                    parted: p.frame()?,
                    to: p.frame()?,
                    hz: u32::from_le_bytes(p.arr()?),
                });
            }
            HOLDS => self.holds = Some(read_holds(&mut p)?),
            BEGAN => self.began = Some(read_holds(&mut p)?),
            NOTED => self.noted = Some((Signature(p.arr()?), p.bytes()?.to_vec())),
            BASE => self.base = Some((p.frame()?, p.bytes()?.to_vec())),
            OLD => {
                self.old = Some(p.list(|p| {
                    let (cell, within, upto) = (read_cell(p)?, read_flag(p)?, p.frame()?);
                    let is = match p.arr::<1>()? {
                        [0] => OldIs::Stood,
                        [1] => OldIs::Unsure,
                        [2] => OldIs::NoFrame,
                        _ => return None,
                    };
                    Some(OldPlace { cell, within, upto, is })
                })?);
            }
            COMING => self.coming = p.list(read_cell)?,
            SAID => {
                let key = |p: &mut Read<'_>| Some((MemberKey(p.arr()?), ChainId(Hash(p.arr()?))));
                self.said.ends = p.list(|p| {
                    let (who, chain) = key(p)?;
                    Some((who, chain, p.u64()?, p.frame()?))
                })?;
                self.said.all_of = p.list(|p| Some((key(p)?, p.u64()?, p.u64()?)))?;
            }
            BEFORE => self.before = p.list(|p| Some((MemberKey(p.arr()?), ChainId(Hash(p.arr()?)))))?,
            REAL => {
                let cells = p.list(|p| Some((read_cell(p)?, read_flag(p)?, Hash(p.arr()?))))?;
                let (at, from, rest) = (p.frame()?, MemberKey(p.arr()?), Hash(p.arr()?));
                self.real.push(Real { cells, at, from, rest, bytes: p.0.to_vec() });
            }
            MISSING => self.missing_from = Some(p.frame()?),
            PARTS => self.parts = Some(p.u64()?),
            SHARED => {
                let [admin, over, with_admin] = p.arr()?;
                let out = p.list(|p| p.arr().map(MemberKey))?;
                self.shared = Some(Shared { admin: admin != 0, with_admin: with_admin != 0, over: over != 0, out });
            }
            LACKS => {
                let (all, []) = p.0.as_chunks::<32>() else { return None };
                self.lacks = Some(all.to_vec());
                return Some(());
            }
            UNBUILT => {
                let (all, []) = p.0.as_chunks::<32>() else { return None };
                let (all, []) = all.as_chunks::<3>() else { return None };
                let of = |[m, t, s]: &[[u8; 32]; 3]| Unbuilt { module: Hash(*m), toolchain: Hash(*t), sdk: Hash(*s) };
                self.unbuilt = all.iter().map(of).collect();
            }
            MODULE => self.modules.push((Hash(p.arr()?), Bytes::copy_from_slice(p.0))),
            ACTS => self.runs.extend(super::packed::read(p.0)?),
            FILE_BYTES => self.files.push(Arc::from(p.0)),
            _ => {}
        }
        // Those are what is left of it, or of a later game.
        if matches!(
            kind,
            ABOUT | HOLDS | BEGAN | NOTED | BASE | OLD | BEFORE | COMING | SAID | MISSING | PARTS | SHARED
        ) {
            p.end()
        } else {
            Some(())
        }
    }

    /// From the first frame that the two sides don't share up to where it goes.
    pub(super) fn spans(&self) -> Option<(Frame, Frame)> {
        self.about.as_ref().map(|a| (a.parted, a.to))
    }

    /// Whose version it is, of which session, by its record, and from where on.
    pub(super) fn of_whom(&self) -> Option<(MemberKey, LineId, Frame, &[u8])> {
        self.about.as_ref().map(|a| (a.who, a.line, a.parted, &a.record[..]))
    }

    /// Whose log it is, and the session's record.
    pub(super) fn whose(&self) -> Option<(&Shared, &[u8])> {
        Some((self.shared.as_ref()?, &self.about.as_ref()?.record))
    }

    /// `None` if something is missing without which nothing can be merged.
    pub(super) fn done(self) -> Option<Apart> {
        let About { game, build, record, line, who, side, parted, to, hz } = self.about?;
        let (sig, noted) = self.noted?;
        Some(Apart {
            game,
            build,
            record,
            line,
            who,
            side,
            parted,
            to,
            hz,
            holds: self.holds?,
            began: self.began?,
            noted,
            sig,
            base: self.base?,
            // Without it nobody would know that some places in the state are wrong.
            old: self.old?,
            before: self.before,
            real: self.real,
            coming: self.coming,
            said: self.said,
            runs: self.runs,
            modules: self.modules,
            unbuilt: self.unbuilt,
            files: self.files,
            lacks: self.lacks?,
            missing_from: self.missing_from,
            shared: self.shared,
        })
    }
}

#[cfg(test)]
pub(super) mod tests {
    use pe_seams::Class;
    use pe_seams::test_util::{EntryBuilder, TestKeys};

    use super::*;

    pub fn some() -> Apart {
        let keys = TestKeys::new(5, 2);
        let mut b = EntryBuilder::new(&keys, 0);
        let acts: Vec<SignedEntry> =
            (0..5).map(|n| b.next(Class::Input, Frame(900 + n), Bytes::from(vec![n as u8; 3]))).collect();
        let chain = acts[0].entry.chain;
        let head = ChainHead { chain, author: keys.key(0), seq: 3, entry: acts[3].id() };
        let but = vec![HeldRun { chain, from: 4, to: 4, stamp: Frame(904) }];
        let holds = Holds {
            until: Some(Frame(1_200)),
            stopped: false,
            heads: vec![head],
            but,
            passed: vec![(ChainId(Hash([3; 32])), 9)],
        };
        Apart {
            game: "0.4.0 é".into(),
            build: b"src 12ab".to_vec(),
            record: vec![5; 30],
            began: Holds { heads: vec![head], ..Holds::default() },
            modules: vec![(Hash([6; 32]), Bytes::from_static(b"a module")), (Hash([7; 32]), Bytes::new())],
            unbuilt: vec![Unbuilt { module: Hash([1; 32]), toolchain: Hash([2; 32]), sdk: Hash([3; 32]) }],
            line: LineId::origin(),
            who: keys.key(0),
            side: vec![keys.key(0), keys.key(1)],
            parted: Frame(900),
            to: Frame(1_500),
            hz: 60,
            holds,
            noted: vec![7; 40],
            sig: Signature([8; 64]),
            base: (Frame(896), vec![9; 50]),
            old: vec![
                OldPlace {
                    cell: CellKey { level: 5, c: [1, -2, 3] },
                    within: false,
                    upto: Frame(700),
                    is: OldIs::Stood,
                },
                OldPlace { cell: CellKey { level: -3, c: [0; 3] }, within: true, upto: Frame(895), is: OldIs::Unsure },
                OldPlace {
                    cell: CellKey { level: 9, c: [i128::MIN; 3] },
                    within: true,
                    upto: Frame(0),
                    is: OldIs::NoFrame,
                },
            ],
            before: vec![(keys.key(1), ChainId(Hash([2; 32])))],
            real: vec![Real {
                cells: vec![
                    (CellKey { level: -3, c: [0; 3] }, true, Hash([8; 32])),
                    (CellKey { level: 0, c: [-1, 2, 3] }, false, Hash([9; 32])),
                ],
                at: Frame(896),
                from: keys.key(1),
                rest: Hash([6; 32]),
                bytes: vec![3; 20],
            }],
            coming: vec![CellKey { level: -4, c: [2, 0, -7] }],
            said: super::super::far::Said {
                ends: vec![(keys.key(1), ChainId(Hash([2; 32])), 40, Frame(1_490))],
                all_of: vec![((keys.key(1), ChainId(Hash([2; 32]))), 5, 30)],
            },
            files: vec![Arc::from(&b"a mesh"[..]), Arc::from(&b""[..])],
            lacks: vec![[4; 32]],
            missing_from: Some(Frame(950)),
            shared: Some(Shared { admin: true, with_admin: false, over: false, out: vec![keys.key(1)] }),
            runs: super::super::packed::runs(acts),
        }
    }

    /// The hash is of what comes before it, so a test that changes something writes it anew.
    fn sealed(mut b: Vec<u8>) -> Vec<u8> {
        let n = b.len() - 32;
        b.truncate(n);
        let hash = Hash::plain(&b);
        b.extend(hash.0);
        b
    }

    /// It comes back as it was, the late action too, which this world didn't hold. A part that this game doesn't know is passed over; a file in another format is said to be of a newer game.
    #[test]
    fn what_a_version_is_merged_from_comes_back_as_it_was() {
        let was = some();
        let bytes = was.to_bytes();
        let is = Apart::from_bytes(&bytes).expect("it reads");
        assert_eq!(is, was);
        assert!(is.acts().any(|e| e.seq == is.holds.but[0].from), "the late one is in it");
        let mut more = bytes[..bytes.len() - 32].to_vec();
        more.push(200);
        put_bytes(&mut more, b"of a later game");
        more.extend([0; 32]);
        assert_eq!(Apart::from_bytes(&sealed(more)), Ok(was));
        let mut newer = bytes;
        newer[4] = 2;
        assert_eq!(Apart::from_bytes(&sealed(newer)), Err(Unread::Newer(2)));
    }

    /// The last of each chain is named only up to where the others were heard again. What was done after that counts too, whoever it is of, but not what is held back, nor what is later than the version. Red with
    /// only what is named: then a replay goes on from there with nobody moving.
    #[test]
    fn what_was_done_once_the_others_were_heard_again_counts_too() {
        let (mut a, keys) = (some(), TestKeys::new(5, 2));
        let done = |by: usize, from: u64| -> Vec<SignedEntry> {
            let mut b = EntryBuilder::new(&keys, by);
            (0..10).map(|n| b.next(Class::Input, Frame(from + 100 * n), Bytes::from(vec![n as u8; 3]))).collect()
        };
        let (own, theirs) = (done(0, 1_000), done(1, 950));
        let of = |e: &SignedEntry, from: u64, to: u64| HeldRun { chain: e.entry.chain, from, to, stamp: e.entry.stamp };
        // This player's second is the last before the others are heard at 1,200, and of theirs nothing is in from before that.
        let head =
            ChainHead { chain: own[1].entry.chain, author: keys.key(0), seq: own[1].entry.seq, entry: own[1].id() };
        a.holds.heads = vec![head];
        a.holds.but = vec![of(&theirs[0], theirs[0].entry.seq, theirs[2].entry.seq)];
        a.to = Frame(1_600);
        a.runs = super::super::packed::runs(own.into_iter().chain(theirs).collect());
        let counted: Vec<u64> = a.counted().into_keys().map(|f| f.0).collect();
        assert_eq!(counted, [1_000, 1_100, 1_200, 1_250, 1_300, 1_350, 1_400, 1_450, 1_500, 1_550, 1_600]);
    }

    fn came(raw: &[u8]) -> Vec<SignedEntry> {
        super::super::packed::as_they_came(raw).expect("read")
    }

    /// What of one player is held back here, of one chain, and how many are said to be.
    struct Back(MemberKey, BTreeMap<u64, SignedEntry>, u64);

    impl HoldsBack for Back {
        fn held_back(&self) -> Vec<pe_seams::holding::HeldBack> {
            let first = self.1.values().map(|e| e.entry.stamp).min();
            vec![pe_seams::holding::HeldBack {
                who: self.0,
                again: Some(None),
                anew: None,
                old: None,
                out: false,
                left: false,
                count: self.2,
                first,
            }]
        }
        fn is_held_back(&self, _: &pe_seams::acting::ActAt) -> bool {
            true
        }
        fn holds(&self) -> Option<Holds> {
            None
        }
        fn holds_below(&self, _: Frame) -> Holds {
            Holds::default()
        }
        fn take_over(&mut self, _: &MemberKey, _: &[pe_seams::acting::ActAt]) -> bool {
            false
        }
        fn take_in(&mut self, _: &[MemberKey], _: &[(ChainId, u64, u64)], _: Option<Frame>) {}
        fn members_with_all(&self) -> Vec<MemberKey> {
            vec![self.0]
        }
        fn held_of(&self, _: &MemberKey, _: Option<Frame>) -> Vec<SignedEntry> {
            self.1.values().cloned().collect()
        }
        fn both_sides(
            &self,
            _: Frame,
            _: Frame,
            _: &[(ChainId, u64, u64)],
        ) -> Option<BTreeMap<Frame, Vec<SignedEntry>>> {
            None
        }
        fn all_here(&self, _: Frame) -> bool {
            true
        }
        fn chains_of(&self, _: &MemberKey) -> Vec<(ChainId, u64)> {
            self.1.values().next().map(|e| (e.entry.chain, 0)).into_iter().collect()
        }
        fn last_place(&self, _: &ChainId, _: u64, _: Frame) -> Option<u64> {
            None
        }
        fn stamp_from(&self, _: &ChainId, _: u64) -> Option<Frame> {
            None
        }
    }

    /// Somebody's actions that are held back are gathered some at a time. One that is filled in further back than that is gathered too, and what is said to be held and can't be had is asked for once more
    /// and not without end. Red with only what comes after the last one looked at.
    #[test]
    fn what_is_held_back_is_gathered_also_if_it_comes_out_of_turn() {
        let keys = TestKeys::new(5, 1);
        let mut b = EntryBuilder::new(&keys, 0);
        let all: Vec<SignedEntry> = (0..9).map(|n| b.next(Class::Input, Frame(n), Bytes::from(vec![1]))).collect();
        let seqs = |g: &Gathered| -> BTreeSet<u64> { came(&g.last).iter().map(|e| e.entry.seq).collect() };
        let mut back = Back(keys.key(0), BTreeMap::new(), 0);
        let put = |back: &mut Back, of: &[usize]| {
            back.1.extend(of.iter().map(|n| (all[*n].entry.seq, all[*n].clone())));
            back.2 = back.1.len() as u64;
        };
        let mut g = Gathered::default();
        put(&mut back, &[4, 5, 6]);
        assert!(!g.held(2, &back), "two at a time");
        assert!(g.held(2, &back));
        put(&mut back, &[2, 7]);
        while !g.held(2, &back) {}
        assert_eq!(seqs(&g), back.1.keys().copied().collect());
        // One more is said to be held.
        back.2 += 1;
        let before = g.n;
        while !g.held(usize::MAX, &back) {}
        (0..100).for_each(|_| assert!(g.held(2, &back)));
        assert_eq!(g.n, before + 5, "once more, and that is all");
        // Some of it goes in, and then one is filled in between: there are no more than before.
        back.1.retain(|n, _| *n > all[4].entry.seq);
        back.2 = back.1.len() as u64;
        while !g.held(usize::MAX, &back) {}
        put(&mut back, &[0]);
        while !g.held(usize::MAX, &back) {}
        assert!(seqs(&g).contains(&all[0].entry.seq), "it is gathered too");
    }

    /// Something changes further back than the common state: nothing from before that is gathered. And a frame that isn't kept any more is passed over once, and said. Red with it gone back to that frame, and
    /// with the same frames gathered in each tick.
    #[test]
    fn nothing_from_before_the_common_state_is_gathered() {
        let keys = TestKeys::new(5, 1);
        let mut b = EntryBuilder::new(&keys, 0);
        let all: Vec<SignedEntry> = (0..30).map(|n| b.next(Class::Input, Frame(n), Bytes::from(vec![1]))).collect();
        let stamps = |g: &Gathered| -> Vec<u64> { came(&g.last).iter().map(|e| e.entry.stamp.0).collect() };
        let there = |gone: std::ops::Range<u64>| {
            let all = all.clone();
            move |f: Frame, put: &mut dyn FnMut(&SignedEntry)| {
                let is = !gone.contains(&f.0);
                all.iter().filter(|e| is && e.entry.stamp == f).for_each(put);
                is
            }
        };
        let mut g = Gathered::default();
        g.effects_of(Frame(10), Frame(15), Frame(0), &mut there(0..0));
        g.has_changed(Frame(3));
        g.effects_of(Frame(10), Frame(20), Frame(0), &mut there(0..0));
        assert_eq!(stamps(&g), (10..15).chain(10..20).collect::<Vec<_>>());
        assert_eq!(g.missing_from, None);
        let mut g = Gathered::default();
        for to in [14, 20, 20, 20] {
            g.effects_of(Frame(10), Frame(to), Frame(17), &mut there(12..17));
        }
        assert_eq!((stamps(&g), g.missing_from), (vec![10, 11, 17, 18, 19], Some(Frame(12))));
    }

    /// The newest seconds are gone through some frames at a time, and what comes late in between is in it, though something comes late in every tick. After it, it begins again from what isn't gathered yet. Red with
    /// what came late left out, and with it never done while something still comes.
    #[test]
    fn the_newest_seconds_have_what_came_late() {
        let keys = TestKeys::new(5, 1);
        let mut b = EntryBuilder::new(&keys, 0);
        let all: Vec<SignedEntry> = (0..2_000).map(|n| b.next(Class::Input, Frame(n), Bytes::from(vec![1]))).collect();
        let mut g = Gathered { next: Some(Frame(1_000)), ..Gathered::default() };
        // Frame 1,100 comes once that was gone through.
        let there = std::cell::Cell::new(false);
        let mut done = None;
        let mut ticks = 0;
        while done.is_none() {
            let present = Frame(1_600 + ticks);
            if ticks == 30 {
                there.set(true);
                g.has_changed(Frame(1_100));
                g.next = Some(Frame(1_000));
            }
            g.has_changed(Frame(present.0 - 5));
            done = g.goes_through(Frame(900), present, 60, &mut |f, put| {
                let is = f != Frame(1_100) || there.get();
                all.iter().filter(|e| is && e.entry.stamp == f).for_each(put);
            });
            ticks += 1;
            assert!(ticks < 120, "it is never done");
        }
        let stamps: BTreeSet<u64> = came(&done.unwrap()).iter().map(|e| e.entry.stamp.0).collect();
        assert_eq!(stamps, (1_000..1_600 + ticks).collect());
        assert!(g.keeps.next.is_none() && g.keeps.acts.is_empty());
    }

    /// Each piece comes back as it went in, from the disk as from memory, also those of a copy that was made before more came. What was on the disk goes with the last who has it. Red with a copy that goes on
    /// where the other one is, and with the folder left.
    #[test]
    fn pieces_come_back_from_the_disk() {
        let data = std::env::temp_dir().join(format!("pe-apart-{}", std::process::id()));
        let (dir, lock) = super::super::kept::folder(&data).expect("a folder");
        let disk = Arc::new(OnDisk::new((dir.clone(), lock)).expect("a file"));
        // Nobody needs it once this is done.
        disk.is_over();
        let piece = |n: u8| vec![n; 1_000 + usize::from(n)];
        for on_disk in [Some(disk), None] {
            let mut p = Pieces { on_disk, ..Pieces::default() };
            let put = |p: &mut Pieces, n: u8| p.push(vec![n; 1_000 + usize::from(n)], None);
            (0..3).for_each(|n| put(&mut p, n));
            let mut copy = p.clone();
            (3..6).for_each(|n| put(&mut p, n));
            let all = |p: &Pieces| p.each().map(|b| b.expect("read")).collect::<Vec<_>>();
            // What is no action is written as it came.
            let piece = |n: u8| [&[0u8][..], &piece(n)].concat();
            assert_eq!(all(&copy), (0..3).map(piece).collect::<Vec<_>>());
            // Both go on, by turns, in the same file.
            for n in 6..9 {
                put(&mut copy, n + 10);
                put(&mut p, n);
            }
            assert_eq!(all(&copy), (0..3).chain(16..19).map(piece).collect::<Vec<_>>());
            assert_eq!(all(&p), (0..9).map(piece).collect::<Vec<_>>());
            drop(p);
            assert_eq!(all(&copy).len(), 6, "it still has them");
        }
        let gone = (0..1_000).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(5));
            !dir.exists()
        });
        assert!(gone, "nothing is left behind");
        let _ = std::fs::remove_dir_all(data);
    }

    /// The state that a merge starts from has places that aren't as they were at that frame. The file alone says of each what is wrong with it, and nothing of one that is right. This player was in the first
    /// cells all the time, and somebody else is 40 cells on. Red with a place said to have stood still that this player was next to, that holds a guess, or that was old already when it came.
    #[test]
    fn the_file_says_which_places_of_its_start_are_wrong_and_why() {
        use pe_seams::presence::{Centres, ORDINARY, Presences, Reach, Trail};
        use pe_seams::{Offset, Pos};
        let keys = TestKeys::new(5, 2);
        let there = |x: f64| Pos::ORIGIN.checked_add(Offset([x, 1.0, 1.0])).expect("in range");
        let cell = |x: f64| there(x).cell(ORDINARY).expect("a cell");
        let mut start = Presences::default();
        start.set_reach(Reach::Cells(1), [keys.key(0), keys.key(1)], Frame(0));
        for (n, x) in [(0, 16.0), (1, 1_296.0)] {
            let centres = Centres::of(there(x), ORDINARY).expect("a place");
            start.sign(keys.key(n), centres, true, Frame(0), 60).expect("they are there");
        }
        let trail = Trail::new(60, Frame(0), start);
        let at = Frame(896);
        let named = [
            (cell(1_296.0), false, Frame(700), false),
            // Beside the player's own.
            (cell(80.0), false, Frame(700), false),
            (cell(1_360.0), false, Frame(895), true),
            (cell(1_424.0), false, Frame(0), false),
        ];
        let (old, from) = crate::walking::old_in(&named, &trail, &keys.key(0), at);
        assert_eq!(from, Frame(700));
        let mut late = trail.clone();
        late.began_with_all(Frame(800));
        let (all_old, none) = crate::walking::old_in(&named[..1], &late, &keys.key(0), at);
        assert_eq!((all_old[0].is, none), (OldIs::Unsure, at));
        let bytes = Apart { old, ..some() }.to_bytes();
        let read = Apart::from_bytes(&bytes).expect("it reads");
        let is = |x: f64| read.old.iter().find(|p| p.cell == cell(x)).map(|p| (p.is, p.upto.0));
        assert_eq!(
            [1_296.0, 80.0, 1_360.0, 1_424.0].map(is),
            [(OldIs::Stood, 700), (OldIs::Unsure, 700), (OldIs::Unsure, 895), (OldIs::NoFrame, 0)].map(Some)
        );
        assert_eq!(is(16.0), None, "right at the start");
    }

    /// (@chunks-reviewer) How places really were is looked at before any of it is kept. If it isn't what its giver says, nothing of it is there, and the next one is asked. Red with it kept as it comes.
    #[test]
    fn places_that_are_not_what_they_say_are_not_kept() {
        use pe_seams::presence::walking::{CellAsk, ForTheDisk, Says, Zone};

        use super::super::real::{Ask, Came};
        let cell = CellKey { level: 0, c: [1, 0, 0] };
        let common = Common {
            at: Frame(1_000),
            old: vec![OldPlace { cell, within: false, upto: Frame(900), is: OldIs::Unsure }].into(),
            old_from: Frame(1_000),
            pack: Arc::new(|| None),
            world: Arc::new(()),
        };
        let keys = TestKeys::new(5, 3);
        let linked = [keys.key(1), keys.key(2)];
        let ask = |g: &mut Gathered, f: u64| g.wants_real(&common, &linked, &|_, _| false, (Frame(f), 60));
        let came = |ask: &Ask| {
            let of =
                |&(cell, within): &(CellKey, bool)| (CellAsk { cell, within, have: None }, Says::Here(Hash([7; 32])));
            let centres = pe_seams::presence::Centres::of(pe_seams::Pos::ORIGIN, pe_seams::presence::ORDINARY);
            Came {
                from: ask.0,
                at: Frame(1_000),
                signed: true,
                says: ask.2.iter().map(of).collect(),
                zone: Zone { centres: centres.expect("a place"), cells: 0 },
                rest: Hash::ZERO,
                bytes: Bytes::from_static(b"what was given"),
            }
        };
        let mut g = Gathered::default();
        assert!(ask(&mut g, 1_000).is_empty());
        let first = ask(&mut g, 1_200);
        let mut wrong = |_: &Came| -> Option<ForTheDisk> { Some(Box::new(|| Err("another hash"))) };
        assert!(g.real_came(&came(&first[0]), &mut wrong, (Frame(1_210), 60)));
        let second = ask(&mut g, 1_300);
        assert_eq!((g.had.n, g.had.here.len(), second.len()), (0, 0, 1));
        assert_ne!(second[0].0, first[0].0, "the next one");
        let mut right = |_: &Came| -> Option<ForTheDisk> { Some(Box::new(|| Ok(Box::new(()) as pe_seams::Sealed))) };
        assert!(g.real_came(&came(&second[0]), &mut right, (Frame(1_310), 60)));
        assert!(ask(&mut g, 1_400).is_empty());
        assert_eq!((g.had.n, g.had.here.len(), g.real.lacks()), (1, 1, 0));
        // What is looked at while another state takes the place of this one isn't kept for that. Red with it kept.
        let mut g = Gathered::default();
        ask(&mut g, 1_000);
        let first = ask(&mut g, 1_200);
        assert!(g.real_came(&came(&first[0]), &mut right, (Frame(1_210), 60)));
        let next = Common { at: Frame(1_100), ..common.clone() };
        assert!(g.wants_real(&next, &linked, &|_, _| false, (Frame(1_220), 60)).is_empty());
        assert_eq!((g.had.n, g.had.here.len(), g.real.lacks()), (0, 0, 1));
    }

    /// A list says of each version whether it can be merged later, by the beginning of its file. Red with one that lacks something taken for whole.
    #[test]
    fn a_list_says_whether_it_can_be_merged_later() {
        let dir = std::env::temp_dir().join(format!("pe-apart-later-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let put = |b: &[u8]| std::fs::write(dir.join(FILE), b).unwrap();
        assert_eq!(later(&dir), Later::Unsaid);
        put(&some().to_bytes());
        assert_eq!(later(&dir), Later::Lacks);
        // Red with nothing said of a script that isn't here as it was built.
        put(&Apart { missing_from: None, ..some() }.to_bytes());
        assert_eq!(later(&dir), Later::WithTheirs);
        let whole = Apart { missing_from: None, unbuilt: vec![], ..some() }.to_bytes();
        put(&whole);
        assert_eq!(later(&dir), Later::Can);
        put(&whole[..40]);
        assert_eq!(later(&dir), Later::Unreadable);
        put(&[&whole[..4], &(FORMAT + 1).to_le_bytes()[..], &whole[8..]].concat());
        assert_eq!(later(&dir), Later::Newer);
        put(&says_came_after().unwrap());
        assert_eq!(later(&dir), Later::CameAfter);
        assert!(about_of(&dir.join(FILE)).is_none(), "nobody goes on keeping anything for that");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// What the last common state or an action names and the version doesn't is kept, once, and what isn't here is named. Red with only one of the two looked at, and with what the version uses taken too.
    #[test]
    fn files_that_only_something_older_names_go_along() {
        use pe_world::components::Renderer;
        use pe_world::edit::{Actor, Op, Row, Target, Transaction};
        use pe_world::{BlobRef, BlobStore, World};
        let keys = TestKeys::new(5, 1);
        let store = BlobStore::default();
        let [before, edited, used] = [&b"deleted since"[..], b"drawn over since", b"still used"].map(|b| store.put(b));
        let never = BlobRef::of(b"never came");
        let with = |of: &[BlobRef]| {
            let mut w = World::new(1, store.clone());
            for (n, r) in of.iter().enumerate() {
                let x = pe_seams::ObjectId::from_u128(100 + n as u128);
                w.create(x, None, keys.key(0), pe_world::GENESIS).expect("made");
                w.insert(x, Renderer { mesh: *r, ..bytemuck::Zeroable::zeroed() }).expect("drawn");
            }
            w.snapshot(Frame(1))
        };
        let row = |r: BlobRef| Row::of(&Renderer { mesh: r, ..bytemuck::Zeroable::zeroed() });
        let ops = [edited, never, before]
            .map(|r| Op::SetRow { id: Target::Existing(pe_seams::ObjectId::from_u128(100)), row: row(r) });
        let tx = Transaction {
            inline: vec![],
            actor: Actor::Person,
            label: None,
            preconditions: vec![],
            ops: ops.to_vec(),
            blobs: vec![],
        };
        let mut b = EntryBuilder::new(&keys, 0);
        let acts = [b.next(Class::Edit, Frame(2), Bytes::from(tx.encode()))];
        assert!(pe_world::branch::decode_edit(&acts[0]).is_some(), "it tests nothing");
        let (then, now) = (with(&[before, used]), with(&[used]));
        let mut of = Files::of(&then, &now);
        of.named_by(&acts[0].entry);
        let mut files: Vec<Vec<u8>> = Vec::new();
        let lacks = of
            .each(|b| {
                files.push(b.to_vec());
                Ok(())
            })
            .expect("in memory");
        let have: BTreeSet<Vec<u8>> = files.iter().cloned().collect();
        assert_eq!(have, [b"deleted since".to_vec(), b"drawn over since".to_vec()].into());
        assert_eq!((files.len(), lacks), (2, vec![never.hash]));
    }

    /// No file is taken for whole that isn't: not one that ends early or in which a bit is another, and not one with a right hash in which a number is wrong. None of them makes it panic.
    #[test]
    fn a_damaged_one_is_not_read() {
        let bytes = some().to_bytes();
        for n in 0..bytes.len() {
            assert_eq!(Apart::from_bytes(&bytes[..n]), Err(Unread::Damaged), "cut at {n}");
            let mut b = bytes.clone();
            b[n] ^= 1;
            assert_eq!(Apart::from_bytes(&b), Err(Unread::Damaged), "bit at {n}");
        }
        // The length of the first part, and how many are on this side.
        for at in [9, 17] {
            let mut b = bytes.clone();
            b[at..at + 8].copy_from_slice(&u64::MAX.to_le_bytes());
            assert_eq!(Apart::from_bytes(&sealed(b)), Err(Unread::Damaged), "length at {at}");
        }
        // A part is missing.
        let first = 9 + 8 + u64::from_le_bytes(bytes[9..17].try_into().unwrap()) as usize;
        let without = [&bytes[..8], &bytes[first..]].concat();
        assert_eq!(Apart::from_bytes(&sealed(without)), Err(Unread::Damaged));
    }
}
