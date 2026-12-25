//! The counters pe-diverge keeps itself (divergence.md 7). The display layer's come from pe-render, rollback depth
//! from pe-replica and `voided_own` from pe-agree; pe-app gathers them all.

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    /// (M2 F6) Pairs this machine is in that went desynced (a matching set digest, different roots), each counted
    /// once; and those that ended (in step again at a later frame, or the peer gone).
    pub desyncs: u64,
    pub desyncs_ended: u64,
    /// Desync episodes: from this machine's first desynced pair until it has none (divergence.md 3-5).
    pub episodes: u64,
    pub episodes_ended: u64,
    /// Step 1, "check myself" (rung 1): rechecks started, and those whose swap changed my state.
    pub rechecks: u64,
    pub rechecks_changed: u64,
    /// Step 2 or 3: worlds taken (asked of pe-app's history fetch), and those that failed.
    pub takes: u64,
    pub takes_failed: u64,
    /// (Recovery finding 3) Automatic takes withdrawn before they went, or while they waited for their bound: the
    /// episode ended, or its group changed, on the tick that decided them. One that never went isn't in `takes`; one
    /// that was already waiting still is.
    pub takes_withdrawn: u64,
    /// Failed takes decided again after their back-off (a standing `TakeFailed`).
    pub take_retries: u64,
    /// Step 3's self-checks run, and those that failed: the physics self-test, or a late action this machine knows it
    /// couldn't apply.
    pub self_checks: u64,
    pub self_checks_failed: u64,
    /// Episodes left standing at step 3 (one against one, no majority, or a script this machine couldn't build): shown,
    /// nothing runs until a player takes a world.
    pub standing: u64,
    /// Repairs by the rung that cured them; index 0 is rung 1 (a recheck), 1 is rung 2 (a world taken).
    pub cured_by_rung: [u64; 5],
    /// Rung attempts that failed.
    pub rung_failures: u64,
    /// From the episode's start to the cure, in host nanoseconds, one entry per cure.
    pub repair_latency_nanos: Vec<u64>,
    /// Bytes of records and physics images pulled for images.
    pub repair_bytes: u64,
    /// A source whose records failed their proof, that did not hold the root, or went silent: each moves to the next.
    pub source_faults: u64,
    /// Sources left after answering `Busy` `n_busy_max` times in a row: over budget, not faulty, so counted apart
    /// from `source_faults` (@shader-reviewer, nit a).
    pub busy_rotations: u64,
    /// Desyncs whose bundles go without replay evidence (6): the base's state or the entries from it no longer kept,
    /// or the state over `evidence_max_bytes`.
    pub evidence_skipped: u64,
    pub bundles_written: u64,
    /// Messages from peers that did not decode.
    pub bad_messages: u64,
    /// Well-formed replies nobody was waiting for (late, or from a source already given up): ignored.
    pub stale_replies: u64,
    /// Requests refused: an unknown root, a peer over its budget, a peer outside the present set, or a second physics
    /// image of one root.
    pub serve_refused: u64,
    /// Messages not sent because they broke a codec limit (nothing is truncated).
    pub encode_refused: u64,
    /// Blobs and record pieces an image's pull fetched after the record replies named them (divergence.md 4.2, step 3).
    pub blobs_pulled: u64,
    pub pieces_pulled: u64,
    /// Named blobs an earlier, failed attempt had already hashed: taken from the cache, not pulled again.
    pub blobs_reused: u64,
    /// M2 F5's image at a signed frame (`crate::image`). As a donor: images offered, and asks refused (not present,
    /// over budget, or nothing held). As a joiner: images imported, and accepted ones that failed (`ImportFailed` or
    /// `Lost`).
    pub images_offered: u64,
    pub image_refused: u64,
    pub images_imported: u64,
    pub image_failures: u64,
    /// (Isolation Invariance, step 18) Pulls compared with a state of mine, so that only what differs is fetched, and the
    /// records any pull took in for an import. As a donor: the records sent.
    pub pulls_onto_own: u64,
    pub records_asked: u64,
    pub records_served: u64,
    /// Bodies whose groups were asked for, requests for them, and pulls that took the whole physics image after all,
    /// though the rest was compared with a state of mine.
    pub groups_asked: u64,
    pub group_requests: u64,
    /// (Regions, step 2) Portions of an image given to the replica.
    pub portions_given: u64,
    pub groups_to_whole: u64,
}
