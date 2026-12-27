//! (Regions, step 4; `37-course-of-a-return.md` 11) Where two sides did something in the same place and it can't be worked out together, one version stays ([`Job::one_stays`]): a script ran there, it was tried often enough, or
//! somebody else gave up. Nobody loses theirs without a word:
//!
//! - **Whoever's version goes has it saved first,** those places alone, as a version of their own under Domains ([`sides::save_own`]). Only once it is on the disk does the return go in.
//! - **If it can't be saved** the return waits, the player reads why, and it is tried again after [`REST`].
//! - **Once the return is in** the player reads that the others' version stays there, and where theirs is.
//! - **In a world that is no home here** nothing is ever saved: the player reads only the first of that.
//! - **Where only a script ran** on this player's side, nobody did anything that could be lost, so nothing is saved either and nobody is told: a counter somewhere in the world would have everybody read this after each
//!   dropout ([`Job::did`]).
//! - **Where both did the same** nothing stays or goes, so nothing is saved and nobody is told (`pe_diverge::returned::sort`).
//! - **A return that is tried again** saves anew, and what was saved for the last try is removed after that: it is one version for one return.
//!
//! The simulation's thread never waits: the version is written on a thread of its own.

use std::collections::BTreeSet;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::Duration;

use pe_diverge::Job;
use pe_diverge::returned::Side as Of;
use pe_seams::{CellKey, Frame, HostTime, Replica};

use super::Now;
use super::card::{Kept, named_places, people};
use crate::home::sides::{self, Side, Site, Unkept};
use crate::home::versions::Version;
use crate::joining::Place;

/// How long until a version that couldn't be saved is tried again.
const REST: Duration = Duration::from_secs(60);

/// What a job takes from this player.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Lost {
    /// The job's number: each try has its own.
    id: u32,
    parted: Frame,
    cells: BTreeSet<CellKey>,
}

/// The places here in which the others' version stays, if somebody of this player's side did something in any of them.
fn lost(job: &Job) -> BTreeSet<CellKey> {
    let theirs = |c: &&CellKey| job.right.get(c) == Some(&Of::B) && job.fetch.contains(*c);
    let cells: BTreeSet<CellKey> = job.one_stays.iter().filter(theirs).copied().collect();
    if cells.is_disjoint(&job.did) { BTreeSet::new() } else { cells }
}

#[derive(Default)]
pub(super) struct OwnKept {
    saving: Option<(Lost, Receiver<Result<Version, String>>)>,
    /// What is saved for the return that is to go in next. `None`: nothing of this world is ever saved.
    done: Option<(Lost, Option<Version>)>,
    /// What went in already: a return that goes in once more takes only more.
    over: Option<(Frame, BTreeSet<CellKey>)>,
    rests: Option<HostTime>,
    /// It couldn't be saved, and the player has read so.
    said: bool,
    news: Vec<String>,
}

impl OwnKept {
    /// Whether `job` may go in: what this player loses by it is saved.
    pub(super) fn is_ready(&mut self, job: &Job, now: &Now<'_>, inline: bool, replica: &mut dyn Replica) -> bool {
        // There one of the two sides is only an old copy.
        if job.is_for_places() {
            return true;
        }
        let l = Lost { id: job.id, parted: job.parted, cells: lost(job) };
        let place = now.place;
        let side = |cells: &[CellKey]| {
            let v = replica.returns()?.version(cells, job.apart)?;
            let of = people(now.world, now.members.iter().copied());
            let side = Kept::of(v, of, now.unix)?.side();
            let names = named_places(now.world, &replica.view(), cells.iter().map(|c| [*c]));
            Some((side, names.into_iter().find(|n| !n.is_empty()).unwrap_or_default()))
        };
        self.may_go_in(l, now.step.steps_before + job.apart.0, now.step.now, place, inline, side)
    }

    fn may_go_in(
        &mut self,
        mut l: Lost,
        parted: u64,
        now: HostTime,
        place: Option<&Place>,
        inline: bool,
        side: impl FnOnce(&[CellKey]) -> Option<(Side, String)>,
    ) -> bool {
        if let Some((_, over)) = self.over.as_ref().filter(|(of, _)| *of == l.parted) {
            l.cells.retain(|c| !over.contains(c));
        }
        if l.cells.is_empty() || self.done.as_ref().is_some_and(|(of, _)| *of == l) {
            return true;
        }
        if let Some((of, rx)) = self.saving.take() {
            match rx.try_recv() {
                Err(TryRecvError::Empty) => {
                    self.saving = Some((of, rx));
                    return false;
                }
                Ok(how) => {
                    let is_it = of == l;
                    if self.is_written(of, how, now) && is_it {
                        return true;
                    }
                }
                Err(TryRecvError::Disconnected) => self.not_saved("the game stopped writing it", now),
            }
        }
        if self.rests.is_some_and(|until| now < until) {
            return false;
        }
        self.rests = None;
        let Some(place) = place.cloned() else {
            self.done = Some((l, None));
            return true;
        };
        let cells: Vec<CellKey> = l.cells.iter().copied().collect();
        let Some((side, name)) = side(&cells) else {
            self.not_saved("its state couldn't be read", now);
            return false;
        };
        let before = self.done.as_ref().and_then(|(_, v)| *v);
        let write = move || -> Result<Version, String> {
            let site = Site { settings: &place.settings, built: place.built, cells, parted, name };
            let v = sides::save_own(&place.versions, &site, &side).map_err(|e| match e {
                Unkept::Full => "this PC's disk is full".to_string(),
                Unkept::Other(e) => e,
            })?;
            if let Some(Err(e)) = before.map(|b| place.versions.delete(&b)) {
                crate::err!("versions: one that was saved for an earlier try of a return couldn't be removed: {e}");
            }
            Ok(v)
        };
        if inline {
            return self.is_written(l, write(), now);
        }
        let (tx, rx) = channel();
        let all = move || {
            crate::world::step_back();
            let _ = tx.send(write());
        };
        // If it doesn't start, `tx` is gone, and that is heard.
        if let Err(e) = std::thread::Builder::new().name("own-version".into()).spawn(all) {
            crate::err!("regions: this player's version can't be written: {e}");
        }
        self.saving = Some((l, rx));
        false
    }

    /// Whether it is on the disk.
    fn is_written(&mut self, of: Lost, how: Result<Version, String>, now: HostTime) -> bool {
        match how {
            Ok(v) => {
                (self.done, self.said) = (Some((of, Some(v))), false);
                true
            }
            Err(why) => {
                self.not_saved(&why, now);
                false
            }
        }
    }

    fn not_saved(&mut self, why: &str, now: HostTime) {
        self.rests = Some(now.plus(REST));
        crate::err!("regions: a return waits, since this player's version of some places couldn't be saved: {why}");
        if !std::mem::replace(&mut self.said, true) {
            self.news.push(not_saved(why));
        }
    }

    /// The job `id` is in.
    pub(super) fn is_in(&mut self, id: u32) {
        let Some((l, saved)) = self.done.take_if(|(l, _)| l.id == id) else { return };
        self.news.push(line(saved.is_some()));
        match &mut self.over {
            Some((of, cells)) if *of == l.parted => cells.extend(l.cells),
            over => *over = Some((l.parted, l.cells)),
        }
    }

    /// What the player is to read.
    pub(super) fn take_news(&mut self) -> Vec<String> {
        std::mem::take(&mut self.news)
    }
}

/// Once it is in. `saved`: under Domains, and not only gone from here since nothing of this world is ever saved.
fn line(saved: bool) -> String {
    let yours = if saved { "Yours is saved under Domains." } else { "What you did there isn't in it." };
    format!("In some places your version and the others' couldn't be put together, so theirs stays there. {yours}")
}

fn not_saved(why: &str) -> String {
    format!(
        "In some places the others' version is to stay, but yours couldn't be saved ({why}). Until it is, the two aren't put together. \
         That's tried again in a minute."
    )
}

#[cfg(test)]
mod tests {
    use pe_seams::{Hash, LineId, Pos};

    use super::*;
    use crate::home::versions::{Health, Versions, Whose};

    const LINE: LineId = LineId(Hash([4; 32]));

    fn cell(x: i128) -> CellKey {
        CellKey { level: -5, c: [x, 0, 0] }
    }

    fn at(s: i64) -> HostTime {
        HostTime(s * 1_000_000_000)
    }

    fn of(id: u32, cells: &[CellKey]) -> Lost {
        Lost { id, parted: Frame(900), cells: cells.iter().copied().collect() }
    }

    fn side(cells: &[CellKey]) -> Option<(Side, String)> {
        let c = pe_world::test_util::big_home(3, 0, 0);
        let w = pe_world::preset::home::home_on(LINE, 5, pe_world::BlobStore::default(), Pos::ORIGIN, &c).ok()?.world;
        assert!(!cells.is_empty());
        let state = sides::state(&w, None);
        Some((Side { state, people: Vec::new(), until: 1000, removed: Vec::new() }, "Barn".into()))
    }

    fn place(dir: &std::path::Path) -> Place {
        let settings = crate::home::Settings { domain: Some([7; 16]), ..Default::default() };
        Place { versions: Versions::at(dir.to_path_buf()), settings, built: (LINE, 5) }
    }

    /// What is lost is on the disk before the return may go in, and the player reads of it once it is in. A return that is tried again saves it anew and leaves one version, and one that goes in
    /// once more saves only what it takes besides. Where nothing is lost nothing happens. Red if it may go in at once, and with the version of the last try left there.
    #[test]
    fn whoever_loses_a_place_has_it_saved_before() {
        let dir = std::env::temp_dir().join(format!("pe-own-kept-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let place = place(&dir);
        let saved = || place.versions.list().expect("the versions");
        let mut k = OwnKept::default();
        assert!(k.may_go_in(of(1, &[]), 900, at(0), Some(&place), true, side), "nothing is lost");
        k.is_in(1);
        assert!(k.take_news().is_empty() && saved().is_empty());

        assert!(k.may_go_in(of(2, &[cell(1)]), 900, at(1), Some(&place), true, side));
        let first = saved();
        assert_eq!(first.iter().map(|v| (v.about.whose, v.health)).collect::<Vec<_>>(), [(Whose::Own, Health::Whole)]);
        let cells = sides::Cells::of(&place.versions, &first[0].version).expect("of a place");
        assert_eq!((cells.cells, cells.parted), (vec![cell(1)], 900));
        assert!(k.may_go_in(of(2, &[cell(1)]), 900, at(2), Some(&place), true, |_| panic!("once")));
        assert!(k.take_news().is_empty(), "it isn't in yet");
        // That one came to nothing.
        assert!(k.may_go_in(of(3, &[cell(1), cell(2)]), 900, at(40), Some(&place), true, side));
        let second = saved();
        assert!(second.len() == 1 && second[0].version != first[0].version, "{second:?}");
        k.is_in(3);
        assert_eq!(k.take_news(), [line(true)]);
        // Once more, with one place besides.
        assert!(k.may_go_in(of(4, &[cell(1), cell(2)]), 900, at(50), Some(&place), true, |_| panic!("it is saved")));
        let more = |cells: &[CellKey]| {
            assert_eq!(cells, [cell(3)]);
            side(cells)
        };
        assert!(k.may_go_in(of(5, &[cell(1), cell(2), cell(3)]), 900, at(60), Some(&place), true, more));
        assert_eq!(saved().len(), 2, "what went in stays saved");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// On a thread of its own it is waited for. If it can't be written nothing goes in, the player reads why once, and a minute later it is tried again. In a world that is no home nothing is
    /// saved, and the player reads that.
    #[test]
    fn nothing_goes_in_while_it_can_t_be_saved() {
        let dir = std::env::temp_dir().join(format!("pe-own-kept-not-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_file(&dir);
        // A file where the folder is to be.
        std::fs::write(&dir, b"x").expect("a file");
        let place = place(&dir);
        let l = || of(1, &[cell(1)]);
        let mut k = OwnKept::default();
        assert!(!k.may_go_in(l(), 900, at(0), Some(&place), true, side));
        let said = k.take_news();
        assert!(said.len() == 1 && said[0].contains("couldn't be saved ("), "{said:?}");
        assert!(!k.may_go_in(l(), 900, at(59), Some(&place), true, |_| panic!("it rests")));
        assert!(!k.may_go_in(l(), 900, at(61), Some(&place), true, side));
        assert!(k.take_news().is_empty(), "once");
        std::fs::remove_file(&dir).expect("removed");
        assert!(!k.may_go_in(l(), 900, at(122), Some(&place), false, side), "it is being written");
        let until = std::time::Instant::now() + Duration::from_secs(20);
        while !k.may_go_in(l(), 900, at(123), Some(&place), false, |_| panic!("it is being written")) {
            assert!(std::time::Instant::now() < until, "it is written");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(place.versions.list().expect("the versions").len(), 1);

        let mut k = OwnKept::default();
        assert!(k.may_go_in(l(), 900, at(0), None, true, |_| panic!("nothing is saved")));
        k.is_in(1);
        assert_eq!(k.take_news(), [line(false)]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
