//! (Regions, step S; `42-opening-a-part.md` 4) The file of the domain that this session was opened from, as the giver of places that
//! nobody online has: it reads them, on a thread of its own, says what may go from memory since it is on the disk, and is told
//! where time runs and where it stopped.
//!
//! - **A place is read as this session saved it last.** The file is the saver's ([`super::Saver`]), which has it locked while it
//!   saves, so a place is never read from half a save.
//! - **What can't be read counts as nowhere to be had,** and the rest of the domain goes on.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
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
use crate::walking::{Elsewhere, Lost, Step};

/// Whether a cell is one of those that come with a cube asked for with all in it.
pub type Holds = Arc<dyn Fn(&CellKey) -> bool + Send + Sync>;

/// Cells that are wanted from the file.
pub struct Ask {
    /// Given back with the answer.
    pub id: u64,
    /// Cubes, each alone or with every smaller cell in it that `holds` says yes to.
    pub cells: Vec<(CellKey, bool)>,
    pub holds: Holds,
    /// Which of the cells that come with them stay out: somebody else has them, or nobody is there yet.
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
    /// Why it can't be had, for the console.
    pub place: Result<Stored, String>,
}

/// Something for the far places that the file stores ([`crate::storing`]). Each is answered, in the order asked.
pub enum FarAsk {
    /// Which of these cells the file has otherwise.
    Differ { of: MemberKey, cells: Vec<CellIs> },
    /// Which cells the file has in the range of somebody, who has told of all theirs.
    Held { of: MemberKey, range: Box<Range> },
    /// Cells to be written, once they are checked.
    Write { id: u64, told: Vec<Told>, given: ForTheDisk },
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
}

enum Work {
    Place(Ask),
    Far(FarAsk),
}

/// What the saver knows for the other side.
#[derive(Default)]
pub(super) struct Shared {
    /// The newest state of which all is in the file.
    saved: Mutex<Option<Arc<WorldSnapshot>>>,
    /// Said since the last save.
    notes: Mutex<Vec<Note>>,
    /// The returns that the running world contains.
    past: Mutex<Past>,
}

impl Shared {
    /// All of `snap` is in the file.
    pub(super) fn is_saved(&self, snap: &Arc<WorldSnapshot>) {
        *self.saved.lock().unwrap_or_else(PoisonError::into_inner) = Some(snap.clone());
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
    known: Arc<Mutex<AsTold>>,
}

impl FileSide {
    pub(super) fn start(job: Arc<Job>) -> io::Result<FileSide> {
        let ((asks, asked), (says, answers), (says_far, far)) = (channel::<Work>(), channel(), channel());
        let j = job.clone();
        std::thread::Builder::new().name("pe-home-read".into()).spawn(move || {
            for work in asked {
                let heard = match work {
                    Work::Place(ask) => says.send(Answer { id: ask.id, place: j.place(ask) }).is_ok(),
                    Work::Far(ask) => says_far.send(j.far(ask)).is_ok(),
                };
                if !heard {
                    break;
                }
            }
        })?;
        Ok(FileSide { job, asks, answers, far, known: Default::default() })
    }

    /// Asks for a place. The answer comes with [`FileSide::answers`], in the order asked.
    pub fn ask(&self, ask: Ask) {
        // It ends only with this end of it.
        let _ = self.asks.send(Work::Place(ask));
    }

    pub fn ask_far(&self, ask: FarAsk) {
        let _ = self.asks.send(Work::Far(ask));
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

    /// The newest state of which all is in the file. `None`: nothing was saved yet.
    pub fn saved(&self) -> Option<Arc<WorldSnapshot>> {
        self.job.file.saved.lock().unwrap_or_else(PoisonError::into_inner).clone()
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
            f(running.as_mut().ok_or("the home isn't open")?)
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
            FarAsk::Write { id, told, given } => {
                let write = || {
                    // Before the file is held: it takes the longest.
                    let given = given()?.downcast::<FromFar>().map_err(|_| "it isn't for the file")?;
                    let mut wrote = FarWrote::default();
                    with(&mut |r| {
                        wrote = r.far(&self.store, &given, &told)?;
                        Ok(())
                    })?;
                    Ok(wrote)
                };
                FarAnswer::Written { id, wrote: write() }
            }
        }
    }

    fn place(&self, ask: Ask) -> Result<Stored, String> {
        let Ask { cells, holds, leave, now, build, .. } = ask;
        let mut saved = {
            let mut running = self.running().map_err(|e| e.to_string())?;
            let r = running.as_mut().ok_or("the home isn't open")?;
            r.place(&now, &cells, &*holds)?
        };
        saved.cells.retain(|(c, _)| !leave(c));
        let (cells, stopped) = (saved.cells.clone(), saved.world.steps());
        let hashes = saved.hashes();
        let (place, awake) = build(Box::new(saved))?;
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
    pub lost: Lose,
}

/// How long a cell that couldn't be read is left alone.
const LEFT_ALONE: Duration = Duration::from_secs(60);
/// How often a place is woken anew, since it came too late.
const TRIES: u32 = 5;

/// Places on their way from the file into the running world.
pub struct Fetches {
    file: FileSide,
    under_way: BTreeMap<u64, UnderWay>,
    asked: u64,
    /// Cells that couldn't be had, and until when they aren't asked for again.
    left_alone: BTreeMap<CellKey, HostTime>,
    counts: FetchCounts,
    said: Vec<String>,
    /// Cells that came without their real state.
    starts: Vec<Start>,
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
    /// Whether somebody else was in a cell after this step of the domain, so that the file's copy isn't the last state of it.
    lost: Lose,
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
            left_alone: BTreeMap::new(),
            counts: FetchCounts::default(),
            said: Vec::new(),
            starts: Vec::new(),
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

    pub fn file(&self) -> &FileSide {
        &self.file
    }

    /// Whether this cell is on its way, or a cube around it is with all that is wanted in it.
    pub fn is_coming(&self, cell: &CellKey) -> bool {
        let brings = |(c, within): &(CellKey, bool)| c == cell || *within && lies_in(cell, c);
        self.under_way.values().any(|u| u.cells.iter().any(brings))
    }

    /// Fetches a cube, alone or with all in it that `holds` says yes to, but for those that `leave` names. Whether it comes: not
    /// if it couldn't be had lately.
    pub fn want(
        &mut self,
        cube: (CellKey, bool),
        Which { holds, leave, lost }: Which,
        world: &Arc<WorldSnapshot>,
        replica: &mut dyn Places,
        now: HostTime,
    ) -> bool {
        self.left_alone.retain(|_, until| now < *until);
        if self.left_alone.contains_key(&cube.0) {
            return false;
        }
        if !self.is_coming(&cube.0) {
            self.asked += 1;
            let (id, cells) = (self.asked, vec![cube]);
            self.file.ask(Ask { id, cells: cells.clone(), holds, leave, now: world.clone(), build: replica.builds() });
            self.under_way.insert(id, UnderWay { cells, lost, tries: 0, stored: None, waking: None });
        }
        true
    }

    /// Takes in what is ready. `frame` is the replica's next to step.
    pub fn step(&mut self, replica: &mut dyn Places, frame: Frame, now: HostTime) {
        // Not only when something is wanted: nobody asks for a cell as long as it is said not to be here.
        self.left_alone.retain(|_, until| now < *until);
        let mut answers = self.file.answers();
        let left = |u: &UnderWay| u.stored.is_none();
        while self.waits && self.under_way.values().filter(|u| left(u)).count() > answers.len() {
            answers.extend(self.file.answers.recv_timeout(Duration::from_secs(60)));
        }
        for a in answers {
            let stored = match a.place {
                Ok(stored) => stored,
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
            replica.keep_state(wakes);
            u.stored = Some((stored, wakes));
        }
        let ids: Vec<u64> = self.under_way.keys().copied().collect();
        for id in ids {
            if let Err(why) = self.bring(id, replica, frame) {
                self.fail(id, why, now);
            }
        }
    }

    fn bring(&mut self, id: u64, replica: &mut dyn Places, frame: Frame) -> Result<(), &'static str> {
        let Some(u) = self.under_way.get_mut(&id) else { return Ok(()) };
        let Some((stored, wakes)) = &mut u.stored else { return Ok(()) };
        let Some(waking) = &u.waking else {
            // The state it goes on from is there once that frame is stepped.
            if *wakes >= frame {
                return Ok(());
            }
            match replica.wake(&stored.place, *wakes) {
                Some(run) => {
                    let (says, woken) = channel();
                    let spawned = std::thread::Builder::new().name("pe-home-wake".into()).spawn(move || {
                        crate::world::lower_priority();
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
                self.starts.extend(stored.cells.iter().filter(|(c, _)| (u.lost)(c, stored.stopped)).map(|(c, _)| {
                    let hash = stored.hashes.get(c).copied().unwrap_or(Hash::ZERO);
                    Start::Copy { cell: *c, copy: Copied { hash, step: stored.stopped } }
                }));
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

    fn fail(&mut self, id: u64, why: &str, now: HostTime) {
        let Some(u) = self.under_way.remove(&id) else { return };
        self.counts.failed += 1;
        self.said.push(format!("home: {} cells couldn't be fetched from the file: {why}", u.cells.len()));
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

/// The cells that are here for a player who arrives at `at`, in a domain where things are there so many cells far: as if they had
/// signed that they are there. `None` if that is no place in the world.
pub(super) fn first_zone(at: Pos, cells: u32) -> Option<Zone> {
    let going = Going { at, speed: 0.0, scale: 1.0 };
    let centres = going.signs(None, Frame(0), pe_seams::SimRate::DEFAULT.hz())?;
    Some(Zone { centres, cells: u8::try_from(cells).ok()?.saturating_add(crate::walking::WANTED) })
}

/// Whether the home's file gets a table of contents and gives places from it: only where `PE_HOME_TABLES=1` says so, for a trial.
pub fn is_on() -> bool {
    std::env::var("PE_HOME_TABLES").is_ok_and(|v| v.trim() == "1")
}

/// Where the saver leaves its end of the file once it runs: the simulation starts before it.
pub type Slot = Arc<Mutex<Option<FileSide>>>;

/// The file for a player who walks ([`crate::walking::Elsewhere`]).
#[derive(Default)]
pub struct FromFile {
    slot: Slot,
    fetches: Option<Fetches>,
    /// Asked for since the last tick.
    wanted: Vec<((CellKey, bool), Which)>,
    /// Cells that are here for others, and until when.
    for_them: BTreeMap<CellKey, HostTime>,
    /// The newest saved state, and where it isn't as it is now.
    saved: Option<(Arc<WorldSnapshot>, Unsaved)>,
}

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

    fn fetch(&mut self, l: &Lost<'_>, who: MemberKey) {
        let (zone, all, trail, present) = (l.zone.clone(), l.step.all.clone(), l.trail.clone(), l.present);
        // Asked for alone, everybody has said that they don't have it.
        let sure = l.alone.then_some(l.cell);
        let (me, steps_before) = (l.step.me, l.steps_before);
        let linked: Vec<MemberKey> = l.step.linked.iter().copied().filter(|m| !l.over.contains(m)).collect();
        let leave = move |c: &CellKey| {
            if all.in_cell(c).next().is_none() {
                // Time stands still there: it comes once somebody is.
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
        let which = Which { holds: Arc::new(holds), leave: Arc::new(leave), lost: Arc::new(lost) };
        self.wanted.push(((l.cell, !l.alone), which));
    }
}

impl Elsewhere for FromFile {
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
        self.fetches.as_ref().is_none_or(|f| !f.left_alone.contains_key(cell))
    }

    fn is_coming(&self, cell: &CellKey) -> bool {
        self.wanted.iter().any(|((c, within), _)| c == cell || *within && lies_in(cell, c))
            || self.fetches.as_ref().is_some_and(|f| f.is_coming(cell))
    }

    fn step(&mut self, s: &Step<'_>, replica: &mut dyn Replica) {
        if self.fetches.is_none() {
            let file = self.slot.lock().unwrap_or_else(PoisonError::into_inner).take();
            self.fetches = file.map(Fetches::new);
        }
        let Some(f) = &mut self.fetches else { return };
        let wanted = std::mem::take(&mut self.wanted);
        let world = (!wanted.is_empty()).then(|| crate::api::snapshot_of(&*replica)).flatten();
        let frame = replica.frame();
        let Some(places) = replica.places() else { return };
        if let Some(world) = world {
            for (cube, which) in wanted {
                f.want(cube, which, &world, places, s.now);
            }
        }
        f.step(places, frame, s.now);
        self.for_them.retain(|_, until| s.now < *until);
    }

    fn look(&mut self, replica: &dyn Replica) {
        let saved = self.fetches.as_ref().and_then(|f| f.file().saved());
        self.saved = saved.zip(crate::api::snapshot_of(replica)).map(|(saved, now)| {
            let unsaved = now.unsaved(&saved);
            (saved, unsaved)
        });
    }

    /// What nobody has touched since the last save is in the file as it is. Where nobody has been since then either, only
    /// physics and scripts have gone on, and that counts for nothing: time stands still there from the save on. But what went
    /// from one cell to another has to be saved in its new place first, or it would be in both, or in none.
    fn may_go(&self, cube: &CellKey, s: &Step<'_>, trail: &Trail) -> bool {
        let Some((saved, unsaved)) = &self.saved else { return false };
        let any = |of: &BTreeSet<CellKey>| of.iter().any(|c| lies_in(c, cube));
        if any(&unsaved.crossed) || self.for_them.keys().any(|c| lies_in(c, cube) || lies_in(cube, c)) {
            return false;
        }
        if !any(&unsaved.changed) {
            return true;
        }
        let last = || trail.last_holding(cube, Frame(u64::MAX));
        s.all.in_cell(cube).next().is_none() && last().iter().all(|(_, f)| *f < saved.frame())
    }

    fn starts(&mut self) -> Vec<Start> {
        self.fetches.as_mut().map(Fetches::take_starts).unwrap_or_default()
    }

    fn went(&mut self, cells: &[(CellKey, bool)]) {
        if let (Some(f), Some((saved, _))) = (&self.fetches, &self.saved) {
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

    /// A session starts before its file is open. Red with a file that isn't there yet counted as one that has nothing: whoever starts
    /// alone would begin every place empty that isn't here yet.
    #[test]
    fn before_the_file_is_open_it_may_have_any_place() {
        let file = FromFile::new(Slot::default());
        let cell = CellKey { level: pe_seams::presence::ORDINARY, c: [1, 2, 3] };
        assert!(file.may_have(&cell) && !file.is_coming(&cell));
    }
}
