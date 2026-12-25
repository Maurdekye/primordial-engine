//! (Regions, step 4; agreement.md 3c) What somebody did while they were apart from this member isn't taken in piece by piece.
//! From the moment they count as silent here, whatever of theirs gets here is kept and has no effect, so that this member's world
//! goes on as its own side made it. What to do with it is decided elsewhere, and then all of it goes in at once.

use std::collections::BTreeMap;

use crate::acting::ActAt;
use crate::agree::ChainHead;
use crate::{ChainId, Frame, MemberKey, SignedEntry};

/// How far back what somebody else on this side has in their world still goes in as an entry that came late, in seconds
/// ([`HoldsBack::take_over`]). What lies further back is worked out beside the game.
pub const TAKE_OVER_S: f64 = 10.0;

/// How long after the parting somebody whose game had ended may be let in anew without an admin's word on what it did, in seconds.
pub const UNASKED_S: f64 = 60.0;
/// And how long that game may have gone on after the parting: up to there nobody counted as silent, so those are the actions that didn't
/// get through before a crash, and no time apart.
pub const UNHEARD_S: f64 = 3.0;

/// Somebody of whom something is held back, or may be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeldBack {
    pub who: MemberKey,
    /// While their world and this one aren't put together: from which frame on they are heard again, and what they do goes in at once.
    /// `Some(None)` while they are away.
    pub again: Option<Option<Frame>>,
    /// Their game had ended, and somebody let them in anew at this frame. What is held back from before it is their old game's; for
    /// the rest they are a newcomer.
    pub anew: Option<Frame>,
    /// Of that old game, the frames of the first action that was ever held back here, and of the last. They stay as they are when some of
    /// it goes in, or an old game could be let in unasked slice by slice.
    pub old: Option<(Frame, Frame)>,
    /// How many of their actions are here and have no effect, and the frame of the first.
    pub count: u64,
    pub first: Option<Frame>,
}

impl HeldBack {
    /// Whether an admin has to agree before any of their old game goes in [the user's ruling, as @engine-architect reads it]: they were let in
    /// anew more than a minute after the parting, and the old game had gone on for more than three seconds after that. It goes by what is
    /// here of their actions, and by nothing that anybody says of them.
    pub fn needs_a_word(&self, hz: f64) -> bool {
        let (Some(anew), Some((first, last))) = (self.anew, self.old) else { return false };
        let past = |f: Frame, secs: f64| f.0.saturating_sub(first.0) > (secs * hz).round() as u64;
        past(anew, UNASKED_S) && past(last, UNHEARD_S)
    }
}

/// Which actions this member's world holds ([`HoldsBack::holds`]): what has been worked in, not what is merely here.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Holds {
    /// Up to which frame it is this side's alone: somebody of another side was heard again then, and what they did since is in
    /// it, while what they did before isn't. `None` if there is nobody whose actions are held back.
    pub until: Option<Frame>,
    /// Nothing happened in it from there on: a game that ended, or a copy of a place. So it is known for every later frame too.
    pub stopped: bool,
    /// The last one of each chain that is stamped below `until`, by chain.
    pub heads: Vec<ChainHead>,
    /// Places before those whose entries are here and aren't in it, from the first to the last of each run.
    pub but: Vec<(ChainId, u64, u64)>,
}

/// Where actions are held back ([`crate::Agreement::holds_back`]).
pub trait HoldsBack {
    /// By key.
    fn held_back(&self) -> Vec<HeldBack>;
    /// Whether this entry is here and has no effect.
    fn is_held_back(&self, at: &ActAt) -> bool;
    /// `None` until all that this side did up to `until` is here.
    fn holds(&self) -> Option<Holds>;
    /// What this world holds that is stamped below `below`, as if it ended there.
    fn holds_below(&self, below: Frame) -> Holds;
    /// `from`, who is on this side, has these in their world, so they go in here too, as anything that comes late. Whether they did:
    /// not if one lies further back than an ordinary roll-back goes, if one is of an old game that waits for an admin's word, or if nothing of
    /// them is held back.
    fn take_over(&mut self, from: &MemberKey, acts: &[ActAt]) -> bool;
    /// What is held back goes in at its frames: all of `whole`, who are heard again, and of anybody else, or of an old game, these
    /// places of a chain, from the first to the last of each run. `as_of`: the world was put in with all of it as of that frame, so only
    /// what comes from there on is a change.
    fn take_in(&mut self, whole: &[MemberKey], runs: &[(ChainId, u64, u64)], as_of: Option<Frame>);
    /// Who is a member with all that is held back taken in.
    fn members_with_all(&self) -> Vec<MemberKey>;
    /// What of `who`'s is held back, in the order of their chains, and with `before` only what is stamped below that: their old game's.
    fn held_of(&self, who: &MemberKey, before: Option<Frame>) -> Vec<SignedEntry>;
    /// The entries from `from` on and before `to`, by frame and in the agreed order, as they would have an effect if these places of chains
    /// were in as well: a kick among them counts, and so does a kick here for them. `None` if some are no longer kept.
    fn both_sides(
        &self,
        from: Frame,
        to: Frame,
        runs: &[(ChainId, u64, u64)],
    ) -> Option<BTreeMap<Frame, Vec<SignedEntry>>>;
    /// Whether everything is here, with an effect or held back, that those who are heard stamped below `below`.
    fn all_here(&self, below: Frame) -> bool;
    /// The chains of somebody, each with its last place that is here.
    fn chains_of(&self, who: &MemberKey) -> Vec<(ChainId, u64)>;
    /// The last place of a chain up to `to` whose entry is here, is stamped below `below` and isn't void; from before memory begins, the
    /// place it begins at. `None` while not everything up to `to` is here.
    fn last_place(&self, chain: &ChainId, to: u64, below: Frame) -> Option<u64>;
    /// The stamp of the first entry of a chain from this place on that is here.
    fn stamp_from(&self, chain: &ChainId, seq: u64) -> Option<Frame>;
}
