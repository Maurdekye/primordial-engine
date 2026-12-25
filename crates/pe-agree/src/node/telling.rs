//! (Regions, step 3; world-model.md 3.5b) What members tell each other of things that come near them, on its way through the
//! node: the lines go out cut to size, and come in from whoever may say so, within a budget. What is told, and what becomes of
//! it, is the replica's.
//!
//! **Somebody it can't reach directly** hears it through whoever passes this member's messages on to them
//! ([`Wire::RelayFor`]): it goes to everybody then, and each hands on what is for somebody they do that for.
//!
//! Off without statements ([`super::NodeConfig::state_every`]): they are what shows that nothing told got lost.

use std::collections::{BTreeMap, BTreeSet};

use bytes::Bytes;
use pe_seams::acting::{ActAt, ActsThere, AskActs};
use pe_seams::told::{AboutActs, Carries, Heard, MAX_ASKED, MAX_SOUGHT, MAX_STATE, MAX_TOLD, Seen, State, Told};
use pe_seams::{FaultKind, Frame, Hash, HostTime, Lane, MemberKey, ObjectId, Outgoing, PeerId};

use super::{ChainKey, Fault, Node};
use crate::codec::{self, MAX_FETCH, Wire};

/// About as much goes into one message, in bytes, unless one state is larger by itself.
const ABOUT: usize = 64 << 10;
/// How much one member may send at once, in bytes of memory, and how much more each second. A tower of a hundred boxes that
/// falls over a border is about 100 KB, told again whenever something late changes it.
const BURST: u64 = 32 << 20;
const PER_SECOND: u64 = 4 << 20;
/// What one thing named costs of it beside its state.
const EACH: u64 = 128;

/// What the node keeps for it.
#[derive(Default)]
pub(super) struct Telling {
    heard: Vec<Heard>,
    about_acts: Vec<AboutActs>,
    /// What each member may still send, and since when it is counted.
    budget: BTreeMap<MemberKey, (u64, i64)>,
    /// Messages past the budget, dropped.
    pub(super) dropped: u64,
}

impl Telling {
    pub(super) fn may_send(&mut self, sender: MemberKey, bytes: u64, now_ns: i64) -> bool {
        let (left, since) = self.budget.entry(sender).or_insert((BURST, now_ns));
        let more = now_ns.saturating_sub(*since).max(0) as u128 * u128::from(PER_SECOND) / 1_000_000_000;
        // A part of a byte isn't lost: the time counts on from where it was until there is a whole one.
        if more > 0 {
            *left = left.saturating_add(u64::try_from(more).unwrap_or(u64::MAX)).min(BURST);
            *since = now_ns;
        }
        let may = *left >= bytes;
        if may {
            *left -= bytes;
        } else {
            pe_seams::measure::add("8 in, dropped past the budget, bytes", bytes);
            self.dropped += 1;
        }
        may
    }
}

fn weight(told: &[Told]) -> u64 {
    told.iter().map(|t| EACH + t.state.as_ref().map_or(0, |b| b.len() as u64)).sum()
}

/// `all` in pieces of about [`ABOUT`] bytes and at most `most`, in order.
fn cut<T>(all: impl IntoIterator<Item = T>, most: usize, size: impl Fn(&T) -> usize) -> Vec<Vec<T>> {
    let mut out: Vec<Vec<T>> = Vec::new();
    let mut full = 0;
    for x in all {
        let n = size(&x);
        match out.last_mut().filter(|last| full + n <= ABOUT && last.len() < most) {
            Some(last) => {
                last.push(x);
                full += n;
            }
            None => {
                out.push(vec![x]);
                full = n;
            }
        }
    }
    out
}

impl Node {
    /// Tells `to` this. `anew`: it is all this member tells them from that frame on, in place of what it told before. A state too
    /// large for a message is left out: whoever lacks it loads the place.
    pub fn tell(&mut self, to: MemberKey, anew: Option<Frame>, mut told: Vec<Told>) {
        if to == self.me || !self.cfg.members.contains(&to) {
            return;
        }
        for t in &mut told {
            t.state = t.state.take().filter(|b| b.len() <= MAX_STATE);
        }
        let size = |t: &Told| EACH as usize + t.state.as_ref().map_or(0, |b| b.len());
        let mut parts = cut(told, MAX_TOLD, size);
        if parts.is_empty() && anew.is_some() {
            parts.push(Vec::new());
        }
        // Only the first part replaces what was told before.
        for (told, anew) in parts.into_iter().zip(std::iter::once(anew).chain(std::iter::repeat(None))) {
            let w = Wire::Told { teller: self.me, to, anew, told };
            if self.link_silent(&to) {
                pe_seams::measure::add(
                    "8 out, to everybody since the link to one is silent, bytes",
                    codec::encode(&w).len() as u64,
                );
                self.send_all(Lane::Protocol, &w, &[]);
            } else {
                self.out.push(Outgoing { to, lane: Lane::Protocol, bytes: Bytes::from(codec::encode(&w)) });
            }
        }
    }

    /// Asks `of` for the states with these hashes.
    pub fn ask_states(&mut self, of: MemberKey, hashes: &[Hash]) {
        for some in hashes.chunks(MAX_ASKED) {
            let bytes = Bytes::from(codec::encode(&Wire::FetchStates(some.to_vec())));
            self.out.push(Outgoing { to: of, lane: Lane::Protocol, bytes });
        }
    }

    /// Gives `to` the states they asked for ([`Heard::Asked`]).
    pub fn send_states(&mut self, to: MemberKey, states: Vec<State>) {
        let fit = states.into_iter().filter(|s| s.bytes.len() <= MAX_STATE);
        for some in cut(fit, MAX_ASKED, |s| EACH as usize + s.bytes.len()) {
            let bytes = Bytes::from(codec::encode(&Wire::States(some)));
            self.out.push(Outgoing { to, lane: Lane::Protocol, bytes });
        }
    }

    /// Asks `of` where they last saw `ids`.
    pub fn ask_where(&mut self, of: MemberKey, ids: &[ObjectId]) {
        for some in ids.chunks(MAX_SOUGHT) {
            let bytes = Bytes::from(codec::encode(&Wire::Sought(some.to_vec())));
            self.out.push(Outgoing { to: of, lane: Lane::Protocol, bytes });
        }
    }

    /// Answers [`Heard::Sought`].
    pub fn say_where(&mut self, to: MemberKey, all: Vec<(ObjectId, Option<Seen>)>) {
        for some in all.chunks(MAX_SOUGHT) {
            let bytes = Bytes::from(codec::encode(&Wire::Seen(some.to_vec())));
            self.out.push(Outgoing { to, lane: Lane::Protocol, bytes });
        }
    }

    /// The other members whose link to this one isn't silent.
    pub fn reached(&self) -> BTreeSet<MemberKey> {
        self.cfg.members.iter().copied().filter(|m| *m != self.me && !self.link_silent(m)).collect()
    }

    /// What came in since the last call, in the order it came.
    pub fn take_heard(&mut self) -> Vec<Heard> {
        std::mem::take(&mut self.telling.heard)
    }

    pub(super) fn take_told(
        &mut self,
        from: PeerId,
        (teller, to): (MemberKey, MemberKey),
        anew: Option<Frame>,
        told: Vec<Told>,
        at: HostTime,
    ) -> Result<(), Fault> {
        self.tells_here(from)?;
        if to != self.me {
            // For somebody who hears its teller only through this member.
            let passes = from == teller && self.relay_subs.get(&teller).is_some_and(|s| s.contains(&to));
            if passes && self.telling.may_send(from, weight(&told), at.0) {
                let bytes = Bytes::from(codec::encode(&Wire::Told { teller, to, anew, told }));
                self.out.push(Outgoing { to, lane: Lane::Protocol, bytes });
            }
            return Ok(());
        }
        // From itself, or from whom this member asked to pass its messages on: nobody else speaks for it.
        let may = from == teller || self.relay_asks.get(&teller).is_some_and(|r| r.peer == from);
        if may && teller != self.me && self.telling.may_send(from, weight(&told), at.0) {
            self.telling.heard.push(Heard::Told { teller, anew, told });
        }
        Ok(())
    }

    pub(super) fn take_states(&mut self, from: PeerId, states: Vec<State>, at: HostTime) -> Result<(), Fault> {
        self.tells_here(from)?;
        let weight = states.iter().map(|s| EACH + s.bytes.len() as u64).sum();
        if self.telling.may_send(from, weight, at.0) {
            self.telling.heard.push(Heard::States(states));
        }
        Ok(())
    }

    /// What it costs to answer counts as if they had sent it: no more than a full message for each state.
    pub(super) fn take_ask(&mut self, from: PeerId, hashes: Vec<Hash>, at: HostTime) -> Result<(), Fault> {
        self.tells_here(from)?;
        if self.telling.may_send(from, hashes.len() as u64 * (ABOUT as u64 / 4), at.0) {
            self.telling.heard.push(Heard::Asked { by: from, hashes });
        }
        Ok(())
    }

    /// It costs them the question and the answer.
    pub(super) fn take_sought(&mut self, from: PeerId, ids: Vec<ObjectId>, at: HostTime) -> Result<(), Fault> {
        self.tells_here(from)?;
        if self.telling.may_send(from, ids.len() as u64 * EACH, at.0) {
            self.telling.heard.push(Heard::Sought { by: from, ids });
        }
        Ok(())
    }

    pub(super) fn take_seen(
        &mut self,
        from: PeerId,
        all: Vec<(ObjectId, Option<Seen>)>,
        at: HostTime,
    ) -> Result<(), Fault> {
        self.tells_here(from)?;
        if self.telling.may_send(from, all.len() as u64 * EACH, at.0) {
            self.telling.heard.push(Heard::Seen { from, all });
        }
        Ok(())
    }

    /// A question costs its sender what the longest answer weighs, and an answer what it names: each entry is looked up here.
    pub(super) fn take_about_acts(&mut self, from: PeerId, what: AboutActs, at: HostTime) -> Result<(), Fault> {
        self.tells_here(from)?;
        let weight = match &what {
            AboutActs::Asked { .. } => ABOUT as u64,
            AboutActs::Answered { there, .. } => EACH * (there.acts.len() as u64 + there.named()),
        };
        if self.telling.may_send(from, weight, at.0) {
            self.telling.about_acts.push(what);
        }
        Ok(())
    }

    fn send_one(&mut self, to: MemberKey, w: &Wire) {
        self.out.push(Outgoing { to, lane: Lane::Protocol, bytes: Bytes::from(codec::encode(w)) });
    }

    fn tells_here(&mut self, from: PeerId) -> Result<(), Fault> {
        match self.stating.is_some() {
            true => Ok(()),
            false => Err(self.fault(from, None, FaultKind::Protocol, "telling where nobody has a part".into())),
        }
    }
}

impl Carries for Node {
    fn sign_given(&self, words: &[u8]) -> Option<pe_seams::Signature> {
        Some(self.signer.sign(words))
    }

    fn is_signed(&self, by: &MemberKey, words: &[u8], sig: &pe_seams::Signature) -> bool {
        self.verifier.verify(by, words, sig)
    }

    fn tell(&mut self, to: MemberKey, anew: Option<Frame>, told: Vec<Told>) {
        Node::tell(self, to, anew, told);
    }

    fn ask_states(&mut self, of: MemberKey, hashes: &[Hash]) {
        Node::ask_states(self, of, hashes);
    }

    fn send_states(&mut self, to: MemberKey, states: Vec<State>) {
        Node::send_states(self, to, states);
    }

    fn ask_where(&mut self, of: MemberKey, ids: &[ObjectId]) {
        Node::ask_where(self, of, ids);
    }

    fn say_where(&mut self, to: MemberKey, all: Vec<(ObjectId, Option<Seen>)>) {
        Node::say_where(self, to, all);
    }

    fn reached(&self) -> BTreeSet<MemberKey> {
        Node::reached(self)
    }

    fn take_heard(&mut self) -> Vec<Heard> {
        Node::take_heard(self)
    }

    fn untold(&self, before: Frame) -> Vec<MemberKey> {
        Node::untold(self, before)
    }

    fn told_right_to(&self, who: &MemberKey) -> Option<Frame> {
        Node::told_right_to(self, who)
    }

    fn all_told_to(&self) -> Option<Frame> {
        self.parts_settled()
    }

    fn ask_acts(&mut self, of: MemberKey, ask: AskActs) {
        self.send_one(of, &Wire::FetchActs(ask));
    }

    fn answer_acts(&mut self, to: MemberKey, there: ActsThere) {
        self.send_one(to, &Wire::Acts(there));
    }

    fn take_about_acts(&mut self) -> Vec<AboutActs> {
        std::mem::take(&mut self.telling.about_acts)
    }

    fn has_act(&self, at: &ActAt) -> bool {
        self.has_at(&ChainKey { author: at.author, chain: at.chain }, at.seq)
    }

    fn send_act(&mut self, at: &ActAt, to: &[MemberKey]) {
        Node::send_act(self, at, to);
    }

    fn said_whom_below(&mut self, f: Frame) {
        Node::said_whom_below(self, f);
    }

    fn fetch_acts(&mut self, of: MemberKey, first: ActAt, last: u64) {
        let count = (last.saturating_sub(first.seq) + 1).min(MAX_FETCH as u64) as u32;
        let ActAt { author, chain, seq: from_seq } = first;
        self.send_one(of, &Wire::FetchRange { author, chain, from_seq, count });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_list_is_cut_by_size_and_number_and_nothing_is_lost() {
        let sizes = [10, ABOUT, 5, ABOUT / 2, ABOUT / 2, 1, 3 * ABOUT];
        let parts = cut(sizes, 4, |n| *n);
        assert_eq!(parts, [vec![10], vec![ABOUT], vec![5, ABOUT / 2], vec![ABOUT / 2, 1], vec![3 * ABOUT]]);
        assert_eq!(cut(0..10, 4, |_| 1), [vec![0, 1, 2, 3], vec![4, 5, 6, 7], vec![8, 9]]);
        assert!(cut(Vec::<u8>::new(), 4, |_| 1).is_empty());
    }

    #[test]
    fn a_member_may_send_so_much_at_once_and_so_much_a_second() {
        let (mut t, m, s) = (Telling::default(), MemberKey([1; 32]), 1_000_000_000);
        assert!(t.may_send(m, BURST, 5 * s));
        assert!(!t.may_send(m, 1, 5 * s));
        assert!(t.may_send(MemberKey([2; 32]), 1, 5 * s), "another one's is their own");
        // Asked every millisecond, it comes to the same.
        let sent = (1..=1_000).filter(|ms| t.may_send(m, PER_SECOND / 1_000, 5 * s + ms * 1_000_000)).count();
        assert!((990..=1_000).contains(&sent), "{sent}");
        assert!(!t.may_send(m, BURST, 6 * s));
        assert!(t.may_send(m, BURST, 60 * s), "never more than at once");
        assert!(!t.may_send(m, 1, 60 * s));
        assert_eq!(t.dropped as usize, 3 + 1_000 - sent);
    }
}
