//! What a member's game would lose with another world in place of its own ([`pe_seams::Agreement::lost_with`]).
//! A world that goes without some actions nobody can give any more still names them; a world with less of that chain is
//! refused for them all the same, which is the careful side.

use std::cell::OnceCell;
use std::collections::BTreeMap;

use pe_log::ChainKey;
use pe_seams::agree::{ChainRun, Lost};
use pe_seams::{ChainHead, ChainId, Frame, MemberKey, Remove, RemoveReason, SignedEntry};

use super::log_keep::DiskLink;
use super::{Cut, CutRef, Node};

impl Node {
    pub(super) fn lost(
        &self,
        frame: Frame,
        heads: &[ChainHead],
        has: Option<&[ChainRun]>,
        starts_again: bool,
    ) -> Option<Lost> {
        if self.awaiting {
            return None;
        }
        let own;
        let has = match has {
            Some(has) => has,
            None => {
                own = self.linked_runs();
                &own
            }
        };
        let theirs: BTreeMap<ChainId, &ChainHead> = heads.iter().map(|h| (h.chain, h)).collect();
        let past = |(chain, a, b): &ChainRun| {
            let to = theirs.get(chain).map_or(0, |h| h.seq);
            (*b > to).then_some((*chain, (*a).max(to + 1), *b, to))
        };
        let keys = OnceCell::new();
        let on_disk = OnceCell::new();
        // Where linking has to go on from the other world's head, if agreement starts again below what memory serves: past a
        // hole it would stop. Otherwise only the world's own actions matter.
        let relinks = starts_again && frame < self.kept_from;
        for (chain, first, last, to) in has.iter().filter_map(past) {
            let keys: &BTreeMap<ChainId, ChainKey> = keys.get_or_init(|| self.chain_keys());
            let author = theirs.get(&chain).map(|h| h.author).or_else(|| keys.get(&chain).map(|k| k.author));
            let gone = match keys.get(&chain) {
                Some(key) => self.first_gone(key, (first, last), relinks.then_some(to + 1), frame, || {
                    on_disk.get_or_init(|| self.disk_links(frame, heads))
                }),
                None => Some(first),
            };
            // One an admin took out: what it did after that has no effect, and of what this member doesn't hold it can't
            // know the time. Were it asked for all the same, a world that has the kick could never be taken.
            if let Some(first) = gone.filter(|seq| !self.after_a_kick(keys.get(&chain), author, *seq, heads)) {
                let last = has.iter().filter(|r| r.0 == chain).map(|r| r.2).max().unwrap_or(last);
                return Some(Lost { chain, author, first, last, theirs: to });
            }
        }
        None
    }

    /// The first of the actions `first` to `last` of chain `key` that a re-run from a world at `frame` wouldn't be fed from
    /// here. With `relinks`, those from there on have to be here as well.
    fn first_gone<'a>(
        &self,
        key: &ChainKey,
        (first, last): (u64, u64),
        relinks: Option<u64>,
        frame: Frame,
        on_disk: impl FnOnce() -> &'a BTreeMap<ChainKey, DiskLink>,
    ) -> Option<u64> {
        let linked = self.linked_seq(key);
        if linked < first {
            return Some(first);
        }
        let slots = self.path_high.get(key);
        let mut disk: Option<bool> = None;
        let mut on_disk = Some(on_disk);
        for seq in relinks.unwrap_or(first)..=last.min(linked) {
            // Passed over: it never was here, so nothing of it goes.
            if self.gaps.at(key, seq).is_some() {
                continue;
            }
            let held = slots.and_then(|m| m.get(&seq)).and_then(|(id, high)| Some((self.log.get(key, id)?, *high)));
            let here = match held {
                // One a late kick took the effect of, or never had any, is no loss.
                Some((e, high)) => seq < first || high >= frame || e.entry.stamp < high || !self.past_keep(e),
                // It has left memory: the log on disk has all of its chain from `frame` on, past the other world's head.
                None => {
                    frame < self.kept_from
                        && *disk.get_or_insert_with(|| on_disk.take().is_some_and(|links| links().contains_key(key)))
                }
            };
            if !here {
                return Some(seq.max(first));
            }
        }
        (linked < last).then_some(linked + 1)
    }

    /// The chains the log on disk has all of from `frame` on, past the heads of a world there.
    fn disk_links(&self, frame: Frame, heads: &[ChainHead]) -> BTreeMap<ChainKey, DiskLink> {
        if frame < self.started_at {
            return BTreeMap::new();
        }
        let mut heads = heads.to_vec();
        heads.sort_by_key(|h| h.chain);
        self.links_on_disk(&Cut { at: CutRef { line: self.cfg.line, height: 0, frame }, heads })
    }

    /// Whose each chain is. Under one id only its real author's entries link, whoever else signs some.
    fn chain_keys(&self) -> BTreeMap<ChainId, ChainKey> {
        let named = self.final_heads.heads.iter().map(|h| ChainKey { author: h.author, chain: h.chain });
        let mut out: BTreeMap<ChainId, ChainKey> = BTreeMap::new();
        for key in named.chain(self.log.keys()) {
            if out.get(&key.chain).is_none_or(|o| self.linked_seq(o) < self.linked_seq(&key)) {
                out.insert(key.chain, key);
            }
        }
        out
    }

    /// What this node's base names, and what it linked since.
    fn linked_runs(&self) -> Vec<ChainRun> {
        self.chain_keys().values().map(|k| (k.chain, 1, self.linked_seq(k))).filter(|r| r.2 > 0).collect()
    }

    /// Whether an admin's kick that is known here, also one from below this node's base, or that others report and the world with
    /// `heads` has ([`pe_seams::Agreement::hear_of_members`]), took `author` out before the
    /// action at `seq`, for all this node can tell, and nobody let it in again since. An action that only the world this node
    /// began with (or took later) names, one from after the kick, can be from just before it: that one is taken for one after it.
    fn after_a_kick(&self, key: Option<&ChainKey>, author: Option<MemberKey>, seq: u64, heads: &[ChainHead]) -> bool {
        let Some(author) = author else { return false };
        // When they kicked: it counts whatever has become of them since.
        let admin = |e: &SignedEntry| {
            let of = self.fold.gov_at(e.entry.stamp).rights(&e.entry.author);
            of.is_some_and(|r| r & pe_seams::ROLE_ADMIN != 0)
        };
        let kicks = |e: &SignedEntry| {
            let r = Remove::of(e).flatten();
            r.is_some_and(|r| r.key == author && matches!(r.reason, RemoveReason::Admin | RemoveReason::Split))
        };
        let held = |k: &ChainKey| self.by_seq.get(k).into_iter().flat_map(|m| m.values());
        let here = || self.by_seq.keys().flat_map(|k| held(k).filter_map(move |id| self.log.get(k, id)));
        let all = || here().chain(self.heard_of_in(heads));
        let Some(kick) = all().filter(|e| kicks(e) && admin(e)).map(|e| e.entry.stamp).max() else {
            return false;
        };
        let back = |e: &SignedEntry| pe_seams::lets_in(e) == Some(author) && e.entry.stamp >= kick;
        // Of one that isn't here all there is to go by is the world this member began with: what that names came before its
        // frame. From before the kick, it counts (@engine-architect).
        let began_after = |k: &ChainKey| seq <= self.base_seq(k) && self.final_heads.at.frame > kick;
        let after = |k: &ChainKey| match self.path_high.get(k).and_then(|m| m.get(&seq)) {
            Some((_, high)) => *high >= kick,
            // It may have left memory: the log on disk says whether it was before the kick.
            None => {
                let mut reads = self.past_reads.get();
                let after = began_after(k) || seq <= self.log.floor(k) && self.none_on_disk(k, seq, kick, &mut reads);
                self.past_reads.set(reads);
                after
            }
        };
        !all().any(back) && key.is_some_and(after)
    }
}
