//! (Regions, step S; `47-storing-far-places.md`) Places are stored on the PCs of players who aren't in them.
//!
//! - **Whoever is there** ([`Kept`]) says what has changed ([`pe_diverge::storing`]), lets go of what is stored, and before leaving the
//!   game waits until what only they have is.
//! - **Whoever stores** ([`Rounds`]) asks everybody who is somewhere else every [`EVERY`], and sooner whoever moves on: they may have been
//!   the last one there. A cell is fetched if the file has it otherwise, from one of those who named it, and written. Only then "it is
//!   stored" goes to them.
//! - **Whoever stores and leaves the game** asks everybody once more first ([`Rounds::may_leave`]): the session may end with them.
//! - **Files of a place that aren't here,** such as pictures, are asked for at once, first of whoever gave the place ([`Rounds::take_files`]). As
//!   long as one is missing the place doesn't count as stored; once all are here it is written again, and not before.
//! - **How old a state is, whoever stores says by their own log:** which returns it contains, and whether the place was begun without its
//!   real state. So nothing is written before all entries up to that state are here. A guess waits only [`LOG`]: somebody's silence may
//!   hold the log back for long, and a guess that is said to contain too few returns only gives way too early.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use pe_diverge::Diverge;
use pe_diverge::cells::{CellEvent, Says};
use pe_diverge::storing::{SaysChanged, StoreEvent, Storing};
use pe_seams::cubes::EVERYTHING;
use pe_seams::presence::walking::{Came, ForTheDisk};
use pe_seams::presence::{Presences, Range};
use pe_seams::{CellIs, CellKey, Ends, Frame, Hash, HostTime, LineId, MemberKey, Replica};
use pe_world::savelog::{Age, Past, Told};
use pe_world::{BlobRef, WorldSnapshot};

#[cfg(doc)]
use crate::home::places::AsTold;
use crate::home::places::{FarAnswer, FarAsk, FileSide};
use crate::walking::Step;

/// How long somebody who leaves the game waits until what only they have is stored.
pub const LEAVES: Duration = Duration::from_secs(15);
/// How long they wait to be asked at all: after that nobody stores.
const NOBODY: Duration = Duration::from_secs(3);
/// How often it is looked what is stored elsewhere.
const LOOKS: Duration = Duration::from_millis(500);

/// What this player's places are elsewhere.
#[derive(Clone, Debug, Default)]
pub struct Kept {
    next: Option<HostTime>,
    /// Since when this player is about to leave, at which frame, and when they said so last.
    leaves: Option<(HostTime, Frame, Option<HostTime>)>,
}

impl Kept {
    /// Answers the admins who want to know what has changed here: nobody else stores places that they aren't in. What is for this
    /// machine as the one that stores comes back.
    pub fn hear(
        &mut self,
        storing: &mut Storing,
        replica: &dyn Replica,
        is_admin: &dyn Fn(&MemberKey) -> bool,
        (line, now): (LineId, HostTime),
    ) -> Vec<StoreEvent> {
        let mut out = Vec::new();
        for e in storing.events() {
            let StoreEvent::Asked { asker, .. } = e else {
                out.push(e);
                continue;
            };
            // Whoever has stated nothing yet says nothing, and is asked again.
            let newest = replica.parts_held().last().map(|(f, _)| *f).filter(|_| is_admin(&asker));
            let Some((at, part)) = newest.and_then(|f| Some((f, replica.part_at(f)?.1))) else { continue };
            storing.tell(line, asker, (at, part), now);
        }
        out
    }

    /// Now and then: for each who stores this player's places, the cells that they don't have as they are here
    /// ([`crate::walking::Walking::stored`]).
    pub fn look(
        &mut self,
        storing: &Storing,
        replica: &dyn Replica,
        s: &Step<'_>,
        is_admin: &dyn Fn(&MemberKey) -> bool,
    ) -> Option<Vec<BTreeSet<CellKey>>> {
        if self.next.is_some_and(|t| s.now < t) {
            return None;
        }
        self.next = Some(s.now.plus(LOOKS));
        let newest = replica.parts_held().last().map(|(f, _)| *f);
        let Some((_, part)) = newest.and_then(|f| replica.part_at(f)) else { return Some(Vec::new()) };
        let who = s.linked.iter().filter(|m| !s.apart.contains(m) && is_admin(m));
        Some(who.filter_map(|m| storing.unstored(m, &*part)).collect())
    }

    /// Whether this player waits with leaving, or did.
    pub fn leaves(&self) -> bool {
        self.leaves.is_some()
    }

    /// Whether this player may leave the game: one of `who` has all that only this player has, or nobody stores it, or it takes too long.
    pub fn may_leave(
        &mut self,
        storing: &mut Storing,
        replica: &dyn Replica,
        (line, all, me): (LineId, &Presences, MemberKey),
        who: &[MemberKey],
        now: HostTime,
    ) -> bool {
        let newest = replica.parts_held().last().map(|(f, _)| *f);
        let Some((_, part)) = newest.and_then(|f| replica.part_at(f)) else { return true };
        let (since, from, said) = *self.leaves.get_or_insert((now, replica.frame(), None));
        // What was done just before isn't in a state from before that.
        let is_new = newest >= Some(from);
        let alone = |c: &CellKey| all.in_cell(c).all(|(m, _)| m == me);
        let has_all = |m: &MemberKey| is_new && storing.unstored(m, &*part).is_some_and(|not| !not.iter().any(alone));
        if who.is_empty() || now >= since.plus(LEAVES) || who.iter().any(has_all) {
            return true;
        }
        if now >= since.plus(NOBODY) && !who.iter().any(|m| storing.stores(m)) {
            return true;
        }
        if said.is_none_or(|said| now >= said.plus(Duration::from_secs(1))) {
            self.leaves = Some((since, from, Some(now)));
            who.iter().for_each(|m| storing.call(line, *m));
        }
        false
    }
}

/// How often everybody who is elsewhere is asked what has changed there.
pub const EVERY: Duration = Duration::from_secs(30);
/// How soon again at the soonest, once they move on or didn't answer.
const SOON: Duration = Duration::from_secs(5);
/// How soon somebody is asked again who can't give a cell just yet: while places come in at theirs they may have a state to give for a moment only,
/// always as long after their last statement. This is no part of the time between two of those, so each try is at another moment.
const NOT_YET: Duration = Duration::from_millis(1300);
/// How long an answer with cells is waited for.
const COMES: Duration = Duration::from_secs(60);
/// How long a guess waits for the log.
const LOG: Duration = Duration::from_secs(5);
/// So many cells are asked for at once.
const AT_ONCE: usize = 64;
/// How often it is looked what is next.
const NEXT: Duration = Duration::from_millis(100);

/// What a round goes by.
pub struct Now<'a> {
    pub step: &'a Step<'a>,
    /// All entries from before this frame are here.
    pub horizon: Frame,
    pub world: &'a WorldSnapshot,
    /// Whether others have a cell of this world newer.
    pub old: &'a dyn Fn(&CellKey) -> bool,
}

impl Now<'_> {
    /// Whether the cell is right in this machine's own world, which is saved by itself. One that is here but old is as far as any other.
    fn is_here(&self, cell: &CellKey) -> bool {
        is_loaded(self.world, cell) && !(self.old)(cell)
    }
}

/// A list of all cells that somebody has.
#[derive(Clone, Debug)]
struct All {
    at: Frame,
    named: BTreeSet<CellKey>,
    /// The cells there that the file has and the list doesn't, which are asked for by name; `None` until the file has been asked. Once none
    /// is left, whoever told the list is told that all is stored.
    left: Option<BTreeSet<CellKey>>,
    /// When the file may be asked.
    ask: HostTime,
}

/// What somebody who is elsewhere was asked, and has said.
#[derive(Clone, Debug)]
struct Round {
    /// The state that they told of last, whole.
    since: Option<Frame>,
    /// How far they are with a list.
    on: Option<(Frame, CellKey)>,
    asked: HostTime,
    next: HostTime,
    range: Range,
    /// The list of all their cells that they are telling, and the last that they told.
    telling: Option<All>,
    all: Option<All>,
    /// Until when cells from them are waited for.
    comes: Option<HostTime>,
    /// What they named, as of which state, that is here too. It is saved from here, and stored once that save has it as they do. If this
    /// player leaves it before, it takes the way of all others.
    here: BTreeMap<CellKey, (CellIs, Frame)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    /// To be compared with the file, and being compared.
    Compare,
    Comparing,
    /// To be fetched, and on its way: from its giver, or to the disk.
    Fetch,
    UnderWay,
}

/// A cell that may have to be written.
#[derive(Clone, Debug)]
struct Todo {
    /// Who has it, as `is` says, the one to ask next first.
    from: Vec<MemberKey>,
    /// `None`: the file has it, and they didn't name it.
    is: Option<CellIs>,
    /// As of which state it was named. One that is as new does.
    at: Frame,
    stage: Stage,
    not_before: HostTime,
    /// It couldn't be written together with others.
    alone: bool,
}

/// Cells that came, and wait for the log.
struct Waits {
    from: MemberKey,
    at: Frame,
    came: HostTime,
    /// Each, and whether it is a guess.
    cells: Vec<(CellKey, bool)>,
    job: ForTheDisk,
}

/// What a cell was written without, and when it is asked for again.
struct Without {
    files: Vec<(BlobRef, bool)>,
    again: HostTime,
}

/// Cells on their way to the disk.
struct Write {
    from: MemberKey,
    at: Frame,
    cells: Vec<CellKey>,
}

/// What came of it so far, for the log and the harness.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StoreCounts {
    /// Questions.
    pub asked: u64,
    /// Cells named to this machine, and those of them that were fetched.
    pub named: u64,
    pub fetched: u64,
    /// Cells written, and bytes.
    pub stored: u64,
    pub bytes: u64,
    /// Answers that nobody signed.
    pub wrong: u64,
}

/// The places of others that go into this machine's file.
#[derive(Default)]
pub struct Rounds {
    of: BTreeMap<MemberKey, Round>,
    todo: BTreeMap<CellKey, Todo>,
    waits: Vec<Waits>,
    writes: BTreeMap<u64, Write>,
    last: u64,
    /// Files to be fetched, by whom to ask first, since [`Rounds::take_files`].
    files: Vec<(MemberKey, Vec<(BlobRef, bool)>)>,
    /// Cells that were written without some of their files. Until all of those are here, or somebody has the cell otherwise, it isn't fetched
    /// again: a file that nobody has would have it written over and over.
    without: BTreeMap<CellKey, Without>,
    next: Option<HostTime>,
    /// The save that was looked at last for what is here too.
    saved: Option<Frame>,
    counts: StoreCounts,
    /// Cells that were named, and those that are in the file since, for [`Rounds::say_known`].
    named: BTreeSet<CellKey>,
    dealt: BTreeSet<CellKey>,
    /// Cells that others named, since [`Rounds::take_old`].
    old: BTreeSet<CellKey>,
    /// Somebody's list is complete, though nothing may be in it.
    told: bool,
    said: BTreeSet<String>,
    lines: Vec<String>,
    leaves: Option<Leaves>,
}

/// This player, who stores, is about to leave the game.
#[derive(Clone, Copy, Debug)]
struct Leaves {
    since: HostTime,
    /// Only a state from here on has what was done just before.
    from: Frame,
    /// Everybody who is elsewhere was looked for since.
    looked: bool,
}

impl Rounds {
    pub fn counts(&self) -> StoreCounts {
        self.counts
    }

    /// Lines for the console, each once in a session.
    pub fn take_lines(&mut self) -> Vec<String> {
        std::mem::take(&mut self.lines)
    }

    /// Cells that others named and that aren't saved from here, since the last call.
    pub fn take_old(&mut self) -> BTreeSet<CellKey> {
        std::mem::take(&mut self.old)
    }

    /// Files that others' places name and that aren't here, each with whether it is a manifest, by who gave the place, since the last call.
    pub fn take_files(&mut self) -> Vec<(MemberKey, Vec<(BlobRef, bool)>)> {
        std::mem::take(&mut self.files)
    }

    /// Cells whose files have all come by now are written again at once: somebody may be waiting for that to leave. What is still missing is
    /// asked for now and then, of whoever has the place.
    fn with_files(&mut self, n: &Now<'_>) {
        let store = n.world.blob_store();
        let now = n.step.now;
        let todo = &mut self.todo;
        self.without.retain(|c, w| {
            // One that was named anew meanwhile takes its own way.
            let Some(t) = todo.get_mut(c).filter(|t| t.stage == Stage::Fetch) else { return false };
            if w.files.iter().all(|f| crate::blobs::is_here(f, store)) {
                t.not_before = now;
                return false;
            }
            if now >= w.again {
                w.again = now.plus(EVERY);
                self.files.push((t.from[0], w.files.clone()));
            }
            true
        });
    }

    pub fn leaves(&self) -> bool {
        self.leaves.is_some()
    }

    /// Whether this player may leave the game, the world being at `frame`: everybody who is elsewhere has said once more what has changed,
    /// and it is written, or it takes too long. Without an admin the session ends for the others too, and nobody else has it.
    pub fn may_leave(&mut self, frame: Frame, now: HostTime) -> bool {
        let l = *self.leaves.get_or_insert(Leaves { since: now, from: frame, looked: false });
        if now >= l.since.plus(LEAVES) {
            return true;
        }
        let told = |r: &Round| r.since >= Some(l.from) && r.on.is_none();
        for r in self.of.values_mut().filter(|r| !told(r)) {
            // The answer may be of a state from just before.
            r.next = r.next.min(r.asked.plus(Duration::from_secs(1)));
        }
        let through = self.todo.is_empty() && self.waits.is_empty() && self.writes.is_empty();
        l.looked && through && self.of.values().all(told)
    }

    /// One tick: takes in what was `heard` and what came, each with whether it was signed, and asks for what is next.
    pub fn step(
        &mut self,
        n: &Now<'_>,
        (heard, far): (Vec<StoreEvent>, Vec<(CellEvent, bool)>),
        d: &mut Diverge,
        replica: &mut dyn Replica,
        file: &FileSide,
    ) {
        let (s, now) = (n.step, n.step.now);
        for e in heard {
            match e {
                StoreEvent::Says { from, says } => self.hear(n, from, says),
                StoreEvent::Silent { from } => self.ask_at(&from, now.plus(SOON)),
                StoreEvent::Calls { by } => self.ask_at(&by, now),
                StoreEvent::Asked { .. } => {}
            }
        }
        for (e, signed) in far {
            self.came(n, e, signed, d.storing(), replica);
        }
        for a in file.far_answers() {
            self.answered(n, a, d.storing());
        }
        self.say_known(file);
        if self.next.is_some_and(|t| now < t) {
            return;
        }
        self.next = Some(now.plus(NEXT));
        let ends = replica.ends();
        file.set_past(returns(&ends, replica.frame(), s.steps_before));
        self.write(n, &ends, file);
        self.only_with(s);
        self.with_files(n);
        self.look_here(n, d.storing(), file);
        self.compare(now, file);
        self.fetch(s, d);
        self.ask(s, d.storing(), file);
        if let Some(l) = &mut self.leaves {
            l.looked = true;
        }
    }

    /// What the file has of others' places by now, for whoever goes there ([`AsTold`]).
    fn say_known(&mut self, file: &FileSide) {
        if !std::mem::take(&mut self.told) && self.dealt.is_empty() && self.named.is_empty() {
            return;
        }
        let mut known = file.known();
        // What was named first: it may have been dealt with since.
        known.not.append(&mut self.named);
        for c in std::mem::take(&mut self.dealt) {
            if !self.todo.contains_key(&c) {
                known.not.remove(&c);
            }
        }
        for (m, r) in &self.of {
            if let (Some(since), None) = (r.since, &r.all) {
                known.to.insert(*m, since);
            }
        }
    }

    fn ask_at(&mut self, who: &MemberKey, at: HostTime) {
        if let Some(r) = self.of.get_mut(who) {
            r.next = at;
        }
    }

    /// `from` named these.
    fn hear(&mut self, n: &Now<'_>, from: MemberKey, says: SaysChanged) {
        let now = n.step.now;
        let Some(r) = self.of.get_mut(&from) else { return };
        self.counts.named += says.cells.len() as u64;
        if says.cells.len() < 60 {
            for c in &says.cells {
                eprintln!(
                    "TRACE named at {} by {}: {:?}/{:?} sure {}, here {}, all {}",
                    says.at.0,
                    from.0[0],
                    c.cell.level,
                    c.cell.c,
                    c.sure,
                    n.is_here(&c.cell),
                    says.all
                );
            }
        }
        if r.on.is_none_or(|(f, _)| f != says.at) {
            // A new list, also where the rest of another was asked for.
            let list = All { at: says.at, named: BTreeSet::new(), left: None, ask: now };
            r.telling = says.all.then_some(list);
        }
        if let Some(all) = &mut r.telling {
            all.named.extend(says.cells.iter().map(|c| c.cell));
        }
        r.on = says.cells.last().filter(|_| says.more).map(|c| (says.at, c.cell));
        if says.more {
            r.next = now;
        } else {
            r.since = Some(says.at);
            self.told = true;
            r.all = r.telling.take().or(r.all.take());
        }
        for is in says.cells {
            if n.is_here(&is.cell) {
                r.here.insert(is.cell, (is, says.at));
            } else {
                r.here.remove(&is.cell);
                self.named.insert(is.cell);
                self.old.insert(is.cell);
                add(&mut self.todo, from, is, says.at, now);
            }
        }
    }

    /// What was here too when it was named.
    fn look_here(&mut self, n: &Now<'_>, storing: &mut Storing, file: &FileSide) {
        let saved = file.saved().filter(|(w, _)| self.saved != Some(w.frame()));
        if let Some((saved, but)) = saved {
            self.saved = Some(saved.frame());
            for (m, r) in &mut self.of {
                let hashes = saved.hash_of_each(&r.here.keys().copied().collect());
                let same = |c: &CellKey, is: &CellIs| {
                    is_loaded(&saved, c) && !but.contains(c) && hashes.get(c) == Some(&is.hash)
                };
                let same: Vec<_> =
                    r.here.extract_if(.., |c, (is, _)| same(c, is)).map(|(c, (is, _))| (c, is.hash)).collect();
                if !same.is_empty() {
                    storing.say_stored(n.step.line, *m, &same);
                }
            }
        }
        for (from, r) in &mut self.of {
            for (_, (is, at)) in r.here.extract_if(.., |c, _| !n.is_here(c)) {
                self.named.insert(is.cell);
                self.old.insert(is.cell);
                add(&mut self.todo, *from, is, at, n.step.now);
            }
        }
    }

    fn only_with(&mut self, s: &Step<'_>) {
        let is = |m: &MemberKey| s.linked.contains(m) && !s.apart.contains(m);
        self.of.retain(|m, _| is(m));
        self.todo.retain(|_, t| {
            t.from.retain(is);
            !t.from.is_empty()
        });
    }

    /// These didn't come, or couldn't be written. They are asked for again from `at` on, of somebody else if there is one.
    fn later(&mut self, cells: impl IntoIterator<Item = CellKey>, at: HostTime, alone: bool) {
        for c in cells {
            // One that was named anew meanwhile takes its own way.
            let Some(t) = self.todo.get_mut(&c).filter(|t| t.stage == Stage::UnderWay) else { continue };
            t.from.rotate_left(1);
            (t.stage, t.not_before, t.alone) = (Stage::Fetch, at, alone);
        }
    }

    /// Cells came.
    fn came(&mut self, n: &Now<'_>, e: CellEvent, signed: bool, storing: &mut Storing, replica: &mut dyn Replica) {
        let CellEvent::Far { from, at, zone, cells, proof, arrival } = e else { return };
        let now = n.step.now;
        storing.came(&from, arrival.len(), now);
        if let Some(r) = self.of.get_mut(&from) {
            r.comes = None;
        }
        let (mut whole, mut not, mut not_yet) = (Vec::new(), Vec::new(), Vec::new());
        for (ask, says) in &cells {
            eprintln!("TRACE came of {}: {:?}/{:?} {says:?}", at.0, ask.cell.level, ask.cell.c);
            match says {
                Says::Here(_) => whole.push((ask.cell, false)),
                Says::Guess(_) => whole.push((ask.cell, true)),
                Says::NotYet => not_yet.push(ask.cell),
                _ => not.push(ask.cell),
            }
        }
        self.later(not, now.plus(EVERY), false);
        self.later(not_yet, now.plus(NOT_YET), false);
        if whole.is_empty() {
            return;
        }
        let rest = proof.as_ref().map_or(Hash::ZERO, |p| p.rest);
        let came = Came { at, cells: &cells, zone: &zone, rest, bytes: &arrival };
        let job = replica.walks().filter(|_| signed).and_then(|w| w.for_the_disk(&came).ok());
        let Some(job) = job else {
            self.counts.wrong += u64::from(!signed);
            return self.later(whole.into_iter().map(|w| w.0), now.plus(EVERY), false);
        };
        self.counts.fetched += whole.len() as u64;
        self.waits.push(Waits { from, at, came: now, cells: whole, job });
    }

    /// What came goes to the file once the log says how old it is.
    fn write(&mut self, n: &Now<'_>, ends: &Ends, file: &FileSide) {
        let now = n.step.now;
        for w in std::mem::take(&mut self.waits) {
            let is_read = w.at < n.horizon;
            if !is_read && now < w.came.plus(LOG) {
                self.waits.push(w);
                continue;
            }
            let (cells, not): (Vec<_>, Vec<_>) = w.cells.into_iter().partition(|(_, guess)| is_read || *guess);
            self.later(not.into_iter().map(|c| c.0), now.plus(EVERY), false);
            if cells.is_empty() {
                continue;
            }
            let past = returns(ends, w.at, n.step.steps_before);
            let told = |&(cell, guess): &(CellKey, bool)| {
                let real = n.world.began(&cell).is_none_or(|b| b.from > w.at);
                let age = Age { past: past.clone(), real, step: n.step.steps_before + w.at.0, sure: !guess };
                Told { cell, within: false, age }
            };
            self.last += 1;
            file.ask_far(FarAsk::Write {
                id: self.last,
                told: cells.iter().map(told).collect(),
                given: w.job,
                asked: n.world.steps(),
            });
            let cells = cells.into_iter().map(|c| c.0).collect();
            self.writes.insert(self.last, Write { from: w.from, at: w.at, cells });
        }
    }

    fn answered(&mut self, n: &Now<'_>, a: FarAnswer, storing: &mut Storing) {
        let (s, now) = (n.step, n.step.now);
        match a {
            FarAnswer::Differ { cells, done: false, .. } => {
                eprintln!("TRACE the file couldn't compare {}", cells.len());
                for is in cells {
                    if let Some(t) = self.todo.get_mut(&is.0.cell).filter(|t| t.stage == Stage::Comparing) {
                        (t.stage, t.not_before) = (Stage::Compare, now.plus(SOON));
                    }
                }
            }
            FarAnswer::Differ { of, cells, done: true } => {
                let mut same = Vec::new();
                for (is, differs) in cells {
                    eprintln!("TRACE compared {:?}/{:?}: differs {differs}", is.cell.level, is.cell.c);
                    if !differs {
                        same.push((is.cell, is.hash));
                    }
                    // It may be another one by now.
                    let Some(t) = self.todo.get_mut(&is.cell).filter(|t| t.is == Some(is)) else { continue };
                    if !differs {
                        self.todo.remove(&is.cell);
                        self.dealt.insert(is.cell);
                    } else if t.stage == Stage::Comparing {
                        t.stage = Stage::Fetch;
                    }
                }
                self.are_stored(s.line, of, &same, storing);
            }
            FarAnswer::Held { of, cells } => {
                let Some(all) = self.of.get_mut(&of).and_then(|r| r.all.as_mut()) else { return };
                let Some(cells) = cells else {
                    (all.left, all.ask) = (None, now.plus(SOON));
                    return;
                };
                // What is here is saved from here.
                let left = cells.into_iter().filter(|c| !all.named.contains(c) && !n.is_here(c));
                let left: BTreeSet<CellKey> = left.collect();
                for c in &left {
                    let new = Todo {
                        from: vec![of],
                        is: None,
                        at: all.at,
                        stage: Stage::Fetch,
                        not_before: now,
                        alone: false,
                    };
                    self.named.insert(*c);
                    self.todo.entry(*c).or_insert(new);
                }
                all.left = Some(left);
                self.are_stored(s.line, of, &[], storing);
            }
            FarAnswer::Written { id, wrote } => {
                let Some(Write { from, at, cells }) = self.writes.remove(&id) else { return };
                let wrote = match wrote {
                    Ok(wrote) => wrote,
                    Err(why) => {
                        let line = format!("home: places of others aren't stored just now: {why}");
                        if self.said.insert(line.clone()) {
                            self.lines.push(line);
                        }
                        return self.later(cells, now.plus(EVERY), true);
                    }
                };
                eprintln!("TRACE written of {}: {cells:?}: {wrote:?}", at.0);
                self.counts.stored += wrote.stored.len() as u64;
                self.counts.bytes += wrote.bytes;
                let done: BTreeSet<CellKey> =
                    wrote.stored.iter().map(|c| c.0).chain(wrote.older.iter().copied()).collect();
                let mut who: BTreeSet<MemberKey> = [from].into();
                for c in &done {
                    if self.todo.get(c).is_some_and(|t| t.at <= at) {
                        self.dealt.insert(*c);
                        who.extend(self.todo.remove(c).into_iter().flat_map(|t| t.from));
                    }
                }
                // Of these the file has a newer state: nothing that they had before is missing in it.
                for left in self.of.values_mut().filter_map(|r| r.all.as_mut()?.left.as_mut()) {
                    left.retain(|c| !wrote.older.contains(c));
                }
                for m in who {
                    self.are_stored(s.line, m, &wrote.stored, storing);
                }
                let left: Vec<CellKey> = cells.into_iter().filter(|c| !done.contains(c)).collect();
                // Of several, nobody knows whose the missing files are: each by itself tells, and the others are stored.
                let several = left.len() > 1 && !wrote.files.is_empty();
                self.later(left.iter().copied(), if several { now } else { now.plus(EVERY) }, true);
                if !wrote.files.is_empty() {
                    if let [one] = left[..] {
                        let without = Without { files: wrote.files.clone(), again: now.plus(EVERY) };
                        self.without.insert(one, without);
                    }
                    self.files.push((from, wrote.files));
                }
            }
        }
    }

    /// `cells` are on the disk, each with its hash: `of` is told. Whoever is waited for nothing more that they had before they were asked
    /// first is told that too.
    fn are_stored(&mut self, line: LineId, of: MemberKey, cells: &[(CellKey, Hash)], storing: &mut Storing) {
        if !cells.is_empty() {
            storing.say_stored(line, of, cells);
        }
        for (m, r) in &mut self.of {
            let Some(All { at, left: Some(left), .. }) = &mut r.all else { continue };
            cells.iter().for_each(|(c, _)| _ = left.remove(c));
            if left.is_empty() {
                storing.say_all_stored(line, *m, *at);
                r.all = None;
                self.told = true;
            }
        }
    }

    fn compare(&mut self, now: HostTime, file: &FileSide) {
        let mut of: BTreeMap<MemberKey, Vec<CellIs>> = BTreeMap::new();
        for t in self.todo.values_mut().filter(|t| t.stage == Stage::Compare && now >= t.not_before) {
            let Some(is) = t.is else { continue };
            of.entry(t.from[0]).or_default().push(is);
            t.stage = Stage::Comparing;
        }
        of.into_iter().for_each(|(of, cells)| file.ask_far(FarAsk::Differ { of, cells }));
    }

    fn fetch(&mut self, s: &Step<'_>, d: &mut Diverge) {
        let late: Vec<MemberKey> =
            self.of.iter().filter(|(_, r)| r.comes.is_some_and(|t| s.now >= t)).map(|(m, _)| *m).collect();
        for m in late {
            if let Some(r) = self.of.get_mut(&m) {
                r.comes = None;
            }
            // Those of them that came are waiting, or being written.
            let came: BTreeSet<CellKey> = (self.waits.iter().flat_map(|w| w.cells.iter().map(|c| c.0)))
                .chain(self.writes.values().flat_map(|w| w.cells.iter().copied()))
                .collect();
            let theirs = self.todo.iter().filter(|(c, t)| t.from[0] == m && !came.contains(c));
            let theirs: Vec<CellKey> = theirs.map(|(c, _)| *c).collect();
            eprintln!("TRACE nothing came for {theirs:?}");
            self.later(theirs, s.now, false);
        }
        let mut of: BTreeMap<MemberKey, Vec<(CellKey, bool)>> = BTreeMap::new();
        let is_due =
            |c: &CellKey, t: &Todo| t.stage == Stage::Fetch && s.now >= t.not_before && !self.without.contains_key(c);
        for (c, t) in self.todo.iter().filter(|(c, t)| is_due(c, t)) {
            let all = of.entry(t.from[0]).or_default();
            if all.is_empty() || all.len() < AT_ONCE && !t.alone && !all[0].1 {
                all.push((*c, t.alone));
            }
        }
        for (m, cells) in of {
            let Some(r) = self.of.get_mut(&m).filter(|r| r.comes.is_none()) else { continue };
            if !d.storing().may_ask(&m, s.now) {
                continue;
            }
            let cells: Vec<CellKey> = cells.into_iter().map(|c| c.0).collect();
            d.cells().ask_far(s.line, m, &cells, s.now);
            eprintln!(
                "TRACE fetch at {:.1} of {}: {} cells {:?}",
                s.now.0 as f64 / 1e9,
                m.0[0],
                cells.len(),
                cells.iter().map(|c| (c.level, c.c)).collect::<Vec<_>>()
            );
            r.comes = Some(s.now.plus(COMES));
            for c in &cells {
                if let Some(t) = self.todo.get_mut(c) {
                    t.stage = Stage::UnderWay;
                }
            }
        }
    }

    /// Asks whoever is due what has changed, and the file for what it has where somebody told all of theirs.
    fn ask(&mut self, s: &Step<'_>, storing: &mut Storing, file: &FileSide) {
        let own = s.all.range(&s.me).and_then(Range::centres);
        for (m, range) in s.all.ranges() {
            // Whoever is at the same place has nothing else.
            let same = range.centres().is_some() && range.centres() == own;
            if *m == s.me || !s.linked.contains(m) || s.apart.contains(m) || same {
                continue;
            }
            let r = self.of.entry(*m).or_insert_with(|| Round {
                since: None,
                on: None,
                asked: s.now,
                // Not all at once.
                next: s.now.plus(Duration::from_millis(4 * u64::from(m.0[0]))),
                range: range.clone(),
                telling: None,
                all: None,
                comes: None,
                here: BTreeMap::new(),
            });
            if r.range != *range {
                // They may have been the last one there.
                r.range = range.clone();
                r.next = r.next.min(r.asked.plus(SOON));
            }
            if let Some(all) = r.all.as_mut().filter(|a| a.left.is_none() && s.now >= a.ask) {
                file.ask_far(FarAsk::Held { of: *m, range: Box::new(range.clone()) });
                // Until the answer: nothing that is stored empties it.
                all.left = Some([EVERYTHING].into());
            }
            if s.now >= r.next && storing.may_ask(m, s.now) {
                storing.ask(s.line, *m, (r.since, r.on), s.now);
                eprintln!(
                    "TRACE asks at {:.1}: {} to do, waits {}, writes {}, comes {:?}",
                    s.now.0 as f64 / 1e9,
                    self.todo.len(),
                    self.waits.len(),
                    self.writes.len(),
                    r.comes
                );
                for (c, t) in &self.todo {
                    eprintln!(
                        "TRACE todo {:?}/{:?}: {:?} from {} not before {:.1} alone {} without {}",
                        c.level,
                        c.c,
                        t.stage,
                        t.from.len(),
                        t.not_before.0 as f64 / 1e9,
                        t.alone,
                        self.without.contains_key(c)
                    );
                }
                (r.asked, r.next) = (s.now, s.now.plus(EVERY));
                self.counts.asked += 1;
            }
        }
    }
}

/// Whether the cell is in this world, right or not. The largest ones are in everybody's, so nobody is asked for them.
fn is_loaded(w: &WorldSnapshot, cell: &CellKey) -> bool {
    w.holds_cell(cell)
}

fn add(todo: &mut BTreeMap<CellKey, Todo>, from: MemberKey, is: CellIs, at: Frame, now: HostTime) {
    match todo.get_mut(&is.cell) {
        // Two have the same.
        Some(t) if t.is == Some(is) => {
            if !t.from.contains(&from) {
                t.from.push(from);
            }
        }
        _ => {
            let new = Todo { from: vec![from], is: Some(is), at, stage: Stage::Compare, not_before: now, alone: false };
            todo.insert(is.cell, new);
        }
    }
}

/// The returns that the state of `at` contains, by the domain's steps.
fn returns(ends: &Ends, at: Frame, steps_before: u64) -> Past {
    let again = ends.iter().filter_map(|(m, g)| Some((m, g.again.filter(|f| *f <= at)?)));
    again.map(|(m, f)| (m, steps_before.saturating_add(f.0))).collect()
}
