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
    /// They ended that game themselves since their return never got in ([`crate::is_out`]). `anew` is then the frame after that, whether they are in again yet or not.
    pub out: bool,
    /// Their leaving is held back, and so all that they did before it is here too. They count as heard again from when it is here, whether they still are or not, and say nothing any more.
    pub left: bool,
    /// How many of their actions are here and have no effect, and the frame of the first.
    pub count: u64,
    pub first: Option<Frame>,
}

impl HeldBack {
    /// [`Self::again`] for who has to go to the others' world if a return never gets in: whoever has left counts as away then. Else those who are still there would wait for them, and go to the world of somebody whose
    /// game is over (@chunks-reviewer).
    pub fn plays(&self) -> Option<Option<Frame>> {
        self.again.map(|again| again.filter(|_| !self.left))
    }

    /// Whether an admin has to agree before any of their old game goes in [the user's ruling, as @engine-architect reads it]: they were let in
    /// anew more than a minute after the parting, and the old game had gone on for more than three seconds after that. It goes by what is
    /// here of their actions, and by nothing that anybody says of them.
    ///
    /// And always if they went because their return never got in: the others were to be free of it, and the player has all of it in a version of their own [the user's ruling: more than a minute apart, and
    /// existing players aren't held up].
    pub fn needs_a_word(&self, hz: f64) -> bool {
        let (Some(anew), Some((first, last))) = (self.anew, self.old) else { return false };
        let past = |f: Frame, secs: f64| f.0.saturating_sub(first.0) > (secs * hz).round() as u64;
        self.out || past(anew, UNASKED_S) && past(last, UNHEARD_S)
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
    /// The last one of each chain that is stamped below `until`, by chain. From `until` on nothing is named one by one: whatever is stamped later and here is in it, but for [`Self::but`].
    pub heads: Vec<ChainHead>,
    /// What is here and isn't in it, also past the last one that is, and of chains of which nothing is.
    pub but: Vec<HeldRun>,
    /// Chains of which all that comes after their head was for others only, up to this place, as their author said: whoever has that in their world has no more than this one.
    /// By chain, and only where there is any.
    pub passed: Vec<(ChainId, u64)>,
}

/// Places of a chain whose entries are held back, from the first to the last.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct HeldRun {
    pub chain: ChainId,
    pub from: u64,
    pub to: u64,
    /// The stamp of the first. Whoever has it in their world may no longer know it by themselves: what is in effect leaves memory once it is on disk,
    /// and what is held back stays.
    pub stamp: Frame,
}

impl Holds {
    /// The first frame of which one of the two worlds holds something that is held back in the other one, as both say. It goes by nothing but
    /// what the two say, so everybody who has both finds the same (@chunks-reviewer).
    pub fn parted(&self, other: &Holds) -> Option<Frame> {
        [self.lacks(other), other.lacks(self)].into_iter().flatten().min().map(|(f, _)| f)
    }

    /// From when on this world lacks something that `other` holds, and whose that is. If both lack the beginning of it, it is that beginning that
    /// counts: nobody says when the rest was.
    pub fn lacks(&self, other: &Holds) -> Option<(Frame, MemberKey)> {
        let heads: BTreeMap<ChainId, (u64, MemberKey)> =
            other.heads.iter().map(|h| (h.chain, (h.seq, h.author))).collect();
        let but: BTreeMap<(ChainId, u64), &HeldRun> = other.but.iter().map(|b| ((b.chain, b.from), b)).collect();
        let first = |run: &HeldRun| {
            let (last, author) = *heads.get(&run.chain)?;
            let last = run.to.min(last);
            let (mut seq, mut stamp) = (run.from, run.stamp);
            let both = |seq: u64| but.range((run.chain, 0)..=(run.chain, seq)).next_back().filter(|(_, b)| b.to >= seq);
            while let Some((_, both)) = both(seq) {
                if both.to >= last {
                    return None;
                }
                (seq, stamp) = (both.to + 1, stamp.max(both.stamp));
            }
            (seq <= last).then_some((stamp, author))
        };
        self.but.iter().filter_map(first).min()
    }
}

/// Where actions are held back ([`crate::Agreement::holds_back`]).
pub trait HoldsBack {
    /// By key.
    fn held_back(&self) -> Vec<HeldBack>;
    /// Who was away and is heard again, until something has settled with their return in it. As long as there is anybody, whoever says nothing for some seconds isn't gone on without.
    fn coming_back(&self) -> Vec<MemberKey> {
        Vec::new()
    }
    /// Who has gone after they were heard again, with all in here that they did in that game. They are still among [`Self::held_back`] until something has settled with it, since they state nothing. But nothing of theirs is still
    /// to come, and whoever waited for that before anything counts as certain would wait for good: nothing could settle. Not if nothing of theirs has come yet, though nothing is held back then either (@chunks-reviewer).
    fn gone_with_all(&self) -> Vec<MemberKey> {
        Vec::new()
    }
    /// Their return has taken too long: nobody waits for it any more.
    fn waits_no_longer_for(&mut self, who: &MemberKey) {
        let _ = who;
    }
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
    /// Of what is held back of this chain of `who`'s, what comes after place `after`, `most` of it at most.
    fn held_after(&self, who: &MemberKey, chain: &ChainId, after: Option<u64>, most: usize) -> Vec<SignedEntry> {
        let mut all = self.held_of(who, None);
        all.retain(|e| e.entry.chain == *chain && after.is_none_or(|a| e.entry.seq > a));
        all.truncate(most);
        all
    }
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
    /// Up to which frame, not with it, everything is here and in effect that this side did: those who aren't silent, and with whom this world isn't yet to be put
    /// together. `None` while it can't say.
    fn side_here_to(&self) -> Option<Frame> {
        None
    }
    /// The chains of somebody, each with its last place that is here.
    fn chains_of(&self, who: &MemberKey) -> Vec<(ChainId, u64)>;
    /// How far everybody's chains go, as they said last themselves: whose, which, its last place, and before which frame that is. Here may be much less of it: what somebody does far away doesn't come here.
    fn said_ends(&self) -> Vec<(MemberKey, ChainId, u64, Frame)> {
        Vec::new()
    }
    /// The last place of a chain up to `to` whose entry is here, is stamped below `below` and isn't void, also if it has left memory. From before
    /// this member had anything of the chain, the place it begins at, but never one behind an entry that is here and stamped later.
    /// `None` while not everything up to `to` is here, and if nothing here can say it any more.
    fn last_place(&self, chain: &ChainId, to: u64, below: Frame) -> Option<u64>;
    /// The stamp of the first entry of a chain from this place on that is here. What was passed over, since it was for others only, isn't.
    fn stamp_from(&self, chain: &ChainId, seq: u64) -> Option<Frame>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Hash;

    fn holds(heads: &[(u8, u64)], but: &[(u8, u64, u64, u64)]) -> Holds {
        let chain = |c: u8| ChainId(Hash([c; 32]));
        let head = |&(c, seq): &(u8, u64)| ChainHead {
            chain: chain(c),
            author: MemberKey([c; 32]),
            seq,
            entry: crate::EntryRef(Hash([9; 32])),
        };
        let run = |&(c, from, to, f): &(u8, u64, u64, u64)| HeldRun { chain: chain(c), from, to, stamp: Frame(f) };
        Holds { heads: heads.iter().map(head).collect(), but: but.iter().map(run).collect(), ..Holds::default() }
    }

    /// (@chunks-reviewer) Whoever has what the other one holds back hears from them from when on it was, whichever of the two asks. A chain of which
    /// one has nothing at all counts too, and of a run that both begin to hold back at the same place the rest that one has. Red with only
    /// the first place of each run looked at.
    #[test]
    fn two_worlds_find_from_when_on_one_lacks_something_of_the_other() {
        let all = holds(&[(1, 20), (2, 30)], &[]);
        let same = |a: &Holds, b: &Holds, f: Option<u64>| {
            assert_eq!((a.parted(b), b.parted(a)), (f.map(Frame), f.map(Frame)), "{a:?} and {b:?}");
        };
        same(&all, &all, None);
        same(&all, &holds(&[(1, 20), (2, 4)], &[(2, 5, 30, 50)]), Some(50));
        same(&all, &holds(&[(1, 20)], &[(2, 1, 30, 10)]), Some(10));
        same(&all, &holds(&[(1, 20), (2, 30)], &[(2, 25, 26, 250), (1, 3, 3, 70)]), Some(70));
        // Both hold back the beginning, and one has what came after it.
        let back = holds(&[(2, 30)], &[(2, 5, 7, 50)]);
        let away = holds(&[(2, 4)], &[(2, 5, 30, 50)]);
        same(&back, &away, Some(50));
        // Then it is from the later run on that one lacks something, if there are two.
        let twice = holds(&[(2, 30)], &[(2, 5, 7, 50), (2, 12, 14, 120)]);
        same(&back, &twice, Some(120));
        // Neither has any of it, and one hasn't heard all of it yet.
        same(&away, &holds(&[(2, 4)], &[(2, 5, 20, 50)]), None);
        // Of a chain that the other one doesn't name nobody knows anything there.
        same(&holds(&[(1, 20)], &[]), &holds(&[(1, 20)], &[(2, 1, 3, 10)]), None);
    }
}
