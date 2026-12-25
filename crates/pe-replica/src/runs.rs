//! A list that only ever grows at its end, for what each kept state has a copy of. Copies share it in parts, so one costs nothing
//! and the next entry a few; and who goes through many copies goes through each part once ([`SeenRuns`]).

use std::collections::HashMap;
use std::sync::Arc;

/// So many lie in one part.
const PART: usize = 16;

/// The list ([module docs](self)).
#[derive(Debug)]
pub struct Runs<T>(Option<Arc<Part<T>>>);

#[derive(Debug)]
struct Part<T> {
    /// [`PART`] of them, or fewer in the last one.
    of: Vec<T>,
    before: Option<Arc<Part<T>>>,
    /// How many there are up to its end.
    len: usize,
}

fn at<T>(p: &Arc<Part<T>>) -> usize {
    Arc::as_ptr(p) as usize
}

impl<T> Default for Runs<T> {
    fn default() -> Runs<T> {
        Runs(None)
    }
}

impl<T> Clone for Runs<T> {
    fn clone(&self) -> Runs<T> {
        Runs(self.0.clone())
    }
}

impl<T> Runs<T> {
    pub fn len(&self) -> usize {
        self.0.as_ref().map_or(0, |p| p.len)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_none()
    }

    pub fn last(&self) -> Option<&T> {
        self.0.as_ref()?.of.last()
    }

    /// The last part first.
    fn parts(&self) -> impl Iterator<Item = &Arc<Part<T>>> {
        std::iter::successors(self.0.as_ref(), |p| p.before.as_ref())
    }

    /// All of them, the first one first.
    pub fn iter(&self) -> impl Iterator<Item = &T> {
        let mut parts: Vec<&Arc<Part<T>>> = self.parts().collect();
        parts.reverse();
        parts.into_iter().flat_map(|p| &p.of)
    }

    /// Whether `is` holds for each. What `seen` knows of a part isn't asked again.
    pub fn all(&self, seen: &mut SeenRuns<T>, mut is: impl FnMut(&T) -> bool) -> bool {
        let mut new = Vec::new();
        let mut before = true;
        for p in self.parts() {
            if let Some((_, known)) = seen.of.get(&at(p)) {
                before = *known;
                break;
            }
            new.push(p);
        }
        seen.grew |= !new.is_empty();
        for p in new.into_iter().rev() {
            before = before && p.of.iter().all(&mut is);
            seen.of.insert(at(p), (Arc::clone(p), before));
        }
        before
    }
}

impl<T: Clone> Runs<T> {
    pub fn push(&mut self, x: T) {
        let len = self.len() + 1;
        match &mut self.0 {
            Some(p) if p.of.len() < PART => match Arc::get_mut(p) {
                Some(p) => {
                    p.of.push(x);
                    p.len = len;
                }
                None => {
                    let of = p.of.iter().cloned().chain([x]).collect();
                    self.0 = Some(Arc::new(Part { of, before: p.before.clone(), len }));
                }
            },
            last => *last = Some(Arc::new(Part { of: vec![x], before: last.take(), len })),
        }
    }
}

/// Of the parts that [`Runs::all`] came past, whether it held for all in them and before them. For one question alone.
#[derive(Debug)]
pub struct SeenRuns<T> {
    /// By where each lies: it is held here, so nothing else comes to lie there.
    of: HashMap<usize, (Arc<Part<T>>, bool)>,
    grew: bool,
}

impl<T> Default for SeenRuns<T> {
    fn default() -> SeenRuns<T> {
        SeenRuns { of: HashMap::new(), grew: false }
    }
}

impl<T> SeenRuns<T> {
    /// Where it didn't hold it may by now, and where it did it still does. What no list has any more goes.
    pub fn keep_what_held(&mut self) {
        if std::mem::take(&mut self.grew) {
            self.of.retain(|_, (p, held)| *held && Arc::strong_count(p) > 1);
        }
    }
}

impl<T: PartialEq> PartialEq for Runs<T> {
    fn eq(&self, o: &Runs<T>) -> bool {
        if self.len() != o.len() {
            return false;
        }
        // As many on both sides, so the parts have the same ends.
        for (a, b) in self.parts().zip(o.parts()) {
            if Arc::ptr_eq(a, b) {
                return true;
            }
            if a.of != b.of {
                return false;
            }
        }
        true
    }
}

impl<T: Eq> Eq for Runs<T> {}

/// One after the other: a long list let go of at once would go down into itself as deep as it has parts.
impl<T> Drop for Part<T> {
    fn drop(&mut self) {
        let mut before = self.before.take();
        while let Some(mut p) = before.and_then(Arc::into_inner) {
            before = p.before.take();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// It is the list that was put in, for every copy taken on the way, and two are the same if what is in them is. Red without the
    /// newest ones, and if a copy sees what was put in after it.
    #[test]
    fn every_copy_has_what_was_in_it() {
        let (mut runs, mut list) = (Runs::default(), Vec::new());
        let mut copies = vec![(runs.clone(), 0)];
        for x in 0..200u64 {
            runs.push(x);
            list.push(x);
            copies.push((runs.clone(), list.len()));
        }
        for (copy, n) in &copies {
            assert_eq!((copy.len(), copy.is_empty()), (*n, *n == 0));
            assert!(copy.iter().eq(&list[..*n]), "{n}");
            let mut anew = Runs::default();
            list[..*n].iter().for_each(|x| anew.push(*x));
            assert!(*copy == anew, "{n}: put in anew");
            if *n > 0 {
                let mut other = Runs::default();
                list[..*n].iter().for_each(|x| other.push(if *x == 0 { 1_000 } else { *x }));
                assert!(*copy != other, "{n}: another first one");
            }
        }
        assert!(copies[70].0 != copies[71].0);
        assert_eq!((copies[0].0.last(), copies[70].0.last()), (None, Some(&69)));
    }

    /// Three hundred copies of a long list are asked about: what they share is asked about once, and each has its own answer. Red if each
    /// copy is gone through by itself.
    #[test]
    fn what_copies_share_is_asked_about_once() {
        let mut runs = Runs::default();
        let mut copies = Vec::new();
        for x in 0..10_000u64 {
            runs.push(x);
            if x >= 9_700 {
                copies.push(runs.clone());
            }
        }
        for bad in [None, Some(5_000), Some(9_800), Some(9_999)] {
            let (mut seen, mut asked) = (SeenRuns::default(), 0);
            for copy in &copies {
                let all = copy.all(&mut seen, |x| {
                    asked += 1;
                    Some(*x) != bad
                });
                assert_eq!(all, bad.is_none_or(|b| copy.len() as u64 <= b), "{bad:?} in {}", copy.len());
            }
            assert!(asked <= 10_000 + copies.len() * PART, "{asked}");
        }
        // Asked once more nothing is, but where it didn't hold. Red if what held isn't kept, and if what didn't is.
        let (mut seen, mut asked, mut good) = (SeenRuns::default(), 0, 9_800);
        for turn in 0..3 {
            for copy in &copies {
                let all = copy.all(&mut seen, |x| {
                    asked += 1;
                    *x < good
                });
                assert_eq!(all, copy.len() as u64 <= good, "{turn}: {}", copy.len());
            }
            seen.keep_what_held();
            assert!(if turn == 0 { asked >= 9_800 } else { asked <= copies.len() * PART }, "{turn}: {asked}");
            (asked, good) = (0, 10_000);
        }
        assert_eq!(copies[299].iter().count(), 10_000);
        // From the longest to the shortest it is the same.
        let mut seen = SeenRuns::default();
        assert!(copies.iter().rev().all(|c| c.all(&mut seen, |x| *x != 9_999) == (c.len() < 10_000)));
    }

    /// A very long one goes without going down into itself. Red (it ends the test) without its own `drop`.
    #[test]
    fn a_long_one_can_go() {
        let mut runs = Runs::default();
        (0..5_000_000u64).for_each(|x| runs.push(x));
        let copy = runs.clone();
        drop(runs);
        assert_eq!(copy.len(), 5_000_000);
        drop(copy);
    }
}
