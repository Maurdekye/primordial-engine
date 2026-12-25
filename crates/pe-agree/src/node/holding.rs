//! (Regions, step 4; agreement.md 3c) What somebody did apart from this member goes in all at once or not at all.
//!
//! **Once somebody counts as silent here** ([`Node::hold_the_silent`]), what gets here of theirs is linked as ever and has no effect:
//! it isn't served, and a kick or an admission among it changes no membership. So this member's world stays what its own side made,
//! and that can be put together with theirs later. What had an effect before stays.
//!
//! **When they are heard again,** what they do from then on goes in at once. What they did before stays held back until
//! - somebody on this side has it in their world, and it isn't far back: then it is an entry that came late, like any
//!   ([`Node::take_over`]); or
//! - this member has worked out how the two worlds go together ([`Node::take_in`]).
//!
//! Until a statement of theirs fits this member's after that, they count as silent for settling.
//!
//! **Somebody whose game had ended and who is let in anew** counts like any newcomer at once. What their old game did stays held back
//! until it is named ([`Apart::anew`]).
//!
//! Only where members send each other what concerns them ([`super::NodeConfig::parts_only`]) and go on without the silent. Else nobody
//! is ever apart, and nothing here does anything.

use std::collections::{BTreeMap, BTreeSet};

use pe_seams::acting::ActAt;
use pe_seams::agree::ChainHead;
use pe_seams::holding::{HeldBack, HeldRun, Holds, HoldsBack, TAKE_OVER_S};
use pe_seams::{ChainId, EntryRef, Frame, MemberKey, SignedEntry};

use super::{AWAY_NS, ChainKey, Node, SeqRanges};

/// An entry with an effect: its place, itself, its stamp.
type Last = (u64, EntryRef, Frame);

#[derive(Default)]
pub(super) struct Holding {
    by: BTreeMap<MemberKey, Apart>,
    /// What this world held when all of its side up to that frame was here.
    holds: Option<Holds>,
}

/// Somebody who fell silent, until their world fits this one again.
#[derive(Default)]
struct Apart {
    /// While they are apart in the game in which they are a member now.
    now: Option<Now>,
    /// Their game had ended, and somebody let them in anew at this frame: what is stamped below it is the old game's.
    anew: Option<Frame>,
    /// The first and the last frame of that game of which something was ever held back ([`HeldBack::old`]).
    old: Option<(Frame, Frame)>,
    chains: BTreeMap<ChainId, Chain>,
}

#[derive(Clone, Copy)]
struct Now {
    since: Frame,
    /// They are heard again, and what they do from this frame on goes in at once.
    again: Option<Frame>,
    /// From where on their statements may fit: all of theirs is in.
    joined: Option<Frame>,
}

#[derive(Default)]
struct Chain {
    /// The places whose entries have an effect, or had one before they left memory.
    worked: SeqRanges,
    /// The last of them, when their author fell silent and now.
    begun: Option<Last>,
    last: Option<Last>,
    /// Here and without effect, by place.
    held: BTreeMap<u64, (Frame, EntryRef)>,
}

impl Chain {
    /// What is held back of it, in runs of places.
    fn runs(&self, chain: ChainId) -> impl Iterator<Item = HeldRun> + '_ {
        let mut runs = SeqRanges::default();
        self.held.keys().for_each(|seq| runs.insert(*seq));
        runs.0.into_iter().map(move |(from, to)| HeldRun { chain, from, to, stamp: self.held[&from].0 })
    }
}

impl Holding {
    fn chain(&self, key: &ChainKey) -> Option<&Chain> {
        self.by.get(&key.author)?.chains.get(&key.chain)
    }

    /// Whether the entry at `seq` is held back.
    pub(super) fn has(&self, key: &ChainKey, seq: u64) -> bool {
        self.chain(key).is_some_and(|c| c.held.contains_key(&seq))
    }

    /// Whether `who`'s world hasn't been put together with this one's yet.
    pub(super) fn is_apart(&self, who: &MemberKey) -> bool {
        self.by.get(who).is_some_and(|a| a.now.is_some())
    }

    /// The frame of the first entry held back of the game in which `who` is a member now.
    pub(super) fn first(&self, who: &MemberKey) -> Option<Frame> {
        self.by.get(who)?.first_of_now()
    }

    /// `None` if `who` isn't apart, else their newest entry with an effect, if there is one, its stamp first.
    pub(super) fn last_of(&self, who: &MemberKey) -> Option<Option<(Frame, u64, EntryRef)>> {
        let lasts = self.by.get(who)?.chains.values().filter_map(|c| c.last);
        Some(lasts.map(|(seq, id, stamp)| (stamp, seq, id)).max())
    }

    /// The path of `key` is another from `seq` on: what was held back of it there.
    pub(super) fn cut(&mut self, key: &ChainKey, seq: u64) -> Vec<(EntryRef, Frame)> {
        let Some(c) = self.by.get_mut(&key.author).and_then(|a| a.chains.get_mut(&key.chain)) else {
            return Vec::new();
        };
        if c.last.is_some_and(|l| l.0 >= seq) {
            c.last = c.begun.filter(|l| l.0 < seq);
        }
        c.held.split_off(&seq).into_values().map(|(f, id)| (id, f)).collect()
    }

    /// The first frame at which somebody was heard again of whom something still isn't in: from there on this world is a mixture. With all
    /// in it holds what everybody's does.
    fn end(&self) -> Option<Frame> {
        self.by.values().filter_map(|a| a.now.filter(|n| n.joined.is_none())?.again).min()
    }
}

impl Apart {
    /// Whether what is stamped `at` is of the game in which they are a member now.
    fn is_of_now(&self, at: Frame) -> bool {
        self.anew.is_none_or(|from| at >= from)
    }

    /// Their game had ended, and they are let in anew at `at`.
    fn comes_anew(&mut self, at: Frame) {
        let held = || self.chains.values().flat_map(|c| c.held.values().map(|(f, _)| *f)).filter(move |f| *f < at);
        // If all of an earlier one is in, this one counts by itself.
        let earlier = self.old.filter(|_| held().any(|f| !self.is_of_now(f)));
        let old = held().fold(earlier, |old, f| Some(with(old, f)));
        (self.now, self.anew, self.old) = (None, Some(at), old);
    }

    fn told(&self, who: MemberKey) -> HeldBack {
        HeldBack {
            who,
            again: self.now.map(|n| n.again),
            anew: self.anew,
            old: self.old,
            count: self.chains.values().map(|c| c.held.len() as u64).sum(),
            first: self.chains.values().filter_map(|c| Some(c.held.first_key_value()?.1.0)).min(),
        }
    }

    fn first_of_now(&self) -> Option<Frame> {
        // Along a chain stamps never go down, and an old game's chains have ended.
        let of_now =
            self.chains.values().filter(|c| c.held.last_key_value().is_some_and(|(_, (f, _))| self.is_of_now(*f)));
        of_now.filter_map(|c| c.held.values().map(|(f, _)| *f).find(|f| self.is_of_now(*f))).min()
    }
}

/// From the first to the last, with `f` among them.
fn with(span: Option<(Frame, Frame)>, f: Frame) -> (Frame, Frame) {
    span.map_or((f, f), |(first, last)| (first.min(f), last.max(f)))
}

impl Node {
    /// Each tick, before anything of it is taken in: who fell silent, and who is heard again.
    pub(super) fn hold_the_silent(&mut self) {
        let Some(present) = self.present else { return };
        if !self.by_parts() || !self.goes_on_without() || self.membership_unknown() {
            return;
        }
        let away = |a: &Apart| a.now.is_some_and(|n| n.again.is_none());
        // Whoever was let in after this member and hasn't said anything yet is on their way in.
        let coming = |m: &MemberKey| {
            let opened = self.fold.opening(m).map(|o| o.at.0).filter(|f| *f > self.own_back());
            opened.is_some_and(|f| self.announced_opened.get(m) != Some(&f))
        };
        let silent = |m: &MemberKey| *m != self.me && self.is_away(m) && !self.holding.by.get(m).is_some_and(away);
        let silent = self.cfg.members.iter().copied().filter(|m| silent(m) && !coming(m));
        for m in silent.collect::<Vec<_>>() {
            self.part(m, present);
        }
        let mut now: Vec<(MemberKey, Now)> = self.holding.by.iter().filter_map(|(m, a)| Some((*m, a.now?))).collect();
        let mut newcomers = Vec::new();
        now.retain_mut(|(m, n)| {
            // Let in anew, they are a newcomer.
            if n.again.is_none()
                && let Some(opened) = self.fold.opening(m).map(|o| o.at.0).filter(|f| *f > n.since)
            {
                if let Some(a) = self.holding.by.get_mut(m) {
                    a.comes_anew(opened);
                }
                newcomers.push((*m, opened));
                return false;
            }
            true
        });
        for (m, from) in newcomers {
            self.put_in_from(m, from);
        }
        for (m, mut n) in now {
            if n.again.is_none() && self.is_there(&m, present) {
                // What came of theirs a moment before is held back already, though it is stamped for now. A stamp far ahead
                // counts no further than anywhere else, or one of `u64::MAX` would keep them apart for good (@world-model).
                let held = self.holding.by.get(&m).into_iter().flat_map(|a| a.chains.values());
                let last = held.filter_map(|c| Some(c.held.last_key_value()?.1.0)).max();
                let again = last.map_or(present, |f| present.max(f.min(self.stamp_cap()).next()));
                n.again = Some(again);
                self.put_in_from(m, again);
            }
            // Whoever has all of theirs in already works nothing out.
            if n.joined.is_none() && self.holding.first(&m).is_none() {
                n.joined = n.again.filter(|from| self.member_horizon(&m) >= *from);
            }
            if let Some(a) = self.holding.by.get_mut(&m) {
                a.now = Some(n);
            }
        }
        let end = self.holding.end();
        if self.holding.holds.as_ref().and_then(|h| h.until) != end {
            let here = self.own_side_complete();
            self.holding.holds = end.filter(|f| here.is_some_and(|h| h >= *f)).map(|f| self.worked_in(Some(f)));
        }
        self.trace_apart(present);
        let looked_for = self.holding.by.iter().filter(|(_, a)| a.now.is_some()).map(|(m, _)| *m).collect();
        self.look_for_fits_of(looked_for);
    }

    fn trace_apart(&self, present: Frame) {
        let since = self.holding.by.values().filter_map(|a| a.now?.again).max();
        let soon = since.is_some_and(|f| present.0 < f.0 + 60);
        if self.holding.by.is_empty() || !(soon || present.0.is_multiple_of(120)) {
            return;
        }
        for (m, a) in &self.holding.by {
            let Some(n) = a.now else { continue };
            let runs: Vec<_> = a
                .chains
                .iter()
                .flat_map(|(c, x)| x.runs(*c))
                .map(|r| (r.chain.0.0[0], r.from, r.to, r.stamp.0))
                .collect();
            let got = self.trace_numbers(m);
            eprintln!(
                "TRACE {:02x} at {} of {:02x}: since {} again {:?} joined {:?}, held {} runs, last {:?}, whole {:?}, horizon {}, {got}, rejudge {:?}, silent {:?}, {}",
                self.me.0[0],
                present.0,
                m.0[0],
                n.since.0,
                n.again.map(|f| f.0),
                n.joined.map(|f| f.0),
                runs.len(),
                runs.last(),
                self.whole_for_trace(m).map(|f| f.0),
                self.member_horizon(m).0,
                self.rejudge_from.map(|f| f.0),
                self.silent_now().iter().map(|m| m.0[0]).collect::<Vec<_>>(),
                self.trace_statements(m)
            );
        }
    }

    /// Whether `m` is there again. An old announcement that turns up shows nothing: it has to be about now.
    fn is_there(&self, m: &MemberKey, present: Frame) -> bool {
        let near = self.frames(AWAY_NS as f64 / 1e9);
        !self.is_away(m) && self.announced.get(m).is_some_and(|(next, ..)| next.0.saturating_add(near) >= present.0)
    }

    /// `m` is silent from now on. What is in effect of theirs stays so, whatever it links with later.
    fn part(&mut self, m: MemberKey, present: Frame) {
        let keys: BTreeSet<ChainKey> = self.log.keys().into_iter().chain(self.pred_head.keys().copied()).collect();
        let mut a = self.holding.by.remove(&m).unwrap_or_default();
        a.now = Some(Now { since: present, again: None, joined: None });
        for key in keys.into_iter().filter(|k| k.author == m) {
            // One of an earlier time apart has been kept up since.
            let c = a.chains.entry(key.chain).or_insert_with(|| {
                let linked = self.linked_seq(&key);
                let mut worked = SeqRanges::default();
                let mut next = 1;
                for (from, to) in self.gaps.runs(&key) {
                    if from > next {
                        worked.insert_all(next, from - 1);
                    }
                    next = to + 1;
                }
                if linked >= next {
                    worked.insert_all(next, linked);
                }
                Chain { worked, last: self.last_worked(&key, None, |_| false), ..Chain::default() }
            });
            c.begun = c.last;
        }
        self.holding.by.insert(m, a);
    }

    /// The last entry of `key` on its path that is stamped below `before` and has an effect: not void, and not one that `held` names.
    /// Only as far back as memory goes.
    fn last_worked(&self, key: &ChainKey, before: Option<Frame>, held: impl Fn(u64) -> bool) -> Option<Last> {
        let void = self.void_seqs.get(&key.chain);
        let effect =
            |seq: u64| !held(seq) && void.is_none_or(|v| !v.contains(&seq)) && self.gaps.at(key, seq).is_none();
        let slots = self.path_high.get(key)?.iter().rev().map(|(seq, (id, stamp))| (*seq, *id, *stamp));
        let mut slots = slots.filter(|(seq, ..)| effect(*seq));
        slots.find(|(.., stamp)| before.is_none_or(|b| *stamp < b))
    }

    /// What this member's world holds below `until`.
    fn worked_in(&self, until: Option<Frame>) -> Holds {
        let keys: BTreeSet<ChainKey> = self.log.keys().into_iter().chain(self.pred_head.keys().copied()).collect();
        let mut out = Holds { until, ..Holds::default() };
        for key in keys {
            let c = self.holding.chain(&key);
            out.but.extend(c.into_iter().flat_map(|c| c.runs(key.chain)));
            let held = |seq| c.is_some_and(|c| c.held.contains_key(&seq));
            let last = self.last_worked(&key, until, held).map(|(seq, id, _)| (seq, id));
            let last = last.or_else(|| match c {
                Some(c) => c.begun.map(|(seq, id, _)| (seq, id)),
                None => Some((self.log.floor(&key), self.log.floor_id(&key)?)),
            });
            let Some((seq, entry)) = last else { continue };
            out.heads.push(ChainHead { chain: key.chain, author: key.author, seq, entry });
        }
        out.heads.sort_unstable_by_key(|h| h.chain);
        out.but.sort_unstable();
        out
    }

    /// `e`, just linked, would take effect. Whether it is held back instead.
    pub(super) fn hold_back(&mut self, key: &ChainKey, id: EntryRef, e: &SignedEntry) -> bool {
        let Some(a) = self.holding.by.get_mut(&key.author) else { return false };
        let (seq, stamp) = (e.entry.seq, e.entry.stamp);
        let c = a.chains.entry(key.chain).or_default();
        let apart = |a: &Now| a.again.is_none_or(|from| stamp < from);
        let waits = c.held.contains_key(&seq) || a.now.as_ref().is_some_and(apart) || a.anew.is_some_and(|f| stamp < f);
        if waits && !c.worked.contains(seq) {
            if a.now.is_some_and(|n| n.again.is_some()) {
                eprintln!(
                    "TRACE {:02x} at {:?} holds back late: {:02x} chain {:02x} place {seq} step {} naming {}",
                    self.me.0[0],
                    self.present.map(|f| f.0),
                    key.author.0[0],
                    key.chain.0.0[0],
                    stamp.0,
                    e.entry.places.len()
                );
            }
            c.held.insert(seq, (stamp, id));
            if a.anew.is_some_and(|f| stamp < f) {
                a.old = Some(with(a.old, stamp));
            }
            // For the replica its place isn't empty.
            self.held_seqs.get_mut().entry(key.chain).or_default().insert(seq);
            // Whoever is let in by it has to be heard, though they are no member here yet.
            self.kept.extend(pe_seams::lets_in(e));
            return true;
        }
        c.worked.insert(seq);
        if c.last.is_none_or(|l| l.0 <= seq) {
            c.last = Some((seq, id, stamp));
        }
        false
    }

    /// Everything is linked anew: what is held back still has its places.
    pub(super) fn mark_held_back(&mut self) {
        let seqs = self.held_seqs.get_mut();
        for (chain, c) in self.holding.by.values().flat_map(|a| &a.chains) {
            c.held.keys().for_each(|seq| seqs.entry(*chain).or_default().insert(*seq));
        }
    }

    /// These go in, each at its frame.
    fn put_in(&mut self, which: Vec<(ChainKey, u64)>) {
        let mut touched = BTreeSet::new();
        for (key, seq) in which {
            let c = self.holding.by.get_mut(&key.author).and_then(|a| a.chains.get_mut(&key.chain));
            let Some((id, c)) = c.and_then(|c| Some((c.held.remove(&seq)?.1, c))) else { continue };
            c.worked.insert(seq);
            let Some(e) = self.log.get(&key, &id).cloned() else { continue };
            self.log.takes_part_late(&key, &id);
            touched.extend(self.put_in_effect(key, id, e));
        }
        for f in touched {
            self.rebuild(f);
        }
        // What it holds up to its end is another now.
        self.holding.holds = None;
    }

    /// What `m` does from `from` on goes in as anybody's does, and so does what was held back of that already: stamped too far ahead, it
    /// waits for its frame like any other ([`Node::hold_ahead`]). Held back it would never go in, since no history says that it has it.
    fn put_in_from(&mut self, m: MemberKey, from: Frame) {
        let chains = self.holding.by.get(&m).into_iter().flat_map(|a| &a.chains);
        let of = |(chain, c): (&ChainId, &Chain)| {
            let key = ChainKey { author: m, chain: *chain };
            c.held.iter().filter(|(_, (f, _))| *f >= from).map(|(seq, _)| (key, *seq)).collect::<Vec<_>>()
        };
        let which: Vec<(ChainKey, u64)> = chains.flat_map(of).collect();
        if !which.is_empty() {
            self.put_in(which);
        }
    }

    /// From which frame on `m` can be compared with this member, who were apart: all that both did is in here.
    fn joined_from(&self, m: &MemberKey, a: &Apart) -> Option<Frame> {
        a.now?.joined.filter(|_| a.first_of_now().is_none() && !self.is_away(m))
    }

    /// Those who were apart and can be compared with this member, but don't count like anybody yet.
    pub(super) fn joined(&self) -> impl Iterator<Item = MemberKey> + '_ {
        self.holding.by.iter().filter(|(m, a)| self.joined_from(m, a).is_some()).map(|(m, _)| *m)
    }

    /// Whoever's statement fits this member's, with all they did apart in both, counts like anybody again.
    pub(super) fn count_those_who_fit(&mut self) {
        let fits = |m: &MemberKey, a: &Apart| self.joined_from(m, a).is_some_and(|from| self.fits_from(m, from));
        let fit: Vec<MemberKey> = self.holding.by.iter().filter(|(m, a)| fits(m, a)).map(|(m, _)| *m).collect();
        for m in fit {
            // What an old game of theirs did is still to be held back.
            match self.holding.by.get_mut(&m) {
                Some(a) if a.anew.is_some() => a.now = None,
                _ => drop(self.holding.by.remove(&m)),
            }
        }
    }
}

impl HoldsBack for Node {
    fn held_back(&self) -> Vec<HeldBack> {
        self.holding.by.iter().map(|(who, a)| a.told(*who)).collect()
    }

    fn is_held_back(&self, at: &ActAt) -> bool {
        self.holding.has(&ChainKey { author: at.author, chain: at.chain }, at.seq)
    }

    fn holds(&self) -> Option<Holds> {
        match self.holding.end() {
            Some(_) => self.holding.holds.clone(),
            None => Some(self.worked_in(None)),
        }
    }

    fn holds_below(&self, below: Frame) -> Holds {
        self.worked_in(Some(below))
    }

    fn take_over(&mut self, from: &MemberKey, acts: &[ActAt]) -> bool {
        let Some(present) = self.present else { return false };
        if self.holding.is_apart(from) || self.is_away(from) || !self.cfg.members.contains(from) {
            return false;
        }
        let held = acts.iter().filter_map(|a| {
            let key = ChainKey { author: a.author, chain: a.chain };
            let (stamp, _) = self.holding.chain(&key)?.held.get(&a.seq)?;
            Some((*stamp, (key, a.seq)))
        });
        let held: Vec<_> = held.collect();
        let far = Frame(present.0.saturating_sub(self.frames(TAKE_OVER_S)));
        let asks = |(f, (key, _)): &(Frame, (ChainKey, u64))| {
            let a = self.holding.by.get(&key.author);
            a.is_some_and(|a| !a.is_of_now(*f) && a.told(key.author).needs_a_word(f64::from(self.rate_hz)))
        };
        if held.iter().any(asks) {
            return false;
        }
        // All of them or none: with some of them the two worlds still aren't the same.
        if held.iter().map(|(f, _)| *f).min().is_none_or(|first| first < far) {
            return false;
        }
        self.put_in(held.into_iter().map(|(_, at)| at).collect());
        true
    }

    fn take_in(&mut self, whole: &[MemberKey], runs: &[(ChainId, u64, u64)], as_of: Option<Frame>) {
        let (mut which, mut first) = (Vec::new(), None);
        for (m, a) in &self.holding.by {
            let all = whole.contains(m) && a.now.is_some_and(|n| n.again.is_some());
            for (chain, c) in &a.chains {
                let named = |seq: &u64| runs.iter().any(|(ch, from, to)| ch == chain && (from..=to).contains(&seq));
                let goes = |(seq, (f, _)): &(&u64, &(Frame, EntryRef))| named(seq) || all && a.is_of_now(*f);
                for (seq, (f, _)) in c.held.iter().filter(goes) {
                    which.push((ChainKey { author: *m, chain: *chain }, *seq));
                    first = Some(first.map_or(*f, |x: Frame| x.min(*f)));
                }
            }
        }
        eprintln!(
            "TRACE {:02x} at {:?} takes in {} as of {as_of:?} from {first:?}: whole {:?}, runs {:?}",
            self.me.0[0],
            self.present.map(|f| f.0),
            which.len(),
            whole.iter().map(|m| m.0[0]).collect::<Vec<_>>(),
            runs.iter().map(|(c, a, b)| (c.0.0[0], *a, *b)).collect::<Vec<_>>()
        );
        let before = (self.changed_from.take(), self.members_from.take());
        self.put_in(which);
        if let Some(to) = as_of {
            let from = first.unwrap_or(to).min(Frame(to.0.saturating_sub(30)));
            let all = HoldsBack::both_sides(self, from, to, &[]).unwrap_or_default();
            let all: Vec<_> = all
                .iter()
                .flat_map(|(f, v)| v.iter().map(|e| (f.0, e.entry.author.0[0], e.entry.chain.0.0[0], e.entry.seq)))
                .collect();
            let late: Vec<_> = all.iter().filter(|x| x.0 + 30 >= to.0).collect();
            let sum = all
                .iter()
                .fold(0u64, |s, x| (s ^ x.0 ^ (u64::from(x.1) << 40) ^ (x.3 << 20)).wrapping_mul(0x100000001b3));
            eprintln!(
                "TRACE {:02x} has {} actions from {} to {}, sum {sum:x}, the last {late:?}",
                self.me.0[0],
                all.len(),
                from.0,
                to.0
            );
        }
        if let Some(at) = as_of {
            // The world has all of it up to there, whoever it makes a member or none.
            self.link_whole();
            let later = |f: &mut Option<Frame>| *f = f.map(|f| f.max(at));
            later(&mut self.changed_from);
            later(&mut self.members_from);
        }
        self.changed_from = [before.0, self.changed_from].into_iter().flatten().min();
        self.members_from = [before.1, self.members_from].into_iter().flatten().min();
        for n in self.holding.by.iter_mut().filter(|(m, _)| whole.contains(m)).filter_map(|(_, a)| a.now.as_mut()) {
            n.joined = n.again.map(|again| as_of.or(first.map(|f| f.min(again))).unwrap_or(again));
        }
    }

    fn members_with_all(&self) -> Vec<MemberKey> {
        let mut fold = self.fold.clone();
        for (m, a) in &self.holding.by {
            for (chain, c) in &a.chains {
                let key = ChainKey { author: *m, chain: *chain };
                c.held.values().filter_map(|(_, id)| self.log.get(&key, id)).for_each(|e| {
                    fold.insert(e);
                });
            }
        }
        fold.table_at(Frame(u64::MAX)).into_keys().collect()
    }

    fn held_of(&self, who: &MemberKey, before: Option<Frame>) -> Vec<SignedEntry> {
        let mut out = Vec::new();
        for (chain, c) in self.holding.by.get(who).into_iter().flat_map(|a| &a.chains) {
            let key = ChainKey { author: *who, chain: *chain };
            let of = c.held.values().filter(|(f, _)| before.is_none_or(|b| *f < b));
            out.extend(of.filter_map(|(_, id)| self.log.get(&key, id)).cloned());
        }
        out
    }

    fn both_sides(
        &self,
        from: Frame,
        to: Frame,
        runs: &[(ChainId, u64, u64)],
    ) -> Option<BTreeMap<Frame, Vec<SignedEntry>>> {
        let mut fold = self.fold.clone();
        let mut more: BTreeMap<Frame, Vec<SignedEntry>> = BTreeMap::new();
        for (m, a) in &self.holding.by {
            for (chain, c) in &a.chains {
                let key = ChainKey { author: *m, chain: *chain };
                for (_, first, last) in runs.iter().filter(|(of, ..)| of == chain) {
                    for e in c.held.range(first..=last).filter_map(|(_, (_, id))| self.log.get(&key, id)) {
                        fold.insert(e);
                        more.entry(e.entry.stamp).or_default().push(e.clone());
                    }
                }
            }
        }
        let mut out = BTreeMap::new();
        for f in (from.0..to.0).map(Frame) {
            // Before who is a member is asked: that is another list with both sides' actions.
            let mut all = match f >= self.kept_from {
                true => {
                    let mut all = self.final_by_frame.get(&f).cloned().unwrap_or_default();
                    all.extend(self.predicted.get(&f).into_iter().flatten().map(|(_, e)| e.clone()));
                    all
                }
                false => self.with_pending(f, self.spilled_final(f)?),
            };
            let new = more.remove(&f).unwrap_or_default();
            all.extend(new);
            let mut seen = BTreeSet::new();
            all.retain(|e| seen.insert(e.id()));
            if all.is_empty() {
                continue;
            }
            self.order(&mut all);
            out.insert(f, super::members_only(&fold, self.cfg.first_phase, f, all).0);
        }
        Some(out)
    }

    fn all_here(&self, below: Frame) -> bool {
        // What is held back is linked, so it counts as here.
        let heard = self.cfg.members.iter().filter(|m| !self.is_away(m));
        heard.map(|m| self.member_horizon_but(m, &BTreeSet::new())).all(|h| h >= below)
    }

    fn side_here_to(&self) -> Option<Frame> {
        self.own_side_complete()
    }

    fn chains_of(&self, who: &MemberKey) -> Vec<(ChainId, u64)> {
        let keys: BTreeSet<ChainKey> = self.log.keys().into_iter().filter(|k| k.author == *who).collect();
        keys.into_iter().map(|k| (k.chain, self.linked_seq(&k))).collect()
    }

    fn last_place(&self, chain: &ChainId, to: u64, below: Frame) -> Option<u64> {
        let key = self.key_of(chain).filter(|k| self.linked_seq(k) >= to)?;
        let void = self.void_seqs.get(&key.chain);
        let counts = |seq: u64| void.is_none_or(|v| !v.contains(&seq)) && self.gaps.at(&key, seq).is_none();
        let slots = || self.path_high.get(&key).into_iter().flat_map(move |slots| slots.range(..=to));
        let last = slots().rev().filter(|(_, (_, stamp))| *stamp < below).map(|(seq, _)| *seq).find(|seq| counts(*seq));
        last.or_else(|| {
            let later = slots().find(|(_, (_, stamp))| *stamp >= below).map(|(seq, _)| seq.saturating_sub(1));
            Some(later.unwrap_or(to).min(self.log.floor(&key)).min(to))
        })
    }

    fn stamp_from(&self, chain: &ChainId, seq: u64) -> Option<Frame> {
        let key = self.key_of(chain)?;
        self.path_high.get(&key)?.range(seq..).next().map(|(_, (_, stamp))| *stamp)
    }
}

impl Node {
    fn key_of(&self, chain: &ChainId) -> Option<ChainKey> {
        self.log.keys().into_iter().find(|k| k.chain == *chain)
    }
}
