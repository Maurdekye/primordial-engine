//! (S3 v1.17; S7 row 4a Part 2; agreement.md 8a.) The package store: verified packages by id, the ones being
//! fetched, and what this member asks for next.
//!
//! - A package is held only once [`verify_package`] passed: the intents are exactly the ones its commitment names,
//!   all signed by the segment's author. So a fetched package counts whoever served it (rules 1 and 8).
//! - It arrives in chunks of at most [`MAX_FETCH`] intents ([`Wire::Package`](crate::codec::Wire::Package)), in
//!   `seq` order. The intents' hash is flat, so a bad chunk shows only at the end: the whole partial is then dropped
//!   and fetched again, from the next holder [I: a server that lies costs one package's bytes].
//! - Bounded: at most [`PER_AUTHOR`] packages held and one partial per author, each at most [`MAX_PACKAGE_BYTES`].
//! - A package that a pending or accepted `M` needs is kept ([`Packages::set_kept`]): it is never evicted, and a new
//!   one past the cap is refused as `Busy` instead (@design-reviewer's H1 on Parts 2-3).
//! - A chunk is taken only from the holder last asked, or from the author, and each intent is checked as it arrives
//!   (M2), so a member that races junk chunks into a fetch costs nothing.
use pe_seams::package::{OfferError, PackageId, SignedCommitment, SignedIntent, verify_package};
use pe_seams::{HostTime, MemberKey, Verifier};
use std::collections::{BTreeMap, BTreeSet};

use crate::codec::MAX_FETCH;

/// Most packages held per author: the current one and its predecessor (r2, "Two successive packages").
pub const PER_AUTHOR: usize = 2;
/// Most bytes in one package's intents [I: the S5 journal's segment scale; 60 s cut off at 120 actions a second is
/// about 1 MB].
pub const MAX_PACKAGE_BYTES: usize = 16 << 20;
/// How long a fetch waits for its next chunk before it asks another holder.
pub const RETRY_NS: i64 = 500_000_000;
/// How long a fetch the author started unasked (its push, before `M`) lasts if no `M` names the package (L1) [I:
/// a push reaches q voters within seconds, and the author pushes each second until they hold it].
pub const UNASKED_NS: i64 = 60_000_000_000;
struct Held {
    p: SignedCommitment,
    intents: Vec<SignedIntent>,
}

struct Partial {
    p: SignedCommitment,
    intents: Vec<SignedIntent>,
    bytes: usize,
}

/// A package this member wants: the `M` that names it is in the log, and it isn't held yet.
struct Want {
    /// Whom to ask, in order: the author first, then hinted holders.
    from: Vec<MemberKey>,
    /// The next one to ask.
    next: usize,
    /// When the last ask went out, if one did.
    asked: Option<HostTime>,
    /// Started by the author's unasked push, with no `M` naming it yet: since when, and the segment's generation.
    unasked: Option<(HostTime, u64)>,
}

#[derive(Default)]
pub struct Packages {
    held: BTreeMap<PackageId, Held>,
    partial: BTreeMap<PackageId, Partial>,
    wanted: BTreeMap<PackageId, Want>,
    /// The packages a pending or accepted `M` needs: never evicted (H1).
    kept: BTreeSet<PackageId>,
}
fn intent_bytes(i: &SignedIntent) -> usize {
    i.intent.payload.len() + 64 + 64
}

impl Packages {
    pub fn get(&self, id: &PackageId) -> Option<(SignedCommitment, Vec<SignedIntent>)> {
        self.held.get(id).map(|h| (h.p, h.intents.clone()))
    }

    pub fn holds(&self, id: &PackageId) -> bool {
        self.held.contains_key(id)
    }

    /// The packages a pending `M` or an accepted one within the window needs (H1): none of them is evicted.
    pub fn set_kept(&mut self, kept: BTreeSet<PackageId>) {
        self.kept = kept;
    }
    /// The held ids, for the holder hint on `Progress` (at most `cap`, newest segment generations first).
    pub fn held_ids(&self, cap: usize) -> Vec<PackageId> {
        let mut v: Vec<_> = self.held.iter().map(|(id, h)| (h.p.p.segment.generation, *id)).collect();
        v.sort_by(|a, b| b.cmp(a));
        v.into_iter().take(cap).map(|(_, id)| id).collect()
    }

    /// Store a whole package (B's own, or one assembled from chunks), once it verifies. Returns its id.
    pub fn insert(
        &mut self,
        p: SignedCommitment,
        intents: Vec<SignedIntent>,
        members: &[MemberKey],
        verifier: &dyn Verifier,
    ) -> Result<PackageId, OfferError> {
        let author = p.p.segment.author;
        if !members.contains(&author) {
            return Err(OfferError::NotMember);
        }
        if intents.iter().map(intent_bytes).sum::<usize>() > MAX_PACKAGE_BYTES {
            return Err(OfferError::TooLarge);
        }
        verify_package(&p, &intents, verifier).map_err(OfferError::Package)?;
        let id = p.id();
        self.wanted.remove(&id);
        self.partial.remove(&id);
        if self.held.contains_key(&id) {
            return Ok(id);
        }
        // Over the cap: the oldest generation of this author that no `M` needs goes first. If every one is needed,
        // the new one is refused (H1: an author can't evict an accepted package from the members still fetching it),
        // unless it is needed itself: then it goes past the cap (@design-reviewer's M1 on the H1 fix: P1, P2, P3
        // chained by `pred` and accepted in one window are all needed). The overflow is bounded by the author's
        // pending and in-window `M`s, and held merges.
        let mine: Vec<(u64, PackageId)> = self
            .held
            .iter()
            .filter(|(_, h)| h.p.p.segment.author == author)
            .map(|(id, h)| (h.p.p.segment.generation, *id))
            .collect();
        if mine.len() >= PER_AUTHOR {
            match mine.iter().filter(|(_, id)| !self.kept.contains(id)).min() {
                Some((_, old)) => {
                    self.held.remove(old);
                }
                None if self.kept.contains(&id) => {}
                None => return Err(OfferError::Busy),
            }
        }
        self.held.insert(id, Held { p, intents });
        Ok(id)
    }

    /// The author's own first chunk of a package nobody asked for yet, pushed at `offer_package` (S3 v1.17; the fix
    /// for `M` going late: agreement offers `M` only once q voters hold the package, so they must fetch it before `M`
    /// exists). Taken only from the author itself (`peer`, the link's authenticated peer), a member, with a commitment
    /// that verifies, and while that author has fewer than [`PER_AUTHOR`] packages wanted here. Returns the id once
    /// the package is complete and held.
    #[allow(clippy::too_many_arguments)]
    pub fn on_offer(
        &mut self,
        peer: MemberKey,
        p: SignedCommitment,
        intents: Vec<SignedIntent>,
        now: HostTime,
        members: &[MemberKey],
        verifier: &dyn Verifier,
    ) -> Option<PackageId> {
        let id = p.id();
        let author = p.p.segment.author;
        if self.held.contains_key(&id) || peer != author || !members.contains(&author) || !p.verify(verifier) {
            return None;
        }
        if !self.wanted.contains_key(&id) {
            // A newer generation replaces the author's older unasked pushes (L1).
            let generation = p.p.segment.generation;
            let stale: Vec<PackageId> = self
                .wanted
                .iter()
                .filter(|(_, w)| w.from.first() == Some(&author) && w.unasked.is_some_and(|(_, g)| g < generation))
                .map(|(id, _)| *id)
                .collect();
            for s in stale {
                self.wanted.remove(&s);
                self.partial.remove(&s);
            }
            let wanted_by_author = self.wanted.values().filter(|w| w.from.first() == Some(&author)).count();
            if wanted_by_author >= PER_AUTHOR {
                return None;
            }
            self.want(id, author, &[]);
            if let Some(w) = self.wanted.get_mut(&id) {
                w.unasked = Some((now, generation));
            }
        }
        self.on_chunk(peer, p, 0, intents, now, members, verifier)
    }

    /// Start (or widen) a fetch of `id`, from its author and then `holders`.
    pub fn want(&mut self, id: PackageId, author: MemberKey, holders: &[MemberKey]) {
        if self.held.contains_key(&id) {
            return;
        }
        let w =
            self.wanted.entry(id).or_insert_with(|| Want { from: vec![author], next: 0, asked: None, unasked: None });
        for h in holders {
            if !w.from.contains(h) {
                w.from.push(*h);
            }
        }
    }

    /// An `M` names `id`: a fetch the author's push started no longer expires (L1).
    pub fn needed(&mut self, id: &PackageId) {
        if let Some(w) = self.wanted.get_mut(id) {
            w.unasked = None;
        }
    }

    /// Stop fetching `id` and forget it, held or not (its `M` was decided without needing it, or expired).
    pub fn forget(&mut self, id: &PackageId) {
        self.wanted.remove(id);
        self.partial.remove(id);
        self.held.remove(id);
    }

    pub fn is_wanted(&self, id: &PackageId) -> bool {
        self.wanted.contains_key(id)
    }

    /// The asks due at `now`: (whom, id, the next intent wanted). One per wanted id, rotating through its holders
    /// when the last ask went unanswered for [`RETRY_NS`].
    pub fn due(&mut self, now: HostTime) -> Vec<(MemberKey, PackageId, u32)> {
        // Unasked fetches that no `M` followed within UNASKED_NS go (L1).
        let expired: Vec<PackageId> = self
            .wanted
            .iter()
            .filter(|(_, w)| w.unasked.is_some_and(|(t, _)| now.0.saturating_sub(t.0) >= UNASKED_NS))
            .map(|(id, _)| *id)
            .collect();
        for id in expired {
            self.wanted.remove(&id);
            self.partial.remove(&id);
        }
        let mut out = Vec::new();
        for (id, w) in &mut self.wanted {
            if w.from.is_empty() {
                continue;
            }
            match w.asked {
                Some(t) if now.0.saturating_sub(t.0) < RETRY_NS => continue,
                Some(_) => w.next = (w.next + 1) % w.from.len(),
                None => {}
            }
            w.asked = Some(now);
            let from = self.partial.get(id).map_or(0, |p| p.intents.len() as u32);
            out.push((w.from[w.next], *id, from));
        }
        out
    }

    /// A chunk to serve: up to [`MAX_FETCH`] intents of `id` from `from`, and at most `budget` of them.
    pub fn chunk(&self, id: &PackageId, from: u32, budget: usize) -> Option<(SignedCommitment, Vec<SignedIntent>)> {
        let h = self.held.get(id)?;
        let n = budget.min(MAX_FETCH);
        let rest: Vec<SignedIntent> = h.intents.iter().skip(from as usize).take(n).cloned().collect();
        // An empty package still answers once, with its commitment, so the asker can complete it.
        if rest.is_empty() && !(from == 0 && h.intents.is_empty()) {
            return None;
        }
        Some((h.p, rest))
    }

    /// A chunk received from `peer` (the link's authenticated peer) for a wanted package. Taken only from the holder
    /// this fetch last asked, or from the author (M2). Each intent is checked as it arrives: the segment, `seq` in
    /// order, the author's signature and the class; a bad one drops the partial, and the next ask goes to the next
    /// holder. Returns the id once the package is complete and held.
    #[allow(clippy::too_many_arguments)]
    pub fn on_chunk(
        &mut self,
        peer: MemberKey,
        p: SignedCommitment,
        from: u32,
        intents: Vec<SignedIntent>,
        now: HostTime,
        members: &[MemberKey],
        verifier: &dyn Verifier,
    ) -> Option<PackageId> {
        let id = p.id();
        let w = self.wanted.get_mut(&id)?;
        let author = p.p.segment.author;
        if peer != author && w.from.get(w.next) != Some(&peer) {
            return None;
        }
        // Only the commitment's own signature makes the partial worth keeping.
        let part = match self.partial.entry(id) {
            std::collections::btree_map::Entry::Occupied(o) => o.into_mut(),
            std::collections::btree_map::Entry::Vacant(v) => {
                if !p.verify(verifier) || !members.contains(&p.p.segment.author) {
                    return None;
                }
                v.insert(Partial { p, intents: Vec::new(), bytes: 0 })
            }
        };
        if from as usize != part.intents.len() {
            return None;
        }
        let add: usize = intents.iter().map(intent_bytes).sum();
        if part.intents.len() + intents.len() > part.p.p.count as usize || part.bytes + add > MAX_PACKAGE_BYTES {
            self.partial.remove(&id);
            return None;
        }
        let seg = part.p.p.segment.hash();
        let start = part.intents.len();
        let bad = intents.iter().enumerate().any(|(k, i)| {
            i.intent.segment != seg
                || i.intent.seq as usize != start + k
                || !matches!(i.intent.class, pe_seams::Class::Input | pe_seams::Class::Edit)
                || !i.verify(&author, verifier)
        });
        if bad {
            self.partial.remove(&id);
            w.asked = Some(HostTime(i64::MIN / 2));
            return None;
        }
        part.bytes += add;
        part.intents.extend(intents);
        // The answer came: the next ask goes to the same holder at once.
        w.asked = None;
        let _ = now;
        if part.intents.len() < part.p.p.count as usize {
            return None;
        }
        let part = self.partial.remove(&id)?;
        match self.insert(part.p, part.intents, members, verifier) {
            Ok(id) => Some(id),
            Err(_) => {
                // A bad server, or a bad package: start over from the next holder.
                if let Some(w) = self.wanted.get_mut(&id) {
                    w.asked = Some(HostTime(i64::MIN / 2));
                }
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use pe_seams::package::{Commitment, PackageError, PackageIntent, SegmentId, intents_root};
    use pe_seams::test_util::TestKeys;
    use pe_seams::{Class, CutRef, Frame, Hash, LineId};

    fn pkg(keys: &TestKeys, b: usize, generation: u64, n: u32) -> (SignedCommitment, Vec<SignedIntent>) {
        let signer = keys.signer(b);
        let segment = SegmentId {
            author: keys.key(b),
            line: LineId::origin(),
            base: CutRef { line: LineId::origin(), height: 0, frame: Frame(0) },
            generation,
            pred: None,
        };
        let intents: Vec<SignedIntent> = (0..n)
            .map(|k| {
                PackageIntent {
                    segment: segment.hash(),
                    seq: k,
                    stamp: Frame(10 + k as u64),
                    class: Class::Input,
                    payload: Bytes::from(vec![k as u8; 40]),
                }
                .sign(&signer)
            })
            .collect();
        let top = intents.iter().map(|i| i.intent.stamp).max().unwrap_or(Frame(0));
        (Commitment { segment, head: None, count: n, top, intents: intents_root(&intents) }.sign(&signer), intents)
    }

    fn members(keys: &TestKeys, n: usize) -> Vec<MemberKey> {
        (0..n).map(|i| keys.key(i)).collect()
    }

    /// Fetch `id` from `server` into `store` chunk by chunk, as the node's asks and answers do.
    fn fetch(store: &mut Packages, server: &Packages, id: PackageId, keys: &TestKeys, ms: &[MemberKey]) -> bool {
        for round in 0..1_000 {
            let asks = store.due(HostTime(round * RETRY_NS));
            let Some(&(to, ask, from)) = asks.iter().find(|a| a.1 == id) else { return store.holds(&id) };
            let Some((p, chunk)) = server.chunk(&ask, from, MAX_FETCH) else { return false };
            if store.on_chunk(to, p, from, chunk, HostTime(0), ms, keys).is_some() {
                return true;
            }
        }
        false
    }

    #[test]
    fn a_package_fetched_in_chunks_is_held_once_it_verifies() {
        let keys = TestKeys::new(1, 3);
        let ms = members(&keys, 3);
        let (p, intents) = pkg(&keys, 2, 1, 700);
        let mut b = Packages::default();
        let id = b.insert(p, intents.clone(), &ms, &keys).unwrap();
        let mut a = Packages::default();
        a.want(id, keys.key(2), &[]);
        assert!(fetch(&mut a, &b, id, &keys, &ms), "700 intents over three chunks");
        assert_eq!(a.get(&id), Some((p, intents)));
        assert!(!a.is_wanted(&id));
        // An empty package completes on its commitment alone.
        let (p0, none) = pkg(&keys, 1, 1, 0);
        let id0 = b.insert(p0, none, &ms, &keys).unwrap();
        a.want(id0, keys.key(1), &[]);
        assert!(fetch(&mut a, &b, id0, &keys, &ms));
    }

    #[test]
    fn a_bad_package_is_never_held_and_the_fetch_moves_to_the_next_holder() {
        let keys = TestKeys::new(2, 3);
        let ms = members(&keys, 3);
        let (p, mut intents) = pkg(&keys, 2, 1, 10);
        let good = intents.clone();
        intents[4].intent.payload = Bytes::from_static(b"tampered");
        let mut a = Packages::default();
        assert_eq!(a.insert(p, intents.clone(), &ms, &keys), Err(OfferError::Package(PackageError::BadIntent(4))));
        assert_eq!(a.insert(p, good.clone(), &[keys.key(0)], &keys), Err(OfferError::NotMember));
        // A server that serves the tampered intents: the partial is dropped, and the next ask goes to the next holder.
        let id = p.id();
        a.want(id, keys.key(2), &[keys.key(1)]);
        let asks = a.due(HostTime(0));
        assert_eq!(asks, vec![(keys.key(2), id, 0)]);
        assert_eq!(a.on_chunk(keys.key(2), p, 0, intents, HostTime(0), &ms, &keys), None);
        assert!(!a.holds(&id) && a.is_wanted(&id));
        let asks = a.due(HostTime(1));
        assert_eq!(asks, vec![(keys.key(1), id, 0)], "asked the next holder from the start");
        assert_eq!(a.on_chunk(keys.key(1), p, 0, good, HostTime(1), &ms, &keys), Some(id));
    }

    #[test]
    fn unsolicited_or_out_of_order_chunks_are_ignored() {
        let keys = TestKeys::new(3, 3);
        let ms = members(&keys, 3);
        let (p, intents) = pkg(&keys, 2, 1, 10);
        let mut a = Packages::default();
        let b = keys.key(2);
        assert_eq!(a.on_chunk(b, p, 0, intents.clone(), HostTime(0), &ms, &keys), None, "not wanted");
        assert!(!a.holds(&p.id()));
        a.want(p.id(), keys.key(2), &[]);
        // A commitment with a bad signature (it has the good one's id: the id doesn't cover it) starts nothing.
        let forged = SignedCommitment { p: p.p, sig: pe_seams::Signature([9; 64]) };
        assert_eq!(a.on_chunk(b, forged, 0, intents.clone(), HostTime(0), &ms, &keys), None);
        assert!(!a.holds(&p.id()));
        assert_eq!(a.on_chunk(b, p, 3, intents[3..].to_vec(), HostTime(0), &ms, &keys), None, "a gap");
        // Once a verified commitment started the partial, a chunk's own commitment bytes are only its id: a forged
        // one can't swap the kept commitment, and the intents are checked against the kept one at the end.
        assert_eq!(a.on_chunk(b, p, 0, intents, HostTime(0), &ms, &keys), Some(p.id()));
        let _ = Hash::of("unused", b"");
    }

    #[test]
    fn an_author_keeps_at_most_two_packages_the_oldest_generation_goes() {
        let keys = TestKeys::new(4, 2);
        let ms = members(&keys, 2);
        let mut a = Packages::default();
        let ids: Vec<PackageId> = (1..=3)
            .map(|g| {
                let (p, i) = pkg(&keys, 1, g, 3);
                a.insert(p, i, &ms, &keys).unwrap()
            })
            .collect();
        assert!(!a.holds(&ids[0]) && a.holds(&ids[1]) && a.holds(&ids[2]));
        assert_eq!(a.held_ids(8), vec![ids[2], ids[1]], "newest generation first");
    }

    #[test]
    fn a_package_an_m_needs_is_never_evicted_and_a_new_one_past_the_cap_is_refused() {
        // H1: an author can't push two newer packages to evict the one its accepted `M` needs.
        let keys = TestKeys::new(5, 2);
        let ms = members(&keys, 2);
        let mut a = Packages::default();
        let (p1, i1) = pkg(&keys, 1, 1, 3);
        let id1 = a.insert(p1, i1, &ms, &keys).unwrap();
        a.set_kept([id1].into_iter().collect());
        let (p2, i2) = pkg(&keys, 1, 2, 0);
        let id2 = a.insert(p2, i2, &ms, &keys).unwrap();
        let (p3, i3) = pkg(&keys, 1, 3, 0);
        let id3 = a.insert(p3, i3, &ms, &keys).unwrap();
        assert!(a.holds(&id1) && !a.holds(&id2) && a.holds(&id3), "the unneeded one went, the needed one stayed");
        a.set_kept([id1, id3].into_iter().collect());
        let (p4, i4) = pkg(&keys, 1, 4, 0);
        assert_eq!(a.insert(p4, i4.clone(), &ms, &keys), Err(OfferError::Busy));
        assert!(a.holds(&id1) && a.holds(&id3));
        // M1 on the fix: a newcomer that is needed itself is admitted past the cap (three accepted in one window).
        let id4 = p4.id();
        a.set_kept([id1, id3, id4].into_iter().collect());
        assert_eq!(a.insert(p4, i4, &ms, &keys), Ok(id4));
        assert!(a.holds(&id1) && a.holds(&id3) && a.holds(&id4), "a needed newcomer was refused or evicted another");
    }

    #[test]
    fn a_chunk_from_a_peer_not_asked_is_ignored_and_a_bad_intent_drops_the_partial_at_once() {
        // M2: a member that races chunks into another's fetch, or serves a bad intent first, can't stall it.
        let keys = TestKeys::new(6, 4);
        let ms = members(&keys, 4);
        let (p, intents) = pkg(&keys, 2, 1, 700);
        let id = p.id();
        let mut a = Packages::default();
        a.want(id, keys.key(2), &[keys.key(1)]);
        assert_eq!(a.due(HostTime(0)), vec![(keys.key(2), id, 0)]);
        let first = intents[..MAX_FETCH].to_vec();
        assert_eq!(a.on_chunk(keys.key(3), p, 0, first.clone(), HostTime(0), &ms, &keys), None);
        assert_eq!(a.due(HostTime(1)), vec![], "the racer's chunk started nothing: the ask still stands");
        // The asked holder's first chunk with a bad second intent: dropped at once, the next holder asked.
        let mut bad = first.clone();
        bad[1].intent.payload = Bytes::from_static(b"tampered");
        assert_eq!(a.on_chunk(keys.key(2), p, 0, bad, HostTime(1), &ms, &keys), None);
        assert_eq!(a.due(HostTime(2)), vec![(keys.key(1), id, 0)]);
        let mut good = Packages::default();
        good.insert(p, intents.clone(), &ms, &keys).unwrap();
        let (mut from, mut t) = (0u32, 3i64);
        while a
            .on_chunk(keys.key(1), p, from, good.chunk(&id, from, MAX_FETCH).unwrap().1, HostTime(t), &ms, &keys)
            .is_none()
        {
            let asks = a.due(HostTime(t));
            assert_eq!(asks.len(), 1);
            assert_eq!(asks[0].0, keys.key(1));
            from = asks[0].2;
            t += 1;
        }
        assert!(a.holds(&id));
    }

    #[test]
    fn an_unasked_push_lapses_without_an_m_or_when_a_newer_generation_comes() {
        // L1: an author that crashed mid-push and offers anew is not refused for good.
        let keys = TestKeys::new(7, 3);
        let ms = members(&keys, 3);
        let b = keys.key(2);
        let mut a = Packages::default();
        let (p1, i1) = pkg(&keys, 2, 1, 700);
        let (p2, i2) = pkg(&keys, 2, 2, 700);
        let (p3, i3) = pkg(&keys, 2, 3, 700);
        let push = |a: &mut Packages, p: SignedCommitment, i: &[SignedIntent], t: i64| {
            a.on_offer(b, p, i[..MAX_FETCH].to_vec(), HostTime(t), &ms, &keys)
        };
        assert_eq!(push(&mut a, p1, &i1, 0), None);
        assert_eq!(push(&mut a, p2, &i2, 0), None);
        assert!(a.is_wanted(&p2.id()) && !a.is_wanted(&p1.id()), "the newer generation replaced the older push");
        assert_eq!(push(&mut a, p3, &i3, 0), None);
        assert!(a.is_wanted(&p3.id()) && !a.is_wanted(&p2.id()));
        // Named by an `M`, a fetch stays; unnamed, it lapses after UNASKED_NS.
        let (q1, j1) = pkg(&keys, 1, 1, 700);
        assert_eq!(a.on_offer(keys.key(1), q1, j1[..MAX_FETCH].to_vec(), HostTime(0), &ms, &keys), None);
        a.needed(&q1.id());
        let _ = a.due(HostTime(UNASKED_NS));
        assert!(!a.is_wanted(&p3.id()), "unasked, no M: lapsed");
        assert!(a.is_wanted(&q1.id()), "named by an M: kept");
    }
}
