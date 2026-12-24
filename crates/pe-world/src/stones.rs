//! What deleted objects leave ([`Tombstone`]), found by object, by delete and by when it ends, so that nothing goes over
//! all of them: a frame with nothing to drop looks at one number, an undelete at its own delete's, and a delete copies
//! none of the others.

use std::collections::BTreeMap;
use std::ops::Deref;
use std::sync::Arc;

use pe_core::idmap::ArcRow;
use pe_core::{EntryRef, Frame, IdMap, ObjectId};
use pe_sim::{ComponentId, Registry};

use crate::by_object::Named;
use crate::components::ids;
use crate::script::SCRIPT_ID_FLOOR;
use crate::world::Tombstone;

/// The world's tombstones, by object. Reading is the map's own; writing goes through the methods here, which keep the
/// other ways of finding one in step. Those are no state: never hashed, saved or sent.
#[derive(Clone, Debug, Default)]
pub struct Stones {
    map: IdMap<Arc<Tombstone>>,
    /// The objects of each deleting entry, under the first half of its hash ([`half`]). World logic's deletes all have
    /// the zero entry.
    by: IdMap<Arc<BTreeMap<EntryRef, IdMap<()>>>>,
    /// The objects whose tombstones end at each frame, under its number ([`at`]).
    ends: IdMap<Arc<IdMap<()>>>,
    /// The objects whose tombstones hold a row or a mode of a script's component, or a hand's row, by that component.
    /// A new version of a script changes the first, a leave drops its own of the second.
    named: Named,
    /// The sum of the entries' lengths in the table's record ([`crate::tree::stone_len`]) under this registry, from the
    /// first [`Stones::keep_len`] on.
    len: Option<(Arc<Registry>, usize)>,
}

impl ArcRow for Tombstone {
    type Sum = ();
    fn sum(&self) {}
}

impl Deref for Stones {
    type Target = IdMap<Arc<Tombstone>>;

    fn deref(&self) -> &Self::Target {
        &self.map
    }
}

impl FromIterator<(ObjectId, Tombstone)> for Stones {
    fn from_iter<I: IntoIterator<Item = (ObjectId, Tombstone)>>(stones: I) -> Stones {
        let mut out = Stones::default();
        for (id, t) in stones {
            out.insert(id, t);
        }
        out
    }
}

impl Stones {
    pub fn insert(&mut self, id: ObjectId, t: Tombstone) {
        self.put(id, Arc::new(t));
    }

    pub(crate) fn put(&mut self, id: ObjectId, t: Arc<Tombstone>) {
        self.remove(&id);
        let mut by = self.by.get(&half(&t.by)).cloned().unwrap_or_default();
        Arc::make_mut(&mut by).entry(t.by).or_default().insert(id, ());
        self.by.insert(half(&t.by), by);
        let mut ends = self.ends.get(&at(t.expires)).cloned().unwrap_or_default();
        Arc::make_mut(&mut ends).insert(id, ());
        self.ends.insert(at(t.expires), ends);
        for c in named(&t) {
            self.named.add(c, id);
        }
        if let Some((reg, n)) = &mut self.len {
            *n += crate::tree::stone_len(reg, &t);
        }
        self.map.insert(id, t);
    }

    pub fn remove(&mut self, id: &ObjectId) -> Option<Arc<Tombstone>> {
        let t = self.map.remove(id)?;
        let mut by = self.by.get(&half(&t.by)).cloned().unwrap_or_default();
        let entries = Arc::make_mut(&mut by);
        if let Some(ids) = entries.get_mut(&t.by) {
            ids.remove(id);
            if ids.is_empty() {
                entries.remove(&t.by);
            }
        }
        if by.is_empty() {
            self.by.remove(&half(&t.by))
        } else {
            self.by.insert(half(&t.by), by)
        };
        let mut ends = self.ends.get(&at(t.expires)).cloned().unwrap_or_default();
        Arc::make_mut(&mut ends).remove(id);
        if ends.is_empty() {
            self.ends.remove(&at(t.expires))
        } else {
            self.ends.insert(at(t.expires), ends)
        };
        for c in named(&t) {
            self.named.remove(c, *id);
        }
        if let Some((reg, n)) = &mut self.len {
            *n -= crate::tree::stone_len(reg, &t);
        }
        Some(t)
    }

    /// Writes `id`'s tombstone with `f`. `None`, writing nothing, if it has none.
    pub fn change<R>(&mut self, id: &ObjectId, f: impl FnOnce(&mut Tombstone) -> R) -> Option<R> {
        let mut t = self.remove(id)?;
        let out = f(Arc::make_mut(&mut t));
        self.put(*id, t);
        Some(out)
    }

    /// Whether [`Stones::expire`] would drop any at `frame`.
    pub fn due(&self, frame: Frame) -> bool {
        self.ends.keys().next().is_some_and(|f| *f <= at(frame))
    }

    /// Drops the tombstones that end at or before `frame`.
    pub fn expire(&mut self, frame: Frame) {
        let first = |s: &Stones| s.ends.iter().next().map(|(f, ids)| (*f, Arc::clone(ids)));
        while let Some((f, ids)) = first(self).filter(|(f, _)| *f <= at(frame)) {
            for id in ids.keys() {
                // Its own row says when it ends: this is only a way to it, and a wrong one mustn't change the state.
                if self.map.get(id).is_some_and(|t| t.expires <= frame) {
                    self.remove(id);
                }
            }
            // Gone with its last one, unless a wrong one was named there: a fault, which mustn't hold this up.
            self.ends.remove(&f);
        }
    }

    /// Whether the ways of finding `id`'s tombstone `t` all lead to it.
    fn fits(&self, id: ObjectId, t: &Tombstone) -> bool {
        self.by.get(&half(&t.by)).and_then(|e| e.get(&t.by)).is_some_and(|ids| ids.contains_key(&id))
            && self.ends.get(&at(t.expires)).is_some_and(|ids| ids.contains_key(&id))
            && named(t).all(|c| self.named.holds(c, id))
    }

    /// The same tombstones, with the ways of finding them made anew.
    pub(crate) fn made_anew(&self) -> Stones {
        let mut out = Stones::default();
        for (id, t) in self.map.iter() {
            out.put(*id, Arc::clone(t));
        }
        if let Some((reg, _)) = &self.len {
            out.keep_len(reg);
        }
        out
    }

    /// The objects `entry` deleted, in id order.
    pub fn of_delete(&self, entry: &EntryRef) -> impl Iterator<Item = (ObjectId, &Tombstone)> {
        let ids = self.by.get(&half(entry)).and_then(|entries| entries.get(entry));
        ids.into_iter().flat_map(|ids| ids.keys()).map(move |id| (*id, &*self.map[id]))
    }

    /// The tombstones with a row or a mode of any of `components`, each a script's or [`ids::HAND`], in id order.
    pub(crate) fn with(&self, components: &[ComponentId]) -> impl Iterator<Item = (ObjectId, &Tombstone)> {
        debug_assert!(components.iter().all(|c| is_named(*c)), "no others are kept: {components:?}");
        self.named.of_any(components).into_iter().map(|id| (id, &*self.map[&id]))
    }

    /// The entries' lengths in the table's record under `reg`, summed: the kept sum, or over all of them where none is
    /// kept under this registry.
    pub fn entries_len(&self, reg: &Arc<Registry>) -> usize {
        match &self.len {
            Some((r, n)) if Arc::ptr_eq(r, reg) => *n,
            _ => self.map.values().map(|t| crate::tree::stone_len(reg, t)).sum(),
        }
    }

    /// [`Stones::with`] for any components: all of them where one isn't kept.
    pub(crate) fn with_any(&self, components: &[ComponentId]) -> Vec<ObjectId> {
        if components.iter().all(|c| is_named(*c)) {
            self.with(components).map(|(id, _)| id).collect()
        } else {
            self.map.keys().copied().collect()
        }
    }

    /// Keeps [`Stones::entries_len`] under `reg` from here on. Goes over all of them once, and after a change of the
    /// registry over those with a component it has otherwise.
    pub fn keep_len(&mut self, reg: &Arc<Registry>) {
        let n = match &self.len {
            Some((r, _)) if Arc::ptr_eq(r, reg) => return,
            Some((r, n)) => {
                let changed = self.with_any(&reg.differ(r));
                let sum =
                    |reg: &Registry| changed.iter().map(|id| crate::tree::stone_len(reg, &self.map[id])).sum::<usize>();
                *n + sum(reg) - sum(r)
            }
            None => self.entries_len(reg),
        };
        self.len = Some((Arc::clone(reg), n));
    }
}

/// A check that goes round during play ([`Round::step`]): do the ways of finding a tombstone, and the kept sum of their
/// lengths, agree with the tombstones? It goes over a copy from the round's start, so what comes and goes meanwhile doesn't
/// disturb the sums. No state.
#[derive(Clone, Debug, Default)]
pub(crate) struct Round {
    of: Stones,
    after: ObjectId,
    len: usize,
    named: usize,
    /// The ends, and the tombstones they name: each counted at the first it names.
    ends: (usize, usize),
    /// The same for the deletes, and for the keys they lie under ([`half`]) with the deletes there.
    deletes: (usize, usize),
    halves: (usize, usize),
}

impl Round {
    /// Looks at the next `most` tombstones, of `now` where a round begins. How many it looked at, and how many differences
    /// it found: any is a fault.
    pub fn step(&mut self, now: &Stones, most: usize) -> (u64, u64) {
        if self.after.is_none() {
            *self = Round { of: now.clone(), ..Round::default() };
        }
        let (mut seen, mut wrong, mut last) = (0, 0, ObjectId::NONE);
        for (&id, t) in self.of.map.iter_after(self.after).take(most) {
            (seen, last) = (seen + 1, id);
            wrong += u64::from(!self.of.fits(id, t));
            self.len += self.of.len.as_ref().map_or(0, |(reg, _)| crate::tree::stone_len(reg, t));
            self.named += named(t).collect::<std::collections::BTreeSet<_>>().len();
            let first = |ids: &IdMap<()>| ids.keys().next() == Some(&id);
            if let Some(ids) = self.of.ends.get(&at(t.expires)).filter(|ids| first(ids)) {
                self.ends = (self.ends.0 + 1, self.ends.1 + ids.len());
            }
            let here = self.of.by.get(&half(&t.by));
            if let Some((here, ids)) = here.and_then(|h| Some((h, h.get(&t.by).filter(|ids| first(ids))?))) {
                self.deletes = (self.deletes.0 + 1, self.deletes.1 + ids.len());
                if here.keys().next() == Some(&t.by) {
                    self.halves = (self.halves.0 + 1, self.halves.1 + here.len());
                }
            }
        }
        self.after = last;
        if seen < most as u64 {
            // The end: no way leads to more than there are, and the sum is theirs. Counted on the way, so it costs no
            // more after many deletes: only the components are gone over here.
            let (of, n) = (&self.of, self.of.map.len());
            let same = [
                self.ends == (of.ends.len(), n),
                self.deletes == (self.halves.1, n),
                self.halves.0 == of.by.len(),
                of.named.total() == self.named,
            ];
            wrong += same.into_iter().filter(|same| !same).count() as u64;
            wrong += u64::from(self.of.len.as_ref().is_some_and(|(_, n)| *n != self.len));
            *self = Round::default();
        }
        (seen, wrong)
    }
}

/// Whether [`Stones::with`] finds the tombstones with a row of `c`.
fn is_named(c: ComponentId) -> bool {
    c == ids::HAND || c.0 >= SCRIPT_ID_FLOOR
}

fn named(t: &Tombstone) -> impl Iterator<Item = ComponentId> + '_ {
    let rows = t.rows.iter().map(|(c, ..)| *c);
    rows.chain(t.modes.iter().map(|(k, _)| k.component)).filter(|c| is_named(*c))
}

/// The key of `by`: hashes that share a half share its row there.
fn half(entry: &EntryRef) -> ObjectId {
    ObjectId::from_u128(u128::from_be_bytes(entry.0.0[..16].try_into().expect("16 bytes")))
}

/// The key of `ends`: in the frames' order.
fn at(frame: Frame) -> ObjectId {
    ObjectId::from_u128(u128::from(frame.0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use pe_core::Hash;
    use pe_core::coords::PosRow;

    fn oid(n: u128) -> ObjectId {
        ObjectId::from_u128(n)
    }

    fn script(n: u8) -> ComponentId {
        ComponentId(SCRIPT_ID_FLOOR + u128::from(n % 3))
    }

    fn stone(by: u8, expires: u64, with_parent: bool) -> Tombstone {
        Tombstone {
            by: EntryRef(Hash([by; 32])),
            frame: Frame(1),
            expires: Frame(expires),
            parent: with_parent.then(|| oid(3)),
            place: 0,
            owner: None,
            world: None,
            node: pe_sim::Node::default(),
            rows: vec![(script(by), vec![0; size_of::<PosRow>()], pe_sim::RowVersion::default())],
            modes: vec![],
        }
    }

    /// The check that goes round finds a way that is missing or leads to nothing, and a wrong sum, each in one round; made
    /// anew they are right again. Nothing is found where nothing is wrong, also while others come and go.
    #[test]
    fn a_round_finds_what_no_longer_agrees() {
        let reg = Arc::new(Registry::new());
        let mut right = Stones::default();
        right.keep_len(&reg);
        for n in 0..50u8 {
            right.insert(oid(1 + u128::from(n)), stone(n % 4, 10 + u64::from(n % 7), n % 2 == 0));
        }
        let round = |s: &mut Stones, change: bool| {
            let mut r = Round::default();
            let (mut seen, mut wrong) = (0, 0);
            for step in 0..13 {
                let (a, b) = r.step(s, 4);
                (seen, wrong) = (seen + a, wrong + b);
                if change {
                    s.remove(&oid(1 + step));
                    s.insert(oid(100 + step), stone(1, 9, false));
                }
            }
            assert!(r.after.is_none(), "one round");
            assert_eq!(seen, 50);
            wrong
        };
        assert_eq!((round(&mut right.clone(), false), round(&mut right.clone(), true)), (0, 0));
        let id = oid(7);
        let t = right.get(&id).cloned().expect("a tombstone");
        let without = |ids: &Arc<IdMap<()>>| {
            let mut ids = (**ids).clone();
            ids.remove(&id);
            Arc::new(ids)
        };
        type Fault<'a> = (&'a str, &'a dyn Fn(&mut Stones));
        let faults: [Fault<'_>; 8] = [
            ("its end is missing", &|s| {
                let ids = without(&s.ends[&at(t.expires)]);
                s.ends.insert(at(t.expires), ids);
            }),
            ("an end leads to nothing", &|s| {
                s.ends.insert(at(Frame(99)), Arc::new([(oid(1000), ())].into_iter().collect()));
            }),
            ("its end is named too early", &|s| {
                s.ends.insert(at(Frame(2)), Arc::new([(id, ())].into_iter().collect()));
            }),
            ("a delete leads to nothing", &|s| {
                let by = EntryRef(Hash([77; 32]));
                let ids: IdMap<()> = [(oid(1000), ())].into_iter().collect();
                s.by.insert(half(&by), Arc::new([(by, ids)].into_iter().collect()));
            }),
            ("a delete leads to one too many", &|s| {
                let mut by = (*s.by[&half(&t.by)]).clone();
                by.get_mut(&t.by).expect("its delete").insert(oid(1), ());
                s.by.insert(half(&t.by), Arc::new(by));
            }),
            ("its delete is missing", &|s| {
                let mut by = (*s.by[&half(&t.by)]).clone();
                by.get_mut(&t.by).expect("its delete").remove(&id);
                s.by.insert(half(&t.by), Arc::new(by));
            }),
            ("its component is missing", &|s| named(&t).for_each(|c| s.named.remove(c, id))),
            ("the sum is wrong", &|s| s.len.as_mut().expect("kept").1 += 1),
        ];
        for (what, fault) in faults {
            let mut s = right.clone();
            fault(&mut s);
            assert!(round(&mut s, false) > 0, "{what}");
            assert_eq!(round(&mut s.made_anew(), false), 0, "{what}: made anew");
            s.expire(Frame(5));
            assert!(s.keys().eq(right.keys()), "{what}: none ends before its own row says");
            s.expire(Frame(200));
            assert!(s.ends.is_empty(), "{what}: it holds nothing up");
        }
    }

    /// Whatever is put in, changed, taken out and dropped, the ways of finding one and the sum are those of going over all.
    #[test]
    fn what_is_kept_beside_the_map_is_what_going_over_it_gives() {
        let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = move |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        let mut reg = Arc::new(Registry::new());
        let mut s = Stones::default();
        let mut now = 0;
        for step in 0..600 {
            let id = oid(1 + u128::from(next(40)));
            match next(6) {
                0..=2 => s.insert(id, stone(next(5) as u8, now + 1 + next(20), next(2) == 0)),
                3 => {
                    let had = s.contains_key(&id);
                    assert_eq!(s.remove(&id).is_some(), had);
                }
                4 => {
                    s.change(&id, |t| {
                        t.expires.0 += 1;
                        t.parent = t.parent.xor(Some(oid(3)));
                    });
                }
                _ => {
                    now += next(4);
                    let left: Vec<ObjectId> = s.iter().filter(|(_, t)| t.expires.0 > now).map(|(id, _)| *id).collect();
                    assert_eq!(s.due(Frame(now)), left.len() < s.len());
                    s.expire(Frame(now));
                    assert!(s.keys().eq(&left), "step {step}");
                }
            }
            for by in 0..5 {
                let by = EntryRef(Hash([by; 32]));
                let all: Vec<ObjectId> = s.iter().filter(|(_, t)| t.by == by).map(|(id, _)| *id).collect();
                assert_eq!(s.of_delete(&by).map(|(id, _)| id).collect::<Vec<_>>(), all, "step {step}");
            }
            for n in 0..3 {
                let c = [script(n)];
                let all: Vec<ObjectId> = s.iter().filter(|(_, t)| t.rows[0].0 == c[0]).map(|(id, _)| *id).collect();
                assert_eq!(s.with(&c).map(|(id, _)| id).collect::<Vec<_>>(), all, "step {step}");
            }
            // A registry that knows more of the rows' components, now and then.
            if step % 150 == 149 {
                let id = script((step / 150) as u8);
                // A position is shorter in the record than in its row.
                let field = pe_sim::FieldDesc::new("v", pe_sim::FieldKind::Pos, 0, 1);
                let desc = pe_sim::ComponentDesc::new(id, "c", vec![field]).expect("a component");
                Arc::make_mut(&mut reg).register(desc).expect("registered");
            }
            let sum: usize = s.values().map(|t| crate::tree::stone_len(&reg, t)).sum();
            s.keep_len(&reg);
            assert_eq!(s.len.as_ref().map(|l| l.1), Some(sum), "step {step}");
            let other = Arc::new(Registry::new());
            let sum: usize = s.values().map(|t| crate::tree::stone_len(&other, t)).sum();
            assert_eq!(s.entries_len(&other), sum, "step {step}: under a registry it isn't kept for");
        }
    }
}
