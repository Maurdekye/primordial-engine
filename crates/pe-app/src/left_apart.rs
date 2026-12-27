//! (Regions, step 4) A visitor who leaves while the others don't have what they did: it would be gone with their game, since only the domain's owner saves it. So it is saved as a version of their own under Domains first
//! ([`crate::home::versions`]).
//!
//! - **The others have it** as long as an admin among them is connected and one with this player: nothing of theirs is held back here, and they don't say that they lack something of this player's. Another visitor isn't enough: if
//!   the owner's line goes, two who visit them are left with each other, and once both have gone nobody has it. Now and then that saves a version too many.
//! - **It counts since the last moment they had it,** and [`BEFORE`] more: somebody counts as away only some seconds after their line went.
//! - **Only if this player did something since then:** an edit, a push, a grab or a throw. Walking about and shoving things with the body or a hand don't count.
//! - **An ordinary leave** saves nothing and waits for nothing.
//! - **Whoever closes the game twice** doesn't lose it either: a second request to quit ends the game at once, but as long as there is something that only this machine has it waits for that ([`waits`]). It is written once, since
//!   the quit runs once ([`crate::console`]).
//!
//! `Sim` does the saving; there is no I/O here.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use pe_seams::{Class, Frame, MemberKey, SignedEntry};
use pe_world::Input;

/// How long before it shows that nobody has it any more the line may have been gone: 3 s until somebody counts as away, and what was on its way.
pub const BEFORE: Duration = Duration::from_secs(5);
/// How long the game waits for the version to be written. A large world takes some seconds. A disk that hangs may not keep the game from closing for good.
pub const SAVES: Duration = Duration::from_secs(30);
pub const SAVING: &str = "Saving what you did while you were cut off…";
pub const SAVED: &str = "What you did while you were cut off is saved as your own version, under Domains.";

pub fn not_saved(why: &str) -> String {
    format!("What you did while you were cut off couldn't be saved: {why}")
}

/// How many games in this process have something that nobody else has and that isn't written yet.
static AT_RISK: AtomicUsize = AtomicUsize::new(0);

/// The process is to end at once: first what only it has is written, for [`SAVES`] at most. Nothing is waited for if there is none.
pub fn waits() {
    waits_for(&AT_RISK, SAVES);
}

fn waits_for(risk: &AtomicUsize, limit: Duration) {
    if risk.load(Ordering::Acquire) == 0 {
        return;
    }
    crate::out!("{SAVING}");
    let until = Instant::now() + limit;
    while risk.load(Ordering::Acquire) > 0 && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// One game's part of such a count. It ends with the game.
#[derive(Debug)]
struct Risk {
    of: &'static AtomicUsize,
    is: bool,
}

impl Default for Risk {
    fn default() -> Self {
        Risk { of: &AT_RISK, is: false }
    }
}

impl Risk {
    fn set(&mut self, is: bool) {
        match (std::mem::replace(&mut self.is, is), is) {
            (false, true) => _ = self.of.fetch_add(1, Ordering::AcqRel),
            (true, false) => _ = self.of.fetch_sub(1, Ordering::AcqRel),
            _ => {}
        }
    }
}

impl Drop for Risk {
    fn drop(&mut self) {
        self.set(false);
    }
}

/// What this player did, and since when nobody else has it.
#[derive(Debug, Default)]
pub struct Did {
    risk: Risk,
    /// All before this frame was looked at.
    to: Option<Frame>,
    last: Option<Frame>,
    since: Option<Frame>,
    /// Who had it, as of the last tick before they left.
    pub had_by: Vec<MemberKey>,
    /// One of those has said since that they have the `Leave`.
    pub heard: bool,
}

fn is_doing(e: &SignedEntry) -> bool {
    match e.entry.class {
        Class::Edit => true,
        Class::Input => {
            matches!(
                Input::decode(&e.entry.payload),
                Some(Input::Push { .. } | Input::Grab { .. } | Input::Throw { .. })
            )
        }
        _ => false,
    }
}

impl Did {
    /// Each tick: what `me` did before frame `to`. `entries` gives those of a frame.
    pub fn look<'a>(&mut self, me: &MemberKey, to: Frame, entries: impl Fn(Frame) -> &'a [SignedEntry]) {
        let from = self.to.unwrap_or(to);
        for f in from.0..to.0 {
            if entries(Frame(f)).iter().any(|e| e.entry.author == *me && is_doing(e)) {
                self.last = Some(Frame(f));
            }
        }
        self.to = Some(from.max(to));
        self.risk.set(self.is_lost());
    }

    /// Each tick until they leave, at frame `at`: who else has all that they did. `alone`: no other admin is a member, so nobody is cut off from one now.
    pub fn is_with(&mut self, had_by: Vec<MemberKey>, alone: bool, at: Frame, hz: u32) {
        self.since = match (had_by.is_empty(), alone) {
            (true, false) => self.since.or(Some(before(at, hz))),
            // An admin who has left since doesn't bring back what they never had.
            (true, true) => self.since,
            (false, _) => None,
        };
        self.had_by = had_by;
        self.risk.set(self.is_lost());
    }

    /// They left by themselves at `at`, and nobody has heard so of those who had it then. Not for whoever was sent home: the others have all that they did, and are gone all the same.
    pub fn nobody_heard(&mut self, at: Frame, hz: u32) {
        self.since = self.since.or(Some(before(at, hz)));
        self.risk.set(self.is_lost());
    }

    /// It is written, or can't be.
    pub fn is_over(&mut self) {
        self.since = None;
        self.risk.set(false);
    }

    /// Whether something they did would be gone.
    pub fn is_lost(&self) -> bool {
        self.since.is_some_and(|since| self.last.is_some_and(|last| last >= since))
    }
}

fn before(at: Frame, hz: u32) -> Frame {
    Frame(at.0.saturating_sub(BEFORE.as_secs() * u64::from(hz)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ANA: MemberKey = MemberKey([2; 32]);

    /// Did something at `last`, was with Ana until `until`, and leaves at 6,000.
    fn lost(last: Option<u64>, until: Option<u64>) -> bool {
        let mut d = Did { last: last.map(Frame), ..Did::default() };
        for f in (0..=6_000).step_by(60) {
            let with = until.is_none_or(|until| f < until);
            d.is_with(if with { vec![ANA] } else { vec![] }, false, Frame(f), 60);
        }
        d.is_lost()
    }

    /// Red if an ordinary leave saves something, if it is saved though nothing was done since the cut, and if what was done in the seconds before the cut showed is left out.
    #[test]
    fn only_what_nobody_else_has_is_lost() {
        assert!(!lost(Some(5_990), None), "the others have it");
        assert!(lost(Some(4_000), Some(3_000)));
        assert!(!lost(Some(1_000), Some(3_000)), "from before the cut");
        assert!(lost(Some(2_800), Some(3_000)), "just before it showed");
        assert!(!lost(None, Some(3_000)), "nothing was done");
    }

    /// The game is closed a second time while the version is being written: it ends only after that, and at once if there is nothing to write. A disk that hangs holds it up no longer than the limit. Red if the second request
    /// ends it in any case.
    #[test]
    fn closing_it_twice_waits_for_what_is_being_written() {
        static OF: AtomicUsize = AtomicUsize::new(0);
        let waited = |limit| {
            let since = Instant::now();
            waits_for(&OF, Duration::from_millis(limit));
            since.elapsed().as_millis()
        };
        assert!(waited(10_000) < 1_000, "there is nothing to write");
        let mut risk = Risk { of: &OF, is: false };
        risk.set(true);
        risk.set(true);
        assert!((100..5_000).contains(&waited(100)), "the limit");
        let writes = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            drop(risk);
        });
        assert!((100..5_000).contains(&waited(10_000)), "until it is written");
        writes.join().expect("it wrote");
        assert_eq!(OF.load(Ordering::Acquire), 0);
    }

    /// Once they are one again nothing is lost any more. Somebody without another admin isn't cut off, but what they did while they were stays lost. And if the line goes just as they leave, it is seen by nobody having heard of that.
    #[test]
    fn it_ends_when_they_are_one_again() {
        let mut d = Did { last: Some(Frame(1_000)), ..Did::default() };
        d.is_with(vec![], false, Frame(900), 60);
        d.is_with(vec![], false, Frame(1_100), 60);
        assert!(d.is_lost());
        d.is_with(vec![ANA], false, Frame(1_200), 60);
        assert!(!d.is_lost());
        d.nobody_heard(Frame(1_250), 60);
        assert!(d.is_lost());
        let mut d = Did { last: Some(Frame(1_000)), ..Did::default() };
        d.is_with(vec![], true, Frame(1_000), 60);
        assert!(!d.is_lost());
        d.is_with(vec![], false, Frame(1_010), 60);
        d.is_with(vec![], true, Frame(1_020), 60);
        assert!(d.is_lost());
    }
}
