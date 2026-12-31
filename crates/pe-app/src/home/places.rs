//! (Regions, step S; `42-opening-a-part.md` 4) The file of the domain that this session was opened from, as the giver of places that
//! nobody online has: it reads them, on a thread of its own, says what may go from memory since it is on the disk, and is told
//! where time runs and where it stopped.
//!
//! - **A place is read as this session saved it last.** The file is the saver's ([`super::Saver`]), which has it locked while it
//!   saves, so a place is never read from half a save.
//! - **What can't be read counts as nowhere to be had,** and the rest of the domain goes on.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use pe_seams::presence::walking::{ForTheDisk, Zone};
use pe_seams::presence::{Going, Range, Trail};
use pe_seams::{BuildPlace, CellIs, CellKey, Frame, Hash, HostTime, MemberKey, NotPutIn, Places, Pos, Replica, Sealed};
use pe_world::WorldSnapshot;
use pe_world::content::Unsaved;
use pe_world::here::Known;
use pe_world::presence::{Copied, Start};
use pe_world::savelog::{FromFar, Note, Past, Told, Until};

use super::Job;
use super::growing::{FarWrote, Running};
use crate::walking::{Elsewhere, Lost, Step, Stood};

/// Whether a cell is one of those that come with a cube asked for with all in it.
pub type Holds = Arc<dyn Fn(&CellKey) -> bool + Send + Sync>;

/// Cells that are wanted from the file.
pub struct Ask {
    /// Given back with the answer.
    pub id: u64,
    /// Cubes, each alone or with every smaller cell in it that `holds` says yes to.
    pub cells: Vec<(CellKey, bool)>,
    pub holds: Holds,
    /// Which of the cells that come with them stay out: somebody else has them, or they are asked for otherwise.
    pub leave: Holds,
    /// The world as it runs: who is in it, its settings and its scripts.
    pub now: Arc<WorldSnapshot>,
    pub build: BuildPlace,
}

/// A place as it was saved, for the replica ([`pe_seams::Places::wake`]).
pub struct Stored {
    /// Its cells, and whether anything smaller lies in each.
    pub cells: Vec<(CellKey, Known)>,
    /// The domain's step at which time stopped there ([`pe_world::World::steps`]).
    pub stopped: u64,
    /// The hash of each of its cells that hold anything, as it was saved.
    pub hashes: BTreeMap<CellKey, Hash>,
    /// How many of its piles start awake, since they don't fit.
    pub awake: usize,
    pub place: Sealed,
}

pub struct Answer {
    pub id: u64,
    pub place: Result<Stored, Unread>,
}

/// Why a place couldn't be read, for the console.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unread {
    pub why: String,
    /// Reading it again won't help: something in the file is wrong. Otherwise another program may only have it open just now.
    pub for_good: bool,
    /// The file has no table of contents before the session's first save.
    pub not_yet: bool,
}

impl Unread {
    pub(super) fn now(why: impl ToString) -> Unread {
        Unread { why: why.to_string(), for_good: false, not_yet: false }
    }

    pub(super) fn for_good(why: impl ToString) -> Unread {
        Unread { for_good: true, ..Unread::now(why) }
    }

    pub(super) fn not_yet(why: impl ToString) -> Unread {
        Unread { not_yet: true, ..Unread::now(why) }
    }
}

impl std::fmt::Display for Unread {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.why)
    }
}

/// Something for the far places that the file stores ([`crate::storing`]). Each is answered, in the order asked.
pub enum FarAsk {
    /// Which of these cells the file has otherwise.
    Differ { of: MemberKey, cells: Vec<CellIs> },
    /// Which cells the file has in the range of somebody, who has told of all theirs.
    Held { of: MemberKey, range: Box<Range> },
    /// Cells to be written, once they are checked. `asked`: the domain's step at which others had them newer than this machine.
    Write { id: u64, told: Vec<Told>, given: ForTheDisk, asked: u64 },
}

pub enum FarAnswer {
    /// Whether each of them differs. Not `done`: the file can't say it now.
    Differ {
        of: MemberKey,
        cells: Vec<(CellIs, bool)>,
        done: bool,
    },
    /// `None`: the same.
    Held {
        of: MemberKey,
        cells: Option<Vec<CellKey>>,
    },
    Written {
        id: u64,
        wrote: Result<FarWrote, String>,
    },
}

/// Up to when the file has the places of others as they were, though its states of them are older: whoever was there has told that nothing
/// changed since (`47-storing-far-places.md` 5). For one session.
#[derive(Debug, Default)]
pub struct AsTold {
    /// Each player's last frame of which all that they named is dealt with, but for `not`.
    pub to: BTreeMap<MemberKey, Frame>,
    /// Cells that were named and aren't in the file as they were.
    pub not: BTreeSet<CellKey>,
}

impl AsTold {
    /// Whether the file has this cell as `who` left it at `f`.
    fn has(&self, cell: &CellKey, who: &MemberKey, f: Frame) -> bool {
        !self.not.contains(cell) && self.to.get(who).is_some_and(|to| f <= *to)
    }

    /// The last frame at which somebody else had this cell and which the file has it from. `None` if it doesn't have what they did last, or
    /// nobody has told of it.
    fn as_of(&self, cell: &CellKey, trail: &Trail) -> Option<Frame> {
        if self.not.contains(cell) {
            return None;
        }
        self.to.iter().filter_map(|(m, to)| trail.last_by(m, cell, to.next())).max()
    }
}

enum Work {
    Place(Ask),
    Far(FarAsk),
    /// All of the home's files are to be kept as they are now.
    PutAside,
}

/// What the saver knows for the other side.
#[derive(Default)]
pub(super) struct Shared {
    /// The newest state of which all is in the file, but for the cells that were left out.
    saved: Mutex<Option<(Arc<WorldSnapshot>, BTreeSet<CellKey>)>>,
    /// Places can be read from the file by themselves ([`Running::gives_places`]).
    gives: std::sync::atomic::AtomicBool,
    /// Said since the last save.
    notes: Mutex<Vec<Note>>,
    /// The returns that the running world contains.
    past: Mutex<Past>,
    /// How often something from others was written, and the copy of the home's files that was made last, with that number then.
    from_others: std::sync::atomic::AtomicU64,
    aside: Mutex<Option<(u64, PathBuf)>>,
}

impl Shared {
    /// All of `snap` is in the file, but for these cells.
    pub(super) fn is_saved(&self, snap: &Arc<WorldSnapshot>, but: &BTreeSet<CellKey>) {
        *self.saved.lock().unwrap_or_else(PoisonError::into_inner) = Some((snap.clone(), but.clone()));
    }

    /// After whatever was written.
    pub(super) fn gives(&self, r: &Running) {
        self.gives.store(r.gives_places(), std::sync::atomic::Ordering::SeqCst);
    }

    /// Those of them that a state of this step contains.
    pub(super) fn past(&self, step: u64) -> Past {
        let past = self.past.lock().unwrap_or_else(PoisonError::into_inner);
        past.iter().filter(|(_, s)| *s <= step).copied().collect()
    }

    pub(super) fn take_notes(&self) -> Vec<Note> {
        std::mem::take(&mut *self.notes.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// Notes of a save that failed, for the next one, before those said meanwhile.
    pub(super) fn put_back(&self, mut notes: Vec<Note>) {
        let mut later = self.notes.lock().unwrap_or_else(PoisonError::into_inner);
        notes.append(&mut later);
        *later = notes;
    }
}

/// The simulation's end of it ([`super::Saver::file`]).
pub struct FileSide {
    job: Arc<Job>,
    asks: Sender<Work>,
    answers: Receiver<Answer>,
    far: Receiver<FarAnswer>,
    aside: Receiver<Result<PathBuf, String>>,
    known: Arc<Mutex<AsTold>>,
}

impl FileSide {
    pub(super) fn start(job: Arc<Job>) -> io::Result<FileSide> {
        let ((asks, asked), (says, answers), (says_far, far)) = (channel::<Work>(), channel(), channel());
        let (says_aside, aside) = channel();
        let j = job.clone();
        std::thread::Builder::new().name("pe-home-read".into()).spawn(move || {
            for work in asked {
                let heard = match work {
                    Work::Place(ask) => says.send(Answer { id: ask.id, place: j.place(ask) }).is_ok(),
                    Work::Far(ask) => says_far.send(j.far(ask)).is_ok(),
                    Work::PutAside => says_aside.send(j.put_aside()).is_ok(),
                };
                if !heard {
                    break;
                }
            }
        })?;
        Ok(FileSide { job, asks, answers, far, aside, known: Default::default() })
    }

    /// Asks for a place. The answer comes with [`FileSide::answers`], in the order asked.
    pub fn ask(&self, ask: Ask) {
        // It ends only with this end of it.
        let _ = self.asks.send(Work::Place(ask));
    }

    pub fn ask_far(&self, ask: FarAsk) {
        let _ = self.asks.send(Work::Far(ask));
    }

    /// Asks for a copy of all that the home has now, as its files are. Where it is, or why there is none, comes with
    /// [`FileSide::aside`].
    fn put_aside(&self) {
        let _ = self.asks.send(Work::PutAside);
    }

    fn aside(&self) -> Option<Result<PathBuf, String>> {
        self.aside.try_iter().last()
    }

    /// What the file has of others' places ([`AsTold`]).
    pub fn known(&self) -> std::sync::MutexGuard<'_, AsTold> {
        self.known.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn far_answers(&self) -> Vec<FarAnswer> {
        self.far.try_iter().collect()
    }

    /// The returns that the running world contains, for the next saves.
    pub fn set_past(&self, past: Past) {
        *self.job.file.past.lock().unwrap_or_else(PoisonError::into_inner) = past;
    }

    /// The answers there are by now.
    pub fn answers(&self) -> Vec<Answer> {
        self.answers.try_iter().collect()
    }

    /// The newest state of which all is in the file, but for these cells, which others had newer. `None`: nothing was saved yet.
    pub fn saved(&self) -> Option<(Arc<WorldSnapshot>, BTreeSet<CellKey>)> {
        self.job.file.saved.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Whether a place that is in the file can be read from it just now.
    pub fn gives_places(&self) -> bool {
        self.job.file.gives.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Says from when or until when time runs in some cells, for the next save.
    pub fn note(&self, notes: impl IntoIterator<Item = Note>) {
        self.job.file.notes.lock().unwrap_or_else(PoisonError::into_inner).extend(notes);
    }
}

impl Job {
    fn far(&self, ask: FarAsk) -> FarAnswer {
        // While another world is shown, none of this is of this domain.
        let with = |f: &mut dyn FnMut(&mut Running) -> Result<(), String>| -> Result<(), String> {
            let mut running = self.running().map_err(|e| e.to_string())?;
            self.hold.free().ok_or("another world is shown")?;
            let r = running.as_mut().ok_or("the home isn't open")?;
            let done = f(r);
            self.file.gives(r);
            done
        };
        match ask {
            FarAsk::Differ { of, cells } => {
                let mut differ = Vec::new();
                let done = with(&mut |r| {
                    differ = r.differs(&self.store, &cells)?;
                    Ok(())
                });
                differ.resize(cells.len(), true);
                FarAnswer::Differ { of, cells: cells.into_iter().zip(differ).collect(), done: done.is_ok() }
            }
            FarAsk::Held { of, range } => {
                let mut held = Vec::new();
                let done = with(&mut |r| {
                    held = r.held_in(&self.store, &|c| range.holds(c))?;
                    Ok(())
                });
                FarAnswer::Held { of, cells: done.ok().map(|()| held) }
            }
            FarAsk::Write { id, told, given, asked } => {
                let write = || {
                    // Before the file is held: it takes the longest.
                    let given = given()?.downcast::<FromFar>().map_err(|_| "it isn't for the file")?;
                    let mut wrote = FarWrote::default();
                    with(&mut |r| {
                        // How old what this machine had is was said before, and not saved yet.
                        r.note(&self.file.take_notes());
                        let far = r.far(&self.store, &given, &told, asked);
                        // One that failed may have written a part of it.
                        if far.as_ref().map_or(true, |w| w.bytes > 0) {
                            self.file.from_others.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        }
                        wrote = far?;
                        Ok(())
                    })?;
                    Ok(wrote)
                };
                FarAnswer::Written { id, wrote: write() }
            }
        }
    }

    /// Nothing is written meanwhile. It costs a copy of the last file, and a name for each of the others, which never change. One copy does for
    /// all that can't be read, until others' states are written again: only those are newer than what this machine has.
    fn put_aside(&self) -> Result<PathBuf, String> {
        let _running = self.running.lock().unwrap_or_else(PoisonError::into_inner);
        let written = self.file.from_others.load(std::sync::atomic::Ordering::SeqCst);
        let mut last = self.file.aside.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((_, at)) = last.as_ref().filter(|(then, at)| *then == written && at.is_dir()) {
            return Ok(at.clone());
        }
        let at = self.store.keep_all().map_err(|e| e.to_string())?;
        *last = Some((written, at.clone()));
        Ok(at)
    }

    fn place(&self, ask: Ask) -> Result<Stored, Unread> {
        let Ask { cells, holds, leave, now, build, .. } = ask;
        #[cfg(test)]
        if self.refuses.load(std::sync::atomic::Ordering::Acquire) {
            return Err(Unread::for_good("a test wants it so"));
        }
        let mut saved = {
            let mut running = self.running().map_err(Unread::now)?;
            let r = running.as_mut().ok_or_else(|| Unread::now("the home isn't open"))?;
            r.place(&now, &cells, &*holds)?
        };
        // What is here already stays, right or not: one that others had newer is asked for alone, and takes the place of it.
        let here = |c: &CellKey| !now.is_whole() && now.cell_since(c).is_some();
        saved.cells.retain(|(c, _)| !leave(c) && (cells.contains(&(*c, false)) || !here(c)));
        saved.replaces = saved.cells.iter().any(|(c, _)| here(c));
        if saved.replaces {
            // Each smaller cell there has an age of its own.
            saved.cells.iter_mut().for_each(|(_, known)| known.within = false);
        }
        let (cells, stopped) = (saved.cells.clone(), saved.world.steps());
        let hashes = saved.hashes();
        let (place, awake) = build(Box::new(saved)).map_err(Unread::for_good)?;
        Ok(Stored { cells, stopped, hashes, awake, place })
    }
}

/// Whether the state of a cell from this step of the domain on is lost: somebody else was there since.
pub type Lose = Arc<dyn Fn(&CellKey, u64) -> bool + Send + Sync>;

/// Which cells of a cube are asked for, and what is known of them.
#[derive(Clone)]
pub struct Which {
    pub holds: Holds,
    pub leave: Holds,
    /// Whether somebody else was in a cell after this step of the domain, so that the file's copy isn't the last state of it.
    pub lost: Lose,
    /// Nobody is there: it is put in as it stands, and not woken.
    pub stands: bool,
    /// For whom, and what of a cube they want: if it has to be read again, who was where is looked up anew.
    pub whose: Option<(MemberKey, Arc<Zone>)>,
}

/// The moment of [`Fetches::step`].
pub struct Moment<'a> {
    /// The replica's next to step.
    pub frame: Frame,
    pub now: HostTime,
    /// A frame before which nobody can come anywhere any more: as of that one what stands goes in, so whoever comes wakes it.
    pub as_of: Option<Frame>,
    /// Whether somebody is present in a cell.
    pub there: &'a dyn Fn(&CellKey) -> bool,
}

/// How long after each try a cell that couldn't be read is tried again: mostly another program had the file open for a moment. Until the last
/// one has failed it counts as on its way.
const READ_AGAIN: [Duration; 4] =
    [Duration::from_secs(1), Duration::from_secs(2), Duration::from_secs(4), Duration::from_secs(4)];
/// How soon again before the session's first save, which doesn't count as a try.
const NOT_YET: Duration = Duration::from_secs(1);
/// How long it is left alone after that.
const LEFT_ALONE: Duration = Duration::from_secs(60);
/// How long until it is tried again to put the home's files aside.
const ASIDE_AGAIN: Duration = Duration::from_secs(60);
/// How long a place that can't be put in standing is left until somebody comes to it.
const NOT_STANDING: Duration = Duration::from_secs(30);
/// How often a place is woken anew, since it came too late.
const TRIES: u32 = 5;

/// Places on their way from the file into the running world.
pub struct Fetches {
    file: FileSide,
    under_way: BTreeMap<u64, UnderWay>,
    asked: u64,
    /// Cells that couldn't be read, how often, and when they are asked for again.
    again: Vec<(HostTime, (CellKey, bool), Which)>,
    /// By the cell, and whether it was to stand there.
    tries: BTreeMap<(CellKey, bool), usize>,
    /// Cells that couldn't be had, and until when they aren't asked for again.
    left_alone: BTreeMap<CellKey, HostTime>,
    /// Those of them since [`Fetches::take_given_up`].
    given_up: Vec<CellKey>,
    counts: FetchCounts,
    said: Vec<String>,
    /// Cells that came without their real state.
    starts: Vec<Start>,
    /// Those of them where nobody is.
    stood: Vec<Stood>,
    /// Cells that can't be put in standing, and until when that isn't tried again.
    not_standing: BTreeMap<CellKey, HostTime>,
    /// All that came, each with all in it if so said.
    came: Vec<(CellKey, bool)>,
    /// What isn't ready is waited for: on scripted time (tests).
    waits: bool,
}

/// What came from the file so far, for the log and the harness.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FetchCounts {
    pub places: u64,
    pub things: u64,
    pub failed: u64,
    /// Places that were woken anew, since the frame they were woken at was gone.
    pub late: u64,
}

struct UnderWay {
    cells: Vec<(CellKey, bool)>,
    which: Which,
    tries: u32,
    /// What came from the file, and the frame at which time goes on there. It counts as missed up to then.
    stored: Option<(Stored, Frame)>,
    /// Its minute is being stepped.
    waking: Option<Receiver<Option<Sealed>>>,
}

impl Fetches {
    pub fn new(file: FileSide) -> Fetches {
        Fetches {
            file,
            under_way: BTreeMap::new(),
            asked: 0,
            again: Vec::new(),
            tries: BTreeMap::new(),
            left_alone: BTreeMap::new(),
            given_up: Vec::new(),
            counts: FetchCounts::default(),
            said: Vec::new(),
            starts: Vec::new(),
            stood: Vec::new(),
            not_standing: BTreeMap::new(),
            came: Vec::new(),
            waits: false,
        }
    }

    /// Whatever is asked for is ready by the next tick, however long that takes: for a test on scripted time.
    #[cfg(test)]
    pub(crate) fn waiting(self) -> Fetches {
        Fetches { waits: true, ..self }
    }

    pub fn counts(&self) -> FetchCounts {
        self.counts
    }

    /// Lines for the console.
    pub fn take_lines(&mut self) -> Vec<String> {
        std::mem::take(&mut self.said)
    }

    /// The cells that came since the last call without their real state ([`Which::lost`]).
    pub fn take_starts(&mut self) -> Vec<Start> {
        std::mem::take(&mut self.starts)
    }

    /// The cells that came since the last call without their real state, for places where nobody is.
    pub fn take_stood(&mut self) -> Vec<Stood> {
        std::mem::take(&mut self.stood)
    }

    /// The cells that came since the last call, each with all in it if so said.
    pub fn take_came(&mut self) -> Vec<(CellKey, bool)> {
        std::mem::take(&mut self.came)
    }

    pub fn file(&self) -> &FileSide {
        &self.file
    }

    /// Whether this cell is on its way, or a cube around it is with all that is wanted in it.
    pub fn is_coming(&self, cell: &CellKey) -> bool {
        let brings = |(c, within): &(CellKey, bool)| c == cell || *within && lies_in(cell, c);
        self.under_way.values().any(|u| u.cells.iter().any(brings)) || self.again.iter().any(|(_, c, _)| brings(c))
    }

    /// The same of what stands in it, or of what runs.
    fn is_coming_so(&self, cell: &CellKey, stands: bool) -> bool {
        let brings = |(c, within): &(CellKey, bool)| c == cell || *within && lies_in(cell, c);
        self.under_way.values().any(|u| u.which.stands == stands && u.cells.iter().any(brings))
            || self.again.iter().any(|(_, c, which)| which.stands == stands && brings(c))
    }

    /// Those that couldn't be read and are to be asked for once more now.
    pub fn due(&mut self, now: HostTime) -> Vec<((CellKey, bool), Which)> {
        self.again.extract_if(.., |(at, ..)| *at <= now).map(|(_, cube, which)| (cube, which)).collect()
    }

    /// The cells since the last call that can't be read, however often it was tried.
    pub fn take_given_up(&mut self) -> Vec<CellKey> {
        std::mem::take(&mut self.given_up)
    }

    /// Fetches a cube, alone or with all in it that `holds` says yes to, but for those that `leave` names. Whether it comes: not
    /// if it couldn't be had lately.
    pub fn want(
        &mut self,
        cube: (CellKey, bool),
        which: Which,
        world: &Arc<WorldSnapshot>,
        replica: &mut dyn Places,
        now: HostTime,
    ) -> bool {
        self.left_alone.retain(|_, until| now < *until);
        if self.left_alone.contains_key(&cube.0) {
            return false;
        }
        self.not_standing.retain(|_, until| now < *until);
        if which.stands && self.not_standing.contains_key(&cube.0) {
            return false;
        }
        if !self.is_coming_so(&cube.0, which.stands) {
            self.asked += 1;
            let (id, cells) = (self.asked, vec![cube]);
            let (holds, leave) = (which.holds.clone(), which.leave.clone());
            self.file.ask(Ask { id, cells: cells.clone(), holds, leave, now: world.clone(), build: replica.builds() });
            self.under_way.insert(id, UnderWay { cells, which, tries: 0, stored: None, waking: None });
        }
        true
    }

    /// Takes in what is ready.
    pub fn step(&mut self, replica: &mut dyn Places, m: &Moment<'_>) {
        let (frame, now) = (m.frame, m.now);
        // Not only when something is wanted: nobody asks for a cell as long as it is said not to be here.
        self.left_alone.retain(|_, until| now < *until);
        let mut answers = self.file.answers();
        let left = |u: &UnderWay| u.stored.is_none();
        while self.waits && self.under_way.values().filter(|u| left(u)).count() > answers.len() {
            answers.extend(self.file.answers.recv_timeout(Duration::from_secs(60)));
        }
        for a in answers {
            let stored = match a.place {
                Ok(stored) => {
                    if let Some(u) = self.under_way.get(&a.id) {
                        u.cells.iter().for_each(|(c, _)| _ = self.tries.remove(&(*c, u.which.stands)));
                    }
                    stored
                }
                Err(why) => {
                    self.fail(a.id, &why, now);
                    continue;
                }
            };
            if stored.awake > 0 {
                let line = "pile(s) from the file don't fit their things, so they start awake";
                self.said.push(format!("home: {} {line}", stored.awake));
            }
            let Some(u) = self.under_way.get_mut(&a.id) else { continue };
            if stored.cells.is_empty() {
                // All of it stays out.
                self.under_way.remove(&a.id);
                continue;
            }
            // Nobody else has this place, so the frame is this machine's to choose.
            let wakes = Frame(frame.0 + 1);
            if !u.which.stands {
                replica.keep_state(wakes);
            }
            u.stored = Some((stored, wakes));
        }
        let ids: Vec<u64> = self.under_way.keys().copied().collect();
        for id in ids {
            if self.under_way.get(&id).is_some_and(|u| u.which.stands) {
                self.stand(id, replica, m);
            } else if let Err(why) = self.bring(id, replica, frame) {
                self.fail(id, &Unread::now(why), now);
            }
        }
    }

    /// A place where nobody is goes in as it stands. If somebody has come there meanwhile, it is asked for again, to be woken.
    fn stand(&mut self, id: u64, replica: &mut dyn Places, m: &Moment<'_>) {
        let Some(u) = self.under_way.get_mut(&id) else { return };
        let (Some((stored, _)), Some(at)) = (&u.stored, m.as_of) else { return };
        if stored.cells.iter().any(|(c, _)| (m.there)(c)) {
            self.under_way.remove(&id);
            return;
        }
        let real = |c: &CellKey| !(u.which.lost)(c, stored.stopped);
        match replica.stands(&stored.place, at, &real).map(|place| replica.put_in(place)) {
            Some(Ok(things)) => {
                self.counts.places += 1;
                self.counts.things += things as u64;
                self.came.extend(stored.cells.iter().map(|(c, k)| (*c, k.within)));
                self.stood.extend(stored.cells.iter().filter(|(c, _)| !real(c)).map(|(c, _)| Stood {
                    cell: *c,
                    hash: stored.hashes.get(c).copied().unwrap_or(Hash::ZERO),
                    step: stored.stopped,
                }));
            }
            Some(Err(NotPutIn::When)) if u.tries < TRIES => {
                u.tries += 1;
                return;
            }
            Some(Err(NotPutIn::Whole)) => {}
            // It waits until somebody comes.
            _ => self.not_standing.extend(u.cells.iter().map(|(c, _)| (*c, m.now.plus(NOT_STANDING)))),
        }
        self.under_way.remove(&id);
    }

    fn bring(&mut self, id: u64, replica: &mut dyn Places, frame: Frame) -> Result<(), &'static str> {
        let Some(u) = self.under_way.get_mut(&id) else { return Ok(()) };
        let Some((stored, wakes)) = &mut u.stored else { return Ok(()) };
        let Some(waking) = &u.waking else {
            // The state it goes on from is there once that frame is stepped.
            if *wakes >= frame {
                return Ok(());
            }
            let since = frame.0.saturating_sub(wakes.0);
            if since < u64::from(crate::walking::LEANS) && replica.waits_for(&stored.place, *wakes) {
                return Ok(());
            }
            match replica.wake(&stored.place, *wakes) {
                Some(run) => {
                    let (says, woken) = channel();
                    let spawned = std::thread::Builder::new().name("pe-home-wake".into()).spawn(move || {
                        crate::world::step_back();
                        let _ = says.send(run());
                    });
                    spawned.map_err(|_| "no thread for it")?;
                    u.waking = Some(woken);
                }
                None => again((&mut u.tries, wakes), replica, frame, &mut self.counts)?,
            }
            return Ok(());
        };
        let woken = if self.waits {
            waking.recv_timeout(Duration::from_secs(60)).map_err(|_| TryRecvError::Disconnected)
        } else {
            waking.try_recv()
        };
        let woken = match woken {
            Ok(Some(woken)) => woken,
            Ok(None) | Err(TryRecvError::Disconnected) => return Err("what happened there since couldn't be stepped"),
            Err(TryRecvError::Empty) => return Ok(()),
        };
        match replica.put_in(woken) {
            Ok(things) => {
                self.counts.places += 1;
                self.counts.things += things as u64;
                // From now on time runs there.
                let runs = |(c, k): &(CellKey, Known)| Note::new(*c, Until::Last, k.within);
                self.file.note(stored.cells.iter().map(runs));
                self.came.extend(stored.cells.iter().map(|(c, k)| (*c, k.within)));
                self.starts.extend(stored.cells.iter().filter(|(c, _)| (u.which.lost)(c, stored.stopped)).map(
                    |(c, _)| {
                        let hash = stored.hashes.get(c).copied().unwrap_or(Hash::ZERO);
                        Start::Copy { cell: *c, copy: Copied { hash, step: stored.stopped } }
                    },
                ));
                self.under_way.remove(&id);
                Ok(())
            }
            Err(NotPutIn::When) => {
                u.waking = None;
                again((&mut u.tries, wakes), replica, frame, &mut self.counts)
            }
            Err(NotPutIn::Whole) => {
                self.under_way.remove(&id);
                Ok(())
            }
            Err(NotPutIn::NoPlace) => Err("the replica doesn't know it"),
        }
    }

    fn fail(&mut self, id: u64, why: &Unread, now: HostTime) {
        let Some(u) = self.under_way.remove(&id) else { return };
        let mut over = false;
        for cube in &u.cells {
            let key = (cube.0, u.which.stands);
            let tries = self.tries.entry(key).or_default();
            match READ_AGAIN.get(*tries).filter(|_| !why.for_good) {
                _ if why.not_yet => self.again.push((now.plus(NOT_YET), *cube, u.which.clone())),
                Some(after) => {
                    *tries += 1;
                    self.again.push((now.plus(*after), *cube, u.which.clone()));
                }
                None => {
                    self.tries.remove(&key);
                    self.given_up.push(cube.0);
                    over = true;
                }
            }
        }
        if !over {
            return;
        }
        self.counts.failed += 1;
        let first = u.cells.first().map(|(c, _)| c);
        self.said.push(format!(
            "home: {} cells couldn't be fetched from the file, the first {first:?}: {why}",
            u.cells.len()
        ));
        self.left_alone.extend(u.cells.iter().map(|(c, _)| (*c, now.plus(LEFT_ALONE))));
    }
}

/// The state of the frame it was to be woken at is gone, so it goes on from the next one instead.
fn again(
    (tries, wakes): (&mut u32, &mut Frame),
    replica: &mut dyn Places,
    frame: Frame,
    counts: &mut FetchCounts,
) -> Result<(), &'static str> {
    *tries += 1;
    if *tries > TRIES {
        return Err("it always came too late");
    }
    counts.late += 1;
    *wakes = Frame(frame.0 + 1);
    replica.keep_state(*wakes);
    Ok(())
}

/// Whether `inner` is `outer` or lies in it.
fn lies_in(inner: &CellKey, outer: &CellKey) -> bool {
    let up = outer.level - inner.level;
    up >= 0 && (0..3).all(|a| inner.c[a] >> up.min(127) == outer.c[a])
}

/// How long a cell that was fetched for another player stays here for them, after they last asked.
const FOR_THEM: Duration = Duration::from_secs(30);

/// The cells that are here for a player who arrives at `at`, in a domain in which something is gone once it looks that small: as if they had
/// signed that they are there. `None` if that is no place in the world, or if they would be everywhere.
pub(super) fn first_zone(at: Pos, angle: u32) -> Option<Zone> {
    let pe_seams::presence::Reach::Cells(cells) = pe_seams::presence::Reach::of_angle(angle) else { return None };
    let going = Going { at, speed: 0.0, scale: 1.0 };
    let centres = going.signs(None, Frame(0), pe_seams::SimRate::DEFAULT.hz())?;
    Some(Zone { centres, cells: cells + crate::walking::WANTED })
}

/// Whether the home's file gets a table of contents, and with it gives places and stores those of others: where members send each other only
/// what concerns the other, or what friends do far from its owner would be in no file. `PE_HOME_TABLES` says otherwise, for a trial.
pub fn is_on() -> bool {
    match std::env::var("PE_HOME_TABLES").as_deref().map(str::trim) {
        Ok("1") => true,
        Ok("0") => false,
        _ => crate::genesis::parts_only(),
    }
}

/// Whether a place may go from memory once it is stored. Never where everybody holds the whole domain
/// ([`pe_world::here::SOME_LACK_PARTS`] off): what went would be missing in the next save, so `PE_LET_GO=1` changes nothing there,
/// and the log says so.
pub fn lets_go() -> bool {
    let asked = std::env::var("PE_LET_GO").is_ok_and(|v| v.trim() == "1");
    if asked && !pe_world::here::SOME_LACK_PARTS {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            crate::err!("PE_LET_GO=1 is ignored: every player holds the whole domain, and no place goes from memory")
        });
        return false;
    }
    asked
}

/// Where the saver leaves its end of the file once it runs: the simulation starts before it.
pub type Slot = Arc<Mutex<Soon>>;

#[derive(Default)]
pub enum Soon {
    #[default]
    Waits,
    Open(FileSide),
    /// There will be none: the saver didn't start.
    Never,
}

/// The file for a player who walks ([`crate::walking::Elsewhere`]).
#[derive(Default)]
pub struct FromFile {
    slot: Slot,
    fetches: Option<Fetches>,
    /// There will be no file ([`Soon::Never`]): it has no place, and nothing is on its way from it.
    none: bool,
    /// Every place is in memory, as new as in the file or newer, but for these ([`Elsewhere::all_is_here`]): no other is read.
    all_but: Option<Arc<[CellKey]>>,
    /// Asked for since the last tick.
    wanted: Vec<((CellKey, bool), Which)>,
    /// Cells that are here for others, and until when.
    for_them: BTreeMap<CellKey, HostTime>,
    /// The newest saved state, the cells that were left out of it, and where it isn't as it is now.
    saved: Option<(Arc<WorldSnapshot>, BTreeSet<CellKey>, Unsaved)>,
    /// Cells that can't be read: nothing is saved over them until the home's files were put aside.
    unread: BTreeSet<CellKey>,
    /// Since those were asked for: the cells that they are to have.
    asked_aside: Option<BTreeSet<CellKey>>,
    aside_again: Option<HostTime>,
    told: Vec<&'static str>,
    /// What was told, once a session each.
    were_told: BTreeSet<&'static str>,
}

/// What the player is told once a place can't be read ([`FromFile::keep_unread`]).
pub const KEPT_UNREAD: &str =
    "A newer state of a place in your domain couldn't be read. It was kept in your domain's folder.";
pub const NOT_KEPT: &str =
    "A newer state of a place in your domain couldn't be read, nor copied. That place isn't saved for now.";

impl FromFile {
    #[cfg(test)]
    pub(crate) fn waiting(file: FileSide) -> FromFile {
        FromFile { fetches: Some(Fetches::new(file).waiting()), ..FromFile::default() }
    }

    /// Once `slot` has the file.
    pub fn new(slot: Slot) -> FromFile {
        FromFile { slot, ..FromFile::default() }
    }

    pub fn counts(&self) -> FetchCounts {
        self.fetches.as_ref().map(Fetches::counts).unwrap_or_default()
    }

    /// Where somebody is, it is woken; where nobody is, but this player's range ends beside it, it stands. A cube may have both in it.
    fn fetch(&mut self, l: &Lost<'_>, who: MemberKey) {
        let nobody = l.step.all.in_cell(&l.cell).next().is_none();
        if !l.alone || !nobody {
            self.fetch_so(l, who, false);
        }
        if l.alone && nobody || !l.alone && who == l.step.me && l.step.all.range(&who).is_some() {
            self.fetch_so(l, who, true);
        }
    }

    fn fetch_so(&mut self, l: &Lost<'_>, who: MemberKey, stands: bool) {
        if self.none || !self.is_needed(&l.cell) {
            return;
        }
        let (zone, all, trail, present) = (l.zone.clone(), l.step.all.clone(), l.trail.clone(), l.present);
        // Asked for alone, everybody has said that they don't have it.
        let sure = l.alone.then_some(l.cell);
        let (me, steps_before) = (l.step.me, l.steps_before);
        let linked: Vec<MemberKey> = l.step.linked.iter().copied().filter(|m| !l.over.contains(m)).collect();
        let all_but = self.all_but.clone();
        let leave = move |c: &CellKey| {
            // Of a cube only what isn't in memory.
            if !is_needed(all_but.as_deref(), c) {
                return true;
            }
            if all.in_cell(c).next().is_none() != stands {
                return true;
            }
            // Where nobody is this player has only what lies beside their range. Another one asks for just what they want.
            if stands && who == me && all.range(&me).is_none_or(|r| r.ring_since(c).is_none()) {
                return true;
            }
            let last = || trail.last_holding(c, Frame(present.0 + 1));
            let had = |m: &MemberKey| crate::walking::had(&trail, &all, m, c, present);
            // Somebody who is here may have a newer copy than the file: they are asked first, for each cell alone.
            let own = had(&me);
            if sure != Some(*c) && linked.iter().any(|m| *m != me && had(m) > own) {
                return true;
            }
            sure != Some(*c) && last().iter().any(|(m, _)| *m != who && *m != me && linked.contains(m))
        };
        let holds = move |c: &CellKey| zone.holds(c);
        let trail = l.trail.clone();
        let known = self.disk().map(|f| f.known.clone());
        let lost = move |c: &CellKey, stopped: u64| {
            let known = known.as_ref().map(|k| k.lock().unwrap_or_else(PoisonError::into_inner));
            let has = |m: &MemberKey, f: Frame| known.as_ref().is_some_and(|k| k.has(c, m, f));
            let after = |(m, f): &(MemberKey, Frame)| *m != me && f.0 + steps_before > stopped && !has(m, *f);
            trail.last_holding(c, Frame(present.0 + 1)).iter().any(after)
        };
        let whose = Some((who, Arc::new(l.zone.clone())));
        let which = Which { holds: Arc::new(holds), leave: Arc::new(leave), lost: Arc::new(lost), stands, whose };
        self.wanted.push(((l.cell, !l.alone), which));
    }
}

/// Whether a cube may have to be read from the file, if all but these places are in memory ([`Elsewhere::all_is_here`]).
fn is_needed(all_but: Option<&[CellKey]>, cube: &CellKey) -> bool {
    all_but.is_none_or(|coming| coming.iter().any(|c| lies_in(c, cube)))
}

impl FromFile {
    fn is_needed(&self, cube: &CellKey) -> bool {
        is_needed(self.all_but.as_deref(), cube)
    }

    /// What can't be read is still in the file. Before anything is saved over it, all of it is put aside; if that fails, it is tried again.
    fn keep_unread(&mut self, now: HostTime) {
        let Some(f) = &mut self.fetches else { return };
        self.unread.extend(f.take_given_up());
        let mut tell = None;
        if let Some(aside) = f.file().aside() {
            let had = self.asked_aside.take().unwrap_or_default();
            tell = Some(match aside {
                Ok(at) => {
                    f.said.push(format!(
                        "home: {} cells can't be read; the home was kept as {}",
                        had.len(),
                        at.display()
                    ));
                    self.unread.retain(|c| !had.contains(c));
                    KEPT_UNREAD
                }
                Err(why) => {
                    f.said.push(format!("home: {} cells can't be read, and it can't be put aside: {why}", had.len()));
                    self.aside_again = Some(now.plus(ASIDE_AGAIN));
                    NOT_KEPT
                }
            });
        }
        if !self.unread.is_empty() && self.asked_aside.is_none() && self.aside_again.is_none_or(|t| now >= t) {
            f.file().put_aside();
            (self.asked_aside, self.aside_again) = (Some(self.unread.clone()), None);
        }
        self.told.extend(tell.filter(|line| self.were_told.insert(line)));
    }

    /// Whether the file is open by now, or never will be.
    fn look_for_the_file(&mut self) {
        if self.fetches.is_some() || self.none {
            return;
        }
        match std::mem::take(&mut *self.slot.lock().unwrap_or_else(PoisonError::into_inner)) {
            Soon::Waits => {}
            Soon::Open(file) => self.fetches = Some(Fetches::new(file)),
            Soon::Never => {
                self.none = true;
                self.wanted.clear();
                self.for_them.clear();
            }
        }
    }
}

impl Elsewhere for FromFile {
    fn all_is_here(&mut self, coming: Option<Arc<[CellKey]>>) {
        self.all_but = coming;
        let needed = |c: &CellKey| is_needed(self.all_but.as_deref(), c);
        self.wanted.retain(|((c, _), _)| needed(c));
        self.for_them.retain(|c, _| needed(c));
    }

    fn forget_wanted(&mut self) {
        self.wanted.clear();
        self.for_them.clear();
        if let Some(f) = &mut self.fetches {
            // What the file still says of them finds nothing to go to.
            f.under_way.clear();
            f.again.clear();
        }
    }

    fn wanted(&mut self, want: &Lost<'_>) {
        self.fetch(want, want.step.me);
    }

    fn wanted_by(&mut self, who: MemberKey, want: &Lost<'_>) -> bool {
        if !self.may_have(&want.cell) {
            return false;
        }
        self.for_them.insert(want.cell, want.step.now.plus(FOR_THEM));
        self.fetch(want, who);
        true
    }

    fn may_have(&self, cell: &CellKey) -> bool {
        // Before the saver has opened it, it may have any: what is asked for by then is fetched once it is there.
        !self.none && self.is_needed(cell) && self.fetches.as_ref().is_none_or(|f| !f.left_alone.contains_key(cell))
    }

    fn has_refused(&self, cell: &CellKey) -> bool {
        self.fetches.as_ref().is_some_and(|f| f.left_alone.contains_key(cell))
    }

    fn is_coming(&self, cell: &CellKey) -> bool {
        self.wanted.iter().any(|((c, within), _)| c == cell || *within && lies_in(cell, c))
            || self.fetches.as_ref().is_some_and(|f| f.is_coming(cell))
    }

    fn as_of(&self, cell: &CellKey, trail: &Trail) -> Option<Frame> {
        let file = self.fetches.as_ref().filter(|_| self.may_have(cell))?.file();
        file.known().as_of(cell, trail)
    }

    fn unread(&self) -> BTreeSet<CellKey> {
        self.unread.clone()
    }

    fn take_told(&mut self) -> Vec<&'static str> {
        std::mem::take(&mut self.told)
    }

    fn came(&mut self) -> Vec<(CellKey, bool)> {
        self.fetches.as_mut().map(Fetches::take_came).unwrap_or_default()
    }

    fn step(&mut self, s: &Step<'_>, trail: Option<(&Trail, &BTreeSet<MemberKey>)>, replica: &mut dyn Replica) {
        self.look_for_the_file();
        self.keep_unread(s.now);
        let present = replica.frame();
        for ((cell, within), which) in self.fetches.as_mut().map(|f| f.due(s.now)).unwrap_or_default() {
            // Somebody may have been there since it was asked for first.
            match (trail, which.whose.clone()) {
                (Some((trail, over)), Some((who, zone))) => {
                    let steps_before = s.steps_before;
                    let l = Lost { cell, alone: !within, zone: &zone, trail, step: s, present, steps_before, over };
                    self.fetch_so(&l, who, which.stands);
                }
                _ => self.wanted.push(((cell, within), which)),
            }
        }
        let Some(f) = &mut self.fetches else { return };
        let wanted = std::mem::take(&mut self.wanted);
        let world = (!wanted.is_empty()).then(|| crate::api::snapshot_of(&*replica)).flatten();
        let (frame, as_of) = (replica.frame(), replica.walks().and_then(|w| w.asks_as_of()));
        let Some(places) = replica.places() else { return };
        if let Some(world) = world {
            for (cube, which) in wanted {
                f.want(cube, which, &world, places, s.now);
            }
        }
        let there = |c: &CellKey| s.all.in_cell(c).next().is_some();
        f.step(places, &Moment { frame, now: s.now, as_of, there: &there });
        self.for_them.retain(|_, until| s.now < *until);
    }

    fn look(&mut self, replica: &dyn Replica) {
        let saved = self.fetches.as_ref().and_then(|f| f.file().saved());
        self.saved = saved.zip(crate::api::snapshot_of(replica)).map(|((saved, but), now)| {
            let unsaved = now.unsaved(&saved);
            (saved, but, unsaved)
        });
    }

    /// What nobody has touched since the last save is in the file as it is. Where nobody has been since then either, only
    /// physics and scripts have gone on, and that counts for nothing: time stands still there from the save on. Before the domain had a
    /// range everybody was everywhere, so nothing is known of that time, and what changed in it waits for a save. And what went
    /// from one cell to another has to be saved in its new place first, or it would be in both, or in none. A cell that was left out of
    /// the save stays: it is in no file as it is here, and the file's copy is older or newer than that save, not from it.
    /// And nothing goes while the file's table couldn't be written: nothing could be read from it again (@chunks-reviewer).
    fn may_go(&self, cube: &CellKey, s: &Step<'_>, trail: &Trail) -> bool {
        if !self.disk().is_some_and(FileSide::gives_places) {
            return false;
        }
        let Some((saved, but, unsaved)) = &self.saved else { return false };
        let any = |of: &BTreeSet<CellKey>| of.iter().any(|c| lies_in(c, cube));
        if any(but)
            || any(&self.unread)
            || any(&unsaved.crossed)
            || self.for_them.keys().any(|c| lies_in(c, cube) || lies_in(cube, c))
        {
            return false;
        }
        if !any(&unsaved.changed) {
            return true;
        }
        s.all.in_cell(cube).next().is_none() && trail.had_by_nobody_since(cube, saved.frame())
    }

    fn starts(&mut self) -> Vec<Start> {
        self.fetches.as_mut().map(Fetches::take_starts).unwrap_or_default()
    }

    fn stood(&mut self) -> Vec<Stood> {
        self.fetches.as_mut().map(Fetches::take_stood).unwrap_or_default()
    }

    fn went(&mut self, cells: &[(CellKey, bool)]) {
        if let (Some(f), Some((saved, ..))) = (&self.fetches, &self.saved) {
            let until = Until::Step(saved.steps());
            f.file().note(cells.iter().map(|&(cell, within)| Note::new(cell, until, within)));
        }
    }

    fn take_lines(&mut self) -> Vec<String> {
        self.fetches.as_mut().map(Fetches::take_lines).unwrap_or_default()
    }

    fn disk(&self) -> Option<&FileSide> {
        self.fetches.as_ref().map(Fetches::file)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The file's state of a cell counts as the last one only up to where whoever was there has told of it, and not if they named it
    /// since. Red with either left out: what they did there would be lost, and nobody be told.
    #[test]
    fn the_file_has_a_place_as_it_was_left_only_as_far_as_was_told() {
        let (a, b) = (MemberKey([1; 32]), MemberKey([2; 32]));
        let cell = |x| CellKey { level: pe_seams::presence::ORDINARY, c: [x, 0, 0] };
        let known = AsTold { to: [(a, Frame(100))].into(), not: [cell(2)].into() };
        assert!(known.has(&cell(1), &a, Frame(100)));
        assert!(!known.has(&cell(1), &a, Frame(101)) && !known.has(&cell(2), &a, Frame(9)));
        assert!(!known.has(&cell(1), &b, Frame(9)));
    }

    /// (The long run, batch 400) Of the places that are in memory the file is asked for none: 6,084 were asked for in half an hour, none of them could be read by itself, and for that the home was
    /// copied, the player was told that a place couldn't be read, and those places were left out of the next save. But one that is on its way is in the file alone if whoever has it goes
    /// (@chunks-reviewer): it is still asked for, also as part of a larger cube. Red with the file asked for all of them, and with it asked for none: then such a place would begin empty.
    #[test]
    fn only_places_on_their_way_are_read_from_the_file_while_all_others_are_here() {
        use pe_seams::presence::ORDINARY;
        let mut file = FromFile::new(Slot::default());
        let at = |level, x| CellKey { level, c: [x, 0, 0] };
        let (here, comes, around) = (at(ORDINARY, 1), at(ORDINARY, 4), at(ORDINARY + 1, 2));
        let which = || {
            let never = |_: &CellKey| false;
            let lost: Lose = Arc::new(|_, _| false);
            Which { holds: Arc::new(never), leave: Arc::new(never), lost, stands: false, whose: None }
        };
        [here, comes].into_iter().for_each(|c| file.wanted.push(((c, false), which())));
        assert!([here, comes].iter().all(|c| file.may_have(c) && file.is_coming(c)));
        file.all_is_here(Some(Arc::from([comes])));
        assert!(!file.may_have(&here) && !file.is_coming(&here));
        assert!(file.may_have(&comes) && file.is_coming(&comes) && file.may_have(&around));
        file.all_is_here(Some(Arc::from([])));
        assert!([here, comes, around].iter().all(|c| !file.may_have(c) && !file.is_coming(c)));
        file.all_is_here(None);
        assert!(file.may_have(&here), "a machine that lets places go reads them again");
    }

    /// A session starts before its file is open. Red with a file that isn't there yet counted as one that has nothing: whoever starts
    /// alone would begin every place empty that isn't here yet. If it can't be opened after all, it has nothing, and what was asked for isn't
    /// coming (@chunks-reviewer): red with it waited for, since then such a place never begins.
    #[test]
    fn before_the_file_is_open_it_may_have_any_place() {
        let slot = Slot::default();
        let mut file = FromFile::new(slot.clone());
        let cell = CellKey { level: pe_seams::presence::ORDINARY, c: [1, 2, 3] };
        assert!(file.may_have(&cell) && !file.is_coming(&cell));
        let never = |_: &CellKey| false;
        let lost: Lose = Arc::new(|_, _| false);
        let which = Which { holds: Arc::new(never), leave: Arc::new(never), lost, stands: false, whose: None };
        file.wanted.push(((cell, true), which));
        file.look_for_the_file();
        assert!(file.may_have(&cell) && file.is_coming(&cell));
        *slot.lock().unwrap() = Soon::Never;
        file.look_for_the_file();
        assert!(!file.may_have(&cell) && !file.is_coming(&cell));
    }
}
