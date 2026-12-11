//! (M2 F6) What is left of the cut protocol's consensus core once the vote is gone: the timing a node's `Progress`
//! cadence and its acknowledgement grace still read, the body budget its settings still name, and the hash an invite
//! pins a set of members by. The views, proposals, votes, certificates and timeouts are removed.

use pe_seams::{Hash, LineId, MemberKey};

/// Timing, every limit a duration (user ruling). Since F6 only `cadence_ns` (the `Progress` cadence) and the sum
/// `cadence_ns + min_timeout_ns` (an acknowledgement's grace) are read; `max_timeout_ns` stays a world setting pe-app
/// reads for its own waits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timing {
    /// The least time between two `Progress` messages (before F6: between a block and its child's proposal).
    pub cadence_ns: i64,
    /// The view timeout's floor, beyond the cadence (before F6); now part of the acknowledgement grace.
    pub min_timeout_ns: i64,
    /// Its ceiling.
    pub max_timeout_ns: i64,
}

impl Default for Timing {
    fn default() -> Timing {
        Timing { cadence_ns: 100_000_000, min_timeout_ns: 300_000_000, max_timeout_ns: 10_000_000_000 }
    }
}

/// The committed bodies a holder kept to serve members catching up, in encoded bytes (before F6). Still the default
/// of `NodeConfig::body_bytes`, a setting in the world's settings hash.
pub const BODY_BYTES: usize = 64 << 20;

/// The hash an invite pins an epoch's members by (agreement.md 8; @engine-architect, pe-app's invite): the line, the
/// epoch and the members, sorted and distinct.
pub fn members_hash(line: LineId, epoch: u64, members: &[MemberKey]) -> Hash {
    let mut sorted = members.to_vec();
    sorted.sort();
    sorted.dedup();
    let mut h = pe_seams::Hasher::new("pe.agree.members");
    h.write(&line.0.0);
    h.write_u64(epoch);
    h.write_u64(sorted.len() as u64);
    for m in &sorted {
        h.write(&m.0);
    }
    h.finish()
}
