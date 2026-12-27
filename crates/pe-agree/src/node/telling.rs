//! (Regions, step 3; world-model.md 3.5b) What members tell each other of things that come near them, on its way through the
//! node: the lines go out cut to size, and come in from whoever may say so, within a budget. What is told, and what becomes of
//! it, is the replica's.
//!
//! **Somebody it can't reach directly** hears it through whoever passes this member's messages on to them
//! ([`Wire::RelayFor`]): it goes to everybody then, and each hands on what is for somebody they do that for.
//!
//! **What is told anew counts only once all of it is here** ([`Pieces`]). It takes the place of all that was told before, so whatever a part that is still on its way names would be taken back for a moment,
//! and be put in again: all since then was stepped twice more for each time, without end (case 44, `l44-753c`). And messages may overtake each other.
//!
//! Off without statements ([`super::NodeConfig::state_every`]): they are what shows that nothing told got lost.

use std::collections::{BTreeMap, BTreeSet};

use bytes::Bytes;
use pe_seams::acting::{ActAt, ActsThere, AskActs};
use pe_seams::told::{AboutActs, Carries, Heard, MAX_ASKED, MAX_SOUGHT, MAX_STATE, MAX_TOLD, Seen, State, Told};
use pe_seams::{FaultKind, Frame, Hash, HostTime, Lane, MemberKey, ObjectId, Outgoing, PeerId};

use super::{ChainKey, Fault, Node};
use crate::codec::{self, MAX_FETCH, MAX_PARTS, Part, Wire};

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
    /// What each teller tells this member anew, as long as parts of it are missing.
    pieces: BTreeMap<MemberKey, Pieces>,
    /// The number of what this member told anew last.
    anew: Option<u32>,
}

/// Of so many that a teller tells anew at the same time parts are kept, and so many that are done are remembered.
const AT_ONCE: usize = 4;

#[derive(Default)]
struct Pieces {
    /// Those with parts missing, the one that began first in front.
    open: Vec<Pieced>,
    /// The numbers of those that went in last: what of them comes a second time is nothing new.
    done: Vec<u32>,
}

struct Pieced {
    id: u32,
    parts: BTreeMap<u32, Vec<Told>>,
    /// What they told by itself since the first part came. It may be newer than what all of it says, or not be in it at all.
    since: Vec<Told>,
}

impl Pieces {
    /// One part more. All of it if that was the last one: then those that began before it are out of date.
    fn take(&mut self, p: Part, told: Vec<Told>) -> Option<Vec<Told>> {
        if self.done.contains(&p.id) {
            return None;
        }
        let at = self.open.iter().position(|o| o.id == p.id).unwrap_or_else(|| {
            if self.open.len() == AT_ONCE {
                self.open.remove(0);
            }
            self.open.push(Pieced { id: p.id, parts: BTreeMap::new(), since: Vec::new() });
            self.open.len() - 1
        });
        self.open[at].parts.entry(p.nr).or_insert(told);
        if self.open[at].parts.len() < p.of as usize {
            self.stay_small();
            return None;
        }
        let all = self.open.drain(..=at).next_back()?;
        self.is_done(p.id);
        let mut out = BTreeMap::new();
        for t in all.parts.into_values().flatten().chain(all.since) {
            if !t.apart {
                out.remove(&(t.at, t.what, true));
            }
            out.insert((t.at, t.what, t.apart), t);
        }
        Some(out.into_values().collect())
    }

    /// What they told by itself counts at once, and once more after all of it: that may have been put together before.
    fn told_since(&mut self, told: &[Told]) {
        self.open.iter_mut().for_each(|o| o.since.extend(told.iter().cloned()));
        self.stay_small();
    }

    /// Nobody makes this member keep more than they may send at once. What is thrown away is told once more as something lost.
    fn stay_small(&mut self) {
        let of = |o: &Pieced| o.parts.values().map(|t| weight(t)).sum::<u64>() + weight(&o.since);
        let mut all: u64 = self.open.iter().map(of).sum();
        while all > BURST {
            all -= of(&self.open.remove(0));
        }
    }

    fn is_done(&mut self, id: u32) {
        if self.done.len() == AT_ONCE {
            self.done.remove(0);
        }
        self.done.push(id);
    }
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
        let of = parts.len() as u32;
        // With more parts than anybody takes only the first one takes the place of what was told before.
        let id = (anew.is_some() && (2..=MAX_PARTS).contains(&of)).then(|| {
            // Another one in the next game too.
            let id = self.telling.anew.map_or(self.now.0 as u32, |last| last.wrapping_add(1));
            self.telling.anew = Some(id);
            id
        });
        for (nr, told) in (0..).zip(parts) {
            let part = id.map(|id| Part { id, nr, of });
            let w = Wire::Told { teller: self.me, to, anew: anew.filter(|_| id.is_some() || nr == 0), part, told };
            if self.link_silent(&to) {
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
        (anew, part): (Option<Frame>, Option<Part>),
        told: Vec<Told>,
        at: HostTime,
    ) -> Result<(), Fault> {
        self.tells_here(from)?;
        if to != self.me {
            // For somebody who hears its teller only through this member.
            let passes = from == teller && self.relay_subs.get(&teller).is_some_and(|s| s.contains(&to));
            if passes && self.telling.may_send(from, weight(&told), at.0) {
                let bytes = Bytes::from(codec::encode(&Wire::Told { teller, to, anew, part, told }));
                self.out.push(Outgoing { to, lane: Lane::Protocol, bytes });
            }
            return Ok(());
        }
        // From itself, or from whom this member asked to pass its messages on: nobody else speaks for it.
        let may = from == teller || self.relay_asks.get(&teller).is_some_and(|r| r.peer == from);
        if may && teller != self.me && self.telling.may_send(from, weight(&told), at.0) {
            let told = match part {
                Some(p) => self.telling.pieces.entry(teller).or_default().take(p, told),
                None => {
                    self.telling.pieces.entry(teller).or_default().told_since(&told);
                    Some(told)
                }
            };
            if let Some(told) = told {
                self.telling.heard.push(Heard::Told { teller, anew, told });
            }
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

    pub(super) fn send_one(&mut self, to: MemberKey, w: &Wire) {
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

    fn let_in_soon(&mut self, of: &MemberKey, most: u64, frames: (Frame, Frame)) {
        Node::let_in_soon(self, of, most, frames);
    }

    fn waiting(&self, these: &[ActAt]) -> BTreeSet<ActAt> {
        Node::waiting(self, these)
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
