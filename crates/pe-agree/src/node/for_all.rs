//! (Every player holds the whole domain; agreement.md 4.0) What somebody who joins lacks of what each of the others did before their start.
//!
//! Whoever gave the start was sent only what concerned them. Of a player far away they know the chain up to the last action that went to everybody, and that can be an hour back. The
//! newcomer has no numbers for what lies between that and their admission, so they would ask for all of it by its place: 9 s after a minute (case 26), and minutes after half an
//! hour. And they state nothing before it is here.
//!
//! **But nearly nothing of it is missing.** What names where it acts is in that place, and every place that may be old at the giver's is named with the start. Only what names no place counts: who is a
//! member, rights, settings, the end of a visit. So the newcomer asks the author for that alone ([`Wire::FetchForAll`]): of all after what they know and from before their start. The author sends
//! those few and says up to which action there is nothing else. All between counts as passed over, as in play.
//!
//! - **Only the author can say so,** and only of a chain that their game has signed from its beginning. If they can't, are gone or don't answer, everything is asked for as before
//!   ([`Node::ask_ranges`]). Whoever only didn't answer is asked again meanwhile, ever more rarely: of what is long ago nobody may have everything any more, and the newcomer would wait for it for as long as they are here
//!   (`l46-1100b`). And they answer that though they owe the newcomer a lot already, as long as it is little ([`WHILE_OWING`]). Of a chain that ended before, somebody's who came back since, nothing is asked for at all: only its author's announcements say how far a chain goes.
//! - **What is from after the start is asked for as before:** the newcomer steps those frames.
//! - **Nothing is passed over before all that was sent is here.** Until then the gap is a real one, and nothing settles without what was done to members or rights.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound;

use bytes::Bytes;
use pe_seams::{ChainId, EntryRef, Frame, Lane, Outgoing, PeerId, SignedEntry};

use super::{ANSWERS_OWED_MOST, ChainKey, ENTRIES_MSG_BYTES, Node, entry_bytes, within_bytes};
use crate::codec::{self, ForAll, MAX_FETCH, Wire};

/// After how many questions without an answer everything is asked for, too.
const TRIES: u32 = 3;
/// It is asked again no more rarely than this.
const AGAIN_MOST_NS: i64 = 30_000_000_000;
/// So many bytes of entries an answer has at most while its author owes the asker more than [`ANSWERS_OWED_MOST`]. Past twice that they get none.
const WHILE_OWING: usize = 16 << 10;

#[derive(Default)]
pub(super) struct BeforeStarts {
    /// This member's own that name no place, by chain and place in it: of each chain that this game has signed from its beginning.
    own: BTreeMap<ChainId, BTreeMap<u64, SignedEntry>>,
    /// What was asked: after which place of the chain, when, and how often before.
    asked: BTreeMap<ChainKey, (u64, i64, u32)>,
    /// The answers of which not all is here yet.
    came: BTreeMap<ChainKey, ForAll>,
    /// Of these all is passed over that can be, or their author can't say.
    done: BTreeSet<ChainKey>,
}

impl BeforeStarts {
    /// This member's world begins with a start somebody gave it.
    pub(super) fn begin_anew(&mut self) {
        self.asked.clear();
        self.came.clear();
        self.done.clear();
    }
}

impl Node {
    /// `e`, this member's own, was just signed.
    pub(super) fn note_for_all(&mut self, e: &SignedEntry) {
        if !self.by_parts() {
            return;
        }
        let (chain, seq) = (e.entry.chain, e.entry.seq);
        if seq == 1 {
            self.before_starts.own.entry(chain).or_default();
        }
        if e.entry.places.is_empty()
            && let Some(all) = self.before_starts.own.get_mut(&chain)
        {
            all.insert(seq, e.clone());
        }
    }

    /// Whether `key`'s author is asked what of it is for everybody, before anything else of it is asked for. Asks them if it is time.
    pub(super) fn asks_for_all(&mut self, key: &ChainKey) -> bool {
        let Some(before) = self.base.filter(|_| self.is_from_before_start(key)) else { return false };
        let after = self.linked_seq(key);
        if after == 0 || self.before_starts.done.contains(key) || self.nobody_answers(&key.author) {
            return false;
        }
        let now = self.now.0;
        let tries = match self.before_starts.asked.get(key) {
            // Once everything is asked for, some of it may come. That changes nothing here.
            Some(&(a, at, t)) if a == after || t >= TRIES => {
                if now.saturating_sub(at) < (self.cfg.fetch_retry_ns << t.min(6)).min(AGAIN_MOST_NS) {
                    return t < TRIES;
                }
                t + 1
            }
            _ => 0,
        };
        self.before_starts.asked.insert(*key, (after, now, tries));
        self.send_one(key.author, &Wire::FetchForAll { chain: key.chain, after, before });
        tries < TRIES
    }

    fn everything_is_asked_for(&mut self, key: &ChainKey) {
        self.before_starts.done.insert(*key);
        self.before_starts.came.remove(key);
        self.before_starts.asked.remove(key);
    }

    /// (Tests) Of its own chain `key` this game holds and has linked only what is up to `seq`, as after going over to a world whose giver knew no more of it, with the rest gone from memory and disk.
    #[cfg(test)]
    pub(crate) fn holds_only_up_to(&mut self, key: &ChainKey, seq: u64) {
        let all = self.by_seq.get(key).cloned().unwrap_or_default();
        for (at, id) in all.range(seq + 1..) {
            self.log.remove(key, id);
            self.by_ref.remove(id);
            self.by_seq.get_mut(key).expect("held").remove(at);
        }
        let id = all[&seq];
        let stamp = self.log.get(key, &id).expect("held").entry.stamp;
        self.pred_head.insert(*key, (seq, id));
        self.pred_high.insert(*key, stamp);
    }

    /// (Tests) This game says nothing of what it signed so far, like that of somebody who came back says of their old chain.
    #[cfg(test)]
    pub(crate) fn began_no_chain(&mut self) {
        self.before_starts.own.clear();
    }

    /// What `to` asked for of this member's own `chain`.
    pub(super) fn tell_for_all(&mut self, to: PeerId, chain: ChainId, after: u64, before: Frame) {
        let owed = self.answers_owed.as_ref().and_then(|m| m.get(&to)).copied().unwrap_or(0);
        if owed > 2 * ANSWERS_OWED_MOST {
            self.answers_held += 1;
            return;
        }
        let most = if owed > ANSWERS_OWED_MOST { WHILE_OWING } else { ENTRIES_MSG_BYTES };
        let answer = self.for_all_between(chain, after, before, most);
        // At least one entry goes into an answer, and that one may be long.
        let bytes: usize = answer.iter().flat_map(|a| &a.entries).map(entry_bytes).sum();
        if owed > ANSWERS_OWED_MOST && bytes > most {
            self.answers_held += 1;
            return;
        }
        let answer = answer.unwrap_or(ForAll { chain, after, through: None, more: false, entries: Vec::new() });
        // As any answer with entries in it.
        let lane = if answer.entries.is_empty() { Lane::Protocol } else { Lane::Action };
        let bytes = Bytes::from(codec::encode(&Wire::ForAll(answer)));
        if let Some(owed) = &mut self.answers_owed {
            *owed.entry(to).or_default() += bytes.len() as u64;
        }
        self.out.push(Outgoing { to, lane, bytes });
    }

    fn for_all_between(&self, chain: ChainId, after: u64, before: Frame, most: usize) -> Option<ForAll> {
        let own = self.before_starts.own.get(&chain)?;
        let last = self.last_before(&ChainKey { author: self.me, chain }, before)?;
        if last.0 <= after {
            return Some(ForAll { chain, after, through: Some((after, last.1)), more: false, entries: Vec::new() });
        }
        let some: Vec<SignedEntry> = own.range(after + 1..=last.0).take(MAX_FETCH).map(|(_, e)| e.clone()).collect();
        let entries = if some.is_empty() { some } else { within_bytes(some, most) };
        // What doesn't go into one answer is asked for after it.
        let past = |e: &SignedEntry| (Bound::Excluded(e.entry.seq), Bound::Included(last.0));
        let more = entries.last().is_some_and(|e| own.range(past(e)).next().is_some());
        let through = entries.last().filter(|_| more).map_or(last, |e| (e.entry.seq, e.id()));
        Some(ForAll { chain, after, through: Some(through), more, entries })
    }

    /// This member's own last entry of `key` stamped below `before`. `None` if what is in memory doesn't say.
    pub(crate) fn last_before(&self, key: &ChainKey, before: Frame) -> Option<(u64, EntryRef)> {
        // Of a chain that this game has ended it knows the end, whatever of it is still in memory. Not what is linked of it: after a new base that is only as much as whoever gave it knew (@chunks-reviewer).
        if let Some(c) = self.closed.iter().find(|c| c.key == *key && c.stamp < before) {
            return Some((c.seq, c.id));
        }
        // Its end is known, whether that is still in memory or not. An old action that always stays, such as somebody's admission, would else be taken for the end once all after it has left (@chunks-reviewer).
        let ends = self.closed.iter().map(|c| (c.key, c.seq, c.id)).chain(self.my_head);
        let mut last: Option<(u64, EntryRef)> = ends.into_iter().find(|e| e.0 == *key).map(|(_, seq, id)| (seq, id));
        for (seq, id) in self.by_seq.get(key)?.iter().rev() {
            // What lies between has left memory. Single older ones stay: they would say far too little (@chunks-reviewer).
            if last.is_some_and(|(before, _)| before != *seq) {
                break;
            }
            let e = self.log.get(key, id)?;
            if e.entry.stamp < before {
                return Some((*seq, *id));
            }
            last = e.entry.prev.map(|p| (seq - 1, p));
        }
        // All that has left memory is from before that.
        last.filter(|_| before >= self.kept_from)
    }

    /// `from` says what of their chain is for everybody. The entries come first: they are held until what is before them is known.
    pub(super) fn take_for_all(&mut self, from: PeerId, mut said: ForAll, at: pe_seams::HostTime) {
        let key = ChainKey { author: from, chain: said.chain };
        if self.before_starts.asked.get(&key).is_none_or(|(after, ..)| *after != said.after) {
            return;
        }
        let Some((last, _)) = said.through else { return self.everything_is_asked_for(&key) };
        let fits = |e: &SignedEntry| ChainKey::of(e) == key && said.after < e.entry.seq && e.entry.seq <= last;
        if !said.entries.iter().all(fits) {
            return self.everything_is_asked_for(&key);
        }
        let entries = said.entries.clone();
        // Which of them are waited for is enough from here on.
        said.entries.retain(|e| !self.by_ref.contains_key(&e.id()));
        self.before_starts.came.insert(key, said);
        if !entries.is_empty() {
            self.ingest(from, entries, at);
        }
        self.pass_over_what_came();
    }

    /// Once all is here that an author sent for everybody, the rest up to there is passed over.
    pub(super) fn pass_over_what_came(&mut self) {
        let here = |(key, said): (&ChainKey, &ForAll)| {
            said.entries.iter().all(|e| self.by_ref.contains_key(&e.id())).then_some(*key)
        };
        let all: Vec<ChainKey> = self.before_starts.came.iter().filter_map(here).collect();
        for key in all {
            let Some(said) = self.before_starts.came.remove(&key) else { continue };
            let Some((last, id)) = said.through else { continue };
            // Linked otherwise meanwhile: what is still open is asked for anew.
            let Some(head) = self.linked_head(&key).filter(|_| self.linked_seq(&key) == said.after) else { continue };
            if self.has_lost(&key, said.after + 1, last) {
                self.everything_is_asked_for(&key);
                continue;
            }
            self.before_starts.asked.remove(&key);
            if !said.more {
                self.before_starts.done.insert(key);
            }
            if last > said.after {
                self.skip(key, (said.after, head), last, id);
                self.pred_head.insert(key, (last, id));
                let held: Vec<EntryRef> = (self.log.after_by_seq(&key, said.after))
                    .take_while(|(seq, _)| *seq <= last)
                    .flat_map(|(_, es)| es.into_iter().map(|e| e.id()).collect::<Vec<_>>())
                    .collect();
                for id in held {
                    self.fill(key, id, key.author);
                }
            }
            self.repredict(key);
        }
    }
}
