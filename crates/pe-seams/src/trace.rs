//! One trace vocabulary (DESIGN.md 10, S3.8): what the harness records and its properties read, from both cores
//! that decide things about a session, agreement (S3) and divergence (pe-diverge). Each core returns its own event
//! type; the harness wraps them in [`TraceEvent`].
//!
//! The model (models/cuts) keeps its own action vocabulary; the harness's `conform` maps these onto it.

use crate::agree::AgreeEvent;
use crate::ids::{Frame, Hash, MemberKey};

/// A repair rung (divergence.md 4).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Rung(pub u8);

/// What pe-diverge reports (divergence.md 11.4; @diverge-eng's list in DESIGN.md S3.8). (M2 F6) Keyed by the
/// signature frame `at` a desync was found at (note 4.1's `since`), not by a cut: there are none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DivergeEvent {
    /// A pair this machine is in went desynced at `at`: a matching set digest, with `mine` and `theirs` as roots.
    Desynced {
        peer: MemberKey,
        at: Frame,
        mine: Hash,
        theirs: Hash,
    },
    RungStarted {
        at: Frame,
        rung: Rung,
    },
    RungFailed {
        at: Frame,
        rung: Rung,
        why: String,
    },
    Repaired {
        at: Frame,
        rung: Rung,
    },
    /// The pair with `peer` desynced at `at` compares in step again, or `peer` left the present set.
    DesyncEnded {
        peer: MemberKey,
        at: Frame,
    },
    /// A fault bundle was written (pe-app writes it to disk).
    BundleWritten {
        at: Frame,
        name: String,
    },
    /// A merge was computed (M2).
    MergeComputed {
        at: Frame,
    },
}

/// The harness's trace event: one vocabulary, two producers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TraceEvent {
    Agree(AgreeEvent),
    Diverge(DivergeEvent),
}

impl From<AgreeEvent> for TraceEvent {
    fn from(e: AgreeEvent) -> Self {
        TraceEvent::Agree(e)
    }
}

impl From<DivergeEvent> for TraceEvent {
    fn from(e: DivergeEvent) -> Self {
        TraceEvent::Diverge(e)
    }
}
