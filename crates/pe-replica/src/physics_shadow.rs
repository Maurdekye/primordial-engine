//! L1's shadow (re-solve step 4, track Q, d2 L1 (d)): at every root the replica takes, the whole image's check hash
//! (`physics_global` before L1's switch) beside the id-free `physics_hash` of the same world (`physics_global` since),
//! recorded per member and frame so a run can check that the two agree. Debug and harness only: it costs a second hash per root. The fork's canonical rules (L0),
//! which the id-free hash is sound under, are on in every engine world (track P step 1).
//!
//! The rule a run checks ([`PhysicsShadow::verdicts`]), at every frame where two members' records are compared:
//! 1. equal `physics_global` must give equal `physics_hash` (a miss: the id-free hash is not a function of the state);
//! 2. unequal `physics_global` with equal `physics_hash` is allowed only where the difference is in what the digest
//!    masks (ids, slots, order), and then every later compared frame's `physics_hash` must stay equal (R-H1);
//! 3. unequal `physics_hash` with equal `physics_global` is a finding.
//!
//! Case 1 and case 3 are one check seen from either side: one `physics_global` with two `physics_hash`es. It is also
//! checked across every record, frames and members alike, since the check hash covers the whole state.

use std::collections::BTreeMap;
use std::sync::Mutex;

use pe_seams::{Frame, Hash};

/// One root's two physics hashes: the whole image's check hash (`global`) and `physics_hash` (`l1`) of the same world.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShadowRecord {
    pub member: usize,
    pub frame: Frame,
    pub global: Hash,
    /// `None` when the world could not be encoded (a fault of its own, counted as a finding).
    pub l1: Option<[u8; 32]>,
    /// What the id-free hash masks, fingerprinted by kind (@design-reviewer's addition): a masked-only frame names
    /// which kinds differed.
    pub masked: Option<pe_physics::MaskedPrints>,
}

/// Which masked kinds differ between two records ([`pe_physics::MaskedPrints`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MaskedKinds {
    pub slots: bool,
    pub ids: bool,
    pub order: bool,
}

impl MaskedKinds {
    fn of(a: Option<pe_physics::MaskedPrints>, b: Option<pe_physics::MaskedPrints>) -> Option<MaskedKinds> {
        let (a, b) = (a?, b?);
        Some(MaskedKinds { slots: a.slots != b.slots, ids: a.ids != b.ids, order: a.order != b.order })
    }

    /// No fingerprinted kind differs: the images differ in something else the hash masks (a finding to explain).
    pub fn none(self) -> bool {
        !(self.slots || self.ids || self.order)
    }
}

/// The records of every member that shares it (one per run), in the order they were taken.
#[derive(Debug, Default)]
pub struct PhysicsShadow {
    records: Mutex<Vec<ShadowRecord>>,
}

/// What a run's records show ([`PhysicsShadow::verdicts`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Verdicts {
    /// Records taken.
    pub records: usize,
    /// Frames where at least two members have a record (each member's last at that frame).
    pub compared: usize,
    /// Rule 1 held: the members' check hashes are equal, and so are their id-free hashes.
    pub both_equal: usize,
    /// Rule 2's allowed case: check hashes differ, id-free hashes equal, with the masked kinds that differ (`None`:
    /// a record without fingerprints).
    pub masked_only: Vec<(Frame, usize, usize, Option<MaskedKinds>)>,
    /// Findings to explain: masked-only frames where no fingerprinted kind differs (a subset of `masked_only`).
    pub unexplained: Vec<(Frame, usize, usize)>,
    /// Both differ (a real divergence, which the id-free hash sees too).
    pub both_unequal: usize,
    /// Findings: one check hash with two id-free hashes (rules 1 and 3), as (frame, member, frame, member).
    pub not_a_function: Vec<(Frame, usize, Frame, usize)>,
    /// Findings: after a masked-only frame for a pair of members, a later compared frame where their id-free hashes
    /// differ (rule 2's R-H1 check), as (masked frame, later frame, member, member).
    pub later_split: Vec<(Frame, Frame, usize, usize)>,
    /// Findings: records whose world could not be encoded.
    pub unencoded: usize,
}

impl Verdicts {
    /// No finding: every rule held.
    pub fn clean(&self) -> bool {
        self.not_a_function.is_empty()
            && self.later_split.is_empty()
            && self.unencoded == 0
            && self.unexplained.is_empty()
    }
}

impl PhysicsShadow {
    pub fn new() -> Self {
        Self::default()
    }

    pub(crate) fn note(&self, record: ShadowRecord) {
        self.records.lock().expect("the shadow's lock").push(record);
    }

    /// Every record so far, in the order taken.
    pub fn records(&self) -> Vec<ShadowRecord> {
        self.records.lock().expect("the shadow's lock").clone()
    }

    /// The rule over every record so far.
    pub fn verdicts(&self) -> Verdicts {
        verdicts(&self.records())
    }
}

/// One record's hashes: the check hash, the id-free hash and the masked kinds' prints.
type Hashes = (Hash, Option<[u8; 32]>, Option<pe_physics::MaskedPrints>);

/// The rule over `records` (see the module).
pub fn verdicts(records: &[ShadowRecord]) -> Verdicts {
    let mut v = Verdicts { records: records.len(), ..Verdicts::default() };
    // Rules 1 and 3 across every record: a check hash names one id-free hash.
    let mut first: BTreeMap<Hash, (Option<[u8; 32]>, Frame, usize)> = BTreeMap::new();
    for r in records {
        if r.l1.is_none() {
            v.unencoded += 1;
            continue;
        }
        let seen = first.entry(r.global).or_insert((r.l1, r.frame, r.member));
        if seen.0 != r.l1 {
            v.not_a_function.push((seen.1, seen.2, r.frame, r.member));
        }
    }
    // Each member's last record at each frame: what its final history held there.
    let mut last: BTreeMap<Frame, BTreeMap<usize, Hashes>> = BTreeMap::new();
    for r in records {
        last.entry(r.frame).or_default().insert(r.member, (r.global, r.l1, r.masked));
    }
    // For rule 2: the first masked-only frame of each member pair.
    let mut masked: BTreeMap<(usize, usize), Frame> = BTreeMap::new();
    for (&frame, members) in &last {
        if members.len() < 2 {
            continue;
        }
        v.compared += 1;
        let list: Vec<_> = members.iter().collect();
        for (i, &(&a, &(ga, la, ma))) in list.iter().enumerate() {
            for &(&b, &(gb, lb, mb)) in &list[i + 1..] {
                let (Some(la), Some(lb)) = (la, lb) else { continue };
                match (ga == gb, la == lb) {
                    (true, true) => v.both_equal += 1,
                    (true, false) => {} // counted by the function check above
                    (false, true) => {
                        let kinds = MaskedKinds::of(ma, mb);
                        if kinds.is_some_and(MaskedKinds::none) {
                            v.unexplained.push((frame, a, b));
                        }
                        v.masked_only.push((frame, a, b, kinds));
                        masked.entry((a, b)).or_insert(frame);
                    }
                    (false, false) => {
                        v.both_unequal += 1;
                        if let Some(&since) = masked.get(&(a, b)) {
                            v.later_split.push((since, frame, a, b));
                        }
                    }
                }
            }
        }
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(member: usize, frame: u64, global: u8, l1: u8) -> ShadowRecord {
        ShadowRecord { member, frame: Frame(frame), global: Hash([global; 32]), l1: Some([l1; 32]), masked: None }
    }

    #[test]
    fn agreeing_members_are_clean() {
        let v = verdicts(&[r(0, 6, 1, 1), r(1, 6, 1, 1), r(0, 12, 2, 2), r(1, 12, 2, 2)]);
        assert!(v.clean());
        assert_eq!((v.compared, v.both_equal), (2, 2));
    }

    #[test]
    fn one_check_hash_with_two_id_free_hashes_is_a_finding() {
        let v = verdicts(&[r(0, 6, 1, 1), r(1, 6, 1, 9)]);
        assert!(!v.clean());
        assert_eq!(v.not_a_function, vec![(Frame(6), 0, Frame(6), 1)]);
    }

    #[test]
    fn a_masked_only_difference_that_splits_later_is_a_finding() {
        let ok = verdicts(&[r(0, 6, 1, 5), r(1, 6, 2, 5), r(0, 12, 3, 6), r(1, 12, 4, 6)]);
        assert!(ok.clean());
        assert_eq!(ok.masked_only.len(), 2);
        let split = verdicts(&[r(0, 6, 1, 5), r(1, 6, 2, 5), r(0, 12, 3, 6), r(1, 12, 4, 7)]);
        assert_eq!(split.later_split, vec![(Frame(6), Frame(12), 0, 1)]);
    }

    #[test]
    fn a_masked_only_frame_names_the_kinds_that_differ() {
        let prints = |slots, order| Some(pe_physics::MaskedPrints { slots, ids: 1, order });
        let m = |member, global, masked| ShadowRecord { masked, ..r(member, 6, global, 5) };
        let v = verdicts(&[m(0, 1, prints(1, 1)), m(1, 2, prints(2, 1))]);
        assert!(v.clean());
        let kinds = MaskedKinds { slots: true, ids: false, order: false };
        assert_eq!(v.masked_only, vec![(Frame(6), 0, 1, Some(kinds))]);
        // The images differ, the encodings don't, and no fingerprinted kind does: a finding to explain.
        let v = verdicts(&[m(0, 1, prints(1, 1)), m(1, 2, prints(1, 1))]);
        assert_eq!(v.unexplained, vec![(Frame(6), 0, 1)]);
        assert!(!v.clean());
    }

    #[test]
    fn the_last_record_at_a_frame_is_compared() {
        // Member 1 re-simulated frame 6 onto the agreed state: only its last record there counts across members.
        let v = verdicts(&[r(0, 6, 1, 1), r(1, 6, 2, 2), r(1, 6, 1, 1)]);
        assert!(v.clean());
        assert_eq!((v.both_equal, v.both_unequal), (1, 0));
    }
}
