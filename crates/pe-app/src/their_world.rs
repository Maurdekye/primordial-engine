//! (Regions, step 4; divergence.md 4.5n) Whoever comes back after a time apart is among the others at once, while this machine works out
//! what both sides did ([`crate::returning`]). If that takes longer than a moment, the others' world is begun beside the running one, as a
//! newcomer begins it ([`crate::part_start`]), the cells around the player come into it, and from then on they see it and act in it. What
//! they did alone is out of view until it is merged, and a line says so. This says what comes when; `Sim` does it, and there is no
//! I/O here.
//!
//! - **Only what is shown changes.** The running world goes on, is what this machine states and saves, and gives others their cells but
//!   for those of the world looked at. Once the merged world is in, it is shown again and the other one goes.
//! - **Nobody signs anything for it.** If it can't be had, the player goes on seeing their own side's world.

use std::collections::BTreeSet;
use std::time::Duration;

use pe_seams::{Frame, HostTime, MemberKey, Pos};

use crate::part_start::Starting;
use crate::walking::Walking;

/// How long a merge may take before the player is shown the others' world.
pub const SOON: Duration = Duration::from_secs(3);
/// How long the cells around the player may take before it is given up for now, and how long until it is tried again.
const FETCH: Duration = Duration::from_secs(30);
const REST: Duration = Duration::from_secs(30);

/// The others whose world is to be seen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Theirs {
    pub who: BTreeSet<MemberKey>,
    /// From when on all of them are heard again: what they did before that comes only with their world.
    pub from: Frame,
}

#[derive(Debug)]
enum Phase {
    Starting(Box<Starting>),
    Fetching { since: HostTime },
    Shown,
    Resting { until: HostTime },
}

/// What is to be done now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Do {
    Wait,
    /// The player is in the others' world from here on.
    Show,
    /// The world beside is given up for now.
    Rest,
}

pub struct TheirWorld {
    pub of: Theirs,
    /// How many returns were merged when this began.
    pub joined: u64,
    phase: Phase,
    at: Option<Pos>,
    /// The walk of the player in that world.
    pub walking: Walking,
}

impl TheirWorld {
    pub fn new(of: Theirs, joined: u64) -> TheirWorld {
        let phase = Phase::Starting(Box::new(Starting::new(None, false)));
        TheirWorld { of, joined, phase, at: None, walking: Walking::default() }
    }

    /// The place that is fetched for the player before they are there; another one only once they are more than a metre from it.
    pub fn aim(&mut self, at: Option<Pos>, now: HostTime) {
        if let (Some(old), Some(new)) = (self.at, at)
            && old.dist2(&new) < 1.0
        {
            return;
        }
        self.at = at;
        self.walking.aim(at, now);
    }

    /// While what every part of it has is asked for.
    pub fn starting(&mut self) -> Option<&mut Starting> {
        match &mut self.phase {
            Phase::Starting(s) => Some(s),
            _ => None,
        }
    }

    /// The world beside has begun.
    pub fn started(&mut self, now: HostTime) {
        (self.phase, self.at, self.walking) = (Phase::Fetching { since: now }, None, Walking::default());
    }

    pub fn rest(&mut self, now: HostTime) {
        self.phase = Phase::Resting { until: now.plus(REST) };
    }

    /// Whether cells come into it.
    pub fn is_there(&self) -> bool {
        matches!(self.phase, Phase::Fetching { .. } | Phase::Shown)
    }

    pub fn is_shown(&self) -> bool {
        matches!(self.phase, Phase::Shown)
    }

    /// One tick. `ready`: all near the player is there, and it has come to the present.
    pub fn next(&mut self, ready: bool, now: HostTime) -> Do {
        match self.phase {
            Phase::Fetching { .. } if ready => {
                self.phase = Phase::Shown;
                Do::Show
            }
            Phase::Fetching { since } if now >= since.plus(FETCH) => {
                self.rest(now);
                Do::Rest
            }
            Phase::Resting { until } if now >= until => {
                self.phase = Phase::Starting(Box::new(Starting::new(None, false)));
                Do::Wait
            }
            _ => Do::Wait,
        }
    }
}

/// Said once the player sees it.
pub fn among_them() -> String {
    "You're back with the others. What you did while you were apart is still being merged and shows up in a moment."
        .into()
}

/// Said once the merged world is shown.
pub fn merged() -> String {
    "What you did while you were apart is merged.".into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: f64) -> HostTime {
        HostTime((s * 1e9) as i64)
    }

    fn begun() -> TheirWorld {
        let mut t = TheirWorld::new(Theirs { who: [MemberKey([1; 32])].into(), from: Frame(600) }, 0);
        assert!(t.starting().is_some() && !t.is_there());
        t.started(at(1.0));
        t
    }

    /// The player is in it once all near them is there, and stays in it.
    #[test]
    fn it_is_shown_once_all_is_there() {
        let mut t = begun();
        assert_eq!((t.next(false, at(2.0)), t.is_shown(), t.is_there()), (Do::Wait, false, true));
        assert_eq!((t.next(true, at(3.0)), t.is_shown()), (Do::Show, true));
        assert_eq!((t.next(false, at(300.0)), t.is_shown()), (Do::Wait, true));
    }

    /// What takes too long rests, and is asked for anew after that.
    #[test]
    fn what_doesn_t_come_is_tried_again_later() {
        let mut t = begun();
        assert_eq!(t.next(false, at(30.9)), Do::Wait);
        assert_eq!((t.next(false, at(31.0)), t.is_there()), (Do::Rest, false));
        assert_eq!((t.next(true, at(60.9)), t.starting().is_some()), (Do::Wait, false));
        assert_eq!((t.next(true, at(61.0)), t.starting().is_some()), (Do::Wait, true));
    }
}
