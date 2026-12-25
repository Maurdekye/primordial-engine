//! While a returning player's own work isn't in the world they play in, both worlds are on disk (`saved-versions-design.md`
//! 3 and 4, @domain-eng; @design-reviewer's rule): their own where it is always saved, and the others' beside it as a version
//! ([`super::versions`]). So neither a crash nor quitting costs either.
//!
//! - **The home's own saver is held** from the moment the player goes over to the others until their own world is back or the
//!   merge is in ([`Hold`]): it saves whatever world the session shows, and that isn't the player's own then.
//! - **The calls** are made on the simulation's thread ([`Merging`]'s methods, by divergence.md's 4.5e) and return at once. A
//!   thread of its own does the work, one call after the other.
//! - **Which world a state is of** can't be seen on it. So the others' is only ever taken while they are the ones played with:
//!   what comes after [`Merging::alone`] is thrown away ([`Hold::theirs`]).
//! - **What was saved before stays in the file** (pe-world's `savelog`), so an earlier state of either needs no copy.

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use pe_physics::Keyframe;
use pe_seams::{LineId, MemberKey};
use pe_world::WorldSnapshot;

use super::versions::{About, Health, Keeper, Versions, Whose, name};
use super::{Job, SAVE_EVERY, Settings};

/// The world's state for a save.
pub struct State {
    pub world: Arc<WorldSnapshot>,
    pub physics: Option<Arc<Keyframe>>,
}

/// Gives the state played in now, from the simulation itself and from no earlier publication; `None` if it doesn't answer
/// in time.
pub type Live = Box<dyn Fn() -> Option<State> + Send>;

/// What a player's key is called.
pub type Names = Box<dyn Fn(&MemberKey) -> String + Send>;

/// Whether the world that is shown is the player's own.
#[derive(Debug, Default)]
pub struct Hold(Mutex<Held>);

#[derive(Debug, Default)]
struct Held {
    held: bool,
    /// The world played in is the others', for sure.
    theirs: bool,
    /// How often it was held.
    times: u64,
    /// It was held, and the simulation hasn't said since what is played in: the last state it published may be the others'.
    unsaid: bool,
}

impl Hold {
    fn state(&self) -> MutexGuard<'_, Held> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Nothing may be saved in the place of the player's own world.
    pub fn held(&self) -> bool {
        self.state().held
    }

    /// If it isn't held, how often it has been. What is shown while that stays so is the player's own world all along.
    pub fn free(&self) -> Option<u64> {
        Some(self.state()).filter(|s| !s.held).map(|s| s.times)
    }

    /// The simulation has said what is played in, while it was held `times` times and no more.
    pub fn said(&self, times: u64) {
        let mut s = self.state();
        s.unsaid &= s.held || s.times != times;
    }

    /// Whether only the simulation's own word counts for what is played in.
    pub fn unsaid(&self) -> bool {
        self.state().unsaid
    }

    fn theirs(&self) -> bool {
        self.state().theirs
    }

    fn hold(&self) {
        let mut s = self.state();
        (s.held, s.unsaid) = (true, true);
        s.times += 1;
    }

    /// Lets go, but never while the others' world is shown.
    fn release(&self) {
        let mut s = self.state();
        s.held &= s.theirs;
    }

    /// Which world is shown from now on.
    fn shows(&self, theirs: bool) {
        let mut s = self.state();
        (s.theirs, s.held) = (theirs, s.held || theirs);
    }
}

/// Where the player's own world is saved.
#[allow(clippy::large_enum_variant)]
pub enum Own {
    /// It is their home, whose saver this is.
    Home(Arc<Job>),
    /// It is another's domain, which nothing else saves here: `settings` say which. A version from the first return on.
    /// `new`: it was made for the return that is under way, and not kept from one before.
    Version { settings: Settings, keeper: Option<Keeper>, new: bool },
}

/// Where things stand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// The player is in their own world, and it is saved as always.
    Own,
    /// It is saved and held, and no other world is there yet.
    Parted,
    /// The others' world is played in and saved beside it.
    Beside,
    /// The others left, and theirs had its last save. Their own is on its way back.
    Alone,
    /// The merge is in, and what is on disk doesn't show it yet.
    Merged,
}

/// The last state of a world of the others' that couldn't be written yet. It may be nowhere else.
struct Owed {
    state: State,
    /// Its version, if there is one already.
    keeper: Option<Keeper>,
    members: Vec<MemberKey>,
}

/// Both worlds' savers, on the thread that saves.
struct Both {
    versions: Versions,
    own: Own,
    beside: Option<Keeper>,
    /// The last state of the world beside, until it's written.
    unsaved: Option<State>,
    /// Those of earlier returns. They are tried again until they're written.
    owed: Vec<Owed>,
    phase: Phase,
    members: Vec<MemberKey>,
    /// The line and the seed the session's world was built with.
    built: (LineId, u64),
    live: Live,
    names: Names,
    hold: Arc<Hold>,
}

impl Both {
    fn people(&self, members: &[MemberKey]) -> Vec<(MemberKey, String)> {
        members.iter().map(|k| (*k, (self.names)(k))).collect()
    }

    fn settings(&self) -> Result<Settings, String> {
        match &self.own {
            Own::Home(j) => j.store.read_settings().map_err(|e| e.to_string()),
            Own::Version { settings, .. } => Ok(settings.clone()),
        }
    }

    fn new_version(&self, whose: Whose, people: Vec<(MemberKey, String)>, s: &State) -> Result<Keeper, String> {
        let about = About { whose, saved: 0, people, merging: true, missing: 0, place: None };
        let settings = self.settings()?;
        self.versions.create(&settings, about, self.built, &s.world, s.physics.as_ref()).map_err(|e| e.to_string())
    }

    /// Saves `s` as the player's own world.
    fn save_own(&mut self, s: &State) -> Result<(), String> {
        let new = match &mut self.own {
            Own::Home(j) => return j.save_own(&s.world, s.physics.as_ref()),
            Own::Version { keeper: Some(k), .. } => {
                return k.save(&s.world, s.physics.as_ref(), &[], false).map(drop).map_err(|e| e.to_string());
            }
            Own::Version { .. } => self.new_version(Whose::Own, Vec::new(), s)?,
        };
        if let Own::Version { keeper, new: made, .. } = &mut self.own {
            (*keeper, *made) = (Some(new), true);
        }
        Ok(())
    }

    /// [`Self::save_own`], and what is on the disk then reads back whole.
    fn save_own_for_good(&mut self, s: &State) -> Result<(), String> {
        self.save_own(s)?;
        let Own::Home(j) = &self.own else { return Ok(()) };
        match self.versions.health_of(&j.store) {
            Health::Whole => Ok(()),
            h => Err(format!("the saved home reads back as {h:?}")),
        }
    }

    /// Saves `s` as the others' world, in the version beside the player's own.
    fn save_theirs(&mut self, s: &State, last: bool) -> Result<(), String> {
        let people = self.people(&self.members);
        match &mut self.beside {
            Some(k) => k.save(&s.world, s.physics.as_ref(), &people, last).map(drop).map_err(|e| e.to_string())?,
            None => self.beside = Some(self.new_version(Whose::Others, people, s)?),
        }
        // An older one that waited has nothing to add.
        self.unsaved = None;
        Ok(())
    }

    /// Writes the last state of the world beside, if it couldn't be written when it came.
    fn save_last(&mut self) -> Result<(), String> {
        let Some(s) = self.unsaved.take() else { return Ok(()) };
        self.save_theirs(&s, true).inspect_err(|_| self.unsaved = Some(s))
    }

    /// The same for those of earlier returns too. Those that still can't be written stay.
    fn pay(&mut self) -> Result<(), String> {
        let mut r = self.save_last();
        for mut o in std::mem::take(&mut self.owed) {
            let people = self.people(&o.members);
            let done = match &mut o.keeper {
                Some(k) => {
                    k.save(&o.state.world, o.state.physics.as_ref(), &people, true).map(drop).map_err(|e| e.to_string())
                }
                None => self.new_version(Whose::Others, people, &o.state).map(|k| o.keeper = Some(k)),
            };
            match done {
                Ok(()) => over(&mut o.keeper),
                Err(e) => {
                    self.owed.push(o);
                    r = Err(e);
                }
            }
        }
        r
    }

    fn part(&mut self, own: Option<Arc<WorldSnapshot>>) -> Result<(), String> {
        // Again: a call from before this one may have let go by now. Nobody goes over before this is answered.
        self.hold.hold();
        let world = own.ok_or("its state couldn't be read")?;
        let s = State { world, physics: None };
        if self.phase == Phase::Own {
            self.save_own(&s)?;
            if let Own::Version { keeper: Some(k), .. } = &mut self.own {
                k.merging(true).map_err(|e| e.to_string())?;
            }
            self.phase = Phase::Parted;
            return Ok(());
        }
        if self.phase == Phase::Merged {
            // The merge was in, and only the disk didn't show it yet: this is a return from her own world.
            self.save_own_for_good(&s)?;
            self.merge_is_over();
            self.phase = Phase::Parted;
            return Ok(());
        }
        // A second return before the first merge: the world they were alone in is one of the others', and their own is held
        // as it was.
        self.save_theirs(&s, false)
    }

    fn imported(&mut self, members: Vec<MemberKey>) {
        (self.members, self.phase) = (members, Phase::Beside);
        if let Err(e) = self.beside_now(false) {
            crate::err!("versions: the others' world isn't saved yet: {e}");
        }
    }

    /// The version beside, as the world is now.
    fn beside_now(&mut self, last: bool) -> Result<(), String> {
        let s = (self.live)().ok_or("the simulation didn't answer")?;
        // Asked after the state was taken: if it is theirs now, it was then.
        if self.phase != Phase::Beside || !self.hold.theirs() {
            return Ok(());
        }
        self.save_theirs(&s, last)
    }

    fn alone(&mut self, others: Option<Arc<WorldSnapshot>>) -> Result<String, String> {
        self.phase = Phase::Alone;
        let saved = match others {
            Some(world) => {
                // Kept until it's written: it may be nowhere else soon.
                self.unsaved = Some(State { world, physics: None });
                self.save_last()
            }
            None => Err("its last state couldn't be read".into()),
        };
        match (&self.beside, saved) {
            (Some(k), Ok(())) => Ok(name(k.about())),
            // An older save of it is there all the same.
            (Some(k), Err(e)) => Err(format!("{} is as it was a little earlier: {e}", name(k.about()))),
            (None, saved) => Err(saved.err().unwrap_or_else(|| "nothing of it was saved".into())),
        }
    }

    /// The player's own world is back, and the others' stays as a version.
    fn back(&mut self) {
        self.phase = Phase::Own;
        self.hold.release();
        match self.unsaved.take() {
            // Its version stays open until that is in it.
            Some(state) => {
                self.owed.push(Owed { state, keeper: self.beside.take(), members: self.members.clone() });
            }
            None => over(&mut self.beside),
        }
        if let Own::Version { keeper, new, .. } = &mut self.own {
            *new = false;
            if let Some(k) = keeper {
                no_merge(k);
            }
        }
    }

    /// The player didn't go over after all.
    fn stayed(&mut self) {
        if self.phase != Phase::Parted && self.phase != Phase::Own {
            return; // They are in a world of the others', and their own is held.
        }
        self.phase = Phase::Own;
        self.hold.release();
        if let Some(k) = self.new_own() {
            remove(&self.versions, k);
        } else if let Own::Version { keeper: Some(k), .. } = &mut self.own {
            no_merge(k);
        }
    }

    /// The version of the player's own world, if it was made for this return.
    fn new_own(&mut self) -> Option<Keeper> {
        match &mut self.own {
            Own::Version { keeper, new: true, .. } => keeper.take(),
            _ => None,
        }
    }

    /// The merged world in the player's own place, read back; only then does the version beside it go. In a domain that isn't
    /// their home both go: they were kept for the merge, and the domain is live. One from an earlier return stays as the
    /// player last left it, and nothing goes on saving it.
    fn merged(&mut self) -> Result<(), String> {
        self.phase = Phase::Merged;
        if matches!(self.own, Own::Home(_)) {
            let s = (self.live)().ok_or("the simulation didn't answer")?;
            // Asked after the state was taken, as in `beside_now`.
            if self.hold.theirs() {
                return Err("the others' world is shown".into());
            }
            self.save_own_for_good(&s)?;
        }
        self.phase = Phase::Own;
        self.hold.release();
        self.merge_is_over();
        Ok(())
    }

    /// The merged world is where the player's own is saved. What was kept for the merge goes.
    fn merge_is_over(&mut self) {
        let own = self.new_own();
        [self.beside.take(), own].into_iter().flatten().for_each(|k| remove(&self.versions, k));
        self.unsaved = None;
        if let Own::Version { keeper, .. } = &mut self.own {
            over(keeper);
        }
        self.members.clear();
    }

    /// Every [`SAVE_EVERY`], and as the session ends (`last`).
    fn tick(&mut self, last: bool) -> Result<(), String> {
        let paid = self.pay();
        let saved = match self.phase {
            Phase::Beside => self.beside_now(last),
            Phase::Merged => self.merged(),
            // Alone in their own version of another's domain: it goes on being saved.
            Phase::Own if matches!(&self.own, Own::Version { keeper: Some(_), .. }) => {
                let s = (self.live)().ok_or("the simulation didn't answer")?;
                self.save_own(&s)
            }
            Phase::Own | Phase::Parted | Phase::Alone => Ok(()),
        };
        saved.and(paid)
    }
}

fn no_merge(k: &mut Keeper) {
    if let Err(e) = k.merging(false) {
        crate::err!("versions: a version still says that a merge is under way: {e}");
    }
}

/// Nothing goes on saving this one, and it stays.
fn over(k: &mut Option<Keeper>) {
    if let Some(mut k) = k.take() {
        no_merge(&mut k);
    }
}

fn remove(versions: &Versions, mut k: Keeper) {
    // First, or it would be told of at the next start if it can't be removed.
    no_merge(&mut k);
    let v = k.version;
    drop(k); // its lock, which would refuse it
    if let Err(e) = versions.delete(&v) {
        crate::err!("versions: one that was kept for a merge couldn't be removed: {e}");
    }
}

enum Call {
    Part(Option<Arc<WorldSnapshot>>, Sender<Result<(), String>>),
    Imported(Vec<MemberKey>),
    Merged,
    Alone(Option<Arc<WorldSnapshot>>, Sender<Result<String, String>>),
    Back,
    Stayed,
    /// Save now, for the last time of the session or not.
    Save(bool, Sender<Result<(), String>>),
}

/// The calls a return makes, and the thread that answers them.
pub struct Merging {
    calls: Sender<Call>,
    hold: Arc<Hold>,
}

/// The calls again, for the simulation.
#[derive(Clone)]
pub struct Calls {
    calls: Sender<Call>,
    hold: Arc<Hold>,
}

impl Merging {
    /// `hold` is the home saver's, if the domain is the player's home ([`super::Saver::hold`]).
    pub fn start(
        versions: Versions,
        own: Own,
        built: (LineId, u64),
        live: Live,
        names: Names,
        hold: Arc<Hold>,
    ) -> std::io::Result<Merging> {
        let mut both = Both {
            versions,
            own,
            beside: None,
            unsaved: None,
            owed: Vec::new(),
            phase: Phase::Own,
            members: Vec::new(),
            built,
            live,
            names,
            hold: hold.clone(),
        };
        let (calls, rx) = mpsc::channel();
        // It ends once nobody can call it any more, the simulation neither.
        std::thread::Builder::new().name("pe-versions".into()).spawn(move || work(&mut both, &rx))?;
        Ok(Merging { calls, hold })
    }

    pub fn calls(&self) -> Calls {
        Calls { calls: self.calls.clone(), hold: self.hold.clone() }
    }

    /// While the player's own world is held, saves the others' beside it, as the home's saver would save the home.
    pub fn save_now(&self, last: bool) -> Result<(), String> {
        let (tx, rx) = mpsc::channel();
        let sent = self.calls.send(Call::Save(last, tx)).is_ok();
        rx.recv().ok().filter(|_| sent).unwrap_or_else(|| Err("the versions' saver has stopped".into()))
    }

    /// The last save of the session. Both worlds stay as they are then.
    pub fn stop(self) -> Result<(), String> {
        self.save_now(true)
    }
}

impl Calls {
    /// The player is about to go over to the others' world. From now on nothing is saved in their own one's place.
    pub fn part(&self, own: Option<Arc<WorldSnapshot>>) -> Receiver<Result<(), String>> {
        self.hold.hold();
        let (tx, rx) = mpsc::channel();
        let _ = self.calls.send(Call::Part(own, tx));
        rx
    }

    /// The world played in is the others' now, with these members; or still, since the player's own couldn't be put back after
    /// [`Calls::alone`]. Without that, nothing the player does there from then on is saved.
    pub fn imported(&self, members: Vec<MemberKey>) {
        self.hold.shows(true);
        let _ = self.calls.send(Call::Imported(members));
    }

    /// All of the player's work is in the world they play in.
    pub fn merged(&self) {
        self.hold.shows(false);
        self.own_again(Call::Merged);
    }

    /// The others are gone, and the player's own world is about to be put back.
    pub fn alone(&self, others: Option<Arc<WorldSnapshot>>) -> Receiver<Result<String, String>> {
        self.hold.shows(false);
        let (tx, rx) = mpsc::channel();
        let _ = self.calls.send(Call::Alone(others, tx));
        rx
    }

    /// The player's own world is the one played in again.
    pub fn back(&self) {
        self.own_again(Call::Back);
    }

    /// The player stays in their own world.
    pub fn stayed(&self) {
        self.own_again(Call::Stayed);
    }

    /// If the thread has ended, nobody else would ever let go of the home's saver.
    fn own_again(&self, call: Call) {
        if self.calls.send(call).is_err() {
            self.hold.release();
        }
    }
}

fn work(both: &mut Both, calls: &Receiver<Call>) {
    let mut next = Instant::now() + SAVE_EVERY;
    loop {
        match calls.recv_timeout(next.saturating_duration_since(Instant::now()).max(Duration::from_millis(1))) {
            Ok(call) => answer(both, call),
            Err(RecvTimeoutError::Timeout) => {
                if let Err(e) = both.tick(false) {
                    crate::err!("versions: not saved, tried again in {} s: {e}", SAVE_EVERY.as_secs());
                }
                next = Instant::now() + SAVE_EVERY;
            }
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

fn answer(both: &mut Both, call: Call) {
    // Nobody may be waiting for an answer any more: that changes nothing of what was done.
    match call {
        Call::Part(own, tx) => {
            let r = both.part(own);
            let _ = tx.send(r);
        }
        Call::Imported(members) => both.imported(members),
        Call::Merged => {
            if let Err(e) = both.merged() {
                crate::err!("versions: the merged world isn't in its place yet, and both versions stay: {e}");
            }
        }
        Call::Alone(others, tx) => {
            let r = both.alone(others);
            let _ = tx.send(r);
        }
        Call::Back => both.back(),
        Call::Stayed => both.stayed(),
        Call::Save(last, tx) => {
            let r = both.tick(last);
            let _ = tx.send(r);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    use pe_seams::{Frame, Hash, Pos};
    use pe_world::content::Content;

    use super::super::{CONTENT, Store, content_of};
    use super::*;

    const LINE: LineId = LineId(Hash([4; 32]));
    const BEN: MemberKey = MemberKey([2; 32]);

    fn snap(c: &Content) -> Arc<WorldSnapshot> {
        let blobs = pe_world::BlobStore::default();
        pe_world::preset::home::home_on(LINE, 0, blobs, Pos::ORIGIN, c).unwrap().world.snapshot(Frame(0))
    }

    /// A home of `n` boxes, the first of them at `x`.
    fn boxes(n: u32, x: f64) -> Content {
        let mut c = pe_world::test_util::big_home(n, 0, 0);
        assert!(c.move_top(0, x, -50.0));
        c
    }

    /// Where the box is that [`boxes`] placed, and how many there are.
    fn seen(c: &Content) -> (usize, f64) {
        let at: Vec<[f64; 3]> = c.tops().filter_map(|t| c.top_view(t)).map(|v| v.pos).collect();
        let first = at.iter().find(|p| p[2] == -50.0).expect("the box");
        (at.len(), first[0])
    }

    /// A player who returns: what is shown, what saves it, and the files.
    struct Return {
        dir: PathBuf,
        shown: Arc<Mutex<Option<Content>>>,
        both: Both,
        calls: Calls,
        rx: Receiver<Call>,
        job: Option<Arc<Job>>,
    }

    impl Return {
        fn new(name: &str, home: bool) -> Return {
            let dir = std::env::temp_dir().join(format!("pe-merging-{name}-{home}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            let settings = Settings { domain: Some([7; 16]), ..Settings::default() };
            let shown = Arc::new(Mutex::new(Some(boxes(5, 1.0))));
            let hold: Arc<Hold> = Arc::default();
            let job = home.then(|| {
                let store = Store::beside(&dir.join("identity.key"));
                store.save(&boxes(5, 0.0)).unwrap();
                store.save_settings(&settings).unwrap();
                // What it is shown is the others' world, so whatever it saves by itself while it is held would be theirs.
                let theirs = pe_world::preset::home::home_on(LINE, 0, Default::default(), Pos::ORIGIN, &boxes(9, 9.0));
                let (_, mut job) = super::super::tests::saver_of(&theirs.unwrap().world, &store);
                job.exclude = pe_world::preset::home::scenery_ids().to_vec();
                job.hold = hold.clone();
                *job.opened.lock().unwrap() = Some(Arc::new(boxes(5, 0.0)));
                Arc::new(job)
            });
            let own = match &job {
                Some(j) => Own::Home(j.clone()),
                None => Own::Version { settings, keeper: None, new: false },
            };
            let live = shown.clone();
            let live: Live = Box::new(move || {
                let c = live.lock().unwrap();
                Some(State { world: snap(c.as_ref()?), physics: None })
            });
            let (tx, rx) = mpsc::channel();
            let both = Both {
                versions: Versions::beside(&dir.join("identity.key")),
                own,
                beside: None,
                unsaved: None,
                owed: Vec::new(),
                phase: Phase::Own,
                members: Vec::new(),
                built: (LINE, 0),
                live,
                names: Box::new(|k| if *k == BEN { "Ben".into() } else { String::new() }),
                hold: hold.clone(),
            };
            Return { dir, shown, both, calls: Calls { calls: tx, hold }, rx, job }
        }

        fn show(&self, c: Content) {
            *self.shown.lock().unwrap() = Some(c);
        }

        /// Does what was asked for so far.
        fn work(&mut self) {
            while let Ok(c) = self.rx.try_recv() {
                answer(&mut self.both, c);
            }
        }

        fn part(&mut self, own: &Content) -> Result<(), String> {
            let r = self.calls.part(Some(snap(own)));
            self.work();
            r.recv().unwrap()
        }

        fn over(&mut self, theirs: Content) {
            self.show(theirs);
            self.calls.imported(vec![BEN]);
            self.work();
        }

        fn alone(&mut self, theirs: &Content) -> Result<String, String> {
            let r = self.calls.alone(Some(snap(theirs)));
            self.work();
            r.recv().unwrap()
        }

        fn home(&self) -> (usize, f64) {
            seen(&content_of(&fs::read(Store::beside(&self.dir.join("identity.key")).dir().join(CONTENT)).unwrap()))
        }

        /// Each version: whose, whether a merge is under way, and what is in it.
        fn versions(&self) -> Vec<(Whose, bool, (usize, f64))> {
            let all = &self.both.versions;
            let mut v: Vec<_> = (all.list().unwrap().iter())
                .map(|l| (l.about.whose, l.about.merging, seen(&all.open(&l.version).unwrap().0)))
                .collect();
            v.sort_by_key(|v| v.0 == Whose::Own);
            v
        }

        fn end(self) {
            let dir = self.dir.clone();
            drop(self);
            let _ = fs::remove_dir_all(dir);
        }
    }

    use Whose::{Others, Own as Hers};

    /// While the others' world is shown, nothing changes the player's saved home: no autosave, no "save now", no last save.
    /// Both worlds are on disk, so it doesn't matter where the game ends. Red with the home's saver not held.
    #[test]
    fn the_home_stays_while_another_world_is_shown() {
        let mut r = Return::new("held", true);
        let job = r.job.clone().unwrap();
        r.part(&boxes(6, 2.0)).unwrap();
        assert_eq!(r.home(), (6, 2.0), "her own as she left it");
        let was = fs::read(job.store.content_path()).unwrap();
        r.over(boxes(8, 3.0));
        for why in ["autosave", "leaving", super::super::SESSION_END] {
            job.save_latest(why).unwrap();
        }
        // Nor does a save that had begun before she went over, and has the others' state by now.
        // Also if she's back by then.
        assert!(job.save_state(&snap(&boxes(9, 9.0)), None, "autosave", Some(0), &Default::default()).is_none());
        assert_eq!(fs::read(job.store.content_path()).unwrap(), was);
        assert_eq!(r.versions(), [(Others, true, (8, 3.0))]);
        r.show(boxes(8, 4.0));
        r.both.tick(false).unwrap();
        assert_eq!(r.versions(), [(Others, true, (8, 4.0))], "it goes on");
        assert_eq!(fs::read(job.store.content_path()).unwrap(), was);
        let named = r.both.versions.list().unwrap()[0].about.people.clone();
        assert_eq!(named, [(BEN, "Ben".to_string())]);
        r.end();
    }

    /// The others leave first: theirs stays as a version with its last state, and the player's own goes on being saved. What
    /// falls due between the two is neither's. Red without the look at [`Hold::theirs`] behind the state.
    #[test]
    fn the_others_leave_and_both_worlds_stay() {
        for home in [true, false] {
            let mut r = Return::new("alone", home);
            r.part(&boxes(6, 2.0)).unwrap();
            r.over(boxes(8, 3.0));
            // The last call is on its way while the world is changed back, and a save falls due.
            let said = r.calls.alone(Some(snap(&boxes(8, 5.0))));
            r.show(boxes(6, 2.0));
            r.both.tick(false).unwrap();
            assert_eq!(r.versions()[0], (Others, true, (8, 3.0)), "home: {home}");
            r.work();
            assert_eq!(said.recv().unwrap().unwrap(), "the others' version (with Ben)");
            r.both.tick(false).unwrap();
            if let Some(j) = &r.job {
                assert!(j.hold.held(), "her own isn't back yet");
            }
            r.calls.back();
            r.work();
            assert!(!r.both.hold.held());
            // Her own world goes on.
            r.show(boxes(6, 7.0));
            r.both.tick(false).unwrap();
            let mut want = vec![(Others, false, (8, 5.0))];
            if !home {
                want.push((Hers, false, (6, 7.0)));
            }
            assert_eq!(r.versions(), want, "home: {home}");
            r.end();
        }
    }

    /// The merge lands: the merged world is in the home, and the version beside it is gone. In another's domain both go. If the
    /// merged world can't be saved, both stay, and it is tried again.
    #[test]
    fn a_merge_that_lands_leaves_one_world() {
        for home in [true, false] {
            let mut r = Return::new("merged", home);
            r.part(&boxes(6, 2.0)).unwrap();
            r.over(boxes(8, 3.0));
            assert_eq!(r.versions().len(), if home { 1 } else { 2 });
            if home {
                *r.shown.lock().unwrap() = None; // the simulation doesn't answer in time
                r.calls.merged();
                r.work();
                assert_eq!(
                    (r.home(), r.versions().len()),
                    ((6, 2.0), 1),
                    "nothing goes before the merged world is saved"
                );
                assert!(r.both.hold.held());
                r.show(boxes(12, 6.0));
                r.both.tick(false).unwrap();
                assert_eq!(r.home(), (12, 6.0));
            } else {
                r.show(boxes(12, 6.0));
                r.calls.merged();
                r.work();
            }
            assert_eq!(r.versions(), []);
            assert!(!r.both.hold.held());
            r.end();
        }
    }

    /// Two returns before one merge: the home is still her world from the first, there is one version beside it, and what she
    /// did between the two is in that one's file.
    #[test]
    fn a_second_return_before_the_merge_keeps_the_first_world() {
        let mut r = Return::new("twice", true);
        r.part(&boxes(6, 2.0)).unwrap();
        r.over(boxes(8, 3.0));
        r.part(&boxes(8, 33.0)).unwrap();
        assert_eq!(r.versions(), [(Others, true, (8, 33.0))]);
        r.over(boxes(8, 4.0));
        assert_eq!((r.home(), r.versions()), ((6, 2.0), vec![(Others, true, (8, 4.0))]));
        let v = r.both.versions.list().unwrap()[0].version;
        let file = fs::read(r.both.versions.store(&v).dir().join(CONTENT)).unwrap();
        let earlier = pe_world::savelog::saves(&file);
        let earlier: Vec<f64> = (earlier.iter().skip(1)).map(|(_, end)| seen(&content_of(&file[..*end])).1).collect();
        assert_eq!(earlier, [3.0, 33.0, 4.0]);
        r.end();
    }

    /// She can't go over, or her own world couldn't be saved: she stays, it goes on being saved, and there is no version. One
    /// from an earlier return stays.
    #[test]
    fn staying_leaves_no_version() {
        let mut r = Return::new("stayed", true);
        let none = r.calls.part(None);
        r.work();
        assert!(none.recv().unwrap().is_err());
        r.calls.stayed();
        r.work();
        assert!(!r.both.hold.held() && r.versions().is_empty());
        r.end();

        let mut r = Return::new("stayed", false);
        r.part(&boxes(6, 2.0)).unwrap();
        assert_eq!(r.versions(), [(Hers, true, (6, 2.0))]);
        r.calls.stayed();
        r.work();
        assert_eq!(r.versions(), []);
        r.part(&boxes(6, 3.0)).unwrap();
        r.over(boxes(8, 3.0));
        r.alone(&boxes(8, 4.0)).unwrap();
        r.calls.back();
        r.part(&boxes(6, 5.0)).unwrap();
        r.calls.stayed();
        r.work();
        assert_eq!(r.versions(), [(Others, false, (8, 4.0)), (Hers, false, (6, 5.0))]);
        r.end();
    }

    /// Her own world can't be put back: she plays on in the others', which goes on being saved, and hers stays as it was.
    #[test]
    fn when_her_own_world_can_t_come_back_theirs_goes_on_being_saved() {
        let mut r = Return::new("not-back", true);
        r.part(&boxes(6, 2.0)).unwrap();
        r.over(boxes(8, 3.0));
        for x in [4.0, 5.0] {
            r.alone(&boxes(8, x)).unwrap(); // tried twice
        }
        r.calls.imported(vec![]);
        r.work();
        r.show(boxes(8, 6.0));
        r.both.tick(true).unwrap();
        assert_eq!((r.home(), r.versions()), ((6, 2.0), vec![(Others, true, (8, 6.0))]));
        assert_eq!(r.both.versions.list().unwrap()[0].about.people, [(BEN, "Ben".to_string())]);
        r.end();
    }

    /// A merge in another's domain leaves the version of an earlier return as it was when the player last went over, says no
    /// more that a merge is under way, and lets go of it. Red without letting go: the others' world would go on being saved in it.
    #[test]
    fn a_merge_leaves_an_earlier_version_alone() {
        let mut r = Return::new("earlier", false);
        r.part(&boxes(6, 2.0)).unwrap();
        r.over(boxes(8, 3.0));
        r.alone(&boxes(8, 4.0)).unwrap();
        r.calls.back();
        r.part(&boxes(6, 5.0)).unwrap();
        r.over(boxes(8, 6.0));
        assert_eq!(r.versions().len(), 3);
        r.calls.merged();
        r.work();
        r.show(boxes(8, 7.0));
        r.both.tick(false).unwrap();
        assert_eq!(r.versions(), [(Others, false, (8, 4.0)), (Hers, false, (6, 5.0))]);
        let hers = r.both.versions.list().unwrap().into_iter().find(|l| l.about.whose == Hers).unwrap().version;
        r.both.versions.delete(&hers).unwrap();
        r.end();
    }

    /// The disk is slow, and the next return comes before the last one's end was worked off: her home is held all the same.
    /// Red if only the call holds it.
    #[test]
    fn a_return_right_behind_another_holds_the_home_too() {
        for end in [Calls::stayed, Calls::back] {
            let mut r = Return::new("behind", true);
            let _first = r.calls.part(Some(snap(&boxes(6, 2.0))));
            end(&r.calls);
            let second = r.calls.part(Some(snap(&boxes(6, 3.0))));
            r.work();
            second.recv().unwrap().unwrap();
            assert!(r.both.hold.held());
            r.over(boxes(8, 4.0));
            r.job.clone().unwrap().save_latest("autosave").unwrap();
            assert_eq!(r.home(), (6, 3.0));
            r.end();
        }
    }

    /// (@design-reviewer) The merge is in and couldn't be saved yet, and she is cut off and comes back again: the
    /// home is her world from that return, whatever falls due, and the others' is the version beside it. Red with that taken for a
    /// second return before the merge, and with a hold that is let go of while theirs is shown.
    #[test]
    fn a_return_while_the_merged_world_waits_is_one_from_her_own() {
        let mut r = Return::new("waits", true);
        r.part(&boxes(6, 2.0)).unwrap();
        r.over(boxes(8, 3.0));
        *r.shown.lock().unwrap() = None;
        r.calls.merged();
        r.work();
        assert_eq!((r.both.phase, r.home()), (Phase::Merged, (6, 2.0)));
        r.part(&boxes(12, 5.0)).unwrap();
        assert_eq!((r.home(), r.versions()), ((12, 5.0), vec![]));
        r.show(boxes(12, 5.5));
        r.both.tick(false).unwrap();
        r.over(boxes(9, 6.0));
        r.job.clone().unwrap().save_latest("autosave").unwrap();
        r.both.tick(false).unwrap();
        assert!(r.both.hold.held());
        assert_eq!((r.home(), r.versions()), ((12, 5.0), vec![(Others, true, (9, 6.0))]));
        // Whatever is still on its way, nothing lets go now.
        r.both.hold.release();
        assert!(r.both.hold.held());
        r.end();
    }

    /// The last save of the others' world fails: it is tried again, also once she is back in her own and through another return,
    /// until it is in a version of its own. Red if the state goes with the failed save.
    #[test]
    fn a_last_save_that_fails_is_tried_again() {
        let mut r = Return::new("owed", true);
        let settings = Store::beside(&r.dir.join("identity.key")).dir().join(super::super::SETTINGS);
        let kept = fs::read(&settings).unwrap();
        r.part(&boxes(6, 2.0)).unwrap();
        // Without the home's settings nobody knows which domain a version would be of.
        fs::write(&settings, "").unwrap();
        r.over(boxes(8, 3.0));
        assert!(r.alone(&boxes(8, 4.0)).is_err());
        r.calls.back();
        r.work();
        assert!(!r.both.hold.held() && r.versions().is_empty());
        assert!(r.both.tick(false).is_err());
        fs::write(&settings, &kept).unwrap();
        r.part(&boxes(6, 7.0)).unwrap();
        r.over(boxes(9, 8.0));
        r.both.tick(true).unwrap();
        let mut all = r.versions();
        all.sort_by_key(|v| v.2.0);
        assert_eq!(all, [(Others, false, (8, 4.0)), (Others, true, (9, 8.0))]);
        assert!(r.both.owed.is_empty());
        r.end();
    }

    /// The thread that saves versions has ended: she stays, and her home goes on being saved. But not while theirs is shown.
    #[test]
    fn without_its_thread_the_home_goes_on_being_saved() {
        let r = Return::new("no-thread", true);
        let (calls, hold, job) = (r.calls.clone(), r.both.hold.clone(), r.job.clone().unwrap());
        drop(r.rx);
        assert!(calls.part(Some(snap(&boxes(6, 2.0)))).recv().is_err());
        assert!(hold.held());
        calls.imported(vec![BEN]);
        calls.stayed();
        assert!(hold.held(), "theirs is shown");
        let _ = calls.alone(None);
        calls.back();
        assert!(!hold.held());
        // Nothing has said yet that it is her world again.
        assert!(hold.unsaid());
        assert!(job.save_latest("autosave").is_err(), "nobody answers here, and what was published last may be theirs");
        hold.said(hold.free().unwrap());
        job.save_latest("autosave").unwrap();
        // The same if it ends once all of her work is in with theirs.
        let _ = calls.part(None);
        calls.imported(vec![BEN]);
        assert!(hold.held());
        calls.merged();
        assert!(!hold.held(), "the world that is shown is hers");
        let _ = fs::remove_dir_all(r.dir);
    }

    /// The thread answers in order and saves when it is asked to.
    #[test]
    fn the_calls_are_answered_by_a_thread() {
        let r = Return::new("thread", false);
        let (dir, versions) = (r.dir.clone(), r.both.versions.clone());
        let shown = r.shown.clone();
        let live: Live = Box::new(move || Some(State { world: snap(shown.lock().unwrap().as_ref()?), physics: None }));
        let own = Own::Version {
            settings: Settings { domain: Some([7; 16]), ..Settings::default() },
            keeper: None,
            new: false,
        };
        let m = Merging::start(versions.clone(), own, (LINE, 0), live, Box::new(|_| "Ben".into()), Arc::default());
        let m = m.unwrap();
        let calls = m.calls();
        let wait = Duration::from_secs(60);
        calls.part(Some(snap(&boxes(6, 2.0)))).recv_timeout(wait).unwrap().unwrap();
        r.show(boxes(8, 3.0));
        calls.imported(vec![BEN]);
        m.save_now(false).unwrap();
        assert_eq!(r.versions().len(), 2);
        r.show(boxes(8, 4.0));
        m.stop().unwrap();
        assert_eq!(r.versions()[0], (Others, true, (8, 4.0)), "it ends in the middle of the merge: both stay");
        assert!(Path::new(&dir).exists());
        r.end();
    }
}
