//! What the log on disk (the spill) is kept for, and what goes when its drive is nearly full (M3 A8 1f; the design
//! with @engine-architect and @diverge-eng, agreement.md 5).
//!
//! - **Kept** from the lowest frame anything here may still read or be asked for ([`Node::release_log`]); every whole
//!   segment below it goes. In step that is the last `merge_window_s` and [`LOG_MARGIN_S`]. While a present member is
//!   silent, or doesn't get what it is sent, its whole absence stays, however long.
//! - **At [`FREE_FLOOR`] bytes free** on the log's drive one whole absence goes at a time, the oldest first: part of
//!   one is of no use, since a re-run needs every frame from its base and a returner every seq from where it stopped.
//!   The log is one run of frames, so the oldest is also the only one whose going frees anything. This member's own
//!   work that reached nobody starts no earlier than any absence (each starts at or below the first entry its member
//!   lacks), so it goes with the last of them, and the player is told [`OWN_NOTICE_S`] before.
//! - **With no reading of the free space** the log's byte cap applies, as before.

use pe_log::{CHECKPOINT_GAP, CHECKPOINT_SPAN, ChainKey};
use pe_seams::{Cut, CutRef, EntryRef, Frame, LogNote, MemberKey, SignedEntry};
use std::collections::BTreeMap;

use super::{JoinBase, Node};
use crate::spill::LogPlace;

/// (@engine-architect) How long after an image is chosen the entries above it may first be asked for, seconds: what
/// the log keeps past `merge_window_s`, for the pull and the import.
const LOG_MARGIN_S: f64 = 60.0;

/// The free bytes on the log's drive below which absences go.
pub const FREE_FLOOR: u64 = 5 << 30;

/// The free bytes below which this member's own work is warned of, if it would go next.
pub(crate) const FREE_WARN: u64 = 6 << 30;

/// The least time between that warning and the work going, seconds.
const OWN_NOTICE_S: u64 = 60;

/// The free bytes below which the floor waits for nothing, a running re-run and a caller's pin included: a full drive
/// would cost the whole log.
pub(crate) const FREE_LAST: u64 = FREE_FLOOR / 2;

/// How far below the newest frame two members signed alike one may still lack an entry, seconds: a member signs up to
/// its present, so an entry stamped a little lower can come to one of them after both signed.
const SIGNED_MARGIN_S: u64 = 60;

/// The bytes kept for one absence that are first noted ([`LogNote::Growing`]); then at each doubling. (Little in this
/// crate's tests, whose sessions are minutes.)
pub(crate) const GROWN_FIRST: u64 = if cfg!(test) { 64 << 10 } else { 1 << 30 };

/// What [`Node::release_log`] keeps between its looks.
#[derive(Default)]
pub(super) struct LogKeep {
    /// The replica's tail as last reported (`keep_from`): it goes back when an import starts a new history.
    pub(super) tail: Option<Frame>,
    /// The lowest frame a re-run still reads, as last reported (`rerun_reads_from`), or this node's base from a re-base
    /// until then.
    pub(super) rerun: Option<Frame>,
    /// A frame the caller keeps the log from ([`Node::pin_log`]).
    pin: Option<Frame>,
    /// This member's present at the last look.
    looked: Option<Frame>,
    /// The absences kept at the last look, from where.
    kept: BTreeMap<MemberKey, Frame>,
    /// The first frame of this member's own work that nobody else has, if the log held it at the last look.
    own: Option<Frame>,
    /// The members whose absence went, each with this member's present then: it stays gone, the rest of it included,
    /// until the member lacks nothing from before.
    gone: BTreeMap<MemberKey, Frame>,
    /// Per absence, the bytes kept for it at which it is noted next.
    grown: BTreeMap<MemberKey, u64>,
    /// When (this member's present) the player was warned that its own work goes next.
    warned: Option<Frame>,
    pub(super) notes: Vec<LogNote>,
    /// (M3 A8, own-log) Per chain, the frame the log holds all of it from, where a re-base left a hole below
    /// ([`Node::note_holes`]).
    whole_from: BTreeMap<ChainKey, Frame>,
    /// Per chain that this node followed on a fork's other branch until a re-base ([`Node::leave_branches`]): what the log
    /// has of it below this place isn't on its path, or is there again further up.
    left: BTreeMap<ChainKey, LogPlace>,
    /// Per other member, the frame it held everything through ([`Node::has_through`]) as this node last re-based.
    through: BTreeMap<MemberKey, Frame>,
}

/// (M3 A8, own-log) A chain a re-base leaves linked through what is on disk ([`Node::links_on_disk`]).
pub(super) struct DiskLink {
    /// Its last pruned entry: it links on from there.
    pub(super) floor: (u64, EntryRef),
    /// Its first entry above the base's head, pruned, and that one's stamp.
    pub(super) first: Option<(u64, Frame)>,
}

/// (M3 A8, 1c-4) How a chain held here goes through a base's head on it ([`Node::past_head`]).
pub(super) enum PastHead {
    /// The head is on this node's linked path, so nothing of that path changes.
    On {
        /// The stamp of its first served entry past the head, if that lies below the base: the base's world lacks it.
        lacked: Option<Frame>,
        /// The seq and stamp of its first entry past the head, if that has left memory.
        read: Option<(u64, Frame)>,
    },
    /// This node links it only below the head: it links on from there.
    Short,
}

/// (M3 A8, 1c-4) Why a base can't leave a chain as it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Moved {
    /// The base's head is on another branch.
    Fork,
    /// The chain has a hole past the head, or the head has left memory and the log on disk doesn't show it on the path.
    Unread,
    /// Linked short of the head, yet with entries stamped at or above the base.
    Stamps,
}

impl Node {
    /// Let the log on disk go below what is still needed, and at the free-space floor the oldest absence with it.
    /// Looked at once a second, and only when a segment lies wholly below the window.
    pub(super) fn release_log(&mut self, present: Frame) {
        let second = u64::from(self.rate_hz.max(1));
        if self.awaiting || self.log_keep.looked.is_some_and(|l| present.0 >= l.0 && present.0 - l.0 < second) {
            return;
        }
        self.log_keep.looked = Some(present);
        if self.spill.as_ref().is_some_and(|s| s.borrow().broken()) {
            // Everything went with it, for a reason of its own (`spill_misses`): nothing here to tell.
            self.log_keep.kept.clear();
            self.log_keep.own = None;
            return;
        }
        // With no reading of the free space the byte cap may have taken some of it since the last look.
        self.note_gone(present);
        let window = self.log_window(present);
        if self.log_oldest().is_none_or(|h| h >= window) {
            // Nothing is kept past the window: the next absence is told of from the start.
            self.log_keep.grown.clear();
            self.log_keep.kept.clear();
            (self.log_keep.own, self.log_keep.warned) = (None, None);
            return;
        }
        let absences = self.absences(window);
        self.log_keep.own = self.own_work_from().filter(|f| self.log_covers(*f));
        self.log_keep.kept.clone_from(&absences);
        let need = self.log_holds().chain(absences.values().copied()).fold(window, Frame::min);
        if let Some(spill) = &self.spill {
            spill.borrow_mut().release(need);
        }
        self.note_growth(&absences, window);
        self.make_room(&absences, window, present);
    }

    /// (M3 A8, own-log; @engine-architect) At a re-base to `base`, below what this node holds in memory: the chains that
    /// stay linked as they are, since the log on disk holds all of them from there on. Nothing of them is read back or
    /// asked for again, and a re-run reads them from the log. Each has to go through the base's head: its first entry
    /// above that head, read here, names it as its predecessor. A chain that can't be shown to relinks from the base's
    /// head.
    pub(super) fn links_on_disk(&self, base: &Cut) -> BTreeMap<ChainKey, DiskLink> {
        let mut out = BTreeMap::new();
        let from = base.at.frame;
        if self.awaiting || from > self.kept_from || !self.log_covers(from) {
            return out;
        }
        let mut read = BTreeMap::new();
        for key in self.log.keys() {
            let floor = self.log.floor(&key);
            let Some(id) = self.log.floor_id(&key).filter(|_| self.linked_seq(&key) >= floor) else { continue };
            let head = base.heads.iter().find(|h| h.chain == key.chain && h.author == key.author);
            let (seq, entry) = (head.map_or(0, |h| h.seq), head.map(|h| h.entry));
            let first = if seq == floor && entry == Some(id) {
                None
            } else if seq < floor && self.on_disk_from(&key) <= from {
                let Some(at) = self.first_past(&key, seq, entry, from, &mut read) else { continue };
                Some((seq + 1, at))
            } else {
                continue;
            };
            out.insert(key, DiskLink { floor: (floor, id), first });
        }
        out
    }

    /// The stamp of chain `key`'s pruned entry after `seq`, at or above `from`, if it names `head` as its predecessor.
    /// The log keeps a pruned entry's stamp after every silence over [`CHECKPOINT_GAP`], so with `seq` stamped below
    /// `from` the next is within that of `from`, or right at a kept stamp. `read`: the frames read so far, for the next
    /// chain. None if it isn't there, or two entries are at its seq (a fork's branches, from before a re-base).
    fn first_past(
        &self,
        key: &ChainKey,
        seq: u64,
        head: Option<EntryRef>,
        from: Frame,
        read: &mut BTreeMap<Frame, Vec<SignedEntry>>,
    ) -> Option<Frame> {
        let (next, _) = self.after_head(key, seq, head)?;
        let start = self.log.low_stamp(key, next)?.max(from);
        self.pruned_after(key, seq, head, (start, CHECKPOINT_GAP), read).filter(|at| *at >= from)
    }

    /// [`Node::first_past`] at any stamp: among the `frames.1` frames from `frames.0` on.
    fn pruned_after(
        &self,
        key: &ChainKey,
        seq: u64,
        head: Option<EntryRef>,
        frames: (Frame, u64),
        read: &mut BTreeMap<Frame, Vec<SignedEntry>>,
    ) -> Option<Frame> {
        let (next, head) = self.after_head(key, seq, head)?;
        let links = |e: &SignedEntry| (e.entry.prev == head).then_some(e.entry.stamp);
        // A membership entry, on disk and held.
        match self.log.ids_at(key, next)[..] {
            [] => {}
            [id] => return self.log.get(key, &id).and_then(links),
            _ => return None,
        }
        let (start, last) = (frames.0.0, frames.0.0.saturating_add(frames.1));
        for f in (start..=last).map(Frame).take_while(|f| *f < self.kept_from) {
            let es = read.entry(f).or_insert_with(|| self.spilled_final(f).unwrap_or_default());
            let mut at = es.iter().filter(|e| e.entry.seq == next && ChainKey::of(e) == *key);
            if let Some(e) = at.next() {
                return if at.next().is_none() { links(e) } else { None };
            }
        }
        None
    }

    /// (M3 A8, 1c-4) How chain `key` goes through `base`'s head on it ([`Node::rebase_in_place`]).
    /// `read`: the frames read off the log on disk so far.
    pub(super) fn past_head(
        &self,
        base: &Cut,
        key: &ChainKey,
        read: &mut BTreeMap<Frame, Vec<SignedEntry>>,
    ) -> Result<PastHead, Moved> {
        let from = base.at.frame;
        let head = base.heads.iter().find(|h| h.chain == key.chain && h.author == key.author);
        let (seq, entry) = (head.map_or(0, |h| h.seq), head.map(|h| h.entry));
        let linked = self.linked_seq(key);
        if linked < seq {
            let above = self.pred_high.get(key).is_some_and(|high| *high >= from);
            return if above { Err(Moved::Stamps) } else { Ok(PastHead::Short) };
        }
        if self.on_disk_from(key) > from {
            return Err(Moved::Unread);
        }
        let floor = self.log.floor(key);
        if seq < floor {
            // (@world-chunks) What a member did while away can have left memory at once, its stamps being old: the first
            // entry past the head is read from disk, and its link shows that the head is on the path.
            let next = self.first_past(key, seq, entry, from, read).or_else(|| {
                let low = self.log.low_stamp(key, self.after_head(key, seq, entry)?.0)?;
                self.pruned_after(key, seq, entry, (low, CHECKPOINT_SPAN), read)
            });
            let at = next.filter(|at| self.log_covers(*at) && self.on_disk_from(key) <= *at).ok_or(Moved::Unread)?;
            return Ok(PastHead::On { lacked: (at < from).then_some(at), read: Some((seq + 1, at)) });
        }
        let at_head = match entry {
            None => None,
            // Passed over here: the base's word for it.
            Some(_) if self.gaps.at(key, seq).is_some_and(|(to, _)| to > seq) => entry,
            Some(_) if seq == linked => self.linked_head(key),
            Some(_) if seq == floor => self.log.floor_id(key),
            Some(_) => match self.path_at(key, seq) {
                pe_seams::PathAt::Entry(id) => Some(id),
                _ => None,
            },
        };
        if entry.is_some() && at_head.is_none() {
            return Err(Moved::Unread);
        }
        if at_head != entry {
            return Err(Moved::Fork);
        }
        // Served stamps never go down along a path; a slot's stamp is the highest through it, so a back-stamped entry,
        // never served, is one stamped below its slot's.
        let slots = self.path_high.get(key).into_iter().flat_map(|m| m.range(seq + 1..));
        let below = slots.map(|(_, slot)| slot).take_while(|(_, high)| *high < from);
        let served = |(id, high): &&(EntryRef, Frame)| {
            self.log.get(key, id).is_some_and(|e| e.entry.stamp == *high && self.is_for_all(e))
        };
        let lacked = below.filter(served).map(|(_, high)| *high).next();
        Ok(PastHead::On { lacked, read: None })
    }

    /// At a re-base to `base`, once memory is on disk ([`Node::write_out`]): the chains that this node linked through another
    /// entry than the base's head at its place, each with the seq of that head. Their author signed two branches, and the
    /// base's world follows the other one, so this node goes over to it for good: what it linked of them leaves memory, and
    /// what the log has of them so far isn't read any more. Without that, a later re-base below the fork would link the old
    /// branch again before the other one is here, or feed it to a re-run from disk. The part before the fork goes with it, as
    /// nothing here says where the two part, and is asked of the others where it is needed again. Not of this member's own
    /// chains, which it goes on signing on.
    ///
    /// A branch that ends below the base's head shows no difference there, and stays. `on_path`: the chains known to go
    /// through their heads.
    pub(super) fn leave_branches(
        &mut self,
        base: &Cut,
        on_path: impl Fn(&ChainKey) -> bool,
    ) -> BTreeMap<ChainKey, u64> {
        let mut left = BTreeMap::new();
        if self.awaiting {
            return left;
        }
        let mut read = BTreeMap::new();
        for h in base.heads.iter().filter(|h| h.author != self.me) {
            let key = ChainKey { author: h.author, chain: h.chain };
            if !on_path(&key) && self.linked_seq(&key) >= h.seq && self.off_path(&key, h.seq, h.entry, &mut read) {
                left.insert(key, h.seq);
            }
        }
        for key in left.keys() {
            let linked = self.linked_ids(key);
            for (at, id) in linked {
                self.drop_held(key, at, &id);
            }
            // By place alone, so the other branch's sound entry there would count as void.
            self.void_seqs.remove(&key.chain);
            self.gaps.back += 1;
            if let Some(spill) = &self.spill {
                self.log_keep.left.insert(*key, spill.borrow().end());
            }
            let from = base.at.frame.max(self.kept_from);
            let whole = self.log_keep.whole_from.entry(*key).or_insert(from);
            *whole = (*whole).max(from);
        }
        left
    }

    /// Whether chain `key`, linked at least through `seq`, goes through another entry there than `head`. No where neither
    /// memory nor the log on disk can say.
    fn off_path(&self, key: &ChainKey, seq: u64, head: EntryRef, read: &mut BTreeMap<Frame, Vec<SignedEntry>>) -> bool {
        let floor = self.log.floor(key);
        if seq > floor {
            return self.linked_at(key, seq).is_some_and(|(id, _)| id != head);
        }
        if seq == floor {
            return self.log.floor_id(key).is_some_and(|id| id != head);
        }
        let Some(low) = self.log.low_stamp(key, seq).filter(|low| self.log_covers(*low)) else { return false };
        // The first frame with an entry of the chain there has the one it was linked through.
        for f in (low.0..=low.0.saturating_add(CHECKPOINT_SPAN)).map(Frame).take_while(|f| *f < self.kept_from) {
            let es = read.entry(f).or_insert_with(|| self.spilled_final(f).unwrap_or_default());
            let mut at = es.iter().filter(|e| e.entry.seq == seq && ChainKey::of(e) == *key).peekable();
            if at.peek().is_some() {
                return at.all(|e| e.id() != head);
            }
        }
        false
    }

    /// What this node holds of chain `key`'s linked path, each with its seq.
    fn linked_ids(&self, key: &ChainKey) -> Vec<(u64, EntryRef)> {
        let slots = self.path_high.get(key).into_iter().flatten().map(|(seq, (id, _))| (*seq, *id));
        let kept = self.kept_places.get(key).into_iter().flatten().map(|(seq, id)| (*seq, *id));
        let mut out: Vec<(u64, EntryRef)> = slots.chain(kept).chain(self.pred_head.get(key).copied()).collect();
        // The path from its head back, for what has no slot.
        let mut at = self.pred_head.get(key).map(|(_, id)| *id);
        while let Some(e) = at.and_then(|id| self.log.get(key, &id)) {
            out.push((e.entry.seq, e.id()));
            at = e.entry.prev;
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Whether what the log on disk holds of `key` at `place` counts: not what this node linked before it went over to a
    /// fork's other branch.
    pub(super) fn counts_on_disk(&self, key: &ChainKey, place: LogPlace) -> bool {
        self.log_keep.left.get(key).is_none_or(|from| place >= *from)
    }

    /// The frame the log on disk holds all of `key` from ([`LogKeep::whole_from`]).
    pub(super) fn on_disk_from(&self, key: &ChainKey) -> Frame {
        self.log_keep.whole_from.get(key).copied().unwrap_or(Frame(0))
    }

    /// (Tests) [`Node::on_disk_from`] from now on, as after a re-base that links the chain again from below its floor.
    #[cfg(test)]
    pub(crate) fn whole_only_from(&mut self, key: &ChainKey, from: Frame) {
        self.log_keep.whole_from.insert(*key, from);
    }

    /// (M3 A8, own-log) At a re-base to `base`, before it forgets what memory serves: the frames below the base go to
    /// disk, so a later re-base below this one finds them there.
    pub(super) fn write_out(&self, base: Frame) {
        let Some(spill) = &self.spill else { return };
        if self.awaiting {
            return;
        }
        spill.borrow_mut().start(self.kept_from);
        for (f, v) in self.predicted.range(..base) {
            let mut es: Vec<SignedEntry> = v.iter().map(|(_, e)| e.clone()).collect();
            self.order(&mut es);
            if self.log_covers(*f) {
                spill.borrow_mut().append(*f, &es);
            }
        }
    }

    /// (M3 A8, own-log) At a re-base to `base`, where the log on disk has a hole from now on. A chain this node held
    /// short of the base's head lacks what lies between. One that relinks from below its floor (`kept` names those that
    /// don't) counts as whole only from what is in memory now, though the rest may all come back.
    pub(super) fn note_holes(&mut self, base: &Cut, kept: impl Fn(&ChainKey) -> bool) {
        let named = base.heads.iter().map(|h| (ChainKey { author: h.author, chain: h.chain }, h.seq));
        let mut heads: BTreeMap<ChainKey, u64> = self.log.keys().into_iter().map(|k| (k, 0)).collect();
        heads.extend(named);
        for (key, seq) in heads.into_iter().filter(|(k, _)| !kept(k)) {
            let from = if self.linked_seq(&key) < seq {
                base.at.frame
            } else if seq < self.log.floor(&key) {
                self.kept_from
            } else {
                continue;
            };
            let whole = self.log_keep.whole_from.entry(key).or_insert(from);
            *whole = (*whole).max(from);
        }
    }

    /// (M3 A8, 1c; @diverge-eng) Whether a re-base to `base` keeps every entry this member signed since it became a member
    /// and no other present member's receipt names. Asked before the re-base: if not, its chain can't be made whole
    /// again by anyone, and it comes back as a new member rather than merge. With no other member present, by every
    /// receipt it ever had. Two things have to hold for a chain with such work:
    /// - it can all be read here, in memory or on disk, so the others can still get it;
    /// - its chain here holds together at the re-base (@engine-architect): it stays linked through the log on disk
    ///   ([`Node::links_on_disk`], so the log has to reach back to the base), or all of it that links again from the
    ///   base's head is in memory, or what isn't the others have.
    pub fn own_work_held(&self, base: &JoinBase) -> bool {
        let cut = Cut { at: CutRef { line: self.cfg.line, height: 0, frame: base.frame }, heads: base.heads.clone() };
        let on_disk = self.links_on_disk(&cut);
        let others: Vec<MemberKey> = self.cfg.members.iter().copied().filter(|m| *m != self.me).collect();
        self.own_signed().all(|(key, seq, head)| {
            let got = if others.is_empty() {
                self.receipts.values().filter_map(|r| r.get(&key)).max().copied()
            } else {
                others.iter().map(|m| self.has_seq(m, &key, seq, &head, self.has_through(m))).max()
            };
            let next = got.unwrap_or(0) + 1;
            if next > seq {
                return true;
            }
            let floor = self.log.floor(&key);
            let head = cut.heads.iter().find(|h| h.chain == key.chain && h.author == key.author).map_or(0, |h| h.seq);
            let stays = on_disk.contains_key(&key);
            // Past the base's head all of it is stamped at the base or later, where the log is whole. Else by the
            // stamp kept at or below it, which can be some seconds lower: rather no than a gap nobody can fill.
            let read = (stays && head < next)
                || self.log.low_stamp(&key, next).is_none_or(|f| self.log_covers(f) && self.on_disk_from(&key) <= f);
            let whole = stays || head >= floor || floor < next;
            self.linked_seq(&key) >= seq && read && whole
        })
    }

    /// The highest frame in the log's oldest whole segment, if one can go.
    fn log_oldest(&self) -> Option<Frame> {
        self.spill.as_ref()?.borrow().oldest_high()
    }

    pub(super) fn log_covers(&self, f: Frame) -> bool {
        self.spill.as_ref().is_some_and(|s| s.borrow().covers(f))
    }

    /// The lowest frame the log always keeps: a fetched image may be `merge_window_s` old when it is chosen, and is
    /// pulled and imported ([`LOG_MARGIN_S`]) before the entries above it are asked for.
    fn log_window(&self, present: Frame) -> Frame {
        let s = (self.cfg.merge_window_s.max(0.0) + LOG_MARGIN_S) * f64::from(self.rate_hz);
        Frame(present.0.saturating_sub(s.ceil() as u64))
    }

    /// What holds the log besides the present members: the replica's tail, what a re-run still reads (a history job's
    /// feed can be below the tail) and the caller's pin. A tail or a pin the log no longer reaches holds nothing. What is
    /// still read holds all that is left then (@diverge-eng): it is the lowest of several reads, and those above it still
    /// find their frames.
    fn log_holds(&self) -> impl Iterator<Item = Frame> {
        let keep = &self.log_keep;
        let [tail, pin] = [keep.tail, keep.pin].map(|f| f.filter(|f| self.log_covers(*f)));
        [tail, keep.rerun, pin].into_iter().flatten()
    }

    /// Per present member that needs the log from below `window` ([`Node::member_needs`]): from where. Each need the
    /// log no longer reaches is past help from it, and is left out by itself: it doesn't end the others. One whose
    /// absence went at the floor holds nothing until it lacks nothing from before then.
    fn absences(&mut self, window: Frame) -> BTreeMap<MemberKey, Frame> {
        let mut out = BTreeMap::new();
        let mut gone = std::mem::take(&mut self.log_keep.gone);
        gone.retain(|m, _| self.cfg.members.contains(m));
        for m in self.cfg.members.iter().filter(|m| **m != self.me) {
            let needs: Vec<Frame> = self.member_needs(m).filter(|f| *f < window).collect();
            if let Some(went) = gone.get(m) {
                if needs.iter().any(|f| f < went) {
                    continue;
                }
                gone.remove(m);
            }
            if let Some(from) = needs.into_iter().filter(|f| self.log_covers(*f)).min() {
                out.insert(*m, from);
            }
        }
        self.log_keep.gone = gone;
        out
    }

    /// The frames of the log on disk present member `m` still needs it from:
    /// - its own horizon here: a silent member's whole absence stays, for the re-run its entries start when they
    ///   come. A kick or leave ends that;
    /// - on every other author's chain the first entry it may lack ([`Node::has_seq`]), since any member may be asked
    ///   to serve it. This is the one-way fault: this member hears `m`, so h moves on, while `m` lacks everything since
    ///   the fault. An entry still in memory needs no log.
    fn member_needs(&self, m: &MemberKey) -> impl Iterator<Item = Frame> {
        let has = self.has_through(m);
        let lacks = self.pred_head.iter().filter(|(k, _)| k.author != *m).filter_map(move |(k, (seq, head))| {
            let got = self.has_seq(m, k, *seq, head, has);
            if got >= *seq { None } else { Some(self.log.low_stamp(k, got + 1)?.max(has)) }
        });
        lacks.chain([self.member_horizon(m)])
    }

    /// The frame through which `m` holds every entry this member does: its admission, or later the newest frame the two
    /// signed one entry set for, less [`SIGNED_MARGIN_S`]. Its signatures alone wouldn't do: it signs up to its present
    /// whether or not it holds this member's entries. Nor does a re-base of this node's ([`Node::keep_through`]), where the
    /// fold starts again and names no admission below: what was known before it still holds. At its first base, the base.
    fn has_through(&self, m: &MemberKey) -> Frame {
        let alike = self.sigs.same_set_through(self.me, *m).unwrap_or(Frame(0));
        let margin = SIGNED_MARGIN_S * u64::from(self.rate_hz.max(1));
        let admitted = self.fold.opening(m).map(|o| o.at.0);
        let before = self.log_keep.through.get(m).copied();
        let known = admitted.max(before).unwrap_or(self.cfg.genesis.at.frame);
        known.max(Frame(alike.0.saturating_sub(margin)))
    }

    /// At a re-base to `base`, before the fold and the signature pairs start again there: what each other member held of
    /// this node's entries. A world this node takes says nothing about what the others lack: a member that hears nothing
    /// from here still needs the log from where that began. For one the world's table has and this node's didn't, nothing is
    /// known, and the base counts.
    pub(super) fn keep_through(&mut self, base: Frame) {
        if self.awaiting {
            return;
        }
        let others = self.cfg.members.iter().filter(|m| **m != self.me);
        self.log_keep.through = others.map(|m| (*m, self.has_through(m).min(base))).collect();
    }

    /// The seq `m` holds chain `k` through, whose head here is `head` at `seq`: its receipt, or the whole chain if that
    /// ends at or below `has` ([`Node::has_through`]). `Progress` names only heads past a member's base, so an author
    /// that stopped below it is never named and would otherwise hold the log for good.
    fn has_seq(&self, m: &MemberKey, k: &ChainKey, seq: u64, head: &EntryRef, has: Frame) -> u64 {
        if self.log.get(k, head).is_some_and(|e| e.entry.stamp <= has) {
            return seq;
        }
        self.receipts.get(m).and_then(|r| r.get(k)).copied().unwrap_or(0)
    }

    /// The first frame of this member's own work, on any chain of its, that no other present member holds, if it is on
    /// disk.
    fn own_work_from(&self) -> Option<Frame> {
        let others: Vec<(&MemberKey, Frame)> =
            self.cfg.members.iter().filter(|m| **m != self.me).map(|m| (m, self.has_through(m))).collect();
        let unshared = self.pred_head.iter().filter(|(k, _)| k.author == self.me).filter_map(|(k, (seq, head))| {
            let got = others.iter().map(|(m, has)| self.has_seq(m, k, *seq, head, *has)).max()?;
            if got >= *seq { None } else { self.log.low_stamp(k, got + 1) }
        });
        unshared.min()
    }

    /// Note each absence kept at the last look that the log no longer reaches, and this member's own work with it.
    fn note_gone(&mut self, present: Frame) {
        let kept = std::mem::take(&mut self.log_keep.kept);
        let (kept, went): (BTreeMap<_, _>, BTreeMap<_, _>) = kept.into_iter().partition(|(_, f)| self.log_covers(*f));
        self.log_keep.kept = kept;
        for member in went.into_keys() {
            self.log_keep.gone.insert(member, present);
            self.log_keep.notes.push(LogNote::LetGo { member });
        }
        if self.log_keep.own.is_some_and(|f| !self.log_covers(f)) {
            (self.log_keep.own, self.log_keep.warned) = (None, None);
            self.log_keep.notes.push(LogNote::OwnLetGo);
        }
    }

    /// Note each absence whose kept log reached the next size to tell of: the segments wholly below `window`, since
    /// the log keeps the rest anyway.
    fn note_growth(&mut self, absences: &BTreeMap<MemberKey, Frame>, window: Frame) {
        self.log_keep.grown.retain(|m, _| absences.contains_key(m));
        let Some(spill) = &self.spill else { return };
        let always = spill.borrow().bytes_from(window);
        for (member, from) in absences {
            let bytes = spill.borrow().bytes_from(*from).saturating_sub(always);
            let next = self.log_keep.grown.entry(*member).or_insert(GROWN_FIRST);
            if bytes >= *next {
                while *next <= bytes {
                    *next = next.saturating_mul(2);
                }
                self.log_keep.notes.push(LogNote::Growing { member: *member, bytes });
            }
        }
    }

    /// At [`FREE_FLOOR`] bytes free: let the oldest absence go, whole. At [`FREE_WARN`]: warn if this member's own
    /// work goes with it. Below [`FREE_LAST`] a re-run and a pin hold nothing either, with or without an absence.
    fn make_room(&mut self, absences: &BTreeMap<MemberKey, Frame>, window: Frame, present: Frame) {
        let free = self.spill.as_ref().and_then(|s| s.borrow().free());
        let (Some(free), Some(oldest)) = (free, self.log_oldest()) else { return };
        if free >= FREE_WARN {
            self.log_keep.warned = None;
            return;
        }
        let first = absences.values().min().copied();
        let waits = free >= FREE_LAST;
        let pin = self.log_keep.pin.filter(|f| waits && self.log_covers(*f));
        if first.is_none() && pin.is_some_and(|f| f < window) {
            return;
        }
        // Up to the next absence, the caller's pin or the window: the first of them that frees a segment.
        let pin = pin.filter(|f| first.is_some_and(|a| *f > a));
        let to = absences.values().copied().chain(pin).filter(|f| *f > oldest).fold(window, Frame::min);
        if to <= oldest {
            return;
        }
        let second = u64::from(self.rate_hz.max(1));
        let own = self.log_keep.own.is_some_and(|f| f < to);
        if !own {
            // An older warning was of work that has reached someone since: what goes next is warned of anew.
            self.log_keep.warned = None;
        } else if self.log_keep.warned.is_none() {
            self.log_keep.warned = Some(present);
            self.log_keep.notes.push(LogNote::OwnGoesNext);
        }
        if free >= FREE_FLOOR {
            return;
        }
        if own && self.log_keep.warned.is_none_or(|at| present.0.saturating_sub(at.0) < OWN_NOTICE_S * second) {
            return;
        }
        // What a re-run there still reads stays until it is done. (The tail alone holds nothing here: while a member is
        // away it stands at the settled frame, about where the absence starts.)
        if waits && self.log_keep.rerun.is_some_and(|f| f < to) {
            return;
        }
        if let Some(spill) = &self.spill {
            spill.borrow_mut().let_go(to);
        }
        self.note_gone(present);
        self.log_keep.warned = None;
    }

    /// Keep the log on disk from `from` on, whatever else needs it, until released with `None`: for a caller whose
    /// own work below the usual bounds is still to be read (a returner that starts from another machine's image while
    /// its away-work is needed from here). It keeps what is there: what went before stays gone, and an absence above
    /// it that goes at the free-space floor takes it along. Below [`FREE_LAST`] it holds nothing.
    pub fn pin_log(&mut self, from: Option<Frame>) {
        self.log_keep.pin = from;
    }
}
