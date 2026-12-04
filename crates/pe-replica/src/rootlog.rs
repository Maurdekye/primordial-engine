//! Re-solve step 4, L4 piece 4: the live root log, what a masked job reads for the unreached part of its roots
//! (@engine-architect's option (A); the L4 plan's piece 4).
//!
//! A cut's root covers every object's leaf and the domain's `physics_global`. In a masked chase the unreached bodies
//! are parked at P0 and their records stay at K, so their part of a root at a cut c in K..P0 comes from this log: the
//! replaced history's.
//!
//! With [`crate::ReplicaConfig::masked_jobs`] on, every root the live history takes at a cut adds a record: the group
//! digests its `physics_global` composed ([`pe_physics::PhysicsWorld::physics_hash_and_groups`]) and the leaves its row
//! write refreshed, the objects written since the root before ([`crate::world::WorldModel::take_cut_leaves`]). So an
//! object's leaf at c is the newest record at or below c that lists it, or, listed by none since K, its leaf at K.
//!
//! Re-steps of an unscripted world take no root at a cut (E3's owed cuts), so a cut can lack a record: a job reads
//! such a cut from the ring keyframe there. A delta chains on the root before it on the same line, so a rollback to k
//! drops every record above k ([`RootLog::truncate_after`]): the restored world carries its stale marks since its last
//! root at or below k, and the next root's delta covers them. Like the entry log (C1), the log is exactly the replaced
//! history's: kept from the tail, charged and capped, reset at an import, and a swap splices the copy's own over the
//! frames the copy re-stepped.

use std::collections::BTreeMap;
use std::sync::Arc;

use pe_physics::GroupDigest;
use pe_seams::{Frame, Hash, ObjectId};

/// One taken root's record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CutRecord {
    /// Every group's digest at the cut, in key order.
    pub groups: Arc<Vec<GroupDigest>>,
    /// The objects written since the root before on this line, each with its leaf at the cut (`None`: gone), in id
    /// order.
    pub leaves: Arc<Vec<(ObjectId, Option<Hash>)>>,
    /// L4 (b), ruling E: the table rows keyed by an object that differ from `base`'s, as the root hashes them (a
    /// removed row as `None`), in table and key order.
    pub rows: Arc<Vec<crate::world::TableRowRec>>,
    /// The take these rows are (`None`: no take, a record the replica made itself, which nothing names), and the take
    /// they are a delta from (@fable-reviewer: records don't always arrive in frame order, so a record names its base
    /// rather than chaining on the one below it).
    pub take: Option<u64>,
    pub base: crate::world::RowsBaseRec,
}

impl CutRecord {
    fn bytes(&self) -> usize {
        let groups: usize = self.groups.iter().map(|g| 16 + 32 + 16 * g.members.len()).sum();
        let rows: usize = self.rows.iter().map(crate::world::TableRowRec::bytes).sum();
        groups + self.leaves.len() * (16 + 33) + rows + 64 + 32
    }
}

/// The live root log ([module docs](self)).
#[derive(Clone, Debug, Default)]
pub(crate) struct RootLog {
    cuts: BTreeMap<Frame, CutRecord>,
    bytes: usize,
}

impl RootLog {
    /// The root at cut `c` on the live line: its record replaces any older one there.
    pub fn record(&mut self, c: Frame, record: CutRecord) {
        self.bytes += record.bytes();
        if let Some(old) = self.cuts.insert(c, record) {
            self.bytes -= old.bytes();
        }
    }

    /// A rollback to `k`: the records above it were the replaced line's.
    pub fn truncate_after(&mut self, k: Frame) {
        let gone = self.cuts.split_off(&Frame(k.0 + 1));
        self.bytes -= gone.values().map(CutRecord::bytes).sum::<usize>();
    }

    /// Drops the records below `f`.
    pub fn trim_below(&mut self, f: Frame) {
        let keep = self.cuts.split_off(&f);
        self.bytes -= self.cuts.values().map(CutRecord::bytes).sum::<usize>();
        self.cuts = keep;
    }

    /// Drops the oldest record, returning the frame after it (the log's coverage then starts there).
    pub fn pop_oldest(&mut self) -> Option<Frame> {
        let (f, r) = self.cuts.pop_first()?;
        self.bytes -= r.bytes();
        Some(Frame(f.0 + 1))
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// The records in `[from, to)`, shared.
    pub fn slice(&self, from: Frame, to: Frame) -> RootLog {
        let mut out = RootLog::default();
        for (f, r) in self.cuts.range(from..to) {
            out.record(*f, r.clone());
        }
        out
    }

    /// The records in `[from, to)` become `other`'s there (a swapped-in copy re-stepped that history).
    pub fn splice(&mut self, from: Frame, to: Frame, other: &RootLog) {
        let mut above = self.cuts.split_off(&from);
        let rest = above.split_off(&to);
        self.bytes -= above.values().map(CutRecord::bytes).sum::<usize>();
        for (f, r) in other.cuts.range(from..to) {
            self.record(*f, r.clone());
        }
        for (f, r) in rest {
            self.cuts.insert(f, r);
        }
    }

    /// The record at cut `c`, if a root was taken there.
    pub fn at(&self, c: Frame) -> Option<&CutRecord> {
        self.cuts.get(&c)
    }

    /// The records in `(after, upto]`, oldest first.
    pub fn between(&self, after: Frame, upto: Frame) -> impl Iterator<Item = (Frame, &CutRecord)> {
        self.cuts.range(Frame(after.0 + 1)..=upto).map(|(f, r)| (*f, r))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(n: u8) -> CutRecord {
        let id = ObjectId::from_u128(u128::from(n) + 1);
        CutRecord {
            groups: Arc::new(vec![GroupDigest { key: id, members: vec![id], hash: [n; 32] }]),
            leaves: Arc::new(vec![(id, Some(Hash([n; 32])))]),
            rows: Arc::default(),
            take: Some(u64::from(n) + 1),
            base: crate::world::RowsBaseRec::Full,
        }
    }

    #[test]
    fn records_truncate_trim_splice_and_charge_their_bytes() {
        let mut log = RootLog::default();
        for c in [7, 14, 21, 28] {
            log.record(Frame(c), rec(c as u8));
        }
        let each = rec(0).bytes();
        assert_eq!(log.bytes(), 4 * each);
        log.record(Frame(14), rec(99));
        assert_eq!(log.bytes(), 4 * each, "a record replaces the one at its cut");
        log.truncate_after(Frame(20));
        assert_eq!(log.between(Frame(0), Frame(100)).map(|(f, _)| f.0).collect::<Vec<_>>(), [7, 14]);
        assert_eq!(log.bytes(), 2 * each);
        let mut copy = RootLog::default();
        for c in [7, 14, 21] {
            copy.record(Frame(c), rec(c as u8 + 50));
        }
        log.record(Frame(28), rec(28));
        log.splice(Frame(10), Frame(25), &copy);
        let got: Vec<(u64, u8)> = log.between(Frame(0), Frame(100)).map(|(f, r)| (f.0, r.groups[0].hash[0])).collect();
        assert_eq!(got, [(7, 7), (14, 64), (21, 71), (28, 28)], "the copy's records over [10, 25)");
        assert_eq!(log.bytes(), 4 * each);
        log.trim_below(Frame(14));
        assert_eq!(log.pop_oldest(), Some(Frame(15)));
        assert_eq!(log.bytes(), 2 * each);
        assert_eq!(log.slice(Frame(0), Frame(28)).between(Frame(0), Frame(100)).count(), 1);
    }
}
