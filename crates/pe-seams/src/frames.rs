//! (S3 v1.26; M2 F1, @fable-reviewer's design note "frame signatures replace the vote", draft 4c, sections 2 and 4.)
//! Frame signatures: every `N`th frame each member signs its own world's root there, with the set digest of the
//! entries that state applied. Two signatures of one frame with one digest must carry one root; if they don't, that
//! pair of members is desynced from that frame. A different digest means one of them lacks entries: "catching up",
//! never desynced. In F1 they run beside the vote and change no behaviour.
//!
//! This module holds the seam's types and the one definition of the set digest. pe-agree keeps the signatures and the
//! pair states ([`crate::Agreement::sign_frame`], [`crate::Agreement::pair_states`],
//! [`crate::Agreement::sig_events`]); the replica supplies the points it signs.

use crate::{ChainId, EntryRef, Frame, Hash, Hasher, MemberKey};

/// The set digest's hashing context.
const SET_DIGEST: &str = "pe.seams.set-digest.v1";

/// The set digest D(k) (note 2.2): for every chain with an entry applied in the state, in chain-id order, the chain id,
/// the seq of its last applied entry and that entry's id. Chains are hash-linked and an author's stamps never go down,
/// so the last applied entry commits to every earlier one of its chain. Absolute: from the chains' heads, never
/// relative to a state the machine imported. Heads may come in any order; at most one per chain.
pub fn set_digest(heads: impl IntoIterator<Item = (ChainId, u64, EntryRef)>) -> Hash {
    let mut heads: Vec<(ChainId, u64, EntryRef)> = heads.into_iter().collect();
    heads.sort_unstable_by_key(|&(chain, _, _)| chain);
    debug_assert!(heads.windows(2).all(|w| w[0].0 != w[1].0), "one head per chain (@fable-reviewer's Low)");
    let mut h = Hasher::new(SET_DIGEST);
    h.write_u64(heads.len() as u64);
    for (chain, seq, entry) in heads {
        h.write_hash(&chain.0).write_u64(seq).write_hash(&entry.0);
    }
    h.finish()
}

/// The signature interval in frames (design note 2.1, draft 4d; @fable-reviewer and @engine-architect): `sig_every`
/// (`N`, a world setting) rounded to the nearest multiple of the cut grid `cut_every`, and at least one grid step, so
/// every signature frame is a grid frame, where the replica already takes a root. 120 at 60 and 120 Hz, 119 at 72 Hz,
/// 117 at 90 Hz. Signature frames are its multiples under the rate in force, never counted from a rate change.
pub fn sig_interval(sig_every: u64, cut_every: u64) -> u64 {
    let c = cut_every.max(1);
    ((sig_every.saturating_mul(2) + c) / (2 * c)).max(1) * c
}

/// About how many seconds lie between two common frames ([`common_interval`]).
pub const COMMON_EVERY: u64 = 5;

/// (Every player holds the whole domain; `regions/95`) As of which frames everybody tells the others what has changed at theirs: the multiples of
/// this, the multiple of `stated` ([`sig_interval`]) that is nearest to [`COMMON_EVERY`] seconds. A state can only be given as of a stated
/// frame. 360 at 60 Hz, 600 at 120 Hz, 357 at 72 Hz, 468 at 90 Hz. 0 where nothing is stated.
pub fn common_interval(stated: u64, rate_hz: u32) -> u64 {
    if stated == 0 {
        return 0;
    }
    let want = COMMON_EVERY * u64::from(rate_hz);
    ((want * 2 + stated) / (2 * stated)).max(1) * stated
}

/// (M2 F6, the signature-frame predicate.) Whether `f` is a signature frame at `interval` (a [`sig_interval`]): its
/// multiples, never counted from a rate change. Frame 0 is one, so a joiner's first frame can be. The replica takes a
/// root, and records it, at exactly these frames (F6 piece B). `false` for every frame at interval 0.
pub fn is_sig_frame(f: Frame, interval: u64) -> bool {
    interval > 0 && f.0.is_multiple_of(interval)
}

/// What a member signs at a frame: the frame, the set digest of the state there, and the state's root.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SigPoint {
    pub frame: Frame,
    pub digest: Hash,
    pub root: Hash,
}

/// How two members stand, as one member sees it from the frame signatures it holds (note 4.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PairState {
    /// No frame compared yet.
    Unknown,
    /// At `at`, the newest frame compared, a digest matched and the roots were equal.
    InStep { at: Frame },
    /// No digest has matched for [`CATCHING_UP_PERIODS`] signature periods past `last_in_step` (or since the pair
    /// was first seen): one of them lacks entries. Not a fault.
    CatchingUp { last_in_step: Option<Frame> },
    /// At `since`, a digest matched and the roots differed (`roots`: the lower key's, then the higher's). It stays
    /// until a later frame matches with equal roots.
    Desynced { since: Frame, roots: [Hash; 2], last_in_step: Option<Frame> },
}

/// Signature periods without a matching digest after which a pair counts as catching up (note 4.1, "longer than a
/// few signature periods"; @fable-reviewer's A3: a named constant).
pub const CATCHING_UP_PERIODS: u64 = 3;

/// One pair's state, the lower key first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PairView {
    pub a: MemberKey,
    pub b: MemberKey,
    pub state: PairState,
}

/// What the frame signatures report.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SigEvent {
    /// A pair's state changed.
    Pair(PairView),
    /// A pair matched a digest at `frame`, below the newest frame it compared: recorded, its state left alone
    /// (@fable-reviewer's A3). `in_step`: the roots were equal.
    Late { a: MemberKey, b: MemberKey, frame: Frame, in_step: bool },
    /// `signer` signed two roots for one frame and digest under one revision: provable misbehaviour, shown to admins,
    /// changing nothing else (note 2.3). The first root received is kept.
    Misbehaviour { signer: MemberKey, frame: Frame, digest: Hash, revision: u64, roots: [Hash; 2] },
}

/// (S2 v1.22; M2 F1) What kept this machine's own signature frames from being signed, counted since its start
/// (@fable-reviewer's reviews of F1b): this machine's figures, never world state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SigCounts {
    /// Signature frames passed without a record: the state's heads couldn't be made absolute.
    pub unrecorded: u64,
    /// Records dropped because no root of their state can be had any more, or because this machine is too slow to take
    /// every signature frame's.
    pub dropped: u64,
    /// Set roots refused because the state re-stepped didn't hold the set asked for.
    pub wrong_set: u64,
    /// (M2 F6 E, @engine-architect) Holes held past `T_join`: a chain's entry missing below its head, neither stepped
    /// nor declared void by the source, for 30 s or more. Each counts once (and as a fault); the frames above it stay
    /// unsigned until it fills.
    pub stale_holes: u64,
    /// Roots taken off the step that were compared with the live state's own (a debug build, or the check's setting).
    pub checked: u64,
    /// Those compared with one taken from the kept state instead, where the step has no whole root to compare: that
    /// checks the thread, not the state it was given.
    pub checked_kept: u64,
    /// Of both, those that differed: a fault each. And the first such frame.
    pub check_failed: u64,
    pub check_failed_at: Option<Frame>,
}

/// One of [`SigCounts::stale_holes`]: actions of `author` that this machine's world lacks though it has later ones of the same chain, for 30 s. It states nothing from `since` on until they are in, or known to be none that count.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LastingGap {
    /// `None` if it can't be told.
    pub author: Option<MemberKey>,
    pub chain: ChainId,
    /// The first of them, from the first number to the last.
    pub lacks: (u64, u64),
    pub since: Frame,
    /// Whether the first of them is here all the same, and only not in the world.
    pub is_here: bool,
}

/// (S2 v1.38) How often and how far late input moved the local member's own body on this machine after it was shown,
/// counted since this machine's start. This machine's own figures, never world state.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct OwnFeet {
    /// How many times a re-step moved the feet by more than 1 mm at the newest frame already stepped: what the player
    /// sees as a snap, since the view follows the body.
    pub corrections: u64,
    /// Of those, by more than 5 cm.
    pub large: u64,
    /// The farthest one, m, and all of them added up.
    pub max_m: f64,
    pub total_m: f64,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(n: u8) -> ChainId {
        ChainId(Hash::of("t", &[n]))
    }
    fn e(n: u8) -> EntryRef {
        EntryRef(Hash::of("e", &[n]))
    }

    #[test]
    fn the_signature_interval_is_n_rounded_to_the_cut_grid() {
        // (rate, the cut grid at 0.1 s, the interval)
        for (rate, grid, interval) in [(60, 6, 120), (72, 7, 119), (90, 9, 117), (120, 12, 120), (30, 3, 120)] {
            assert_eq!(sig_interval(120, grid), interval, "at {rate} Hz");
        }
        assert_eq!(sig_interval(1, 9), 9, "at least one grid step");
        assert_eq!(sig_interval(120, 0), 120);
    }

    #[test]
    fn common_frames_are_stated_ones_about_five_seconds_apart() {
        for (rate, stated, common) in [(60, 120, 360), (72, 119, 357), (90, 117, 468), (120, 120, 600), (30, 120, 120)]
        {
            assert_eq!(common_interval(stated, rate), common, "at {rate} Hz");
            assert!(is_sig_frame(Frame(common * 7), stated));
        }
        assert_eq!((common_interval(0, 60), common_interval(5_000, 60)), (0, 5_000));
    }

    #[test]
    fn signature_frames_are_the_intervals_multiples_frame_0_included() {
        let i = sig_interval(120, 6);
        assert!(is_sig_frame(Frame(0), i), "frame 0 is a signature frame");
        assert!(is_sig_frame(Frame(120), i) && is_sig_frame(Frame(240), i));
        assert!(!is_sig_frame(Frame(6), i) && !is_sig_frame(Frame(119), i) && !is_sig_frame(Frame(121), i));
        assert!(!is_sig_frame(Frame(0), 0), "no signature frame at interval 0");
    }

    #[test]
    fn the_set_digest_ignores_the_heads_order_and_sees_each_field() {
        let d = set_digest([(c(1), 3, e(1)), (c(2), 1, e(2))]);
        assert_eq!(d, set_digest([(c(2), 1, e(2)), (c(1), 3, e(1))]));
        assert_ne!(d, set_digest([(c(1), 4, e(1)), (c(2), 1, e(2))]));
        assert_ne!(d, set_digest([(c(1), 3, e(3)), (c(2), 1, e(2))]));
        assert_ne!(d, set_digest([(c(1), 3, e(1))]));
        assert_ne!(set_digest([]), set_digest([(c(1), 0, e(0))]));
    }
}
