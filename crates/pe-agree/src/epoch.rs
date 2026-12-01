//! What a joiner starts from (agreement.md 8): the epoch certificate that proves the reconfiguring cut E final, and the
//! state at E a new member needs that the certificate doesn't carry. A member that missed E takes the same certificate
//! in ([`verify_certificate`], then `Core::adopt`), and derives the rest itself from E's entries.
//!
//! - **The certificate** is E and its certified descendants in the ending epoch, oldest first, each with a quorum
//!   certificate of it: E's own (its root is the world's root at E, which the joiner's import must match), then each
//!   suffix block's. Some block in it has a child proposed in the very next view, so under the two-chain rule that
//!   block is final, and so is E, its ancestor. A joiner checks it against the ending epoch's members, which its
//!   invite pins ([`EpochStart::verify`]).
//! - **Not covered by the certificate, trusted from the inviter** as the world import at E is (M1): the next epoch's
//!   members and governance state, the head entries of E's chains (each is checked against the head E names) and each
//!   chain's highest final stamp. (S3 v1.17, start v4) Also the merge records at E: the window's checkpoint rows, the
//!   running byte count at E, and the packages accepted within the window (agreement.md 8a; the coordinator's ruling
//!   (e)). (S3 v1.20, start v6) And each member's latest admission frame. A joiner
//!   checks it is among the members. Deriving the members from E's own changes would need E's entries,
//!   which a joiner doesn't hold. A digest over the rows waits with the rest of this list.
//! - **One epoch only:** a joiner whose invite pins an epoch before the one that ended at E can't start yet (it would
//!   need the chain of certificates from the pinned epoch to E and each epoch's entries).

use pe_seams::{Cut, Frame, GovState, Hash, LineId, MemberKey, SignedEntry, Verifier, quorum};

use crate::core::{Block, Proposal, Qc, epoch_domain, vote_bytes};
use pe_log::ChainKey;

/// Most blocks in a certificate: E and its suffix.
pub const MAX_CERT_BLOCKS: usize = 64;

/// A joiner's start (module doc).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EpochStart {
    /// The epoch that ended at E: the one the joiner's invite pins.
    pub epoch: u64,
    /// E, then its certified descendants in `epoch` up to the first block whose parent is in the very previous view
    /// (the shortest such chain), oldest first, each with a certificate of it.
    pub chain: Vec<(Block, Qc)>,
    /// The next epoch's members, sorted, distinct.
    pub members: Vec<MemberKey>,
    /// The next epoch's governance state.
    pub gov: GovState,
    /// The entries E's heads name, those the sender holds.
    pub heads: Vec<SignedEntry>,
    /// Each chain's highest final stamp at E (the back-stamp rule's floor).
    pub final_high: Vec<(ChainKey, Frame)>,
    /// (S3 v1.14) The keys the silence tally removed whose `Remove{k, Departed}` isn't final at E, sorted.
    pub awaiting: Vec<MemberKey>,
    /// (S3 v1.16, start v3.) The next epoch's members that don't vote, sorted, distinct, all among `members`.
    pub non_voters: Vec<MemberKey>,
    /// (S3 v1.17, start v4.) The checkpoint cuts within the merge window at E, E's own included: each one's height,
    /// frame and running byte count, by height, at most [`MAX_CHECKPOINTS`].
    pub checkpoints: Vec<(u64, Frame, u64)>,
    /// (S3 v1.17.) The running byte count at E.
    pub total: u64,
    /// (S3 v1.17.) The packages accepted within the window at E: each id, its segment's hash and `F_M`, by id.
    pub merged: Vec<(pe_seams::package::PackageId, Hash, Frame)>,
    /// (S3 v1.19, start v5.) The landing rules' state at E: the grid, the landing queue with its counted `Ready`
    /// signatures, and the previous verdict's height (no own digests).
    pub landings: crate::ready::Landings,
    /// (S3 v1.20, start v6; v0.1.3 note 2.3.) Every member admitted at a reconfiguring cut, with that cut's frame (its
    /// latest admission), by key. An entry of the key stamped below it has no effect (`BeforeAdmission`). A member from
    /// the line's genesis has none.
    pub admitted: Vec<(MemberKey, Frame)>,
}

/// Most checkpoint rows in a start record: one per second of a 10-minute window, plus the reconfiguring cuts in it.
pub const MAX_CHECKPOINTS: usize = 4096;
/// Most accepted packages in a start record.
pub const MAX_MERGED: usize = 1024;
/// Most grid cuts, signature rows, or differing cuts of one merge in a start record.
pub const MAX_GRID: usize = 4096;

/// Why a start is refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StartError {
    /// Not a start record.
    Malformed,
    /// For another epoch than the invite pins.
    OtherEpoch { start: u64, pinned: u64 },
    /// The certificate doesn't prove E final in the pinned epoch: what failed.
    Certificate(&'static str),
    /// This member isn't among the next epoch's members.
    NotAdmitted,
    /// A head entry isn't the one E names.
    BadHead,
}

impl EpochStart {
    /// E: the first block.
    pub fn e(&self) -> Option<&Cut> {
        self.chain.first().map(|(b, _)| &b.cut)
    }

    /// E's certified root: the world's root at E.
    pub fn root(&self) -> Option<Hash> {
        self.chain.first().map(|(_, q)| q.root)
    }

    /// Check the certificate (module doc) against the ending epoch `pinned` with `members` on `line`, and that `me` is
    /// among the next epoch's members. Returns E.
    pub fn verify(
        &self,
        line: LineId,
        pinned: u64,
        members: &[MemberKey],
        me: MemberKey,
        verifier: &dyn Verifier,
    ) -> Result<&Cut, StartError> {
        if self.epoch != pinned {
            return Err(StartError::OtherEpoch { start: self.epoch, pinned });
        }
        let e = verify_certificate(&self.chain, line, pinned, members, verifier).map_err(StartError::Certificate)?;
        if self.members.binary_search(&me).is_err() {
            return Err(StartError::NotAdmitted);
        }
        if self.members.windows(2).any(|w| w[0] >= w[1]) {
            return Err(StartError::Malformed);
        }
        for h in &self.heads {
            let id = h.id();
            if !e.heads.iter().any(|x| x.entry == id && x.chain == h.entry.chain && x.author == h.entry.author) {
                return Err(StartError::BadHead);
            }
            if !h.verify(verifier) {
                return Err(StartError::BadHead);
            }
        }
        // (S3 v1.20) The admission frames are trusted as `final_high` is, but two things are checked
        // (@fable-reviewer's Low on 390fcb0e1): no one was admitted later than E, and this member, if it wasn't a
        // member of the ending epoch, was admitted at E itself.
        let mine = self.admitted.iter().find(|(k, _)| *k == me).map(|(_, f)| *f);
        let new = members.binary_search(&me).is_err();
        if (new && mine != Some(e.at.frame)) || self.admitted.iter().any(|(_, f)| *f > e.at.frame) {
            return Err(StartError::Malformed);
        }
        Ok(e)
    }
}

/// An epoch certificate as blocks with their certificates (module doc), from the blocks' proposals and the top's
/// certificate: each block is certified by its child's `parent_qc`, the top by `top`.
pub fn chain_of(proposals: &[Proposal], top: &Qc) -> Vec<(Block, Qc)> {
    proposals
        .iter()
        .enumerate()
        .map(|(i, p)| (p.block.clone(), proposals.get(i + 1).map_or_else(|| top.clone(), |c| c.parent_qc.clone())))
        .collect()
}

/// Check an epoch certificate (module doc) against epoch `epoch` with `members` (sorted, distinct) on `line`: every
/// certificate has a quorum of the members signing under the epoch's domain, the blocks chain, every block above E is
/// a suffix cut, and some block's child was proposed in the very next view, so under the two-chain rule E is final.
/// Returns E, or what failed.
pub fn verify_certificate<'a>(
    chain: &'a [(Block, Qc)],
    line: LineId,
    epoch: u64,
    members: &[MemberKey],
    verifier: &dyn Verifier,
) -> Result<&'a Cut, &'static str> {
    if chain.is_empty() || chain.len() > MAX_CERT_BLOCKS {
        return Err("no blocks, or too many");
    }
    let domain = epoch_domain(line, epoch);
    let q = quorum(members.len());
    let e = &chain[0].0;
    if e.cut.at.line != line {
        return Err("another line");
    }
    let mut final_found = false;
    for (i, (b, qc)) in chain.iter().enumerate() {
        if qc.block != b.id() || qc.view != b.view || qc.view == 0 {
            return Err("a certificate of another block");
        }
        if qc.votes.len() < q {
            return Err("fewer votes than the quorum");
        }
        let msg = vote_bytes(domain, qc.view, qc.block, qc.root);
        for (j, (k, s)) in qc.votes.iter().enumerate() {
            if j > 0 && qc.votes[j - 1].0 >= *k {
                return Err("votes not sorted and distinct");
            }
            if members.binary_search(k).is_err() {
                return Err("a vote by a non-member");
            }
            if !verifier.verify(k, &msg, s) {
                return Err("a bad vote signature");
            }
        }
        if i > 0 {
            let p = &chain[i - 1].0;
            if b.parent != p.id() || b.view <= p.view {
                return Err("not a chain");
            }
            if b.cut.at.frame != e.cut.at.frame
                || b.cut.heads != e.cut.heads
                || b.cut.at.line != line
                || b.cut.at.height != p.cut.at.height + 1
            {
                return Err("a descendant of E that isn't a suffix cut");
            }
            if b.view == p.view + 1 {
                final_found = true;
            }
        }
    }
    if !final_found {
        return Err("no block is final under the two-chain rule");
    }
    Ok(&e.cut)
}
