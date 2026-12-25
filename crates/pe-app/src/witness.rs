//! A witness source for the wrappers that stand between the replica and the agreement's source (the coalescer's
//! [`crate::coalesce::Coalesced`], and the test replica's rewound source in `sim`): every [`EntrySource`] method
//! answers something no provided default does, so a wrapper that doesn't forward one shows up as a difference
//! (@fable-reviewer's Medium on the joiner refresh item: nothing asserted that `entries_held` reaches the replica
//! through them; the coordinator's ruling on the pe-app refresh row, piece (a)).

use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{
    ChainHead, ChainId, Class, Cut, CutRef, EntryRef, EntrySource, Frame, HostTime, LineId, SignedEntry, VoidReason,
};

/// The frame every per-frame read answers at; elsewhere the witness answers `None`.
pub const AT: Frame = Frame(5);

/// Answers that differ from every provided default, and a record of the call that changes the source.
pub struct Witness {
    entry: SignedEntry,
    /// The cut `entries_of_set` is asked at.
    cut: Cut,
    /// The last `keep_from` it was told. (The final cut and its retention call went in F6's cut retirement.)
    pub kept_tail: Option<Frame>,
}

impl Witness {
    /// The same witness each time, so one can be read beside another a wrapper borrows.
    pub fn new() -> Witness {
        let keys = TestKeys::new(17, 1);
        let entry = EntryBuilder::new(&keys, 0).next(Class::Input, AT, bytes::Bytes::from_static(b"witness"));
        let at = CutRef { line: LineId::origin(), height: 3, frame: Frame(8) };
        Witness { entry, cut: Cut { at, heads: Vec::new() }, kept_tail: None }
    }

    pub fn entry_ref(&self) -> EntryRef {
        self.entry.id()
    }

    /// A head on the witness entry's chain, for `entries_past`.
    pub fn head(&self) -> ChainHead {
        let e = &self.entry.entry;
        ChainHead { chain: e.chain, author: e.author, seq: e.seq, entry: self.entry.id() }
    }

    fn at(&self, frame: Frame) -> Option<Vec<SignedEntry>> {
        (frame == AT).then(|| vec![self.entry.clone()])
    }
}

impl EntrySource for Witness {
    fn entries_at(&self, frame: Frame) -> Option<&[SignedEntry]> {
        (frame == AT).then(|| std::slice::from_ref(&self.entry))
    }
    // Twice the entry: the default would answer it once.
    fn entries_of_set(&self, _cut: &Cut, frame: Frame) -> Option<Vec<SignedEntry>> {
        (frame == AT).then(|| vec![self.entry.clone(), self.entry.clone()])
    }
    fn kept_from(&self) -> Frame {
        Frame(2)
    }
    fn take_changed_from(&mut self) -> Option<Frame> {
        None
    }
    fn take_changed_before(&mut self) -> Option<Frame> {
        Some(Frame(1))
    }
    fn take_members_from(&mut self) -> Option<Frame> {
        Some(Frame(3))
    }
    fn member_changes(&self) -> Option<std::collections::BTreeSet<(ChainId, u64)>> {
        Some([(self.entry.entry.chain, 80)].into())
    }
    fn horizon(&self) -> Option<Frame> {
        Some(Frame(9))
    }
    fn keep_from(&mut self, tail: Frame) {
        self.kept_tail = Some(tail);
    }
    fn void_reason(&self, entry: &EntryRef) -> Option<VoidReason> {
        (*entry == self.entry.id()).then_some(VoidReason::BackStamped)
    }
    fn entries_spilled(&self, frame: Frame) -> Option<Vec<SignedEntry>> {
        self.at(frame)
    }
    // Not what the default would say of either frame ([`Witness::kept_from`], [`AT`]).
    fn keeps(&self, frame: Frame) -> bool {
        frame == Frame(1)
    }
    fn entries_held(&self, frame: Frame) -> Option<Vec<SignedEntry>> {
        self.at(frame)
    }
    // The heads' count and the bound in the answer, so a forward that changed either shows.
    fn entries_past(&self, heads: &[ChainHead], below: Frame) -> Option<Vec<(ChainId, u64, Frame)>> {
        Some(vec![(self.entry.entry.chain, 40 + heads.len() as u64, below)])
    }
    // The reads' count and the bound in the answer, as `entries_past`'s.
    fn entries_past_from(
        &self,
        reads: &[pe_seams::ChainRead],
        below: Frame,
    ) -> Option<Vec<(pe_seams::MemberKey, ChainId, u64, Frame)>> {
        Some(vec![(self.entry.entry.author, self.entry.entry.chain, 60 + reads.len() as u64, below)])
    }
    // The seq, chain and author in the answer, so a forward that changed any of them shows (@design-reviewer's low).
    fn path_id(&self, chain: &ChainId, author: &pe_seams::MemberKey, seq: u64) -> pe_seams::PathAt {
        let ours = *chain == self.entry.entry.chain && *author == self.entry.entry.author;
        match (ours, seq) {
            (true, 5) => pe_seams::PathAt::Entry(self.entry.id()),
            (true, _) => pe_seams::PathAt::Beyond,
            (false, _) => pe_seams::PathAt::Unknown,
        }
    }
    fn arrived_at(&self, entry: &EntryRef) -> Option<HostTime> {
        (*entry == self.entry.id()).then(|| HostTime::from_millis(77))
    }
    fn held_from(&self) -> Option<Frame> {
        Some(Frame(4))
    }
    // The range's width in the answer, and nothing on another chain, so a forward that changed any shows.
    fn voided_on(&self, chain: &ChainId, after: u64, through: u64) -> u64 {
        if *chain == self.entry.entry.chain { 100 + through.saturating_sub(after) } else { 0 }
    }
    fn held_on(&self, chain: &ChainId, after: u64, through: u64) -> u64 {
        if *chain == self.entry.entry.chain { 200 + through.saturating_sub(after) } else { 0 }
    }
    fn places_back(&self) -> Option<u64> {
        Some(300)
    }
}

/// The read-only methods on which `wrapped` (a wrapper around a [`Witness::new`]) answers otherwise than a witness
/// does, by name, in the trait's order.
pub fn differences(wrapped: &dyn EntrySource) -> Vec<&'static str> {
    let w = Witness::new();
    let ids = |v: Option<Vec<SignedEntry>>| v.map(|v| v.iter().map(|e| e.id()).collect::<Vec<_>>());
    let (e, heads) = (w.entry_ref(), [w.head()]);
    let mut out = Vec::new();
    let mut check = |name, same: bool| {
        if !same {
            out.push(name);
        }
    };
    check("entries_at", ids(wrapped.entries_at(AT).map(<[_]>::to_vec)) == ids(w.entries_at(AT).map(<[_]>::to_vec)));
    let cut = &w.cut;
    check("entries_of_set", ids(wrapped.entries_of_set(cut, AT)) == ids(w.entries_of_set(cut, AT)));
    check("kept_from", wrapped.kept_from() == w.kept_from());
    check("horizon", wrapped.horizon() == w.horizon());
    check("void_reason", wrapped.void_reason(&e) == w.void_reason(&e));
    check("entries_spilled", ids(wrapped.entries_spilled(AT)) == ids(w.entries_spilled(AT)));
    check("keeps", [1, 2].map(|f| wrapped.keeps(Frame(f))) == [true, false]);
    check("entries_held", ids(wrapped.entries_held(AT)) == ids(w.entries_held(AT)));
    check("entries_past", wrapped.entries_past(&heads, Frame(6)) == w.entries_past(&heads, Frame(6)));
    let reads = [pe_seams::ChainRead { chain: heads[0].chain, author: heads[0].author, after: 3, holes: vec![(1, 2)] }];
    check("entries_past_from", wrapped.entries_past_from(&reads, Frame(6)) == w.entries_past_from(&reads, Frame(6)));
    check(
        "path_id",
        wrapped.path_id(&heads[0].chain, &heads[0].author, 5) == w.path_id(&heads[0].chain, &heads[0].author, 5),
    );
    check("arrived_at", wrapped.arrived_at(&e) == w.arrived_at(&e));
    check("held_from", wrapped.held_from() == w.held_from());
    check("member_changes", wrapped.member_changes() == w.member_changes());
    let chain = heads[0].chain;
    check("voided_on", wrapped.voided_on(&chain, 2, 5) == w.voided_on(&chain, 2, 5));
    check("held_on", wrapped.held_on(&chain, 2, 5) == w.held_on(&chain, 2, 5));
    check("places_back", wrapped.places_back() == w.places_back());
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coalesce::{Coalesce, Coalesced};

    /// The coalescer's source forwards every read but `held_from`, which answers the coalescer's own hold (nothing
    /// held here), and passes the call that changes the source on.
    #[test]
    fn the_coalescer_s_source_forwards_every_read_to_the_agreement_s() {
        let mut w = Witness::new();
        let mut c = Coalesce::default();
        let mut s = Coalesced { inner: &mut w, coalesce: &mut c, stepped: Frame(6) };
        assert_eq!(differences(&s), vec!["held_from"], "every other read forwarded");
        assert_eq!(s.held_from(), None, "the coalescer holds nothing");
        assert_eq!(
            (s.take_changed_from(), s.take_changed_before(), s.take_members_from()),
            (None, Some(Frame(1)), Some(Frame(3))),
            "what came from before the start, and who is a member, passed on"
        );
        s.keep_from(Frame(2));
        assert_eq!(w.kept_tail, Some(Frame(2)));
    }
}
