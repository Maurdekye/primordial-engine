//! (Regions, step 4; `43-a-place-gets-its-real-state.md` 5) The real states of cells that were used without them
//! ([`pe_world::World::real_states`]): this machine has some from its file, and gets those that it has to work with from whoever has one.
//!
//! - **The world says which copy it is,** by its hash and that of its bytes. What comes counts only once this machine has worked out that both
//!   are right, so it doesn't matter who gave it. The bytes are kept as they came: written anew they needn't be the same. Whoever gave another one isn't asked for that one again.
//! - **Whoever has it gives it,** also one who got it from somebody else.
//! - **It is kept as long as the world names it,** so a better copy that turns up takes the place of the one before.

use std::collections::{BTreeMap, BTreeSet};

use super::*;

/// How long one who hasn't got it isn't asked again.
const NOT_NOW: Duration = Duration::from_secs(30);

/// Which: the cell, the copy, and the hash of its bytes, which are kept and handed on as they came.
pub(super) type Which = (CellKey, Copied, Hash);

#[derive(Default)]
struct Wanted {
    /// Who was asked, while the answer is under way.
    asked: Option<MemberKey>,
    /// Who hasn't got it, and until when they aren't asked again.
    not: BTreeMap<MemberKey, HostTime>,
    /// Who gave another one for it.
    wrong: BTreeSet<MemberKey>,
}

#[derive(Default)]
pub(super) struct Copies {
    here: BTreeMap<Which, Bytes>,
    wanted: BTreeMap<Which, Wanted>,
    /// They came, from whom, and their hash isn't checked.
    unchecked: Vec<(Which, MemberKey, Bytes)>,
}

impl Copies {
    /// This machine has it, checked.
    pub fn put(&mut self, which: &Which, bytes: Bytes) {
        self.wanted.remove(which);
        self.here.insert(*which, bytes);
    }

    /// None is here, wanted or to be checked.
    pub fn is_empty(&self) -> bool {
        self.here.is_empty() && self.wanted.is_empty() && self.unchecked.is_empty()
    }

    pub fn get(&self, which: &Which) -> Option<&Bytes> {
        self.here.get(which)
    }

    /// A cell is to be worked out from it. Whether it is here already.
    pub fn want(&mut self, which: &Which) -> bool {
        let here = self.here.contains_key(which);
        if !here {
            self.wanted.entry(*which).or_default();
        }
        here
    }

    /// Those the world still names stay, here and wanted.
    pub fn keep(&mut self, names: impl Fn(&Which) -> bool) {
        let still = |w: &Which| names(w);
        self.here.retain(|k, _| still(k));
        self.wanted.retain(|k, _| still(k));
        self.unchecked.retain(|(w, ..)| still(w));
    }

    /// Asks one of `linked` for each that is wanted: `first`, who said that they have it, before the others. `ask` says whether it goes
    /// out.
    pub fn ask(
        &mut self,
        linked: &[MemberKey],
        first: impl Fn(&CellKey) -> Option<MemberKey>,
        now: HostTime,
        mut ask: impl FnMut(MemberKey, &Which) -> bool,
    ) {
        for (which, w) in &mut self.wanted {
            if w.asked.is_some_and(|m| !linked.contains(&m)) {
                w.asked = None;
            }
            w.not.retain(|_, until| now < *until);
            if w.asked.is_some() || self.unchecked.iter().any(|(u, ..)| u == which) {
                continue;
            }
            let may = |m: &MemberKey| linked.contains(m) && !w.not.contains_key(m) && !w.wrong.contains(m);
            let whom = first(&which.0).filter(may).or_else(|| linked.iter().copied().find(may));
            w.asked = whom.filter(|m| ask(*m, which));
        }
    }

    /// `by` gave something for it. How many were others than was said.
    pub fn came(&mut self, by: MemberKey, which: Which, bytes: Bytes) -> u64 {
        let Some(w) = self.wanted.get_mut(&which).filter(|w| w.asked == Some(by)) else { return 0 };
        w.asked = None;
        if Hash::plain(&bytes) != which.2 {
            w.wrong.insert(by);
            return 1;
        }
        self.unchecked.push((which, by, bytes));
        0
    }

    /// The one with these bytes, by what an answer says of it.
    pub fn named(&self, cell: &CellKey, step: u64, bytes: &Hash) -> Option<Which> {
        let all = self.here.keys().chain(self.wanted.keys());
        all.copied().find(|(c, copy, b)| c == cell && copy.step == step && b == bytes)
    }

    /// `by` hasn't got it; `later`: ask again in a while.
    pub fn didnt_come(&mut self, by: MemberKey, which: &Which, later: bool, now: HostTime) {
        if let Some(w) = self.wanted.get_mut(which).filter(|w| w.asked == Some(by)) {
            w.asked = None;
            w.not.insert(by, now.plus(if later { AGAIN } else { NOT_NOW }));
        }
    }

    /// Checks what came: `hash_of` says which hash a cell has in what was given for it, `None` if that is nothing at all. How many were
    /// others than was said.
    pub fn check(&mut self, mut hash_of: impl FnMut(&CellKey, &Bytes) -> Option<Hash>) -> u64 {
        let mut wrong = 0;
        for (which, by, bytes) in std::mem::take(&mut self.unchecked) {
            if hash_of(&which.0, &bytes) == Some(which.1.hash) {
                self.put(&which, bytes);
            } else if let Some(w) = self.wanted.get_mut(&which) {
                w.wrong.insert(by);
                wrong += 1;
            }
        }
        wrong
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: MemberKey = MemberKey([1; 32]);
    const B: MemberKey = MemberKey([2; 32]);
    const C: MemberKey = MemberKey([3; 32]);

    fn at(secs: u64) -> HostTime {
        HostTime(secs as i64 * 1_000_000_000)
    }

    fn which(x: i128, n: u8) -> Which {
        (CellKey { level: 0, c: [x, 0, 0] }, Copied { hash: Hash([n; 32]), step: 5 }, Hash::plain(&[n]))
    }

    /// What stands for a state here: its first byte says its hash.
    fn hash_of(_: &CellKey, b: &Bytes) -> Option<Hash> {
        Some(Hash([*b.first()?; 32]))
    }

    /// Whoever said it is asked first, one at a time, and then the others. What another one gives under its name never counts, and they
    /// aren't asked for it again. Red with what came counting unchecked.
    #[test]
    fn a_copy_counts_once_its_hash_is_checked() {
        let mut c = Copies::default();
        let w = which(1, 7);
        assert!(!c.want(&w));
        let ask = |c: &mut Copies, linked: &[MemberKey], now: u64| {
            let mut out = Vec::new();
            c.ask(
                linked,
                |_| Some(C),
                at(now),
                |m, x| {
                    assert_eq!(*x, w);
                    out.push(m);
                    true
                },
            );
            out
        };
        assert_eq!(ask(&mut c, &[A, B, C], 0), [C]);
        assert_eq!(ask(&mut c, &[A, B, C], 1), [], "one at a time");
        c.came(A, w, Bytes::from_static(&[7]));
        assert_eq!((c.check(hash_of), c.get(&w)), (0, None), "from somebody who wasn't asked");
        assert_eq!(c.came(C, w, Bytes::from_static(&[8])), 1, "other bytes than were named");
        assert_eq!((c.check(hash_of), c.get(&w)), (0, None));
        assert_eq!(ask(&mut c, &[A, B, C], 2), [A], "not the one who gave another");
        c.didnt_come(A, &w, false, at(3));
        assert_eq!(ask(&mut c, &[A, C], 4), []);
        assert_eq!(ask(&mut c, &[A, B, C], 4), [B]);
        assert_eq!(ask(&mut c, &[A, C], 40), [A], "one who left isn't waited for");
        assert_eq!(c.came(A, w, Bytes::from_static(&[7])), 0);
        assert_eq!(ask(&mut c, &[B], 40), [], "not before it is checked");
        assert_eq!(c.check(hash_of), 0);
        assert_eq!(c.get(&w), Some(&Bytes::from_static(&[7])));
        assert!(c.want(&w) && ask(&mut c, &[A, B, C], 80).is_empty(), "it is here");
    }

    /// (@engine-architect) The right bytes for what was named don't make it right: their own hash has to be the one that was said too. Red with
    /// the bytes' hash alone.
    #[test]
    fn a_copy_whose_own_hash_is_another_doesn_t_count() {
        let mut c = Copies::default();
        let w = (which(1, 7).0, which(1, 7).1, Hash::plain(&[8]));
        c.want(&w);
        c.ask(&[A], |_| None, at(0), |_, _| true);
        assert_eq!((c.came(A, w, Bytes::from_static(&[8])), c.check(hash_of), c.get(&w)), (0, 1, None));
    }

    /// Once the world names a better copy, the one before is neither kept nor asked for.
    #[test]
    fn only_what_the_world_names_is_kept() {
        let mut c = Copies::default();
        let (old, new, other) = (which(1, 7), which(1, 6), which(2, 7));
        c.put(&old, Bytes::from_static(&[7]));
        c.want(&other);
        c.keep(|w| *w == new || *w == other);
        assert!(c.get(&old).is_none() && !c.want(&new));
        c.keep(|w| *w == new);
        let mut asked = Vec::new();
        c.ask(
            &[A],
            |_| None,
            at(0),
            |_, w| {
                asked.push(*w);
                true
            },
        );
        assert_eq!(asked, [new]);
    }
}
