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
    fn the_set_digest_ignores_the_heads_order_and_sees_each_field() {
        let d = set_digest([(c(1), 3, e(1)), (c(2), 1, e(2))]);
        assert_eq!(d, set_digest([(c(2), 1, e(2)), (c(1), 3, e(1))]));
        assert_ne!(d, set_digest([(c(1), 4, e(1)), (c(2), 1, e(2))]));
        assert_ne!(d, set_digest([(c(1), 3, e(3)), (c(2), 1, e(2))]));
        assert_ne!(d, set_digest([(c(1), 3, e(1))]));
        assert_ne!(set_digest([]), set_digest([(c(1), 0, e(0))]));
    }
}
