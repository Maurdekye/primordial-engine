//! Picking a joiner's donor (M2 F5 piece B; @fable-reviewer's design note "frame signatures replace the vote",
//! section 6.1 steps 2-3 and correction 1).
//!
//! A joiner takes the world from the member furthest forward that it is linked to. "Furthest forward" is the
//! highest next-stamp frame in each member's signed head announcement (v0.1.3 P2-3, [`Heads`]). That compares
//! frame numbers each member signed for itself, not clocks, so no machine's "now" is trusted. A joiner isn't a
//! member, so the member it dialled passes on the announcements it holds ([`crate::Node::announcements`]). Each is
//! checked against its author's key here.
//!
//! - **Kept:** an announcement from a candidate (a session member the joiner is linked to), signed by its author for
//!   this line, whose next-stamp frame is at most `limit`. That is the joiner's present plus the frame tolerance, the
//!   cap a member's own horizon puts on an announcement (node.rs). So a member that signs a far-future frame isn't
//!   picked first for good: it is skipped, as if it had announced nothing (the plan's Low, from @fable-reviewer).
//! - **Order:** the highest next-stamp frame first, ties by key. A candidate with no kept announcement comes after
//!   every one with an announcement, and the dialled member, if it announced nothing, last of all: it is the joiner's
//!   last resort. An announcement of the dialled member's own is checked and ordered like any other (design note 6.1
//!   step 3, 4e), and the dialled member always counts as a candidate: the joiner is linked to it by definition.
//! - **The dialled member is favoured among equals, as intended:** it signs its own announcement as it relays them,
//!   while the others' are up to 250 ms (the announcement period) plus a link's delay older. So among members equally
//!   far forward the dialled one comes first, and "ties by key" rarely decides. That is harmless, since the base is
//!   10 s back, and it saves the joiner a link.
//! - **Fallback:** when the donor's link drops, the caller drops it from the candidates and takes the next one.

use std::collections::BTreeMap;

use pe_seams::{Frame, LineId, MemberKey, Verifier};

use crate::codec::{Heads, heads_signing_bytes};

/// The joiner's candidate donors in the order to try them (module doc). `candidates` are the session's members the
/// joiner is linked to; `dialled` counts as one whether listed or not; `heads` are the announcements it holds, from
/// any source and in any order; `limit` is the highest next-stamp frame believed.
pub fn donors(
    line: LineId,
    candidates: &[MemberKey],
    dialled: MemberKey,
    heads: &[Heads],
    verifier: &dyn Verifier,
    limit: Frame,
) -> Vec<MemberKey> {
    let mut best: BTreeMap<MemberKey, Frame> = BTreeMap::new();
    for h in heads {
        let candidate = h.author == dialled || candidates.contains(&h.author);
        if !candidate || h.next > limit || best.get(&h.author).is_some_and(|n| *n >= h.next) {
            continue;
        }
        if verifier.verify(&h.author, &heads_signing_bytes(line, h), &h.sig) {
            best.insert(h.author, h.next);
        }
    }
    let mut ranked: Vec<(MemberKey, Frame)> = best.into_iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    let mut order: Vec<MemberKey> = ranked.into_iter().map(|(k, _)| k).collect();
    let mut silent: Vec<MemberKey> =
        candidates.iter().copied().filter(|k| *k != dialled && !order.contains(k)).collect();
    silent.sort();
    silent.dedup();
    order.extend(silent);
    if !order.contains(&dialled) {
        order.push(dialled);
    }
    order
}

#[cfg(test)]
mod tests {
    use pe_seams::test_util::TestKeys;
    use pe_seams::{ChainHead, ChainId, EntryRef, Hash, Signature, Signer};

    use super::*;

    const LINE: LineId = LineId(Hash([7; 32]));

    fn signed(keys: &TestKeys, i: usize, next: u64) -> Heads {
        let chains = vec![ChainHead {
            chain: ChainId(Hash([1; 32])),
            author: keys.key(i),
            seq: 3,
            entry: EntryRef(Hash([i as u8; 32])),
        }];
        let mut h = Heads { author: keys.key(i), next: Frame(next), back: Frame(0), chains, sig: Signature([0; 64]) };
        h.sig = keys.signer(i).sign(&heads_signing_bytes(LINE, &h));
        h
    }

    /// Plan B's first test: three members announcing 900, 1,200 and 1,100 give the 1,200 one first, then 1,100, then
    /// 900, whichever was dialled and in whatever order the announcements arrive.
    #[test]
    fn the_highest_signed_next_stamp_frame_is_the_donor() {
        let keys = TestKeys::new(51, 3);
        let all: Vec<MemberKey> = (0..3).map(|i| keys.key(i)).collect();
        let heads = [signed(&keys, 2, 1_100), signed(&keys, 0, 900), signed(&keys, 1, 1_200)];
        for dialled in 0..3 {
            let order = donors(LINE, &all, keys.key(dialled), &heads, &keys, Frame(2_000));
            assert_eq!(order, [keys.key(1), keys.key(2), keys.key(0)], "dialled {dialled}");
        }
        // Equal frames go by key.
        let tied = [signed(&keys, 2, 1_000), signed(&keys, 0, 1_000), signed(&keys, 1, 1_000)];
        let order = donors(LINE, &all, keys.key(0), &tied, &keys, Frame(2_000));
        assert_eq!(order, keys.sorted_keys());
    }

    /// Plan B's second test: an announcement whose signature doesn't check (changed after signing, signed by another
    /// key, or for another line) is ignored, so its author counts as having announced nothing. The author's genuine
    /// one still counts when both are held.
    #[test]
    fn a_forged_announcement_is_ignored() {
        let keys = TestKeys::new(52, 3);
        let all: Vec<MemberKey> = (0..3).map(|i| keys.key(i)).collect();
        let honest = [signed(&keys, 0, 1_000), signed(&keys, 1, 1_100)];
        let mut raised = signed(&keys, 2, 1_200);
        raised.next = Frame(1_900);
        let mut by_another = signed(&keys, 2, 1_900);
        by_another.sig = keys.signer(1).sign(&heads_signing_bytes(LINE, &by_another));
        let mut other_line = signed(&keys, 2, 1_900);
        other_line.sig = keys.signer(2).sign(&heads_signing_bytes(LineId(Hash([8; 32])), &other_line));
        for forged in [raised, by_another, other_line] {
            let heads = [honest[0].clone(), honest[1].clone(), forged.clone()];
            let order = donors(LINE, &all, keys.key(0), &heads, &keys, Frame(2_000));
            // Member 2 counts as silent: after member 0, which was dialled but announced.
            assert_eq!(order, [keys.key(1), keys.key(0), keys.key(2)], "{forged:?}");
            // Beside its author's genuine announcement, the forged one changes nothing.
            let heads = [honest[0].clone(), honest[1].clone(), forged, signed(&keys, 2, 1_050)];
            let order = donors(LINE, &all, keys.key(0), &heads, &keys, Frame(2_000));
            assert_eq!(order, [keys.key(1), keys.key(2), keys.key(0)]);
        }
    }

    /// The plan's Low: a member that signs a next-stamp frame past the joiner's present plus the frame tolerance is
    /// skipped, as if silent, rather than picked first for good. At the limit itself it still counts.
    #[test]
    fn a_next_stamp_frame_past_the_limit_is_skipped() {
        let keys = TestKeys::new(53, 3);
        let all: Vec<MemberKey> = (0..3).map(|i| keys.key(i)).collect();
        let heads = [signed(&keys, 0, 1_000), signed(&keys, 1, 1_100), signed(&keys, 2, u64::MAX)];
        let order = donors(LINE, &all, keys.key(0), &heads, &keys, Frame(1_200));
        assert_eq!(order, [keys.key(1), keys.key(0), keys.key(2)], "member 2 as if silent");
        let heads = [signed(&keys, 0, 1_000), signed(&keys, 1, 1_100), signed(&keys, 2, 1_200)];
        let order = donors(LINE, &all, keys.key(0), &heads, &keys, Frame(1_200));
        assert_eq!(order, [keys.key(2), keys.key(1), keys.key(0)]);
    }

    /// Plan B's third test: when the donor's link drops the next furthest forward is tried. Members that announced
    /// nothing come after those that did, and a dialled member that announced nothing is the last resort; an
    /// announcement from a key that isn't a candidate (not linked, or not a member) is ignored.
    #[test]
    fn the_fallback_order_when_the_donors_link_drops() {
        let keys = TestKeys::new(54, 5);
        let k = |i| keys.key(i);
        let heads =
            [signed(&keys, 1, 1_300), signed(&keys, 2, 1_200), signed(&keys, 3, 1_100), signed(&keys, 4, 1_400)];
        // Member 4 isn't linked; member 0 was dialled and announced nothing.
        let linked = [k(0), k(1), k(2), k(3)];
        assert_eq!(donors(LINE, &linked, k(0), &heads, &keys, Frame(2_000)), [k(1), k(2), k(3), k(0)]);
        // Member 1's link drops: 2 is next.
        let linked = [k(0), k(2), k(3)];
        assert_eq!(donors(LINE, &linked, k(0), &heads, &keys, Frame(2_000)), [k(2), k(3), k(0)]);
        // Member 3 announced nothing (its announcement isn't held): after 2, before the dialled member.
        let held = [heads[1].clone()];
        assert_eq!(donors(LINE, &linked, k(0), &held, &keys, Frame(2_000)), [k(2), k(3), k(0)]);
        // Only the dialled member is left, announced or not.
        assert_eq!(donors(LINE, &[k(0)], k(0), &heads, &keys, Frame(2_000)), [k(0)]);
        // The dialled member furthest forward comes first, listed among the candidates or not.
        let ahead = [heads[0].clone(), heads[1].clone(), signed(&keys, 0, 1_500)];
        assert_eq!(donors(LINE, &[k(1), k(2)], k(0), &ahead, &keys, Frame(2_000)), [k(0), k(1), k(2)]);
        assert_eq!(donors(LINE, &[], k(0), &heads, &keys, Frame(2_000)), [k(0)]);
    }
}
