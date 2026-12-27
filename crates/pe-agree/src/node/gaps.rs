//! (Regions, step 5; agreement.md 2, "Chains with gaps") Chains of which this member gets only what concerns it.
//!
//! **A gap is passed over at once,** as soon as the entry after it is here: that entry takes effect at its frame, however
//! long its author takes to say that nothing of the gap was meant for this member. What is passed over is kept as one
//! [`Skip`], with the id of its last entry, which the next one names. Whatever comes for it later is taken in at its place,
//! as anything that comes late ([`Node::fill`]). So it needs no difference whether an entry was lost or never sent: the
//! numbers say that ([`super::numbers`]), and until they do the horizon stays below ([`Node::horizon_by_numbers`]).
//!
//! **Three gaps are real ones,** which linking waits for and which are asked for by place, as in a whole chain:
//! - the first entry of a chain, which shows whose it is. It goes to everybody;
//! - what an author did before it numbered anything for this game ([`Node::is_numbered`]), but for what the author says was
//!   for somebody else ([`super::for_all`]);
//! - what came and found no room, or left memory before this member's base changed ([`Gaps::lost`]).
//!
//! Off without [`super::NodeConfig::parts_only`]: then nothing here is ever kept, and every chain links as before.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound;

use bytes::Bytes;
use pe_seams::agree::AgreeEvent;
use pe_seams::statement::KeptAside;
use pe_seams::{ChainId, Class, EntryRef, Frame, Lane, MemberKey, Outgoing, PeerId, SignedEntry};

use super::{ChainKey, MAX_HOLES, Node, RANGE_GIVE_UP, SeqRanges, is_leave};
use crate::codec::{self, MAX_FETCH, Wire};

/// As [`RANGE_GIVE_UP`] for the chain of an earlier game, one's own or of somebody who is back: about 3 s without anything new of it.
const OWN_GIVE_UP: u32 = 3;

/// So many of the edits that are put aside are named one by one, of each who sent some.
const EDITS_TOLD: usize = 8;

/// Entries of a chain that this member goes past without having them, from `from` up to the place it is kept under.
#[derive(Clone, Debug)]
pub(super) struct Skip {
    pub(super) from: u64,
    /// The last of them, named by the entry after it or by its author's announcement.
    pub(super) id: EntryRef,
    /// The entry before the first.
    pub(super) prev: EntryRef,
    /// The chain's highest stamp before it, if known.
    high: Option<Frame>,
    /// The chain's highest stamp through the entry after it, once there is one.
    until: Option<Frame>,
}

#[derive(Default)]
pub(super) struct Gaps {
    /// By chain, then by the last place of each. No two of a chain touch.
    skips: BTreeMap<ChainKey, BTreeMap<u64, Skip>>,
    /// Places whose entries came and aren't here any more.
    lost: BTreeMap<ChainKey, SeqRanges>,
    /// The first of a chain's lost places when they were last asked for, when that was, and how often before.
    asked: BTreeMap<ChainKey, (u64, i64, u32)>,
    /// Chains whose real gaps nobody could fill: they are passed over like any.
    given_up: BTreeSet<ChainKey>,
    /// Per author, up to which frame all that it sent has been taken in: what the numbers say, and no further than what waits here
    /// without one ([`Node::waits_from`]).
    whole: BTreeMap<MemberKey, Frame>,
    /// Per author, up to which frame it is known here how far their chains go: their announcement as of then is here, and so is all that they had sent by then.
    ended: BTreeMap<MemberKey, Frame>,
    /// How often a place that was passed over stopped being that ([`pe_seams::EntrySource::places_back`]).
    pub(super) back: u64,
}

impl Skip {
    pub(super) fn high(&self) -> Option<Frame> {
        self.high
    }

    pub(super) fn until(&self) -> Option<Frame> {
        self.until
    }
}

impl Gaps {
    /// Whether what is missing of `key` was passed over since nobody answered.
    pub(super) fn is_given_up(&self, key: &ChainKey) -> bool {
        self.given_up.contains(key)
    }

    /// The skip `seq` lies in, with its last place.
    pub(super) fn at(&self, key: &ChainKey, seq: u64) -> Option<(u64, &Skip)> {
        let (to, s) = self.skips.get(key)?.range(seq..).next()?;
        (s.from <= seq).then_some((*to, s))
    }

    /// The skip whose last entry is `id` at `seq`.
    pub(super) fn ending(&self, key: &ChainKey, seq: u64, id: &EntryRef) -> Option<&Skip> {
        self.skips.get(key)?.get(&seq).filter(|s| s.id == *id)
    }

    /// The path of `key` ends at `seq` now.
    pub(super) fn cut(&mut self, key: &ChainKey, seq: u64) {
        if let Some(all) = self.skips.get_mut(key) {
            self.back += u64::from(!all.split_off(&(seq + 1)).is_empty());
        }
    }

    /// `seq` is linked, with the chain's highest stamp through it: a skip right before it lies below that.
    pub(super) fn close(&mut self, key: &ChainKey, seq: u64, through: Frame) {
        if let Some(all) = self.skips.get_mut(key)
            && let Some(s) = all.get_mut(&seq.saturating_sub(1))
        {
            s.until = Some(through);
        }
    }

    /// What is passed over of `key`: the first and last place of each run, in order.
    pub(super) fn runs(&self, key: &ChainKey) -> impl Iterator<Item = (u64, u64)> + '_ {
        self.skips.get(key).into_iter().flatten().map(|(to, s)| (s.from, *to))
    }

    /// How many places of `chain` past `after` up to `through` are passed over.
    pub(super) fn count(&self, chain: &ChainId, after: u64, through: u64) -> u64 {
        let all = self.skips.iter().filter(|(k, _)| k.chain == *chain);
        all.map(|(_, all)| {
            let in_reach = all.range(after + 1..).take_while(|(_, s)| s.from <= through);
            in_reach.map(|(to, s)| (*to).min(through) - s.from.max(after + 1) + 1).sum::<u64>()
        })
        .sum()
    }

    /// Whether an entry of `key` from `from` to `to` came and isn't here any more.
    fn lost_in(&self, key: &ChainKey, from: u64, to: u64) -> bool {
        self.lost.get(key).is_some_and(|l| l.count(from, to) > 0)
    }

    pub(super) fn is_back(&mut self, key: &ChainKey, seq: u64) {
        if let Some(l) = self.lost.get_mut(key) {
            l.remove(seq);
            if l.is_empty() {
                self.lost.remove(key);
                self.asked.remove(key);
            }
        }
    }

    /// Everything is linked anew from another base: the skips so far.
    pub(super) fn begin_anew(&mut self) -> BTreeMap<ChainKey, BTreeMap<u64, Skip>> {
        self.back += 1;
        std::mem::take(&mut self.skips)
    }

    /// A chain that stays linked through `floor` keeps its skips below it.
    pub(super) fn keep_below(&mut self, key: ChainKey, was: &BTreeMap<u64, Skip>, floor: u64) {
        self.skips.insert(key, was.range(..floor).map(|(to, s)| (*to, s.clone())).collect());
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.skips.values().map(BTreeMap::len).sum()
    }
}

impl SeqRanges {
    /// Adds all from `from` to `to`.
    pub(super) fn insert_all(&mut self, from: u64, to: u64) {
        let (mut a, mut b) = (from, to);
        // Joined with all it overlaps or touches.
        while let Some((x, y)) = self.0.range(..=b.saturating_add(1)).next_back().map(|(x, y)| (*x, *y)) {
            if y.saturating_add(1) < a {
                break;
            }
            self.0.remove(&x);
            (a, b) = (a.min(x), b.max(y));
        }
        self.0.insert(a, b);
    }
}

impl Node {
    pub(super) fn by_parts(&self) -> bool {
        self.cfg.parts_only && self.stating.is_some()
    }

    /// (@provenance-eng, @engine-architect) Whether an entry from below the base is missing there. Where members send each other only what concerns
    /// them, whoever gave the base may never have been sent one that names where it acts: they weren't there. It is in that place, which whoever comes
    /// there gets from somebody who has it. And nobody could give the whole world from before the base anyway.
    pub(super) fn is_for_all(&self, e: &SignedEntry) -> bool {
        !self.by_parts() || e.entry.places.is_empty()
    }

    /// Whether linking goes past what isn't here of `key`. Of what this game signed itself nothing is ever missing.
    pub(super) fn goes_over(&self, key: &ChainKey) -> bool {
        self.by_parts() && (key.author != self.me || !self.own_signed().any(|(k, _, _)| k == *key))
    }

    /// Whether the entry at `seq` is or was here: linked and not only passed over, or held until what it follows is here.
    pub(crate) fn has_at(&self, key: &ChainKey, seq: u64) -> bool {
        self.linked_seq(key) >= seq && self.gaps.at(key, seq).is_none()
            || self.by_seq.get(key).is_some_and(|m| m.contains_key(&seq))
    }

    /// Whether `seq` lies where everything has left memory. An entry that comes there is a copy or a fork, unless its place
    /// was passed over.
    pub(super) fn below_floor(&self, key: &ChainKey, seq: u64) -> bool {
        seq <= self.log.floor(key) && self.gaps.at(key, seq).is_none()
    }

    /// The first entry past a base's `head` at `seq` that is or was here, by its place, and what it names as the one before
    /// it. What was passed over between them counts as linked; where the head itself was, the base's word is taken for it.
    /// `None` if the head is another than the one known.
    pub(super) fn after_head(
        &self,
        key: &ChainKey,
        seq: u64,
        head: Option<EntryRef>,
    ) -> Option<(u64, Option<EntryRef>)> {
        if let Some((to, s)) = self.gaps.at(key, seq) {
            return (seq < to || head == Some(s.id)).then_some((to + 1, Some(s.id)));
        }
        match self.gaps.at(key, seq + 1) {
            Some((to, s)) => (head == Some(s.prev)).then_some((to + 1, Some(s.id))),
            None => Some((seq + 1, head)),
        }
    }

    /// Whether nobody is there any more to give what is missing of `author`'s. An earlier game of this player's own is gone
    /// too.
    pub(super) fn nobody_answers(&self, author: &MemberKey) -> bool {
        *author == self.me || !self.knows_of(author) || self.is_away(author)
    }

    /// Whether what comes after the part of `key` linked so far has numbers, so that what is missing there shows by them.
    /// Their author numbers all it stamped since this game came in. What it did before that a newcomer has by its base, or
    /// asks for by place: one entry from after that shows where this ends.
    fn is_numbered(&self, key: &ChainKey) -> bool {
        self.linked_head(key).is_some() && self.numbered_from_here(key)
    }

    fn numbered_from_here(&self, key: &ChainKey) -> bool {
        let mine = self.own_back();
        mine == Frame(0)
            || self.gaps.given_up.contains(key)
            || self.pred_high.get(key).is_some_and(|high| *high >= mine)
    }

    /// Goes past the gap after `head`, up to the next entry held: the chain's new head. `None` if there is none, or the gap
    /// is a real one.
    pub(super) fn pass_over(&mut self, key: &ChainKey, head: (u64, EntryRef)) -> Option<(u64, EntryRef)> {
        if !self.goes_over(key) || !self.numbered_from_here(key) {
            return None;
        }
        let (to, id) = {
            let (next, es) = self.log.after_by_seq(key, head.0).next()?;
            // Of a fork's branches the first, as everywhere.
            (next.checked_sub(1).filter(|to| *to > head.0)?, es.first()?.entry.prev?)
        };
        if self.gaps.lost_in(key, head.0 + 1, to) {
            return None;
        }
        self.skip(*key, head, to, id);
        Some((to, id))
    }

    /// Whether something of `key` between these places came and isn't here any more.
    pub(super) fn has_lost(&self, key: &ChainKey, from: u64, to: u64) -> bool {
        self.gaps.lost_in(key, from, to)
    }

    pub(super) fn skip(&mut self, key: ChainKey, head: (u64, EntryRef), to: u64, id: EntryRef) {
        let high = self.pred_high.get(&key).copied();
        let all = self.gaps.skips.entry(key).or_default();
        let slots = self.path_high.entry(key).or_default();
        // One that ends at the head goes on.
        let new = match all.get(&head.0).filter(|s| s.id == head.1).cloned() {
            Some(before) => {
                all.remove(&head.0);
                slots.remove(&head.0);
                Skip { id, until: None, ..before }
            }
            None => Skip { from: head.0 + 1, id, prev: head.1, high, until: None },
        };
        all.insert(to, new);
        slots.insert(to, (id, high.unwrap_or(Frame(0))));
    }

    /// Takes `key` on to `seq`, where its author says it ends, if nothing before that is still to come.
    fn trail(&mut self, key: ChainKey, seq: u64, id: EntryRef) {
        let Some(head) = self.linked_head(&key).map(|id| (self.linked_seq(&key), id)) else { return };
        let held = self.log.after_by_seq(&key, head.0).next().is_some_and(|(s, _)| s <= seq);
        if head.0 >= seq
            || held
            || !self.numbered_from_here(&key)
            || self.relink_more.contains(&key)
            || self.gaps.lost_in(&key, head.0 + 1, seq)
        {
            return;
        }
        self.skip(key, head, seq, id);
        self.pred_head.insert(key, (seq, id));
    }

    /// (@engine-architect) `id`, just stored, comes after all that is linked of `key`: the last that its author ever did, or no later number of theirs is known here yet. If it is from after the
    /// end of their part and all here has settled without it, its place counts as passed over like any before it, and [`Self::fill`] keeps it. Linked as the next one, it would set
    /// back what had settled. Whether it was.
    pub(super) fn pass_over_the_last(&mut self, key: &ChainKey, id: EntryRef) -> bool {
        let Some(e) = self.log.get(key, &id) else { return false };
        let (seq, stamp, prev) = (e.entry.seq, e.entry.stamp, e.entry.prev);
        if self.awaiting
            || self.relinking.is_some()
            || self.relink_more.contains(key)
            || self.is_for_all(e)
            || !self.goes_over(key)
            || self.parts_settled().is_none_or(|s| stamp >= s)
            || !self.has_settled_for_good(&key.author, stamp)
            || !self.is_past_the_end(&key.author, stamp)
            || self.holding.holds_back(key, seq, stamp)
        {
            return false;
        }
        let Some(head) = self.linked_head(key).map(|h| (self.linked_seq(key), h)) else { return false };
        // Alone, and the first one that is here after the head.
        let next = self.log.after_by_seq(key, head.0).next();
        if seq <= head.0 || next.is_none_or(|(s, es)| s != seq || es.len() > 1) {
            return false;
        }
        let follows = match seq == head.0 + 1 {
            true => prev == Some(head.1),
            false => self.numbered_from_here(key) && !self.gaps.lost_in(key, head.0 + 1, seq - 1),
        };
        if follows {
            self.skip(*key, head, seq, id);
            self.pred_head.insert(*key, (seq, id));
        }
        follows
    }

    /// Takes in entry `id`, just stored, where its place was passed over. `false` if it wasn't.
    ///
    /// The skip ends before it and begins again after it. It takes effect at its stamp, which goes back there. A stamp
    /// below what comes before it in the chain, or above what comes after, makes it void: along a chain served stamps never
    /// go down.
    ///
    /// **What has settled stays** (case 27; @engine-architect, @chunks-reviewer). One stamped below the last settled frame is kept, to be handed on, and nothing else: its place stays
    /// passed over. Everything that was for this member was here when that frame settled, by its author's own numbers, and all had stated the same. It comes all the same, whenever two
    /// ask each other what was done where both were ([`pe_seams::acting::AskActs`]). Taken in, it set back what had settled, and this member's world was stepped again from the oldest
    /// state it had, which was a later one: that gap never closed, and nothing was stated any more. Not of somebody this member was apart from ([`super::holding`]), nor of somebody silent of whom nobody
    /// knows yet how far their part goes ([`Node::has_settled_for_good`]).
    ///
    /// Once what had settled has to settle again, what is kept from there on goes in after all ([`Self::fill_again`]). But not from before the oldest state there still is: no frame there is
    /// stepped again, so it would only count as lost, and this member would go over to the others' world with nothing wrong in its own (case 29). All had stated the same without it; if they don't any more,
    /// it goes in later ([`Self::let_the_old_in`]).
    pub(super) fn fill(&mut self, key: ChainKey, id: EntryRef, from: PeerId) -> bool {
        let Some(e) = self.log.get(&key, &id).cloned() else { return false };
        let seq = e.entry.seq;
        let Some((to, skip)) = self.gaps.at(&key, seq).map(|(to, s)| (to, s.clone())) else { return false };
        let Some(prev) = e.entry.prev else { return true };
        if (seq == to && id != skip.id) || (seq == skip.from && prev != skip.prev) {
            // Of another branch than the path: held, as any of a fork's.
            return true;
        }
        let stamp = e.entry.stamp;
        let now = self.parts_settled().filter(|s| stamp < *s);
        let before = || self.had_settled.filter(|s| stamp < *s && self.log_keep.tail.is_some_and(|t| stamp < t));
        if let Some(settled) = now.or_else(before)
            && !self.is_for_all(&e)
            && !self.holding.holds_back(&key, seq, stamp)
            && self.has_settled_for_good(&key.author, stamp)
        {
            let k = self.kept_aside.entry((key.author, from)).or_insert(KeptAside {
                author: key.author,
                sent_by: from,
                acts: 0,
                stamped: [stamp; 2],
                settled,
                edits: Vec::new(),
            });
            if e.entry.class == Class::Edit && k.edits.len() < EDITS_TOLD {
                k.edits.push((seq, stamp, e.entry.places.iter().map(|b| b.place).collect()));
            }
            (k.acts, k.settled) = (k.acts + 1, settled);
            k.stamped = [k.stamped[0].min(stamp), k.stamped[1].max(stamp)];
            if now.is_none() {
                self.old_aside.push((stamp, key, id, from));
                self.old_aside_at = self.old_aside_at.or(self.present);
            }
            // What is older than all that is kept here is never stepped again.
            self.kept_at = self.kept_at.split_off(&self.kept_from);
            if stamp >= self.kept_from {
                self.kept_at.entry(stamp).or_default().push((key, id, from));
            }
            return true;
        }
        let early = skip.high.is_some_and(|h| stamp < h);
        let late = skip.until.is_some_and(|u| stamp > u);
        let void = early || late;
        let through = if void { skip.high } else { Some(stamp) };
        let floor = self.log.floor(&key);
        self.gaps.back += 1;
        let all = self.gaps.skips.entry(key).or_default();
        let slots = self.path_high.entry(key).or_default();
        let slot = |high: Option<Frame>| high.unwrap_or(Frame(0));
        all.remove(&to);
        if seq > skip.from {
            let until = if void { skip.until } else { Some(stamp) };
            all.insert(seq - 1, Skip { id: prev, until, ..skip.clone() });
            if seq - 1 > floor {
                slots.insert(seq - 1, (prev, slot(skip.high)));
            }
        }
        if seq < to {
            all.insert(to, Skip { from: seq + 1, prev: id, high: through, ..skip.clone() });
            if to > floor {
                slots.insert(to, (skip.id, slot(through)));
            }
        }
        // A void one's slot says a stamp above its own, by which every reader knows it.
        let own = if late { Frame(stamp.0.saturating_add(1)) } else { slot(through) };
        slots.insert(seq, (id, own));
        if void {
            self.void_back_stamped(key, id, &e);
        } else {
            let high = self.pred_high.get(&key).map_or(stamp, |h| stamp.max(*h));
            self.pred_high.insert(key, high);
            if let Some(f) = self.put_in_effect(key, id, e) {
                self.rebuild(f);
            }
            self.holding.changes_at(stamp);
        }
        // Another branch may have been here already.
        if self.log.next_at(&key, seq, Some(prev)).len() > 1 {
            self.refork(key, Some(prev), seq);
            self.repredict(key);
        }
        true
    }

    /// What had settled was set back. What was kept since then because it had settled goes in now: nobody sends it once more, since it is here, and those who have it in state
    /// something else.
    pub(super) fn fill_again(&mut self) {
        let from = self.parts_settled().unwrap_or_default();
        for (key, id, by) in self.kept_at.split_off(&from).into_values().flatten() {
            self.fill(key, id, by);
        }
    }

    /// (@engine-architect) All had stated the same without what is older than every state here. But somebody else may still have a state from before it, and have it in by now: then the two never
    /// count the same actions again, and nothing settles for good. So if what had settled hasn't settled again after a quarter of a minute, and it is the actions in which this member and somebody else
    /// differ, it goes in after all, counts as lost, and this member goes over to the others' world. Settling may take that long for quite other reasons too: then it goes on waiting
    /// (@chunks-reviewer).
    pub(super) fn let_the_old_in(&mut self) {
        const WITHIN_S: f64 = 15.0;
        let Some(since) = self.old_aside_at else { return };
        let settled_again = self.parts_settled() >= self.had_settled;
        if !settled_again {
            let due = self.present.filter(|p| p.0 >= since.0 + self.frames(WITHIN_S));
            // What was stated within the last second may only be on its way.
            let before = due.map(|p| Frame(p.0.saturating_sub(self.frames(1.0))));
            let unlike = before.zip(self.stating.as_ref()).map(|(f, s)| s.statements.unlike(f)).unwrap_or_default();
            if !unlike.iter().any(|u| u.acts) {
                return;
            }
        }
        self.old_aside_at = None;
        let old = std::mem::take(&mut self.old_aside);
        if !settled_again {
            self.had_settled = None;
            old.into_iter().for_each(|(_, key, id, from)| _ = self.fill(key, id, from));
        }
    }

    /// This member has another world, with all in it up to `at`: what settled after that did so in the old one, and what stays aside from before that is none of this one's business
    /// (@chunks-reviewer). Nor when what had settled is set back: that goes to the last frame that is stated before `at`, up to two seconds too far. What was done elsewhere in between then went in, the world
    /// lacked it, and the player gave up their part for that right after a return (case 4, 709, 718 and 721).
    pub(super) fn is_another_world_from(&mut self, at: Frame) {
        self.had_settled = self.had_settled.map(|f| f.min(at));
        self.old_aside.retain(|(stamp, ..)| *stamp >= at);
        self.kept_at = self.kept_at.split_off(&at);
        if self.old_aside.is_empty() {
            self.old_aside_at = None;
        }
    }

    /// Whether `id`, just stored at `seq`, shows by itself that its author signed two entries for one place: beside a skip
    /// the entry before both isn't here, by which a fork is known otherwise. Told once, and the two that prove it go to the
    /// others.
    pub(super) fn signed_twice(&mut self, key: ChainKey, seq: u64, id: EntryRef) {
        let here = self.log.ids_at(&key, seq).len();
        let other = match self.gaps.at(&key, seq) {
            // The one after the skip names another here.
            Some((to, s)) if to == seq && s.id != id && here == 1 => {
                let named = s.id;
                let after = self.log.next_at(&key, seq + 1, Some(named)).first().map(|e| (*e).clone());
                self.want([named]);
                after
            }
            Some(_) => return,
            None => {
                let on_path = self.path_high.get(&key).and_then(|m| m.get(&seq)).map(|(x, _)| *x);
                let on_path = on_path.filter(|x| *x != id && here == 2).and_then(|x| self.log.get(&key, &x));
                let (Some(x), Some(e)) = (on_path, self.log.get(&key, &id)) else { return };
                let beside = |p: EntryRef| self.gaps.ending(&key, seq - 1, &p).is_some();
                if x.entry.prev == e.entry.prev || !x.entry.prev.is_some_and(beside) {
                    return;
                }
                Some(x.clone())
            }
        };
        self.events.push(AgreeEvent::Equivocation { author: key.author, chain: key.chain, seq });
        let both: Vec<SignedEntry> = self.log.get(&key, &id).cloned().into_iter().chain(other).collect();
        if both.len() == 2 {
            self.send_all(Lane::Action, &Wire::Entries(both), &[]);
        }
    }

    /// The entry at `seq` came and found no room: it isn't merely passed over.
    pub(super) fn note_lost(&mut self, key: ChainKey, seq: u64) {
        if self.goes_over(&key) && !self.has_at(&key, seq) {
            self.gaps.lost.entry(key).or_default().insert(seq);
        }
    }

    /// `key` links again from place `at`, and what it was linked through up to `floor` has left memory: whatever of it
    /// wasn't passed over (`was`) is missing now, and its number was taken long ago.
    pub(super) fn lost_below(&mut self, key: ChainKey, at: u64, floor: u64, was: Option<&BTreeMap<u64, Skip>>) {
        if floor <= at || !self.goes_over(&key) {
            return;
        }
        let held = self.by_seq.get(&key).into_iter().flat_map(|m| m.range(at + 1..=floor)).map(|(s, _)| (*s, *s));
        let over = was.into_iter().flat_map(|w| w.range(at + 1..)).map(|(to, s)| (s.from, *to));
        let mut known: Vec<(u64, u64)> = held.chain(over).take_while(|(a, _)| *a <= floor).collect();
        known.sort_unstable();
        let lost = self.gaps.lost.entry(key).or_default();
        let mut next = at + 1;
        for (a, b) in known {
            if a > next {
                lost.insert_all(next, a - 1);
            }
            next = next.max(b + 1);
        }
        if next <= floor {
            lost.insert_all(next, floor);
        }
        if lost.is_empty() {
            self.gaps.lost.remove(&key);
        }
    }

    /// Whether anything of `author`'s came and isn't taken in yet.
    pub(crate) fn waits_here(&self, author: &MemberKey) -> bool {
        self.deferred.get(author).is_some_and(|q| !q.entries.is_empty())
            || self.ingest_chains.keys().any(|k| k.author == *author)
            || self.unchecked_chains.keys().any(|(_, k)| k.author == *author)
            || self.gaps.lost.keys().any(|k| k.author == *author)
    }

    /// From which frame on something of `author`'s that came and isn't taken in yet may be, as far as its numbers don't say it: a number counts once its entry is taken in,
    /// so what has one never needs to be looked at here. Somebody whose entries come as fast as they are taken in always has some waiting, and once that alone held everything up, nothing
    /// of theirs counted as here any more, however much was.
    fn waits_from(&self, author: &MemberKey) -> Option<Frame> {
        let opened = self.opened_at(author);
        let mut chains: BTreeSet<ChainId> =
            self.ingest_chains.keys().filter(|k| k.author == *author).map(|k| k.chain).collect();
        chains.extend(self.unchecked_chains.keys().filter(|(_, k)| k.author == *author).map(|(_, k)| k.chain));
        if let Some(q) = self.deferred.get(author) {
            // From chain to chain: thousands can wait of one.
            let mut at = q.entries.keys().next();
            while let Some((chain, ..)) = at {
                chains.insert(*chain);
                let end = (*chain, u64::MAX, EntryRef(pe_seams::Hash([0xff; 32])));
                at = q.entries.range((Bound::Excluded(end), Bound::Unbounded)).next().map(|(k, _)| k);
            }
        }
        // From before they numbered anything for this game: it comes after what is linked.
        let unnumbered = chains.into_iter().map(|chain| ChainKey { author: *author, chain });
        let unnumbered = unnumbered
            .filter(|k| !self.numbered_from_here(k))
            .map(|k| self.pred_high.get(&k).copied().unwrap_or(opened));
        // What was here once, or found no room. The number of the first kind counts.
        let lost = self.gaps.lost.iter().filter(|(k, _)| k.author == *author).filter_map(|(k, l)| {
            let first = *l.0.first_key_value()?.0;
            Some(match self.gaps.at(k, first) {
                Some((_, s)) => s.high.unwrap_or(opened),
                None => self.pred_high.get(k).copied().unwrap_or(opened),
            })
        });
        unnumbered.chain(lost).min()
    }

    /// [`Node::whole_from`], if it is about the game of `author`'s that is a member here.
    fn whole_now(&self, author: &MemberKey) -> Option<Frame> {
        let (back, _) = self.announced_sigs.get(author)?;
        let of_now = self.announced_opened.get(author) == Some(&self.opened_at(author))
            && self.counted_since(author) == Some(*back);
        self.whole_from(author).filter(|_| of_now)
    }

    /// Every tick, once what came is taken in: how far each author's work is whole here. Their chains go on to where they
    /// were said to end then, and a `Leave` that waited for the rest takes effect.
    pub(super) fn settle_gaps(&mut self) {
        if !self.by_parts() || self.awaiting {
            return;
        }
        let me = self.me;
        for m in self.announced.keys().chain(&self.cfg.members).copied().collect::<BTreeSet<_>>() {
            if m == me || !self.knows_of(&m) {
                continue;
            }
            match self.whole_now(&m) {
                Some(w) => {
                    let w = self.waits_from(&m).map_or(w, |f| w.min(f));
                    let whole = self.gaps.whole.entry(m).or_insert(w);
                    *whole = w.max(*whole);
                }
                None => {
                    self.gaps.whole.remove(&m);
                    self.gaps.ended.remove(&m);
                }
            }
        }
        let (mut ends, mut ended) = (Vec::new(), Vec::new());
        for (m, (next, chains, _)) in &self.announced {
            if self.gaps.whole.get(m).is_some_and(|w| w >= next) {
                ended.push((*m, *next));
                let keyed = chains.iter().map(|c| (ChainKey { author: *m, chain: c.chain }, c.seq, c.entry));
                ends.extend(keyed.filter(|(k, seq, _)| self.linked_seq(k) < *seq));
            }
        }
        for (key, seq, id) in ends {
            self.trail(key, seq, id);
        }
        self.gaps.ended.extend(ended);
        let leaves: Vec<ChainKey> = self.leave_waits.keys().filter(|k| self.goes_over(k)).copied().collect();
        for key in leaves {
            self.leave_waits.remove(&key);
            self.repredict(key);
        }
    }

    /// Whether it is known how far the chains of all but `silent` go up to `at`. That all they did until then is here may be known before that: it comes in a message of its own.
    pub(super) fn knows_the_ends(&self, at: Frame, silent: &BTreeSet<MemberKey>) -> bool {
        let others = self.cfg.members.iter().filter(|m| **m != self.me && !silent.contains(*m));
        others.into_iter().all(|m| self.gaps.ended.get(m).is_some_and(|f| *f >= at))
    }

    /// Whether `leave`, the next of its chain, may take effect: all that its author sent this member before it is here. The
    /// chains it closed then go on to their ends, which it names. A leaver who is gone without having counted once more has
    /// nothing to add either. Nor has one who is back already: their new game counts anew, and no count of the one that ended comes any more. While that `Leave` waited, their new admission
    /// opened nothing here and what they announced was taken for another game's, so all this member did went on being counted for the game that ended, and nothing of it was ever complete for
    /// them.
    pub(super) fn may_leave(&mut self, leave: &SignedEntry) -> bool {
        let (author, at) = (leave.entry.author, leave.entry.stamp);
        let whole = self.gaps.whole.get(&author).copied();
        // At its very frame the count can be from before its last entries. Those have lower numbers than the `Leave`.
        let here = whole
            .is_some_and(|w| w > at || w == at && self.missing_from(&author).is_empty() && !self.waits_here(&author));
        let gone = self.nobody_answers(&author) || self.counted_since(&author).is_some_and(|back| back > at);
        if !here && !gone {
            return false;
        }
        let ends = pe_seams::leave_ends(leave).unwrap_or_default();
        for h in &ends {
            self.trail(ChainKey { author, chain: h.chain }, h.seq, h.entry);
        }
        ends.iter().all(|h| {
            let key = ChainKey { author, chain: h.chain };
            self.linked_seq(&key) >= h.seq || gone && self.linked_head(&key).is_none()
        })
    }

    /// Whether `e` is a `Leave` that can't take effect yet on a chain that may have gaps.
    pub(super) fn leave_must_wait(&mut self, key: &ChainKey, e: &SignedEntry) -> bool {
        is_leave(e) && self.goes_over(key) && !self.may_leave(e)
    }

    /// Up to which frame every entry of `m` that concerns this member is here, where `m` sends it only those; `None` where
    /// a chain says it ([`Node::member_horizon_but`]). By its last count, and no higher than the end of a chain of its that
    /// waits for something: what the numbers know has come, and maybe isn't linked. The chains of `but` are left out.
    pub(super) fn horizon_by_numbers(&self, m: &MemberKey, but: &BTreeSet<ChainId>) -> Option<Frame> {
        let opened = self.opened_at(m);
        // One that broke its promise is counted by its entries alone.
        if !self.by_parts() || self.broken_promises.get(m).is_some_and(|b| b.0 == opened) {
            return None;
        }
        let ends = self.announced.get(m).filter(|_| self.announced_opened.get(m) == Some(&opened));
        let ends: BTreeMap<ChainId, u64> =
            ends.into_iter().flat_map(|(_, chains, _)| chains).map(|c| (c.chain, c.seq)).collect();
        let held = self.log.keys().into_iter().filter(|k| k.author == *m).map(|k| k.chain);
        let chains: BTreeSet<ChainId> = held.chain(ends.keys().copied()).collect();
        if !chains.is_empty() && chains.is_subset(but) {
            return Some(Frame(u64::MAX));
        }
        let (Some(whole), Some(_)) = (self.gaps.whole.get(m), self.present) else { return Some(opened) };
        let mut low = (*whole).min(self.stamp_cap());
        for chain in chains.difference(but) {
            let key = ChainKey { author: *m, chain: *chain };
            let high = self.pred_high.get(&key).copied();
            let end = ends.get(chain).copied();
            // A chain of an earlier game's.
            if end.is_none() && high.is_none_or(|h| h < opened) {
                continue;
            }
            if self.waits_for_more(&key, end.unwrap_or(0)) {
                low = low.min(high.unwrap_or(opened));
            }
        }
        Some(low.max(opened))
    }

    /// Whether linking `key` waits for something that is known to be missing or not to be done yet; `end`: where its author
    /// says it ends.
    fn waits_for_more(&self, key: &ChainKey, end: u64) -> bool {
        let linked = self.linked_seq(key);
        self.relink_more.contains(key)
            || self.leave_waits.contains_key(key)
            || linked < u64::MAX && self.gaps.lost_in(key, linked + 1, u64::MAX)
            || !self.is_numbered(key) && (linked < end || self.log.after_by_seq(key, linked).next().is_some())
    }

    /// Nobody has what is missing of `key`: it is passed over as any gap is.
    pub(super) fn give_up_gaps(&mut self, key: ChainKey) {
        self.gaps.given_up.insert(key);
        self.gaps.lost.remove(&key);
        self.gaps.asked.remove(&key);
        self.repredict(key);
    }

    /// Whether `key`'s real gap, asked for `tries` times, is given up.
    pub(super) fn gives_up(&self, key: &ChainKey, tries: u32) -> bool {
        // What an earlier game of this player's own did where nobody else was, nobody ever had. Until that is passed over the world lacks the end of that
        // game, and the player is without a body. If somebody has it after all it goes in as anything late.
        // Of a game that ended with its player back already there is nobody to answer either: they are there, and it's not theirs any more. What they did last and nobody else was sent, nobody has. The others are
        // asked first, as ever. Of a chain that only the start names, no stamp is known, but it is from before the start.
        let ended = || {
            let since = self.counted_since(&key.author);
            let named = || self.base.filter(|_| self.linked_seq(key) > 0);
            since.zip(self.pred_high.get(key).copied().or_else(named)).is_some_and(|(back, high)| high < back)
        };
        if !self.goes_over(key) || tries < OWN_GIVE_UP {
            return false;
        }
        key.author == self.me || ended() || tries >= RANGE_GIVE_UP && self.nobody_answers(&key.author)
    }

    /// Whether the numbers say what is missing of `key`, so nothing of it is asked for by place but what got lost here.
    pub(super) fn asks_by_number(&self, key: &ChainKey) -> bool {
        self.goes_over(key) && self.is_numbered(key)
    }

    /// Asks for what came and found no room, as much as there is room for now.
    pub(super) fn ask_lost(&mut self) {
        let now = self.now.0;
        // Nothing lost: it takes in again whatever comes.
        let free: Vec<ChainKey> = self
            .shed_from
            .keys()
            .filter(|k| !self.gaps.lost.contains_key(k) && self.asks_by_number(k))
            .copied()
            .collect();
        for key in free {
            self.shed_from.remove(&key);
        }
        for key in self.gaps.lost.keys().copied().collect::<Vec<_>>() {
            if !self.kept.contains(&key.author) {
                self.gaps.lost.remove(&key);
                self.gaps.asked.remove(&key);
                continue;
            }
            let waiting = self.deferred.get(&key.author).map_or(0, |q| q.entries.len());
            let allowance = self.defer_allowance(key.author, Frame(0));
            if waiting * 2 >= allowance {
                continue;
            }
            let mut room = MAX_FETCH.min(allowance - waiting) as u64;
            let mut ranges: Vec<(u64, u32)> = Vec::new();
            for (from, to) in &self.gaps.lost[&key].0 {
                if room == 0 || ranges.len() >= MAX_HOLES {
                    break;
                }
                let holes = self.holes_between(&key, *from, *to, room);
                room -= holes.iter().map(|(_, n)| u64::from(*n)).sum::<u64>();
                ranges.extend(holes);
            }
            // All of it waits here, or linking asks for it (`ask_ranges`).
            let Some(&(first, _)) = ranges.first() else { continue };
            if first > self.linked_seq(&key) && !self.asks_by_number(&key) {
                continue;
            }
            let tries = match self.gaps.asked.get(&key) {
                Some(&(f, at, t)) if f == first => {
                    if now.saturating_sub(at) < self.ask_again_ns(&key, t) {
                        continue;
                    }
                    t + 1
                }
                _ => 0,
            };
            if self.gives_up(&key, tries) {
                self.give_up_gaps(key);
                continue;
            }
            self.gaps.asked.insert(key, (first, now, tries));
            self.shed_from.remove(&key);
            let mut targets = self.ask_targets(key, first, tries, false);
            targets.retain(|t| self.unchecked_room(t));
            for (from_seq, count) in ranges {
                let w = Wire::FetchRange { author: key.author, chain: key.chain, from_seq, count };
                let bytes = Bytes::from(codec::encode(&w));
                let one = |to: &MemberKey| Outgoing { to: *to, lane: Lane::Protocol, bytes: bytes.clone() };
                self.out.extend(targets.iter().map(one));
            }
        }
    }

    /// ([`pe_seams::Stating::late_actions`]) Costs a look at each member while nobody is late.
    pub(super) fn late_actions(&self, back: u64) -> Vec<pe_seams::statement::LateActions> {
        /// As many ranges and chains as one line names.
        const SAID: usize = 6;
        // Before the start is here, nothing of anybody's counts yet: that is no news.
        let Some(present) = self.present.filter(|_| !self.awaiting) else { return Vec::new() };
        let silent = self.silent_now();
        let mut out = Vec::new();
        for who in self.cfg.members.iter().filter(|m| **m != self.me && !silent.contains(*m)) {
            let upto = self.member_horizon(who);
            if upto.0.saturating_add(back) >= present.0 {
                continue;
            }
            let short = |c: &ChainId| c.0.0[..4].iter().map(|b| format!("{b:02x}")).collect::<String>();
            let some = |v: Vec<String>| match v.len() {
                n if n > SAID => format!("{} and {} more", v[..SAID].join(", "), n - SAID),
                _ => v.join(", "),
            };
            let numbers = self.missing_from(who).iter().map(|r| format!("{}..{}", r.start(), r.end())).collect();
            let lost = self.gaps.lost.iter().filter(|(k, _)| k.author == *who);
            let lost = lost.map(|(k, l)| {
                format!(
                    "{} {}",
                    short(&k.chain),
                    l.0.iter().take(SAID).map(|(a, b)| format!("{a}..{b}")).collect::<Vec<_>>().join(" ")
                )
            });
            let ends = self.announced.get(who).filter(|_| self.announced_opened.get(who) == Some(&self.opened_at(who)));
            let end = |c: &ChainId| ends.and_then(|(_, cs, _)| cs.iter().find(|e| e.chain == *c)).map(|e| e.seq);
            let held = self.log.keys().into_iter().filter(|k| k.author == *who).map(|k| k.chain);
            let chains: BTreeSet<ChainId> =
                held.chain(ends.iter().flat_map(|(_, cs, _)| cs).map(|c| c.chain)).collect();
            let chains = chains.into_iter().filter_map(|c| {
                let key = ChainKey { author: *who, chain: c };
                let (linked, end) = (self.linked_seq(&key), end(&c));
                let next = self.log.after_by_seq(&key, linked).next().map(|(s, _)| s);
                let leaves = self.leave_waits.contains_key(&key);
                let whole = end.is_none_or(|e| linked >= e) && next.is_none() && !leaves;
                (end.is_some() || !whole).then(|| {
                    let at = self.pred_high.get(&key).map(|f| f.0);
                    let said = format!(
                        "{} linked to {linked} at {at:?}, its end {end:?}, the next one here {next:?}, a leaving waits {leaves}",
                        short(&c)
                    );
                    (whole, said)
                })
            });
            // Those that lack something first: whoever was here often names old ones too, and not all are said.
            let mut chains: Vec<(bool, String)> = chains.collect();
            chains.sort_by_key(|(whole, _)| *whole);
            let unchecked = self.unchecked_chains.keys().filter(|(_, k)| k.author == *who).count();
            let in_line = self.ingest_chains.keys().filter(|k| k.author == *who).count();
            out.push(pe_seams::statement::LateActions {
                who: *who,
                upto,
                missing: format!("numbers [{}], places [{}]", some(numbers), some(lost.collect())),
                rest: format!(
                    "waiting: {} put off, chains in line {in_line}, unchecked {unchecked}; chains [{}]; they came in at {:?}, their count is of the game from {:?} and whole up to {:?}, their announcement of the one from {:?}",
                    self.deferred.get(who).map_or(0, |q| q.entries.len()),
                    some(chains.into_iter().map(|(_, said)| said).collect()),
                    self.opened_at(who).0,
                    self.counted_since(who).map(|f| f.0),
                    self.whole_from(who).map(|f| f.0),
                    self.announced_opened.get(who).map(|f| f.0),
                ),
            });
        }
        out
    }

    /// (Tests) The highest stamp linked of `key`, if any is known.
    #[cfg(test)]
    pub(crate) fn stamp_known(&self, key: &ChainKey) -> Option<Frame> {
        self.pred_high.get(key).copied()
    }

    /// (Tests) What there is to say of why not everything of `author`'s counts as here.
    #[cfg(test)]
    pub(crate) fn why_not_whole(&self, author: &MemberKey) -> String {
        let chains: Vec<String> = (self.log.keys().into_iter())
            .filter(|k| k.author == *author)
            .map(|k| {
                let end = self.announced.get(author).and_then(|(_, cs, _)| cs.iter().find(|c| c.chain == k.chain));
                format!(
                    "chain {:02x}: linked {}, highest {:?}, numbered {}, waits {}, end {:?}, lost {:?}, next held {:?}, leave {}, relink {}, floor {}",
                    k.chain.0.0[0], self.linked_seq(&k), self.pred_high.get(&k), self.is_numbered(&k),
                    self.waits_for_more(&k, end.map_or(0, |c| c.seq)), end.map(|c| c.seq), self.gaps.lost.get(&k).map(|l| l.0.clone()),
                    self.log.after_by_seq(&k, self.linked_seq(&k)).next().map(|(s, _)| s), self.leave_waits.contains_key(&k),
                    self.relink_more.contains(&k), self.log.floor(&k),
                )
            })
            .collect();
        format!(
            "back {:?}, opened {:?}, announced {:?} of {:?} opened {:?}, counts since {:?} whole {:?}, taken {:?}, missing {:?}, waits here {} ({:?} put off, {:?} in line, {:?} unchecked, lost {:?}), broken {:?}, away {}, relays {}; {}",
            self.own_back(),
            self.opened_at(author),
            self.announced.get(author).map(|a| a.0),
            self.announced_sigs.get(author).map(|a| a.0),
            self.announced_opened.get(author),
            self.counted_since(author),
            self.whole_from(author),
            self.gaps.whole.get(author),
            self.missing_from(author),
            self.waits_here(author),
            self.deferred.get(author).map(|q| q.entries.len()),
            self.ingest_chains.iter().filter(|(k, _)| k.author == *author).count(),
            self.unchecked_chains.keys().filter(|(_, k)| k.author == *author).count(),
            self.gaps
                .lost
                .iter()
                .filter(|(k, _)| k.author == *author)
                .map(|(k, l)| (k.chain.0.0[0], l.0.clone()))
                .collect::<Vec<_>>(),
            self.broken_promises.get(author),
            self.is_away(author),
            self.relays_for_test(),
            chains.join("; "),
        )
    }

    /// (Tests) The entry at `seq` comes and finds no room.
    #[cfg(test)]
    pub(crate) fn lose_for_test(&mut self, key: ChainKey, seq: u64) {
        self.note_lost(key, seq);
    }

    /// (Tests) How many runs of entries are passed over, and how many places are known to be lost.
    #[cfg(test)]
    pub(crate) fn passed_over(&self) -> (usize, u64) {
        let lost = self.gaps.lost.values().flat_map(|l| &l.0).map(|(a, b)| b - a + 1).sum();
        (self.gaps.len(), lost)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Adding ranges in any order gives the same as adding every place by itself.
    #[test]
    fn ranges_added_whole_are_as_added_one_by_one() {
        let mut seed = 5u64;
        let mut random = |n: u64| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            (seed >> 33) % n
        };
        for _ in 0..300 {
            let (mut whole, mut single) = (SeqRanges::default(), SeqRanges::default());
            for _ in 0..random(8) {
                let from = 1 + random(40);
                let to = from + random(12);
                whole.insert_all(from, to);
                (from..=to).for_each(|s| single.insert(s));
            }
            assert_eq!(whole.0, single.0);
        }
    }
}
