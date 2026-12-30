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
//! **Whom somebody who is apart let in meanwhile** ([`Apart::by`]) is no member here yet, and is held back like them, from their first action on: they belong to
//! that side. How much they did is known by their own numbers and announcements, as of a member ([`Node::knows_of`]). They are heard again with whoever let them in, and
//! what they did goes in with the entry that lets them in, or not at all.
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

use super::pruned::Pruned;
use super::{AWAY_NS, BACK_NS, ChainKey, Node, SeqRanges};

/// An entry with an effect: its place, itself, its stamp.
type Last = (u64, EntryRef, Frame);

#[derive(Default)]
pub(super) struct Holding {
    by: BTreeMap<MemberKey, Apart>,
    /// Who was away and is heard again, until something has settled with their return in it: from which frame on that has to be. It goes on while they count like anybody already ([`Self::by`]).
    back: BTreeMap<MemberKey, Frame>,
    /// What this world held when all of its side up to that frame was here.
    holds: Option<Holds>,
    /// Something was held back since that names it.
    more: bool,
    /// Something came late since that belongs in it ([`Self::changes_at`]).
    stale: bool,
    /// It was said without knowing how far everybody's chains go ([`Node::can_say`]).
    open: bool,
    /// As of which frame this world was last put together with that of others who had been apart. It begins there: there is no state from before.
    begins: Option<Frame>,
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
    /// That game ended since their return never got in ([`HeldBack::out`]): from which frame on it had gone.
    out: Option<Frame>,
    /// Such a leaving of theirs has just been linked, at this place and with this stamp ([`Node::those_who_go_out`]).
    goes: Option<(ChainId, u64, Frame)>,
    chains: BTreeMap<ChainId, Chain>,
    /// They are no member here: somebody apart from this member let them in, by these entries, each stamped at that frame, which are held back. Whoever left there and came in again names a later
    /// one than the first, and one of a member already only changes their role.
    by: BTreeMap<(ChainKey, u64), Frame>,
}

#[derive(Clone, Copy)]
struct Now {
    since: Frame,
    /// When they had been let in for the last time, by all that was here as they fell silent.
    opened: Option<Frame>,
    /// They are heard again, and what they do from this frame on goes in at once.
    again: Option<Frame>,
    /// From where on their statements may fit: all of theirs is in.
    joined: Option<Frame>,
    /// The frame as of which this world was last put together with theirs, from before they were apart or since ([`Holding::begins`]).
    as_of: Option<Frame>,
    /// All of theirs went in as of that frame, and they have been heard since.
    all_in: bool,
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

    /// Whether what `key`'s author did at `seq`, stamped `at`, is held back, or would be if it came now.
    pub(super) fn holds_back(&self, key: &ChainKey, seq: u64, at: Frame) -> bool {
        self.has(key, seq) || self.by.get(&key.author).is_some_and(|a| a.is_apart_at(at))
    }

    /// Whether `who`'s world hasn't been put together with this one's yet.
    pub(super) fn is_apart(&self, who: &MemberKey) -> bool {
        self.by.get(who).is_some_and(|a| a.now.is_some())
    }

    /// [`Self::begins`].
    pub(super) fn begins(&self) -> Option<Frame> {
        self.begins
    }

    /// Whether `who` may say nothing for a while: somebody who was away is heard again, and nothing has settled with their return in it yet. Not for whoever is away already.
    pub(super) fn may_pause(&self, who: &MemberKey) -> bool {
        let is_away = self.by.get(who).and_then(|a| a.now).is_some_and(|n| n.again.is_none());
        !is_away && !self.back.is_empty()
    }

    /// `frame` is settled, with the statements of `with` for it: whose return is in that are back for good.
    pub(super) fn has_settled(&mut self, frame: Frame, with: impl Fn(&MemberKey) -> bool) {
        let by = &self.by;
        self.back.retain(|m, from| frame < *from || by.get(m).is_some_and(|a| a.now.is_some()) || !with(m));
    }

    /// Whether something that `who` did apart from this member is still held back, or may yet come, that a state at `at` would have in it.
    pub(super) fn is_not_in_yet(&self, who: &MemberKey, at: Frame) -> bool {
        self.by.get(who).is_some_and(|a| {
            a.now.is_some_and(|n| {
                n.joined.is_none() && n.since <= at || a.first_of_now().is_some_and(|first| first < at)
            })
        })
    }

    /// The frame as of which this member's world was last put together with one that `who` had part in. `None` if they have been away since before that, or there was no such frame.
    pub(super) fn put_together_at(&self, who: &MemberKey) -> Option<Frame> {
        self.by.get(who).and_then(|a| a.now).map_or(self.begins, |n| n.as_of)
    }

    /// The frame of the first entry held back of the game in which `who` is a member now.
    pub(super) fn first(&self, who: &MemberKey) -> Option<Frame> {
        self.by.get(who)?.first_of_now()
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

    /// Something stamped `at` came where its place had been passed over. What this world holds is worked out anew if that is below the frame as of which it says so.
    pub(super) fn changes_at(&mut self, at: Frame) {
        self.stale |= self.holds.as_ref().and_then(|h| h.until).is_some_and(|until| at < until);
    }

    /// The first frame at which somebody was heard again of whom something still isn't in: from there on this world is a mixture. With all
    /// in it holds what everybody's does.
    ///
    /// Whoever sent nothing while they were apart has all in at once ([`Now::joined`]). If something of that time comes all the same, it is held back, and this world is a mixture as before. Without an end this
    /// member planned the return only up to the last full ten seconds, everybody else up to where they heard each other again, and the rest took it a second one (803, one who comes back to two others).
    fn end(&self) -> Option<Frame> {
        let waits = |a: &&Apart| a.now.is_some_and(|n| n.joined.is_none()) || a.first_of_now().is_some();
        self.by.values().filter(waits).filter_map(|a| a.now?.again).min()
    }
}

impl Apart {
    /// Whether what is stamped `at` was done apart from this member, and isn't in yet.
    ///
    /// Once the two worlds are put together as of a frame, what comes only now from before that is like anything of anybody's that comes late: it stays aside if that has settled ([`Node::fill`]), or takes
    /// effect, and then the place it names is old in this member's world, which begins at that frame, and is asked for again (pe-replica's `leave_out_places`). Held back, nothing took it out again: no state
    /// is left to begin a second return with, and as long as something is held back of them they don't count, nor does anybody else who has it (the small game with one held up, on a slow machine).
    ///
    /// The same goes for what is from between that frame and the one at which they were heard again here, if all of theirs went in with it. A return goes up to where the first two heard each other again, which is
    /// some steps earlier for somebody else, and what it brings here is asked for from its frame on: held back, those few steps took a second return, or nothing settled any more (case 45). Whoever had sent
    /// nothing while they were apart is no such one: their world was never put together with this one.
    fn is_apart_at(&self, at: Frame) -> bool {
        let is_in = |n: &Now| n.all_in || n.joined.is_some() && n.as_of.is_some_and(|f| at < f);
        let apart = |n: &Now| n.again.is_none_or(|from| at < from && !is_in(n));
        self.now.as_ref().is_some_and(apart) || self.anew.is_some_and(|f| at < f)
    }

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
        self.out = self.out.filter(|_| earlier.is_some());
        (self.now, self.anew, self.old) = (None, Some(at), old);
        // By this side's word they are a member, whatever the other one's entries come to.
        self.by.clear();
    }

    fn told(&self, who: MemberKey) -> HeldBack {
        HeldBack {
            who,
            again: self.now.map(|n| n.again),
            anew: self.anew,
            old: self.old,
            out: self.out.is_some(),
            left: false,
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

/// How long it is waited for how far somebody's chains went. They announce it four times a second, so it is long only for whoever is slow. Said too early something may stay held back for good; said late a
/// return, which takes minutes, begins a few seconds later (@engine-architect).
const ENDS_S: f64 = 10.0;

/// Whether `new` names every chain that `was` names, and goes at least as far in each, with what was for others.
fn says_no_less(new: &Holds, was: &Holds) -> bool {
    let to = |h: &Holds, chain: &ChainId| {
        let head = h.heads.iter().find(|h| h.chain == *chain)?.seq;
        Some(h.passed.iter().find(|(c, _)| c == chain).map_or(head, |(_, to)| head.max(*to)))
    };
    was.heads.iter().all(|h| to(new, &h.chain) >= to(was, &h.chain))
}

/// From the first to the last, with `f` among them.
fn with(span: Option<(Frame, Frame)>, f: Frame) -> (Frame, Frame) {
    span.map_or((f, f), |(first, last)| (first.min(f), last.max(f)))
}

impl Node {
    /// (Tests) The stamp of the first of `who`'s actions that is kept back.
    #[cfg(test)]
    pub(crate) fn first_held_of(&self, who: &MemberKey) -> Option<Frame> {
        self.holding.first(who)
    }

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
        // Nor is anybody silent who has left, whose leaving is here and only waits for something from before it: it waits no longer than this ([`Node::may_leave`]). Held back it would never have an
        // effect, nor would their next game, as they would be a member still (a player without a link to them, who lacked one of their last actions).
        let has_left = |m: &MemberKey| self.leave_waits.keys().any(|k| k.author == *m);
        // Whose leaving is held back says nothing any more, and all that they did is here: they count as heard again from then on, so that it goes in with a return, though nobody hears them. Else it would never
        // have an effect: their game ends some seconds after it (@engine-architect).
        let is_whole = |(m, a): &(&MemberKey, &Apart)| a.now.is_some() && self.held_leaving(m, a).is_some();
        let whole: BTreeSet<MemberKey> = self.holding.by.iter().filter(is_whole).map(|(m, _)| *m).collect();
        let silent = |m: &MemberKey| {
            *m != self.me
                && self.is_away(m)
                && !has_left(m)
                && !whole.contains(m)
                && !self.holding.by.get(m).is_some_and(away)
        };
        let silent = self.cfg.members.iter().copied().filter(|m| silent(m) && !coming(m));
        for m in silent.collect::<Vec<_>>() {
            self.part(m, present);
            // Their last ones may have reached only some. All who go on without them still have what got to them, and won't for long: once that is settled, nobody could send it
            // any more, and the others would name an older one as their last.
            self.pass_on_statements_of(m);
        }
        self.those_who_go_out();
        let left = self.left_and_let_in_anew();
        if !left.is_empty() {
            self.put_in(left);
        }
        self.those_let_in_are_known();
        // Whoever isn't heard any more either is away once more, and counts again from when they are back. Also somebody whom the other side let in and who is no member here: whoever invited them may be gone for
        // good, and then nobody ever takes them out (@chunks-reviewer).
        let is_gone = |m: &&MemberKey| !self.knows_of(m) || self.unheard_ns(m) > BACK_NS;
        let gone: Vec<MemberKey> = self.holding.back.keys().filter(is_gone).copied().collect();
        gone.iter().for_each(|m| _ = self.holding.back.remove(m));
        let mut now: Vec<(MemberKey, Now)> = self.holding.by.iter().filter_map(|(m, a)| Some((*m, a.now?))).collect();
        let mut newcomers = Vec::new();
        now.retain_mut(|(m, n)| {
            // Let in anew, they are a newcomer. Also if they were heard again before that, and the two worlds never became one: then they left and came back, and the old game would keep them
            // apart for good ([`Now::joined`] is set once all of theirs is in).
            if n.joined.is_none()
                && let Some(opened) = self.fold.opening(m).map(|o| o.at.0).filter(|f| Some(*f) > n.opened)
            {
                if let Some(a) = self.holding.by.get_mut(m) {
                    a.comes_anew(opened);
                }
                self.holding.back.remove(m);
                newcomers.push((*m, opened));
                return false;
            }
            true
        });
        for (m, from) in newcomers {
            self.put_in_from(m, from);
        }
        for (m, mut n) in now {
            // Whoever isn't a member here is there with whoever let them in, since they are of one side, or by themselves if that one is gone. Not by an entry of an old game's: nobody
            // knows yet whether it ever counts.
            let by = self.let_in_there(&m).map(|by| by.keys().map(|(key, _)| key.author).collect::<BTreeSet<_>>());
            let is_there = by.as_ref().map_or_else(
                || self.is_there(&m, present) || whole.contains(&m),
                |by| {
                    let now = || by.iter().filter_map(|b| self.holding.by.get(b)?.now);
                    now().any(|n| n.again.is_some()) || now().next().is_some() && self.is_there(&m, present)
                },
            );
            if by.is_some() && !is_there {
                (n.again, n.joined, n.as_of, n.all_in) = (None, None, None, false);
            }
            if n.again.is_none() && is_there {
                // What came of theirs a moment before is held back already, though it is stamped for now. A stamp far ahead
                // counts no further than anywhere else, or one of `u64::MAX` would keep them apart for good (@world-model).
                let held = self.holding.by.get(&m).into_iter().flat_map(|a| a.chains.values());
                let last = held.filter_map(|c| Some(c.held.last_key_value()?.1.0)).max();
                let again = last.map_or(present, |f| present.max(f.min(self.stamp_cap()).next()));
                n.again = Some(again);
                self.holding.back.insert(m, again);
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
        let ends_known = end.is_some_and(|f| self.knows_the_ends(f, &self.silent_now()));
        if self.holding.holds.as_ref().and_then(|h| h.until) != end {
            self.holding.holds = end.filter(|f| self.can_say(*f, present, ends_known)).map(|f| self.worked_in(Some(f)));
            (self.holding.stale, self.holding.open) = (false, !ends_known);
        } else if (self.holding.stale || self.holding.open && ends_known)
            && let Some(until) = end
            && self.own_side_complete().is_some_and(|h| h >= until)
        {
            // Never less than was said: then that stays, and what is held back since comes to it below.
            let holds = self.worked_in(Some(until));
            if self.holding.holds.as_ref().is_none_or(|was| says_no_less(&holds, was)) {
                (self.holding.holds, self.holding.more) = (Some(holds), false);
            }
            (self.holding.stale, self.holding.open) = (false, self.holding.open && !ends_known);
        }
        if self.holding.more
            && let Some(mut holds) = self.holding.holds.take()
        {
            // They were heard again before all that they had done was here, as when a third one passes on what they say.
            let chains = self.holding.by.values().flat_map(|a| &a.chains);
            holds.but = chains.flat_map(|(chain, c)| c.runs(*chain)).collect();
            holds.but.sort_unstable();
            self.holding.holds = Some(holds);
        }
        self.holding.more = false;
        let looked_for = self.holding.by.iter().filter(|(_, a)| a.now.is_some()).map(|(m, _)| *m).collect();
        self.look_for_fits_of(looked_for);
    }

    /// Whether this member can say what its world holds below `until`: all that its side did until then is here, and how far everybody's chains went. Else two who are far from each other name other ends, and
    /// whoever comes back takes them for two sides and joins only one of them. The rest stays held back for good: no state is left to begin it with. It isn't
    /// waited for whoever has left or fallen silent, nor for anybody longer than [`ENDS_S`] after that frame. That goes by this member's own clock alone, whatever others wait for.
    fn can_say(&self, until: Frame, present: Frame, ends_known: bool) -> bool {
        self.own_side_complete().is_some_and(|h| h >= until)
            && (ends_known || present.0 >= until.0.saturating_add(self.frames(ENDS_S)))
    }

    /// The held back leavings of those who are silent here and whom somebody on this side has let in anew since. They have that leaving in their world, or they couldn't have. Without it the player would be a
    /// member of their old game here for good, and nothing that they do in the new one would count (they fell silent first, and their leaving came late, from a third one: a player without a link to them).
    /// What else their old game did stays held back, like any old game's.
    fn left_and_let_in_anew(&self) -> Vec<(ChainKey, u64)> {
        let mut out = Vec::new();
        for (m, a) in self.holding.by.iter().filter(|(_, a)| a.now.is_some()) {
            let Some((key, seq, at)) = self.held_leaving(m, a) else { continue };
            // What somebody who is apart did isn't among these either.
            let names = |op: &pe_seams::GovOp| matches!(op, pe_seams::GovOp::Admit { key, .. } if key == m);
            let mut later = self.fold.ops().filter(|(p, op)| p.0 > at && names(op));
            if later.any(|(p, _)| self.fold.let_in_at(m, p.0) == Some(true)) {
                out.push((key, seq));
            }
        }
        out
    }

    /// The leaving of `m`, of whom `a` is held back, if that is here: its place and its stamp. Nothing comes after it on its chain, and it is linked only once all before it is here, or is known to be for others or missing.
    fn held_leaving(&self, m: &MemberKey, a: &Apart) -> Option<(ChainKey, u64, Frame)> {
        a.chains.iter().find_map(|(chain, c)| {
            let (seq, (at, id)) = c.held.last_key_value().filter(|(_, (f, _))| a.is_of_now(*f))?;
            let key = ChainKey { author: *m, chain: *chain };
            self.log.get(&key, id).is_some_and(pe_seams::is_leave).then_some((key, *seq, *at))
        })
    }

    /// Whoever leaves since their return never got in ([`pe_seams::is_out`]): what they did apart is an old game's from then on, and waits for an admin's word, whether they come back or not. Without it nothing told
    /// the others so until they were let in anew: they planned the return in between, and had to settle minutes of it again just when the limit was to free them (@provenance-eng). The leaving itself counts at once.
    fn those_who_go_out(&mut self) {
        let of = |(m, a): (&MemberKey, &mut Apart)| {
            let (chain, seq, at) = a.goes.take()?;
            // Whom only the other side let in is no member here, and nothing of theirs is an old game's.
            (a.now.is_some() && a.by.is_empty()).then_some((*m, chain, seq, at))
        };
        let gone: Vec<_> = self.holding.by.iter_mut().filter_map(of).collect();
        for (m, chain, seq, at) in gone {
            // Where they weren't heard it is held back like all of theirs.
            self.put_in(vec![(ChainKey { author: m, chain }, seq)]);
            if let Some(a) = self.holding.by.get_mut(&m) {
                let from = a.anew.unwrap_or_default();
                a.comes_anew(at.next());
                a.out = Some(from);
            }
            self.holding.back.remove(&m);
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
        let as_of = self.holding.put_together_at(&m);
        let mut a = self.holding.by.remove(&m).unwrap_or_default();
        let opened = self.fold.opening(&m).map(|o| o.at.0);
        a.now = Some(Now { since: present, opened, again: None, joined: None, as_of, all_in: false });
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
    /// On disk too, if it has left memory ([`super::pruned`]); if it isn't there either, the last one that memory has, which may be too early but never too late: whoever goes by it finds something missing
    /// and asks.
    fn last_worked(&self, key: &ChainKey, before: Option<Frame>, held: impl Fn(u64) -> bool) -> Option<Last> {
        let void = self.void_seqs.get(&key.chain);
        let effect =
            |seq: u64| !held(seq) && void.is_none_or(|v| !v.contains(&seq)) && self.gaps.at(key, seq).is_none();
        let slots = self.path_high.get(key).into_iter().flat_map(|all| all.iter().rev());
        let mut slots = slots.map(|(seq, (id, stamp))| (*seq, *id, *stamp)).filter(|(seq, ..)| effect(*seq));
        let here = slots.find(|(.., stamp)| before.is_none_or(|b| *stamp < b));
        let above = here.map_or(0, |(seq, ..)| seq);
        let on_disk = match self.last_pruned(key, (above, u64::MAX), before, effect) {
            Pruned::At(seq) => self.first_pruned(key, seq).filter(|(at, ..)| *at == seq),
            _ => None,
        };
        on_disk.or(here)
    }

    /// `None` if nothing of `who`'s is or was held back here, else their newest entry with an effect that is stamped up to `at`, if there is one, its stamp first.
    pub(super) fn last_of_apart(&self, who: &MemberKey, at: Frame) -> Option<Option<(Frame, u64, EntryRef)>> {
        let below = Frame(at.0.saturating_add(1));
        let last = |(chain, c): (&ChainId, &Chain)| {
            let key = ChainKey { author: *who, chain: *chain };
            let here = self.last_worked(&key, Some(below), |seq| c.held.contains_key(&seq));
            // Further back than memory goes: as they fell silent, or now.
            here.or_else(|| [c.last, c.begun].into_iter().flatten().find(|l| l.2 <= at))
        };
        let lasts = self.holding.by.get(who)?.chains.iter().filter_map(last);
        Some(lasts.map(|(seq, id, stamp)| (stamp, seq, id)).max())
    }

    /// The head this member's own start named for `key`, if that start is from before `until`.
    ///
    /// Of a chain that had ended by then nothing ever comes here, neither into memory nor onto the disk, and what the world holds of it is known by this alone (case 4, `l4-729c`:
    /// the chain of a game that somebody restarted). A start given on without it has whoever gets it miss that chain from its first action on, for good.
    fn started_with(&self, key: &ChainKey, until: Option<Frame>) -> Option<(u64, EntryRef)> {
        let base = &self.final_heads;
        if until.is_some_and(|b| b < base.at.frame) {
            return None;
        }
        let i = base.heads.binary_search_by(|h| h.chain.cmp(&key.chain)).ok()?;
        base.heads.get(i).filter(|h| h.author == key.author).map(|h| (h.seq, h.entry))
    }

    /// What this member's world holds below `until`.
    fn worked_in(&self, until: Option<Frame>) -> Holds {
        let named = self.final_heads.heads.iter().map(|h| ChainKey { author: h.author, chain: h.chain });
        let known = self.log.keys().into_iter().chain(self.pred_head.keys().copied());
        let keys: BTreeSet<ChainKey> = known.chain(named).collect();
        let mut out = Holds { until, ..Holds::default() };
        for key in keys {
            let c = self.holding.chain(&key);
            out.but.extend(c.into_iter().flat_map(|c| c.runs(key.chain)));
            let held = |seq| c.is_some_and(|c| c.held.contains_key(&seq));
            let last = self.last_worked(&key, until, held).map(|(seq, id, _)| (seq, id));
            let last = last.or_else(|| match c {
                Some(c) => c.begun.filter(|l| until.is_none_or(|b| l.2 < b)).map(|(seq, id, _)| (seq, id)),
                // What was before all that ever came here of it. Of a chain that began later than that there is nothing.
                None => match self.last_pruned(&key, (0, u64::MAX), until, |_| true) {
                    Pruned::Before(seq) if seq == self.log.floor(&key) => Some((seq, self.log.floor_id(&key)?)),
                    Pruned::At(_) if until.is_none() => Some((self.log.floor(&key), self.log.floor_id(&key)?)),
                    _ => None,
                },
            });
            let last = last.or_else(|| self.started_with(&key, until).filter(|(seq, _)| !held(*seq)));
            let Some((seq, entry)) = last else { continue };
            out.passed.extend(self.passed_after(&key, seq).map(|to| (key.chain, to)));
            out.heads.push(ChainHead { chain: key.chain, author: key.author, seq, entry });
        }
        out.heads.sort_unstable_by_key(|h| h.chain);
        out.but.sort_unstable();
        out.passed.sort_unstable();
        out
    }

    /// Up to where all of `key` that comes after `seq` was for others only. In the middle of a chain that shows by the next one that is here; at its end nobody else could know it, and took whoever is far
    /// away for one who lacks something (case 4, 727). Not of somebody whose world isn't put together with this one's yet: what they passed over they did apart, and it is still to be worked out.
    fn passed_after(&self, key: &ChainKey, seq: u64) -> Option<u64> {
        let a = self.holding.by.get(&key.author);
        let apart = a.is_some_and(|a| a.now.is_some_and(|n| n.joined.is_none()));
        let held = self.holding.chain(key).is_some_and(|c| c.held.range(seq..).next().is_some());
        if apart || held {
            return None;
        }
        let void = self.void_seqs.get(&key.chain);
        let (mut end, mut next) = (None, seq.checked_add(1)?);
        loop {
            if let Some((to, _)) = self.gaps.at(key, next) {
                (end, next) = (Some(to), to.checked_add(1)?);
            } else if void.is_some_and(|v| v.contains(&next)) {
                next = next.checked_add(1)?;
            } else {
                return end;
            }
        }
    }

    /// `e`, just linked, would take effect. Whether it is held back instead.
    pub(super) fn hold_back(&mut self, key: &ChainKey, id: EntryRef, e: &SignedEntry) -> bool {
        let Some(a) = self.holding.by.get_mut(&key.author) else { return false };
        let (seq, stamp) = (e.entry.seq, e.entry.stamp);
        if a.now.is_some() && a.is_of_now(stamp) && pe_seams::is_out(e) {
            a.goes = Some((key.chain, seq, stamp));
        }
        let apart = a.is_apart_at(stamp);
        let c = a.chains.entry(key.chain).or_default();
        if (apart || c.held.contains_key(&seq)) && !c.worked.contains(seq) {
            c.held.insert(seq, (stamp, id));
            self.holding.more = true;
            if a.anew.is_some_and(|f| stamp < f) {
                a.old = Some(with(a.old, stamp));
            }
            // For the replica its place isn't empty.
            self.held_seqs.get_mut().entry(key.chain).or_default().insert(seq);
            // Whoever is let in by it has to be heard, though they are no member here yet.
            if let Some(m) = pe_seams::lets_in(e) {
                self.kept.insert(m);
                self.is_let_in_there(m, (*key, seq), stamp);
            }
            return true;
        }
        c.worked.insert(seq);
        if c.last.is_none_or(|l| l.0 <= seq) {
            c.last = Some((seq, id, stamp));
        }
        false
    }

    /// `m` is let in by an entry that is held back. A member already, or one whose old game is held back here, stays what they are.
    fn is_let_in_there(&mut self, m: MemberKey, by: (ChainKey, u64), at: Frame) {
        let Some(present) = self.present else { return };
        let is_known = self.holding.by.get(&m).is_some_and(|a| a.by.is_empty());
        if m == self.me || self.cfg.members.contains(&m) || is_known {
            return;
        }
        if !self.holding.by.contains_key(&m) {
            self.part(m, present);
        }
        if let Some(a) = self.holding.by.get_mut(&m) {
            a.by.insert(by, at);
            // They never were in this world.
            a.now.iter_mut().for_each(|n| n.as_of = None);
        }
    }

    /// The entries by which somebody who is apart from this member let `m` in, each with its frame, while it isn't known here whether that counts.
    pub(super) fn let_in_there(&self, m: &MemberKey) -> Option<&BTreeMap<(ChainKey, u64), Frame>> {
        self.holding.by.get(m).map(|a| &a.by).filter(|by| !by.is_empty())
    }

    /// Whose return is still waited for.
    #[cfg(test)]
    pub(crate) fn who_is_back(&self) -> Vec<MemberKey> {
        self.holding.back.keys().copied().collect()
    }

    #[cfg(test)]
    pub(crate) fn still_knows_of(&self, m: &MemberKey) -> bool {
        self.knows_of(m)
    }

    /// Whether what `m` says of themselves is taken: a member, or somebody whom the other side let in.
    pub(super) fn knows_of(&self, m: &MemberKey) -> bool {
        self.cfg.members.contains(m) || self.let_in_there(m).is_some()
    }

    /// The entries by which the other side let somebody in have gone in, or are none any more. Then they are a member like any, or none, and nobody waits for them.
    fn those_let_in_are_known(&mut self) {
        let over = |a: &Apart| !a.by.is_empty() && !a.by.keys().any(|(key, seq)| self.holding.has(key, *seq));
        let over: Vec<MemberKey> = self.holding.by.iter().filter(|(_, a)| over(a)).map(|(m, _)| *m).collect();
        for m in over {
            let is_member = self.fold.opening(&m).is_some();
            if let Some(a) = self.holding.by.get_mut(&m) {
                a.by.clear();
            }
            if !is_member {
                self.put_in_from(m, Frame(0));
                self.holding.by.remove(&m);
            }
        }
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
        self.joined_since().map(|(m, _)| m)
    }

    /// The same, each with the frame from which on their statements may fit.
    pub(super) fn joined_since(&self) -> impl Iterator<Item = (MemberKey, Frame)> + '_ {
        self.holding.by.iter().filter_map(|(m, a)| Some((*m, self.joined_from(m, a)?)))
    }

    /// `m`, who was heard again, if they have gone since and nothing of the game that they were in then is held back.
    fn is_out_since(&self, m: &MemberKey, a: &Apart) -> Option<Now> {
        let is_out = !self.cfg.members.contains(m) && a.by.is_empty() && a.first_of_now().is_none();
        a.now.filter(|n| is_out && n.again.is_some())
    }

    /// Whoever's statement fits this member's, with all they did apart in both, counts like anybody again.
    pub(super) fn count_those_who_fit(&mut self) {
        let fits = |m: &MemberKey, a: &Apart| self.joined_from(m, a).is_some_and(|from| self.fits_from(m, from));
        // Whoever has gone with all they did states nothing any more: that is over once something has settled with it in. Else there was somebody apart here for good, and one return after the other was planned.
        let settled = self.parts_settled();
        let is_over = |m: &MemberKey, a: &Apart| self.is_out_since(m, a).is_some_and(|n| settled >= n.again);
        let ends = |(m, a): &(&MemberKey, &Apart)| fits(m, a) || is_over(m, a);
        let fit: Vec<MemberKey> = self.holding.by.iter().filter(ends).map(|(m, _)| *m).collect();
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
        // Whom the other side let in is heard again only with whoever did.
        let heard = |a: &Apart| a.now.is_some_and(|n| n.again.is_some());
        let left = |m: &MemberKey, a: &Apart| heard(a) && self.held_leaving(m, a).is_some();
        self.holding.by.iter().map(|(who, a)| HeldBack { left: left(who, a), ..a.told(*who) }).collect()
    }

    fn coming_back(&self) -> Vec<MemberKey> {
        self.holding.back.keys().copied().collect()
    }

    fn gone_with_all(&self) -> Vec<MemberKey> {
        // Joined: nothing is held back either while nothing of theirs has come.
        let has_all = |m: &MemberKey, a: &Apart| self.is_out_since(m, a).is_some_and(|n| n.joined.is_some());
        self.holding.by.iter().filter(|(m, a)| has_all(m, a)).map(|(m, _)| *m).collect()
    }

    fn waits_no_longer_for(&mut self, who: &MemberKey) {
        self.holding.back.remove(who);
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
            // It was going in already as they went.
            let out = a.out.filter(|_| whole.contains(m) && a.now.is_none());
            for (chain, c) in &a.chains {
                let named = |seq: &u64| runs.iter().any(|(ch, from, to)| ch == chain && (from..=to).contains(&seq));
                let goes = |(seq, (f, _)): &(&u64, &(Frame, EntryRef))| {
                    named(seq) || all && a.is_of_now(*f) || out.is_some_and(|from| *f >= from)
                };
                for (seq, (f, _)) in c.held.iter().filter(goes) {
                    which.push((ChainKey { author: *m, chain: *chain }, *seq));
                    first = Some(first.map_or(*f, |x: Frame| x.min(*f)));
                }
            }
        }
        let before = (self.changed_from.take(), self.members_from.take());
        self.put_in(which);
        if let Some(at) = as_of {
            // The world has all of it up to there, whoever it makes a member or none.
            self.link_whole();
            self.is_another_world_from(at);
            let later = |f: &mut Option<Frame>| *f = f.map(|f| f.max(at));
            later(&mut self.changed_from);
            later(&mut self.members_from);
        }
        self.changed_from = [before.0, self.changed_from].into_iter().flatten().min();
        self.members_from = [before.1, self.members_from].into_iter().flatten().min();
        for n in self.holding.by.iter_mut().filter(|(m, _)| whole.contains(m)).filter_map(|(_, a)| a.now.as_mut()) {
            n.joined = n.again.map(|again| as_of.or(first.map(|f| f.min(again))).unwrap_or(again));
            n.as_of = as_of.filter(|_| n.again.is_some()).or(n.as_of);
            n.all_in |= as_of.is_some() && n.again.is_some();
        }
        if let Some(at) = as_of {
            let of = self.holding.back.iter_mut().filter(|(m, _)| whole.contains(m));
            of.for_each(|(_, from)| *from = at.max(*from));
        }
        self.holding.begins = as_of.or(self.holding.begins);
        if let (Some(at), Some(s)) = (as_of, &mut self.stating) {
            s.statements.begins_at(at);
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

    fn held_after(&self, who: &MemberKey, chain: &ChainId, after: Option<u64>, most: usize) -> Vec<SignedEntry> {
        let key = ChainKey { author: *who, chain: *chain };
        let Some(c) = self.holding.chain(&key) else { return Vec::new() };
        let from = after.map_or(0, |a| a.saturating_add(1));
        c.held.range(from..).filter_map(|(_, (_, id))| self.log.get(&key, id)).take(most).cloned().collect()
    }

    fn both_sides(
        &self,
        from: Frame,
        to: Frame,
        runs: &[(ChainId, u64, u64)],
    ) -> Option<BTreeMap<Frame, Vec<SignedEntry>>> {
        // Only with both sides' actions it is another one, and this is asked for single frames too.
        let mut fold = std::borrow::Cow::Borrowed(&self.fold);
        let mut more: BTreeMap<Frame, Vec<SignedEntry>> = BTreeMap::new();
        for (m, a) in &self.holding.by {
            for (chain, c) in &a.chains {
                let key = ChainKey { author: *m, chain: *chain };
                for (_, first, last) in runs.iter().filter(|(of, ..)| of == chain) {
                    for e in c.held.range(first..=last).filter_map(|(_, (_, id))| self.log.get(&key, id)) {
                        fold.to_mut().insert(e);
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
        // Also what somebody did whom the other side let in: nobody else would notice that some of it is missing.
        let there =
            self.holding.by.iter().filter(|(_, a)| !a.by.is_empty() && a.now.is_some_and(|n| n.again.is_some()));
        let heard = self.cfg.members.iter().chain(there.map(|(m, _)| m)).filter(|m| !self.is_away(m));
        heard.map(|m| self.member_horizon_but(m, &BTreeSet::new())).all(|h| h >= below)
    }

    fn side_here_to(&self) -> Option<Frame> {
        self.own_side_complete()
    }

    fn chains_of(&self, who: &MemberKey) -> Vec<(ChainId, u64)> {
        let keys: BTreeSet<ChainKey> = self.log.keys().into_iter().filter(|k| k.author == *who).collect();
        keys.into_iter().map(|k| (k.chain, self.linked_seq(&k))).collect()
    }

    fn said_ends(&self) -> Vec<(MemberKey, ChainId, u64, Frame)> {
        let all = self.announced.iter().flat_map(|(who, (next, ends, _))| ends.iter().map(move |h| (who, next, h)));
        all.map(|(who, next, h)| (*who, h.chain, h.seq, *next)).collect()
    }

    fn last_place(&self, chain: &ChainId, to: u64, below: Frame) -> Option<u64> {
        let key = self.key_of(chain).filter(|k| self.linked_seq(k) >= to)?;
        let void = self.void_seqs.get(&key.chain);
        let counts = |seq: u64| void.is_none_or(|v| !v.contains(&seq)) && self.gaps.at(&key, seq).is_none();
        let slots = || self.path_high.get(&key).into_iter().flat_map(move |slots| slots.range(..=to));
        let last = slots().rev().filter(|(_, (_, stamp))| *stamp < below).map(|(seq, _)| *seq).find(|seq| counts(*seq));
        match self.last_pruned(&key, (last.unwrap_or(0), to), Some(below), counts) {
            Pruned::At(seq) => Some(seq),
            Pruned::Unknown => None,
            // Where nothing from before that is here, it ends where this member's own start says (@world-chunks).
            Pruned::Not => {
                let began = || self.started_with(&key, Some(below)).map(|(seq, _)| seq.min(to));
                Some(last.or_else(began).unwrap_or(0))
            }
            Pruned::Before(first) => last.or_else(|| {
                let later = slots().find(|(_, (_, stamp))| *stamp >= below).map(|(seq, _)| seq.saturating_sub(1));
                Some(later.unwrap_or(to).min(first).min(to))
            }),
        }
    }

    fn stamp_from(&self, chain: &ChainId, seq: u64) -> Option<Frame> {
        let key = self.key_of(chain)?;
        let mut seq = seq;
        loop {
            // What was for others only has no stamp here. The slot at its end says the one from before it: somebody who had done nothing for this member for half a minute
            // counted as having done something else than the others for as long, and a return went through every place in which anybody had ever been (case 45).
            if let Some((to, _)) = self.gaps.at(&key, seq) {
                seq = to.checked_add(1)?;
                continue;
            }
            let slots = self.path_high.get(&key).and_then(|all| all.range(seq..).next());
            let here = slots.map(|(at, (_, stamp))| (*at, *stamp));
            let found = match here.is_some_and(|(at, _)| at == seq) || self.log.floor(&key) < seq {
                true => here,
                false => {
                    let on_disk = self.first_pruned(&key, seq).map(|(at, _, stamp)| (at, stamp));
                    here.into_iter().chain(on_disk).min()
                }
            };
            let (at, stamp) = found?;
            if self.gaps.at(&key, at).is_none() {
                return Some(stamp);
            }
            seq = at;
        }
    }
}

impl Node {
    /// Whose `chain` is, also if it is only known by this member's own start ([`Self::started_with`]): then all of it is from before anything else here. Without that nobody whose game began with somebody's start
    /// could say where their own world stands in it, and no return was ever planned there (case 4, `l4-742b`).
    fn key_of(&self, chain: &ChainId) -> Option<ChainKey> {
        let here = self.log.keys().into_iter().find(|k| k.chain == *chain);
        here.or_else(|| {
            let i = self.final_heads.heads.binary_search_by(|h| h.chain.cmp(chain)).ok()?;
            Some(ChainKey { author: self.final_heads.heads[i].author, chain: *chain })
        })
    }
}
