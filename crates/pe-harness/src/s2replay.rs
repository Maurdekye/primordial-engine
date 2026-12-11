//! P2s's offline replay through S2, for a replica with no key-value oracle (pe-world's): a fresh replica from genesis,
//! given the whole served log up front, steps it straight through with [`Replica::advance`] and takes its root at
//! each signature frame with [`Replica::root_at`]. Nothing in it comes from pe-agree or from the live run's replicas:
//! no late entry, no rollback, no prediction. P2s then holds the live run's signed roots, reached through prediction,
//! late arrivals and re-simulation, to this straight replay ([`crate::props::p2s_live_equals_replay`]).
//!
//! The replay's source holds each served entry at its stamp, in served order; voided entries are absent. It never
//! trims, so the replica keeps a saved state for every frame of the run. Test runs so far are a few hundred frames
//! (the ball-pit run: 240); past [`MAX_FRAMES`] the replay refuses and returns nothing, so P2s fails loudly instead of
//! the replay eating memory.
//!
//! The roots are keyed on line 0.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use pe_seams::{EntrySource, Frame as SeamFrame, Replica, SignedEntry};

use crate::seamnode::FinalLog;
use crate::trace::{Frame, Hash, Line};

/// The longest run the replay steps: a minute at 60 Hz, a bound chosen well above the runs measured (240 frames),
/// not a measured limit.
pub const MAX_FRAMES: u64 = 3_600;

/// The most `advance` calls one frame may take before the replay gives up on it (the budget below makes one enough).
const MAX_CALLS: usize = 1_000;

/// The served log as an entry source: every entry at its stamp, every frame kept.
struct Static {
    at: BTreeMap<u64, Vec<SignedEntry>>,
}

impl EntrySource for Static {
    fn entries_at(&self, frame: SeamFrame) -> Option<&[SignedEntry]> {
        Some(self.at.get(&frame.0).map_or(&[], Vec::as_slice))
    }
    fn kept_from(&self) -> SeamFrame {
        SeamFrame(0)
    }
    fn take_changed_from(&mut self) -> Option<SeamFrame> {
        None
    }
}

/// The straight replay through S2 of `log`'s entries, taking the root at each of `frames` (the signature frames
/// members signed) with `root_at` (`Replica::root_at`, or a test's stand-in). Roots on line 0. A frame whose root the
/// replica can't give is left out, and P2s reports it as missing. Empty if a frame passes [`MAX_FRAMES`].
pub fn replay_frames<R: Replica>(
    mut replica: R,
    log: &FinalLog,
    frames: &BTreeSet<Frame>,
    root_at: impl Fn(&mut R, SeamFrame, &mut dyn EntrySource) -> Result<pe_seams::Hash, pe_seams::RootError>,
) -> BTreeMap<(Line, Frame), Hash> {
    if frames.last().is_some_and(|&f| f > MAX_FRAMES) {
        return BTreeMap::new();
    }
    let mut src = Static { at: BTreeMap::new() };
    for e in &log.entries {
        src.at.entry(e.entry.stamp.0).or_default().push(e.clone());
    }
    replica.set_budget(Duration::from_secs(3_600));
    let mut out = BTreeMap::new();
    for &f in frames {
        let mut calls = 0;
        while calls < MAX_CALLS && !replica.advance(SeamFrame(f), &mut src).caught_up {
            calls += 1;
        }
        if let Ok(root) = root_at(&mut replica, SeamFrame(f), &mut src) {
            out.insert((0, f), root.0);
        }
    }
    out
}

/// The longest log among `logs`: the replay's input. P4s checks that the members' served sets agree.
pub fn reference(logs: &[FinalLog]) -> FinalLog {
    logs.iter().max_by_key(|l| l.entries.len()).cloned().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_replay_refuses_a_run_past_its_frame_bound() {
        let frames: BTreeSet<Frame> = [6, MAX_FRAMES + 6].into();
        let log = FinalLog::default();
        // The bound is checked before the replica is touched, so any replica will do; the key-value one is at hand.
        let r = crate::kvrep::KvSeamReplica::new(Vec::new(), &crate::kv::Template::AllAdmin, &[]);
        assert!(replay_frames(r, &log, &frames, |r, f, s| r.root_at(f, s)).is_empty());
    }
}
