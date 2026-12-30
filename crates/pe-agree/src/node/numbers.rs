//! (Regions, step 5; agreement.md 4.0) How somebody who doesn't get every action knows that they have all that were sent to them.
//!
//! **Each author numbers what it sends, for each receiver by itself:** its 1st, 2nd, 3rd entry to them, over all its chains, in
//! the order in which they go. The number stands beside the entry, not in it. An entry whose author learns late that it concerns
//! somebody gets their next number, whatever its place in its chain.
//!
//! **Every 250 ms it signs how many that are so far for each** ([`Counts`]), with the frame below which it stamps none any more.
//! Whoever has them all has every entry of its that was sent to them and is stamped before that frame ([`Got::whole`]). Signed, so
//! that somebody it can't reach can be told by another.
//!
//! **What is missing is asked for by number.** The answer has the entries, or names those that are no longer in memory by chain
//! and place, for the ordinary ask ([`Wire::FetchRange`]).
//!
//! It says nothing of an entry its author wrongly took to be no business of theirs: that shows in the statements.
//!
//! Both games count: with a new game of either, the numbers begin at 1 ([`Pair`]). Off without statements, as [`super::telling`].

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ops::RangeInclusive;

use bytes::Bytes;
use pe_seams::acting::ActAt;
use pe_seams::statement::{Came, CameSo};
use pe_seams::{ChainId, EntryRef, FaultKind, Frame, Hash, HostTime, Lane, MemberKey, Outgoing, PeerId, SignedEntry};

use super::{ChainKey, Fault, Node, entry_bytes};
use crate::codec::{self, Counts, MAX_FETCH, MAX_RANGES, Named, Pair, Wire};

/// Numbers kept for each receiver: more than half an hour of a player's hands at 60 a second each. Whoever lacks an older one
/// was away for so long that they come in anew.
const KEPT: usize = 1 << 18;
/// Numbers taken ahead of the first that is missing.
const AHEAD: u64 = 1 << 16;
/// Counts waiting for what they count.
const WAITING: usize = 32;
/// A number is asked for once it has been missing for this long, ns: entries may overtake each other. And again after each such
/// wait, twice as long each time, up to [`ASK_AT_MOST`].
const ASK_AFTER: i64 = 150_000_000;
const ASK_AT_MOST: i64 = 5_000_000_000;

/// `range` without the numbers of `named`, which ascend.
fn without(range: &RangeInclusive<u64>, named: &[(u64, (ChainId, u64))]) -> Vec<(u64, u64)> {
    let (mut from, last) = (*range.start(), *range.end());
    let mut out = Vec::new();
    let first = named.partition_point(|(n, _)| *n < from);
    for (n, _) in named[first..].iter().take_while(|(n, _)| *n <= last) {
        if *n > from {
            out.push((from, n - 1));
        }
        from = n + 1;
    }
    if from <= last {
        out.push((from, last));
    }
    out
}

/// What this member sent to one other.
#[derive(Debug, Default)]
struct Given {
    pair: Pair,
    /// The number of the first of `of`, less one.
    before: u64,
    of: VecDeque<(ChainId, u64)>,
    number: BTreeMap<(ChainId, u64), u64>,
}

impl Given {
    fn count(&self) -> u64 {
        self.before + self.of.len() as u64
    }

    /// The number of the entry at `seq` of `chain`: the one it has, or the next.
    fn give(&mut self, chain: ChainId, seq: u64) -> u64 {
        if let Some(n) = self.number.get(&(chain, seq)) {
            return *n;
        }
        if self.of.len() >= KEPT
            && let Some(old) = self.of.pop_front()
        {
            self.number.remove(&old);
            self.before += 1;
        }
        self.of.push_back((chain, seq));
        let n = self.count();
        self.number.insert((chain, seq), n);
        n
    }

    fn at(&self, n: u64) -> Option<(ChainId, u64)> {
        let i = n.checked_sub(self.before + 1)?;
        self.of.get(usize::try_from(i).ok()?).copied()
    }
}

/// What came here from one author.
#[derive(Debug, Default)]
pub(crate) struct Got {
    pair: Pair,
    /// All up to this number are here.
    upto: u64,
    /// Those here beyond it.
    beyond: BTreeSet<u64>,
    /// How many there were by its counts, each with its frame, ascending: those whose entries aren't all here.
    counts: VecDeque<(u64, Frame)>,
    /// The frame of the newest count.
    newest: Frame,
    whole: Option<Frame>,
    /// What the author said is under a number, whose entry isn't here, or not checked yet.
    named: BTreeMap<u64, (ChainId, u64)>,
    /// When what is missing now is asked for, and how long to wait after that.
    ask: Option<(i64, i64)>,
}

impl Got {
    /// Every entry its author sent here and stamped below this frame is here. `None` before the first count.
    pub(crate) fn whole(&self) -> Option<Frame> {
        self.whole
    }

    /// Whether `pair` is the one that counts, a newer one taking the older one's place.
    fn is_of(&mut self, pair: Pair) -> bool {
        if pair > self.pair {
            *self = Got { pair, ..Got::default() };
        }
        pair == self.pair
    }

    fn take(&mut self, n: u64) {
        self.named.remove(&n);
        if n <= self.upto || n > self.upto + AHEAD {
            return;
        }
        self.beyond.insert(n);
        let was = self.upto;
        while self.beyond.remove(&(self.upto + 1)) {
            self.upto += 1;
        }
        if self.upto > was {
            // Something came: whatever else is missing gets its time anew.
            self.ask = None;
        }
        self.settle();
    }

    fn count(&mut self, sent: u64, next: Frame) {
        // One passed on late says nothing new.
        if next < self.newest || self.counts.back().is_some_and(|(s, _)| *s > sent) {
            return;
        }
        self.newest = next;
        let full = self.counts.len() >= WAITING;
        match self.counts.back_mut() {
            Some(last) if last.0 == sent || full => *last = (sent, next),
            _ => self.counts.push_back((sent, next)),
        }
        self.settle();
    }

    fn settle(&mut self) {
        while let Some(&(_, next)) = self.counts.front().filter(|(sent, _)| *sent <= self.upto) {
            self.whole = self.whole.max(Some(next));
            self.counts.pop_front();
        }
    }

    /// The numbers that were given and aren't here, ascending.
    pub(crate) fn missing(&self) -> Vec<RangeInclusive<u64>> {
        let last = self.counts.back().map_or(0, |(s, _)| *s).max(self.beyond.last().copied().unwrap_or(0));
        let mut out = Vec::new();
        let mut from = self.upto + 1;
        for &n in self.beyond.iter().chain([&(last.saturating_add(1))]) {
            if n > from {
                out.push(from..=n - 1);
            }
            from = from.max(n + 1);
        }
        out
    }

    /// What to ask for now, if it is time.
    fn due(&mut self, now: i64) -> Vec<RangeInclusive<u64>> {
        let mut missing = self.missing();
        if missing.is_empty() {
            self.ask = None;
            return missing;
        }
        let (at, wait) = *self.ask.get_or_insert((now.saturating_add(ASK_AFTER), ASK_AFTER));
        if now < at {
            return Vec::new();
        }
        let wait = (2 * wait).min(ASK_AT_MOST);
        self.ask = Some((now.saturating_add(wait), wait));
        missing.truncate(MAX_RANGES);
        missing
    }
}

/// What the node keeps for it.
#[derive(Debug, Default)]
pub(super) struct Numbers {
    given: BTreeMap<MemberKey, Given>,
    got: BTreeMap<MemberKey, Got>,
    /// To whom this member's own entries that name where they act were sent, by chain and place in it.
    whom: BTreeMap<ChainId, BTreeMap<u64, BTreeSet<MemberKey>>>,
    /// The stamps of those of which nobody said yet to whom they go, once whoever says it said up to where it has
    /// ([`Node::said_whom_below`]).
    unsaid: Option<BTreeSet<Frame>>,
    /// When something of each author's for this member last came, by whomever, and whether that was soon after the one before it.
    came: BTreeMap<MemberKey, (i64, bool)>,
    /// How old what came of each was, once somebody has asked for that ([`Node::take_came`]): of those that name a place, and of the others.
    ages: Option<BTreeMap<MemberKey, [CameSo; 2]>>,
    /// Who asked somebody else to pass this member's messages on to them, and when last.
    around: BTreeMap<MemberKey, i64>,
    /// (Tests) How many named entries were looked for so far.
    #[cfg(test)]
    looked_for: usize,
}

/// How many ages are kept of one player between two calls, or a log that nobody asks for any more would grow.
const AGES: usize = 4_096;
/// Whoever sends something for this member twice within this time sends about every step.
const OFTEN: i64 = 120_000_000;
/// For how long that counts after the last one.
const OFTEN_FOR: i64 = 1_000_000_000;
/// For how long an ask to pass messages on counts. It comes once a second while it holds.
const ASKED_FOR: i64 = 3_000_000_000;

impl Numbers {
    fn has_come(&mut self, author: MemberKey, now: i64) {
        let last = self.came.get(&author).map(|(t, _)| *t);
        self.came.insert(author, (now, last.is_some_and(|t| now.saturating_sub(t) <= OFTEN)));
    }

    pub(super) fn sends_often(&self, author: &MemberKey, now: i64) -> bool {
        self.came.get(author).is_some_and(|(t, often)| *often && now.saturating_sub(*t) <= OFTEN_FOR)
    }

    pub(super) fn asks_around(&mut self, who: MemberKey, at: Option<i64>) {
        match at {
            Some(at) => drop(self.around.insert(who, at)),
            None => drop(self.around.remove(&who)),
        }
    }

    pub(super) fn is_asked_around(&self, who: &MemberKey, now: i64) -> bool {
        self.around.get(who).is_some_and(|t| now.saturating_sub(*t) <= ASKED_FOR)
    }
}

impl Node {
    /// Whether `e`, this member's own, goes to `to`. A chain's first entry goes to everybody, since it shows whose the chain is, and
    /// so does one that names no place. Of the others it is said to whom ([`Node::send_act`]), once members send each other only
    /// what concerns them ([`super::NodeConfig::parts_only`]); until then they go to everybody too.
    pub(super) fn goes_to(&self, e: &SignedEntry, to: &MemberKey) -> bool {
        #[cfg(test)]
        if let Some(goes) = &self.goes_for_test {
            return e.entry.seq == 1 || goes(e, to);
        }
        if !self.cfg.parts_only || e.entry.seq == 1 || e.entry.places.is_empty() {
            return true;
        }
        let to_them = |all: &BTreeMap<u64, BTreeSet<MemberKey>>| all.get(&e.entry.seq).is_some_and(|w| w.contains(to));
        self.numbers.whom.get(&e.entry.chain).is_some_and(to_them)
    }

    /// `e`, this member's own and just signed, waits for somebody to say to whom it goes.
    pub(super) fn note_unsaid(&mut self, e: &SignedEntry) {
        if self.cfg.parts_only
            && e.entry.seq != 1
            && !e.entry.places.is_empty()
            && let Some(unsaid) = &mut self.numbers.unsaid
        {
            unsaid.insert(e.entry.stamp);
        }
    }

    /// Whoever says to whom this member's own entries go has come to `f`. It is some frames behind the present, for they go by where things are
    /// at their frame. A count that names a later frame would say that all is there while the last of them are still to be sent: whoever has
    /// to have everything up to a frame, to put two sides together, would do it without them.
    pub(super) fn said_whom_below(&mut self, f: Frame) {
        let unsaid = self.numbers.unsaid.get_or_insert_default();
        *unsaid = unsaid.split_off(&f);
    }

    /// This member's own entry at `at` goes to those of `to` who weren't sent it yet.
    pub(super) fn send_act(&mut self, at: &ActAt, to: &[MemberKey]) {
        if !self.cfg.parts_only || self.stating.is_none() || at.author != self.me {
            return;
        }
        let key = ChainKey { author: self.me, chain: at.chain };
        let id = self.by_seq.get(&key).and_then(|m| m.get(&at.seq));
        let Some(e) = id.and_then(|id| self.log.get(&key, id)).cloned() else { return };
        let is_new = |m: &&MemberKey| **m != self.me && self.cfg.members.contains(m) && !self.goes_to(&e, m);
        let new: Vec<MemberKey> = to.iter().filter(is_new).copied().collect();
        if !new.is_empty() {
            self.numbers.whom.entry(at.chain).or_default().entry(at.seq).or_default().extend(&new);
            self.send_numbered(&e, &new);
        }
    }

    /// What went to `to`. Where one of the two has a new game it begins anew, with all this member stamped since both came in:
    /// the newcomer may have been sent some of it before anybody knew of them, and asks for what they lack.
    fn given_to(&mut self, to: MemberKey) -> &mut Given {
        let was = self.numbers.given.get(&to).map(|g| g.pair);
        // As they say themselves in their announcements, so both go by the same; what a base here folds of it may differ.
        let theirs = self.announced_sigs.get(&to).map_or(Frame(0), |(back, _)| *back);
        let pair = Pair { author: self.own_back(), to: theirs.max(was.map_or(Frame(0), |p| p.to)) };
        if was != Some(pair) {
            let since = pair.author.max(pair.to);
            let mut mine: Vec<(Frame, ChainId, u64)> = Vec::new();
            for (key, all) in self.by_seq.iter().filter(|(k, _)| k.author == self.me) {
                let goes = |e: &&SignedEntry| e.entry.stamp >= since && self.goes_to(e, &to);
                let stamped = |id| self.log.get(key, id).filter(goes).map(|e| e.entry.stamp);
                mine.extend(all.iter().filter_map(|(seq, id)| Some((stamped(id)?, key.chain, *seq))));
            }
            mine.sort_unstable();
            let mut new = Given { pair, ..Given::default() };
            for (_, chain, seq) in mine {
                new.give(chain, seq);
            }
            self.numbers.given.insert(to, new);
        }
        self.numbers.given.entry(to).or_default()
    }

    /// Sends an entry of this member's own to `to`, under its number for each of them: the one it has, if it went to them before.
    pub(super) fn send_numbered(&mut self, e: &SignedEntry, to: &[MemberKey]) {
        let me = self.me;
        for &m in to.iter().filter(|m| **m != me) {
            let given = self.given_to(m);
            let (n, pair) = (given.give(e.entry.chain, e.entry.seq), given.pair);
            self.send_to_one(m, pair, vec![(n, e.clone())], Vec::new());
        }
    }

    /// Directly, or through whoever passes this member's messages on to them. Not through somebody who isn't heard here either: they would have to be reached first. Whoever was cut off from everybody put each entry twice
    /// on each line, and once they were back all of it went over those lines before anything else, for half a minute (case 45 without a limit).
    /// Somebody who hears this member and isn't heard here can't help then either; but nothing they ask would get here.
    fn send_to_one(&mut self, to: MemberKey, pair: Pair, entries: Vec<(u64, SignedEntry)>, named: Vec<Named>) {
        let w = Wire::Numbered { author: self.me, to, pair, entries, named };
        if self.sends_around(&to) {
            let deaf = |m: &MemberKey| *m != to && self.silent_ns(m) > super::RELAY_PEER_SILENT_NS;
            let deaf: Vec<MemberKey> = self.cfg.members.iter().filter(|m| deaf(m)).copied().collect();
            self.send_all(Lane::Action, &w, &deaf);
        } else {
            self.out.push(Outgoing { to, lane: Lane::Action, bytes: Bytes::from(codec::encode(&w)) });
        }
    }

    /// How many entries went to each of the others so far, signed. To be sent right after the announcement of `next`: nothing may
    /// be signed in between.
    pub(crate) fn own_counts(&mut self, next: Frame) -> Counts {
        let author = self.own_back();
        let others: Vec<MemberKey> = self.cfg.members.iter().filter(|m| **m != self.me).copied().collect();
        self.numbers.given.retain(|m, _| others.contains(m));
        // Of what is no longer in memory nobody asks to whom it went.
        let (me, by_seq) = (self.me, &self.by_seq);
        self.numbers.whom.retain(|&chain, all| {
            let first = by_seq.get(&ChainKey { author: me, chain }).and_then(|m| m.keys().next().copied());
            *all = first.map(|first| all.split_off(&first)).unwrap_or_default();
            !all.is_empty()
        });
        let mut sent = Vec::with_capacity(others.len());
        for m in others {
            let given = self.given_to(m);
            sent.push((m, given.pair.to, given.count()));
        }
        let unsaid = self.numbers.unsaid.as_ref().and_then(|u| u.first().copied());
        let next = unsaid.map_or(next, |f| f.min(next));
        let mut c = Counts {
            author: self.me,
            back: author,
            next,
            states: self.states_from(),
            sent,
            sig: pe_seams::Signature([0; 64]),
        };
        c.sig = self.signer.sign(&codec::counts_signing_bytes(self.cfg.line, &c));
        c
    }

    /// Whether `from` may bring what `author` says: they themselves, or who was asked to pass it on.
    fn speaks_for(&self, from: PeerId, author: &MemberKey) -> bool {
        from == *author || self.relay_asks.get(author).is_some_and(|r| r.peer == from)
    }

    pub(super) fn take_counts(&mut self, from: PeerId, c: Counts) -> Result<(), Fault> {
        self.numbers_here(from)?;
        // Of somebody who left it still goes on to whoever this member passes their messages on to.
        let is_member = self.knows_of(&c.author);
        let goes_on = from == c.author && self.relay_subs.contains_key(&from);
        if c.author == self.me || !(is_member || goes_on) || !self.speaks_for(from, &c.author) {
            return Ok(());
        }
        if !self.verifier.verify(&c.author, &codec::counts_signing_bytes(self.cfg.line, &c), &c.sig) {
            return Err(self.fault(from, Some(c.author), FaultKind::BadSignature, "a count of entries sent".into()));
        }
        if from == c.author
            && let Some(subs) = self.relay_subs.get(&from).filter(|s| !s.is_empty())
        {
            let bytes = Bytes::from(codec::encode(&Wire::Counts(c.clone())));
            for to in subs.iter().filter(|m| **m != from) {
                self.out.push(Outgoing { to: *to, lane: Lane::Protocol, bytes: bytes.clone() });
            }
        }
        if !is_member {
            return Ok(());
        }
        if let Some(s) = &mut self.stating {
            s.statements.states_from(c.author, c.states);
            if c.states > Frame(0) && c.states >= c.next {
                s.load.insert(c.author);
            } else {
                s.load.remove(&c.author);
            }
        }
        // An author who has yet to hear of this game counts for the one before.
        let mine = self.own_back();
        let Some((_, to, sent)) = c.sent.iter().find(|(m, to, _)| *m == self.me && *to >= mine) else { return Ok(()) };
        let got = self.numbers.got.entry(c.author).or_default();
        if got.is_of(Pair { author: c.back, to: *to }) {
            got.count(*sent, c.next);
        }
        Ok(())
    }

    /// The numbers of a message for this member are taken, and its entries given back, to be taken in as any. One for somebody else
    /// goes on to them, if this member does that for its author.
    pub(super) fn take_numbered(
        &mut self,
        from: PeerId,
        (author, to, pair): (MemberKey, MemberKey, Pair),
        entries: Vec<(u64, SignedEntry)>,
        named: Vec<Named>,
    ) -> Result<Vec<SignedEntry>, Fault> {
        self.numbers_here(from)?;
        if to != self.me {
            if from == author && self.relay_subs.get(&author).is_some_and(|s| s.contains(&to)) {
                let bytes = Bytes::from(codec::encode(&Wire::Numbered { author, to, pair, entries, named }));
                self.out.push(Outgoing { to, lane: Lane::Action, bytes });
            }
            return Ok(Vec::new());
        }
        let known = author != self.me && self.knows_of(&author) && self.speaks_for(from, &author);
        if known && !entries.is_empty() {
            self.numbers.has_come(author, self.now.0);
        }
        if known && pair.to >= self.own_back() {
            let got = self.numbers.got.entry(author).or_default();
            if got.is_of(pair) {
                // Its word is about its own entries. A number counts once its entry is here: one that is refused is asked for
                // again by its place.
                let own = entries.iter().filter(|(_, e)| e.entry.author == author);
                let own: Vec<Named> =
                    own.map(|(n, e)| Named { number: *n, chain: e.entry.chain, seq: e.entry.seq }).collect();
                let is_new = |n: u64| n > got.upto && n <= got.upto + AHEAD;
                if let Some((ages, present)) = self.numbers.ages.as_mut().zip(self.present) {
                    let ages = ages.entry(author).or_default();
                    let first = |n: &u64| is_new(*n) && !got.named.contains_key(n) && !got.beyond.contains(n);
                    for (_, e) in entries.iter().filter(|(n, e)| e.entry.author == author && first(n)) {
                        let so = &mut ages[usize::from(e.entry.places.is_empty())];
                        so.newest = so.newest.max(Some(e.entry.stamp));
                        if so.ages.len() < AGES {
                            so.ages.push(present.0 as i64 - e.entry.stamp.0 as i64);
                        }
                    }
                }
                let new = own.iter().chain(named.iter().take(MAX_FETCH)).filter(|n| is_new(n.number));
                let new: Vec<_> = new.map(|n| (n.number, (n.chain, n.seq))).collect();
                got.named.extend(new);
            }
        }
        Ok(entries.into_iter().map(|(_, e)| e).collect())
    }

    /// [`pe_seams::statement::Stating::take_came`].
    pub fn take_came(&mut self) -> Vec<Came> {
        let ages = self.numbers.ages.get_or_insert_default();
        ages.retain(|m, _| self.cfg.members.contains(m));
        let take = |so: &mut CameSo| {
            let mut ages = std::mem::take(&mut so.ages);
            ages.sort_unstable();
            CameSo { newest: so.newest, ages }
        };
        ages.iter_mut().map(|(who, [a, b])| Came { who: *who, placed: take(a), others: take(b) }).collect()
    }

    /// Of the numbers that a message brought, those whose entries are here now count. Only these: with thousands waiting to be taken
    /// in, a look at all that `author` named cost a slow player more for each message than the entries in it. The others count at the next tick
    /// ([`Self::ask_missing`]).
    pub(super) fn count_these(&mut self, author: &MemberKey, these: &[u64]) {
        let Some(got) = self.numbers.got.get(author) else { return };
        let named = these.iter().filter_map(|n| Some((*n, *got.named.get(n)?)));
        let here: Vec<u64> = named
            .filter(|(_, (chain, seq))| self.has_at(&ChainKey { author: *author, chain: *chain }, *seq))
            .map(|(n, _)| n)
            .collect();
        #[cfg(test)]
        (self.numbers.looked_for += these.len());
        if let Some(got) = self.numbers.got.get_mut(author) {
            here.into_iter().for_each(|n| got.take(n));
        }
    }

    /// The numbers whose entries are here now count, checked as they are. It gives the others of those that `author` named.
    pub(super) fn count_here(&mut self, author: &MemberKey) -> Vec<(u64, (ChainId, u64))> {
        let Some(got) = self.numbers.got.get(author) else { return Vec::new() };
        let named = got.named.iter().map(|(n, at)| (*n, *at));
        let (here, away): (Vec<_>, Vec<_>) =
            named.partition(|(_, (chain, seq))| self.has_at(&ChainKey { author: *author, chain: *chain }, *seq));
        #[cfg(test)]
        (self.numbers.looked_for += here.len() + away.len());
        if let Some(got) = self.numbers.got.get_mut(author) {
            here.iter().for_each(|(n, _)| got.take(*n));
        }
        away
    }

    /// Asks each author for what is missing of theirs.
    pub(super) fn ask_missing(&mut self) {
        if self.stating.is_none() {
            return;
        }
        let now = self.now.0;
        let mut got = std::mem::take(&mut self.numbers.got);
        got.retain(|m, _| self.knows_of(m));
        self.numbers.got = got;
        for author in self.numbers.got.keys().copied().collect::<Vec<_>>() {
            let away = self.count_here(&author);
            let Some(got) = self.numbers.got.get_mut(&author) else { continue };
            let (pair, due) = (got.pair, got.due(now));
            if due.is_empty() {
                continue;
            }
            // What was named is asked for by its place, from there on. Not what came and waits to be taken in: whoever is slow would
            // get ever more copies of it.
            let is_due = |n: &u64| due.iter().any(|r| r.contains(n));
            let unchecked = self.unchecked_of(&author);
            let mut chains: BTreeMap<ChainId, (u64, u64)> = BTreeMap::new();
            for (_, (chain, seq)) in away.iter().filter(|(n, _)| is_due(n)) {
                if unchecked.contains(&(*chain, *seq)) || self.waits_at(&ChainKey { author, chain: *chain }, *seq) {
                    continue;
                }
                let r = chains.entry(*chain).or_insert((*seq, *seq));
                *r = (r.0.min(*seq), r.1.max(*seq));
            }
            let to = if self.link_silent(&author) {
                self.relay_asks.get(&author).map_or(author, |r| r.peer)
            } else {
                author
            };
            for (chain, (from_seq, last)) in chains {
                let count = u32::try_from(last - from_seq + 1).unwrap_or(u32::MAX).min(MAX_FETCH as u32);
                self.ask_one(to, &Wire::FetchRange { author, chain, from_seq, count });
            }
            // The others by their numbers.
            let mut ranges: Vec<(u64, u64)> = due.iter().flat_map(|r| without(r, &away)).collect();
            ranges.truncate(MAX_RANGES);
            if !ranges.is_empty() {
                self.ask_one(to, &Wire::FetchNumbers { author, by: self.me, pair, ranges });
            }
        }
    }

    /// Whether the entry at `seq` came and waits for a tick that has time for it, or for its author's budget.
    fn waits_at(&self, key: &ChainKey, seq: u64) -> bool {
        let at = (key.chain, seq, EntryRef(Hash([0; 32])));
        self.queued_seqs.get(key).is_some_and(|m| m.contains_key(&seq))
            || (self.deferred.get(&key.author))
                .and_then(|q| q.entries.range(at..).next())
                .is_some_and(|((chain, s, _), _)| (*chain, *s) == (key.chain, seq))
    }

    /// Those of `these` that came and wait, checked or not ([`pe_seams::told::Carries::waiting`]). Of each author's the unchecked ones are looked through once.
    pub(super) fn waiting(&self, these: &[ActAt]) -> BTreeSet<ActAt> {
        let authors: BTreeSet<MemberKey> = these.iter().map(|a| a.author).collect();
        let unchecked: BTreeMap<_, _> = authors.iter().map(|a| (*a, self.unchecked_of(a))).collect();
        let waits = |a: &&ActAt| {
            self.waits_at(&ChainKey { author: a.author, chain: a.chain }, a.seq)
                || unchecked[&a.author].contains(&(a.chain, a.seq))
        };
        these.iter().filter(waits).copied().collect()
    }

    /// The places of those of `author`'s that came and aren't checked yet.
    fn unchecked_of(&self, author: &MemberKey) -> BTreeSet<(ChainId, u64)> {
        let all = self.unchecked.values().flat_map(|q| &q.0).map(|(e, _)| &e.entry);
        all.filter(|e| e.author == *author).map(|e| (e.chain, e.seq)).collect()
    }

    fn ask_one(&mut self, to: MemberKey, w: &Wire) {
        self.out.push(Outgoing { to, lane: Lane::Protocol, bytes: Bytes::from(codec::encode(w)) });
    }

    /// Somebody lacks these numbers of this member's; or of an author's whose messages this member passes on to them: then it goes
    /// on to that author.
    pub(super) fn answer_numbers(
        &mut self,
        from: PeerId,
        (author, by, pair): (MemberKey, MemberKey, Pair),
        ranges: Vec<(u64, u64)>,
        at: HostTime,
    ) -> Result<(), Fault> {
        self.numbers_here(from)?;
        if author != self.me {
            if from == by && self.relay_subs.get(&author).is_some_and(|s| s.contains(&by)) {
                self.ask_one(author, &Wire::FetchNumbers { author, by, pair, ranges });
            }
            return Ok(());
        }
        // What is still in line for them counts there as missing already. It is on its way, and lined up once more with every question the line only gets longer. They ask again. It goes by the line that the answer takes:
        // that to whoever asked for them, if theirs is dead. One in a while is answered all the same, for what never went into that line, on one that is never empty.
        let via = if self.sends_around(&by) { from } else { by };
        let much = self.in_line.as_ref().and_then(|m| m.get(&via)).is_some_and(|b| *b > super::ANSWERS_OWED_MOST);
        if self.owes_enough(via) || much {
            let last = self.let_through.get(&via).copied();
            if last.is_some_and(|t| self.now.0.saturating_sub(t) < ASK_AT_MOST) {
                self.answers_held += 1;
                return Ok(());
            }
            self.let_through.insert(via, self.now.0);
        }
        // Whoever passes an ask on is taken at their word: the answer goes to `by` alone.
        let Some(g) = self.numbers.given.get(&by).filter(|g| g.pair == pair) else { return Ok(()) };
        let asked = ranges.iter().flat_map(|&(a, b)| a.max(g.before + 1)..=b.min(g.count()));
        let asked: Vec<(u64, (ChainId, u64))> = asked.filter_map(|n| Some((n, g.at(n)?))).take(MAX_FETCH).collect();
        let (mut entries, mut named, mut size) = (Vec::new(), Vec::new(), 0);
        for (number, (chain, seq)) in asked {
            let key = ChainKey { author, chain };
            let held = self.by_seq.get(&key).and_then(|m| m.get(&seq)).and_then(|id| self.log.get(&key, id));
            match held {
                Some(e) if size + entry_bytes(e) <= super::ENTRIES_MSG_BYTES => {
                    size += entry_bytes(e);
                    entries.push((number, e.clone()));
                }
                // The rest is asked for again.
                Some(_) => break,
                None => named.push(Named { number, chain, seq }),
            }
        }
        if (!entries.is_empty() || !named.is_empty()) && self.telling.may_send(from, size as u64, at.0) {
            // The driver says what is in line only after the next tick.
            if let Some(b) = self.in_line.as_mut().and_then(|m| m.get_mut(&via)) {
                *b += size as u64;
            }
            self.send_to_one(by, pair, entries, named);
        }
        Ok(())
    }

    /// Up to which frame every entry that `author` sent this member is here, by its last count.
    pub(crate) fn whole_from(&self, author: &MemberKey) -> Option<Frame> {
        self.numbers.got.get(author).and_then(Got::whole)
    }

    /// The frame `author`'s game came in at that [`Node::whole_from`] is about.
    pub(super) fn counted_since(&self, author: &MemberKey) -> Option<Frame> {
        self.numbers.got.get(author).map(|g| g.pair.author)
    }

    /// The numbers of `author`'s that were given to this member and aren't here.
    pub fn missing_from(&self, author: &MemberKey) -> Vec<RangeInclusive<u64>> {
        self.numbers.got.get(author).map_or_else(Vec::new, Got::missing)
    }

    /// (Tests) The last entry that went to `to`, with its number.
    #[cfg(test)]
    pub(crate) fn last_given(&self, to: &MemberKey) -> (Pair, u64, SignedEntry) {
        let given = &self.numbers.given[to];
        let (chain, seq) = given.at(given.count()).expect("something went");
        let key = ChainKey { author: self.me, chain };
        let e = self.log.get(&key, &self.by_seq[&key][&seq]).cloned().expect("its own");
        (given.pair, given.count(), e)
    }

    /// (Tests) This member's own entries still in its memory: their chain, place and stamp.
    #[cfg(test)]
    pub(crate) fn own_entries(&self) -> Vec<(ChainKey, u64, Frame)> {
        let own = self.by_seq.iter().filter(|(k, _)| k.author == self.me);
        own.flat_map(|(k, all)| all.iter().filter_map(|(s, id)| Some((*k, *s, self.log.get(k, id)?.entry.stamp))))
            .collect()
    }

    /// (Tests) An entry of this member's own turns out late to be somebody's business.
    #[cfg(test)]
    pub(crate) fn send_late(&mut self, key: &ChainKey, seq: u64, to: MemberKey) {
        let id = self.by_seq[key][&seq];
        let e = self.log.get(key, &id).cloned().expect("its own");
        self.send_numbered(&e, &[to]);
    }

    /// (Tests) How many messages wait to go out.
    #[cfg(test)]
    pub(crate) fn looked_for(&self) -> usize {
        self.numbers.looked_for
    }

    #[cfg(test)]
    pub(crate) fn queued(&self) -> usize {
        self.out.len()
    }

    fn numbers_here(&mut self, from: PeerId) -> Result<(), Fault> {
        match self.stating.is_some() {
            true => Ok(()),
            false => Err(self.fault(from, None, FaultKind::Protocol, "numbers where everybody gets everything".into())),
        }
    }
}

#[cfg(test)]
#[allow(clippy::single_range_in_vec_init)] // What is missing is one stretch, not its numbers.
mod tests {
    use super::*;

    fn chain(n: u8) -> ChainId {
        ChainId(pe_seams::Hash([n; 32]))
    }

    /// Each entry has one number, however often it goes, and a late one the next. What was forgotten has none any more, and the
    /// count goes on.
    #[test]
    fn what_goes_to_somebody_is_numbered_in_the_order_it_goes() {
        let mut g = Given::default();
        let numbers: Vec<u64> = [(1, 10), (1, 12), (2, 1), (1, 12), (1, 11)].map(|(c, s)| g.give(chain(c), s)).into();
        assert_eq!(numbers, [1, 2, 3, 2, 4]);
        assert_eq!((g.count(), g.at(4), g.at(0), g.at(5)), (4, Some((chain(1), 11)), None, None));
        for s in 0..KEPT as u64 {
            g.give(chain(3), s);
        }
        assert_eq!((g.count(), g.at(4), g.at(5)), (4 + KEPT as u64, None, Some((chain(3), 0))));
        assert_eq!(g.give(chain(1), 10), 5 + KEPT as u64, "forgotten, so it is new");
    }

    /// Everything up to a frame is here once all that was counted for it is: not by what came last, nor by a count alone, and not
    /// before the first count. A late one, counted later, takes nothing back.
    #[test]
    fn all_is_here_once_every_number_counted_is() {
        let mut g = Got::default();
        g.take(1);
        g.take(3);
        assert_eq!((g.whole(), g.missing()), (None, vec![2..=2]));
        g.count(1, Frame(100));
        assert_eq!(g.whole(), Some(Frame(100)));
        g.count(5, Frame(130));
        assert_eq!((g.whole(), g.missing()), (Some(Frame(100)), vec![2..=2, 4..=5]));
        g.count(5, Frame(160));
        g.count(4, Frame(140));
        g.take(5);
        g.take(2);
        assert_eq!((g.whole(), g.missing()), (Some(Frame(100)), vec![4..=4]));
        g.count(9, Frame(190));
        g.take(4);
        assert_eq!((g.whole(), g.missing()), (Some(Frame(160)), vec![6..=9]));
        g.take(u64::MAX);
        (6..=9).for_each(|n| g.take(n));
        assert_eq!((g.whole(), g.missing()), (Some(Frame(190)), vec![]));
    }

    /// Of any order and with any lost, what is missing is exactly what didn't come.
    #[test]
    fn what_is_missing_is_what_did_not_come() {
        let mut seed = 7u64;
        let mut random = |n: u64| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            (seed >> 33) % n
        };
        for _ in 0..200 {
            let last = random(40);
            let mut came: Vec<u64> = (1..=last).filter(|_| random(4) > 0).collect();
            for i in (1..came.len()).rev() {
                came.swap(i, random(i as u64 + 1) as usize);
            }
            let mut g = Got::default();
            g.count(last, Frame(9));
            came.iter().for_each(|n| g.take(*n));
            let missing: Vec<u64> = g.missing().into_iter().flatten().collect();
            let want: Vec<u64> = (1..=last).filter(|n| !came.contains(n)).collect();
            assert_eq!(missing, want);
            assert_eq!(g.whole().is_some(), want.is_empty());
        }
    }

    #[test]
    fn what_was_named_is_left_out_of_a_range() {
        let chain = ChainId(pe_seams::Hash([7; 32]));
        let named: Vec<_> = [2, 5, 6, 9, 12].map(|n| (n, (chain, n))).to_vec();
        assert_eq!(without(&(4..=10), &named), [(4, 4), (7, 8), (10, 10)]);
        assert_eq!(without(&(5..=6), &named), []);
        assert_eq!(without(&(1..=2), &named), [(1, 1)]);
        assert_eq!(without(&(13..=20), &named), [(13, 20)]);
    }

    /// Asked for only once it has been missing for a while, then ever more rarely, and at once anew when something came. A new
    /// game of either begins at 1, and what is said of the old one counts no more.
    #[test]
    fn what_is_missing_is_asked_for_ever_more_rarely_and_a_new_game_begins_anew() {
        let mut g = Got::default();
        g.count(3, Frame(9));
        assert!(g.due(0).is_empty(), "it may only be late");
        let asked: Vec<i64> = (0..40).map(|i| i * 50_000_000).filter(|t| !g.due(*t).is_empty()).collect();
        assert_eq!(asked, [150, 450, 1_050].map(|ms| ms * 1_000_000));
        g.take(1);
        assert!(g.due(3_000_000_000).is_empty());
        assert_eq!(g.due(3_150_000_000), [2..=3]);
        let new = Pair { author: Frame(5), to: Frame(0) };
        assert!(g.is_of(new) && !g.is_of(Pair::default()));
        assert_eq!((g.whole(), g.missing()), (None, vec![]));
    }
}
