//! The canonical trie over ids and their hashes (world-model.md 6.2): the world's objects, and a domain's static bodies
//! and groups under [`Node::Physics`]. Each node's hash is [`Node::hash`], and the shape follows from the ids alone.
//!
//! Tries share what they have in common: [`Trie::with`] makes the one after some changes from the one before, and hashes
//! only the nodes above a change (Isolation Invariance).

use std::cell::Cell;
use std::collections::BTreeSet;
use std::sync::{Arc, LazyLock};

use crate::ids::{Hash, Hasher, ObjectId};
use crate::replica::{Nibbles, Node};

/// A node of a trie with everything below it. An empty trie is no node: `None`, whose hash is [`Trie::root_hash`]'s.
#[derive(Debug)]
pub struct Trie {
    hash: Hash,
    /// A leaf's id; an inner node's prefix, and zeros after it.
    low: u128,
    kind: Kind,
}

#[derive(Debug)]
enum Kind {
    Leaf(Hash),
    /// `depth` is the prefix's length in nibbles. At least two children, by next nibble.
    Inner {
        depth: usize,
        children: Vec<(u8, Arc<Trie>)>,
    },
}

/// What [`build`] puts together, in id order: an entry, or a subtree that stays as it is.
enum Part {
    Entry(ObjectId, Hash),
    Kept(Arc<Trie>),
}

impl Part {
    fn low(&self) -> u128 {
        match self {
            Part::Entry(id, _) => id.to_u128(),
            Part::Kept(t) => t.low,
        }
    }
}

thread_local! {
    static HASHED: Cell<u64> = const { Cell::new(0) };
}

/// How many trie nodes this thread has made so far, each hashed once, for tests that a change costs its own paths alone.
/// Those hashed again for a check ([`Trie::holds`]) aren't in it.
#[doc(hidden)]
pub fn nodes_hashed() -> u64 {
    HASHED.with(Cell::get)
}

/// An id's nibble at `at` (0 is the highest).
fn nibble(id: u128, at: usize) -> u8 {
    ((id >> (4 * (Nibbles::MAX - 1 - at))) & 0xf) as u8
}

/// An id's first `depth` nibbles, and zeros after them.
fn head(id: u128, depth: usize) -> u128 {
    if depth == 0 { 0 } else { id & (u128::MAX << (4 * (Nibbles::MAX - depth))) }
}

/// The trie of `parts`: at least one, in id order, none beneath another.
fn build(mut parts: Vec<Part>) -> Arc<Trie> {
    if parts.len() == 1 {
        return match parts.pop().expect("one part") {
            Part::Entry(id, hash) => Trie::leaf(id, hash),
            Part::Kept(t) => t,
        };
    }
    let (first, last) = (parts[0].low(), parts[parts.len() - 1].low());
    assert!(first < last, "a trie's ids are in order, none twice");
    let depth = (first ^ last).leading_zeros() as usize / 4;
    let mut children: Vec<(u8, Arc<Trie>)> = Vec::new();
    while let Some(from) = parts.last().map(|p| nibble(p.low(), depth)) {
        let at = parts.partition_point(|p| nibble(p.low(), depth) < from);
        children.push((from, build(parts.split_off(at))));
    }
    children.reverse();
    Trie::inner(first, depth, children)
}

impl Trie {
    fn leaf(id: ObjectId, hash: Hash) -> Arc<Trie> {
        Trie::hashed(id.to_u128(), Kind::Leaf(hash))
    }

    fn inner(within: u128, depth: usize, children: Vec<(u8, Arc<Trie>)>) -> Arc<Trie> {
        Trie::hashed(head(within, depth), Kind::Inner { depth, children })
    }

    fn hashed(low: u128, kind: Kind) -> Arc<Trie> {
        HASHED.with(|h| h.set(h.get() + 1));
        let mut t = Trie { hash: Hash::ZERO, low, kind };
        t.hash = t.hash_of();
        debug_assert_eq!(Some(t.hash), t.node().hash());
        Arc::new(t)
    }

    /// [`Node::hash`] of [`Self::node`], without making one: every change of a trie takes it for each node above it.
    fn hash_of(&self) -> Hash {
        match &self.kind {
            Kind::Leaf(hash) => Hasher::new("pe.leaf").write_u128(self.low).write_hash(hash).finish(),
            Kind::Inner { depth, children } => {
                // The depth, the prefix two nibbles a byte, the mask, and up to 16 children.
                let mut bytes = [0; 1 + 16 + 2 + 16 * 32];
                let packed = depth.div_ceil(2);
                bytes[0] = *depth as u8;
                bytes[1..=packed].copy_from_slice(&self.low.to_be_bytes()[..packed]);
                let mask = children.iter().fold(0u16, |m, (n, _)| m | (1 << n));
                bytes[packed + 1..packed + 3].copy_from_slice(&mask.to_le_bytes());
                let mut len = packed + 3;
                for (_, child) in children {
                    bytes[len..len + 32].copy_from_slice(&child.hash.0);
                    len += 32;
                }
                Hash::of("pe.node", &bytes[..len])
            }
        }
    }

    /// The trie of `entries` (in id order, no id twice), every node made anew.
    pub fn new(entries: impl IntoIterator<Item = (ObjectId, Hash)>) -> Option<Arc<Trie>> {
        let parts: Vec<Part> = entries.into_iter().map(|(id, hash)| Part::Entry(id, hash)).collect();
        (!parts.is_empty()).then(|| build(parts))
    }

    /// `old` with `changes` made (in id order, no id twice): an entry set, or taken out with `None`, whether or not it was
    /// there. It's the trie [`Self::new`] gives for the entries then. Only the nodes above a change are hashed; every other
    /// subtree is `old`'s own.
    pub fn with(old: Option<&Arc<Trie>>, changes: &[(ObjectId, Option<Hash>)]) -> Option<Arc<Trie>> {
        assert!(changes.windows(2).all(|w| w[0].0 < w[1].0), "changes in id order, none twice");
        if changes.is_empty() {
            return old.cloned();
        }
        let entries = |changes: &[(ObjectId, Option<Hash>)]| -> Vec<Part> {
            changes.iter().filter_map(|&(id, hash)| Some(Part::Entry(id, hash?))).collect()
        };
        let Some(t) = old else {
            let parts = entries(changes);
            return (!parts.is_empty()).then(|| build(parts));
        };
        // The changes before this node's part of the ids, in it, and after it.
        let depth = t.depth();
        let from = changes.partition_point(|c| head(c.0.to_u128(), depth) < t.low);
        let to = changes.partition_point(|c| head(c.0.to_u128(), depth) <= t.low);
        let within = match (&t.kind, &changes[from..to]) {
            (_, []) => Some(t.clone()),
            (Kind::Leaf(was), [(_, now)]) => now.and_then(|now| match now == *was {
                true => Some(t.clone()),
                false => Some(Trie::leaf(ObjectId::from_u128(t.low), now)),
            }),
            (Kind::Leaf(_), _) => unreachable!("no id twice"),
            (Kind::Inner { children, .. }, mut changes) => {
                let mut kids: Vec<(u8, Arc<Trie>)> = Vec::with_capacity(children.len() + 1);
                for n in 0..16u8 {
                    let (mine, rest) = changes.split_at(changes.partition_point(|c| nibble(c.0.to_u128(), depth) <= n));
                    changes = rest;
                    let child = children.iter().find(|(c, _)| *c == n).map(|(_, c)| c);
                    kids.extend(Trie::with(child, mine).map(|c| (n, c)));
                }
                let same = kids.len() == children.len()
                    && kids.iter().zip(children).all(|(a, b)| a.0 == b.0 && Arc::ptr_eq(&a.1, &b.1));
                match kids.len() {
                    _ if same => Some(t.clone()),
                    0 => None,
                    // An inner node has two children at least: a single one takes its place.
                    1 => kids.pop().map(|(_, c)| c),
                    _ => Some(Trie::inner(t.low, depth, kids)),
                }
            }
        };
        let mut parts = entries(&changes[..from]);
        parts.extend(within.map(Part::Kept));
        parts.append(&mut entries(&changes[to..]));
        (!parts.is_empty()).then(|| build(parts))
    }

    /// This node's hash.
    pub fn hash(&self) -> Hash {
        self.hash
    }

    /// The hash of a trie, the empty one's included.
    pub fn root_hash(trie: Option<&Arc<Trie>>) -> Hash {
        static EMPTY: LazyLock<Hash> = LazyLock::new(|| Node::Empty.hash().expect("empty hashes"));
        trie.map_or_else(|| *EMPTY, |t| t.hash)
    }

    /// What `id` has here, if anything.
    pub fn get(trie: Option<&Arc<Trie>>, id: ObjectId) -> Option<Hash> {
        let (mut t, id) = (trie?, id.to_u128());
        loop {
            match &t.kind {
                Kind::Leaf(hash) => return (t.low == id).then_some(*hash),
                Kind::Inner { depth, children } => {
                    if head(id, *depth) != t.low {
                        return None;
                    }
                    t = &children.iter().find(|(n, _)| *n == nibble(id, *depth))?.1;
                }
            }
        }
    }

    /// This node as the tree gives it out.
    pub fn node(&self) -> Node {
        match &self.kind {
            Kind::Leaf(hash) => Node::Leaf { id: ObjectId::from_u128(self.low), object_hash: *hash },
            Kind::Inner { children, .. } => {
                Node::Inner { prefix: self.prefix(), children: children.iter().map(|(n, c)| (*n, c.hash)).collect() }
            }
        }
    }

    /// How many nibbles this node covers: all of a leaf's id, an inner node's prefix.
    fn depth(&self) -> usize {
        match self.kind {
            Kind::Leaf(_) => Nibbles::MAX,
            Kind::Inner { depth, .. } => depth,
        }
    }

    /// The nibbles this node covers.
    pub fn prefix(&self) -> Nibbles {
        Nibbles::new((0..self.depth()).map(|at| nibble(self.low, at)).collect()).expect("nibbles of an id")
    }

    /// The node covering `prefix` (6.5): the shallowest one whose own prefix starts with it. The nodes above it on the way
    /// down go to `path`.
    pub fn covering<'t>(&'t self, prefix: &Nibbles, path: &mut Vec<&'t Trie>) -> Option<&'t Trie> {
        let mine = self.prefix();
        if mine.starts_with(prefix) {
            return Some(self);
        }
        let Kind::Inner { children, .. } = &self.kind else { return None };
        if !prefix.starts_with(&mine) {
            return None;
        }
        let n = prefix.as_slice()[mine.len()];
        let (_, child) = children.iter().find(|(c, _)| *c == n)?;
        path.push(self);
        child.covering(prefix, path)
    }

    /// [`Self::covering`]'s node as the tree gives it out: `Empty` if no id starts with `prefix`.
    pub fn node_at(trie: Option<&Arc<Trie>>, prefix: &Nibbles) -> Node {
        trie.and_then(|t| t.covering(prefix, &mut Vec::new())).map_or(Node::Empty, Trie::node)
    }

    /// Whether the trie has exactly `hash` for `id` (`None`: no such entry), and every node on the way there is right: its
    /// hash made anew is the one it has, and it is where the shape puts it. For a check that goes round a kept trie: when it
    /// holds for each id the trie has and each id it should have, the trie is the one [`Self::new`] gives.
    pub fn holds(trie: Option<&Arc<Trie>>, id: ObjectId, hash: Option<Hash>) -> bool {
        let Some(mut t) = trie else { return hash.is_none() };
        let key = id.to_u128();
        loop {
            if t.node().hash() != Some(t.hash) {
                return false;
            }
            let (depth, children) = match &t.kind {
                Kind::Leaf(is) => return hash == (t.low == key).then_some(*is),
                Kind::Inner { depth, children } => (*depth, children),
            };
            if children.len() < 2 {
                return false;
            }
            let n = nibble(key, depth);
            let below = children.iter().find(|(c, _)| *c == n).filter(|_| head(key, depth) == t.low);
            let Some((_, child)) = below else { return hash.is_none() };
            if child.depth() <= depth || head(child.low, depth + 1) != head(key, depth + 1) {
                return false;
            }
            t = child;
        }
    }

    /// The first `most` ids after `after` (from the first with `None`), in order.
    pub fn ids_after(trie: Option<&Arc<Trie>>, after: Option<ObjectId>, most: usize) -> Vec<ObjectId> {
        let mut out = Vec::new();
        if let Some(t) = trie {
            t.collect_after(after.map(|id| id.to_u128()), most, &mut out);
        }
        out
    }

    fn collect_after(&self, after: Option<u128>, most: usize, out: &mut Vec<ObjectId>) {
        // The last id that could lie here.
        let last = self.low | !head(u128::MAX, self.depth());
        if out.len() >= most || after.is_some_and(|a| last <= a) {
            return;
        }
        match &self.kind {
            Kind::Leaf(_) => out.push(ObjectId::from_u128(self.low)),
            Kind::Inner { children, .. } => children.iter().for_each(|(_, c)| c.collect_after(after, most, out)),
        }
    }

    /// Every id at or beneath this node.
    pub fn ids(&self, out: &mut BTreeSet<ObjectId>) {
        match &self.kind {
            Kind::Leaf(_) => {
                out.insert(ObjectId::from_u128(self.low));
            }
            Kind::Inner { children, .. } => children.iter().for_each(|(_, c)| c.ids(out)),
        }
    }

    /// The ids that only one of the two tries has, or whose hash differs. Equal hashes are equal subtrees (a node's hash
    /// binds its prefix and children), so only the paths that differ are walked.
    pub fn diff(a: Option<&Arc<Trie>>, b: Option<&Arc<Trie>>, out: &mut BTreeSet<ObjectId>) {
        let (a, b) = match (a, b) {
            (Some(a), Some(b)) if a.hash == b.hash => return,
            (Some(a), Some(b)) => (a, b),
            (one, other) => return one.or(other).into_iter().for_each(|t| t.ids(out)),
        };
        // The one with the shorter prefix, and the other: beneath it, at the same place, or apart from it.
        let (up, down) = if a.depth() <= b.depth() { (a, b) } else { (b, a) };
        match &up.kind {
            Kind::Inner { depth, children } if head(down.low, *depth) == up.low => {
                let below = |n: u8| match &down.kind {
                    Kind::Inner { depth: d, children } if d == depth => {
                        children.iter().find(|(c, _)| *c == n).map(|(_, c)| c)
                    }
                    _ => (nibble(down.low, *depth) == n).then_some(down),
                };
                for n in 0..16u8 {
                    let child = children.iter().find(|(c, _)| *c == n).map(|(_, c)| c);
                    Trie::diff(child, below(n), out);
                }
            }
            _ => {
                up.ids(out);
                down.ids(out);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    /// Numbers from a fixed seed.
    fn numbers(mut seed: u64) -> impl FnMut() -> u128 {
        move || {
            seed = seed.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f);
            u128::from(seed >> 33)
        }
    }

    /// 200 ids with two or three nibbles somewhere and zeros between: neighbours differ early, late, or in between.
    fn close_ids(next: &mut impl FnMut() -> u128) -> Vec<ObjectId> {
        let mut ids: BTreeSet<ObjectId> = BTreeSet::new();
        for _ in 0..200 {
            let mut one = || (next() % 16) << ((next() % 32) * 4);
            ids.insert(ObjectId::from_u128(one() | one() | 1));
        }
        ids.into_iter().collect()
    }

    fn trie(of: &BTreeMap<ObjectId, Hash>) -> Option<Arc<Trie>> {
        Trie::new(of.iter().map(|(&id, &h)| (id, h)))
    }

    /// Every id has what it was given, and one that wasn't has nothing, however close.
    #[test]
    fn an_id_has_what_it_was_given() {
        let mut next = numbers(3);
        let of: BTreeMap<ObjectId, Hash> =
            close_ids(&mut next).into_iter().map(|id| (id, Hash([next() as u8; 32]))).collect();
        let t = trie(&of);
        for id in of.keys().copied().chain(close_ids(&mut next)) {
            assert_eq!(Trie::get(t.as_ref(), id), of.get(&id).copied(), "{id:?}");
        }
        assert_eq!(Trie::get(None, ObjectId::from_u128(1)), None);
    }

    /// A trie's hashes are those of the nodes it gives out, which another player hashes ([`Node::hash`]): in random tries of
    /// ids far apart and close together, at every depth. Red with the depth, the mask or a child left out, or the prefix
    /// packed the other way round.
    #[test]
    fn a_trie_s_hash_is_its_nodes_own() {
        fn compare(t: &Trie, depths: &mut BTreeSet<usize>) {
            assert_eq!(Some(t.hash_of()), t.node().hash());
            if let Kind::Inner { depth, children } = &t.kind {
                depths.insert(*depth);
                children.iter().for_each(|(_, child)| compare(child, depths));
            }
        }
        let (mut next, mut depths) = (numbers(11), BTreeSet::new());
        let any = |next: &mut dyn FnMut() -> u128| (0..5).fold(0, |x, _| x << 31 ^ next());
        for _ in 0..200 {
            let far = (0..next() % 40).map(|_| any(&mut next)).collect::<Vec<_>>();
            // One id, and it with a nibble changed at every other depth or so: a branch as deep as there is.
            let one = any(&mut next);
            let close = (0..32).filter(|_| next() % 2 == 0).map(|n| one ^ (1 << (4 * n))).collect::<Vec<_>>();
            let ids = far.into_iter().chain([one]).chain(close).map(ObjectId::from_u128);
            let of: BTreeMap<ObjectId, Hash> = ids.map(|id| (id, Hash::of("test", &next().to_le_bytes()))).collect();
            if let Some(t) = trie(&of) {
                compare(&t, &mut depths);
            }
        }
        assert_eq!(depths, (0..32).collect(), "at every depth");
        assert_eq!(Some(Trie::root_hash(None)), Node::Empty.hash());
    }

    /// The whole trie in words, to compare shapes and not only root hashes.
    fn every_node(t: Option<&Arc<Trie>>) -> Vec<Node> {
        let mut out: Vec<Node> = t.iter().map(|t| t.node()).collect();
        if let Some(Kind::Inner { children, .. }) = t.map(|t| &t.kind) {
            children.iter().for_each(|(_, c)| out.extend(every_node(Some(c))));
        }
        out
    }

    /// Entries set, changed and taken out over 400 rounds, a few at a time and now and then all: each trie, made from the
    /// one before, is the one made anew, and `diff` names what differs from ten rounds before.
    #[test]
    fn a_changed_trie_is_the_one_built_anew() {
        let mut next = numbers(0x9e37_79b9_7f4a_7c15);
        let ids = close_ids(&mut next);
        let mut now: BTreeMap<ObjectId, Hash> = BTreeMap::new();
        let mut kept: Option<Arc<Trie>> = None;
        let mut earlier = (now.clone(), kept.clone());
        for round in 0..400u128 {
            let mut changes: BTreeMap<ObjectId, Option<Hash>> = BTreeMap::new();
            if round % 97 == 96 {
                changes.extend(ids.iter().map(|&id| (id, None)));
            }
            for _ in 0..next() % 9 {
                let id = ids[(next() % ids.len() as u128) as usize];
                changes.insert(id, (!next().is_multiple_of(3)).then(|| Hash([(next() % 4) as u8; 32])));
            }
            for (&id, h) in &changes {
                match h {
                    Some(h) => now.insert(id, *h),
                    None => now.remove(&id),
                };
            }
            let changes: Vec<_> = changes.into_iter().collect();
            kept = Trie::with(kept.as_ref(), &changes);
            assert_eq!(every_node(kept.as_ref()), every_node(trie(&now).as_ref()), "round {round}");
            if (round + 1).is_multiple_of(10) {
                let mut differ = BTreeSet::new();
                Trie::diff(earlier.1.as_ref(), kept.as_ref(), &mut differ);
                let all = now.keys().chain(earlier.0.keys()).copied();
                let want: BTreeSet<ObjectId> = all.filter(|id| now.get(id) != earlier.0.get(id)).collect();
                assert_eq!(differ, want, "round {round}: what differs");
                earlier = (now.clone(), kept.clone());
            }
        }
    }

    /// (Isolation Invariance) One changed entry hashes the nodes above it, however many entries there are, and one set to
    /// what it was hashes none.
    #[test]
    fn a_change_hashes_the_nodes_above_it_alone() {
        let hashed = |n: u128| {
            // Ids as the game's: hashes, so the depth grows with the logarithm of their number.
            let id = |i: u128| {
                let h = Hash::of("t", &i.to_le_bytes()).0;
                ObjectId::from_u128(u128::from_le_bytes(h[..16].try_into().expect("16 bytes")))
            };
            let all: BTreeMap<ObjectId, Hash> = (0..n).map(|i| (id(i), Hash([1; 32]))).collect();
            let before = trie(&all).expect("entries");
            let from = nodes_hashed();
            let same = Trie::with(Some(&before), &[(id(7), Some(Hash([1; 32])))]).expect("entries");
            assert!(Arc::ptr_eq(&before, &same) && nodes_hashed() == from, "nothing changed");
            let changed = Trie::with(Some(&before), &[(id(7), Some(Hash([2; 32])))]).expect("entries");
            assert_ne!(changed.hash(), before.hash());
            nodes_hashed() - from
        };
        let (few, many) = (hashed(256), hashed(16_384));
        assert!(few >= 2 && many <= few + 3, "{few} nodes among 256 entries, {many} among 16,384");
    }

    /// Going round by [`Trie::ids_after`], each entry holds and none that isn't there does; a wrong value, an entry left
    /// over, one that's missing, a node with a stale hash and one with a single child are all found.
    #[test]
    fn a_wrong_entry_or_node_does_not_hold() {
        let mut next = numbers(7);
        let ids = close_ids(&mut next);
        let (left_out, held): (Vec<ObjectId>, Vec<ObjectId>) = ids.into_iter().partition(|_| next().is_multiple_of(5));
        let value = |id: ObjectId| Hash::of("t", &id.to_u128().to_le_bytes());
        let t = Trie::new(held.iter().map(|&id| (id, value(id))));
        let (mut at, mut seen) = (None, Vec::<ObjectId>::new());
        loop {
            let some = Trie::ids_after(t.as_ref(), at, 7);
            assert!(some.iter().all(|&id| Trie::holds(t.as_ref(), id, Some(value(id)))));
            seen.extend(&some);
            at = some.last().copied();
            if some.len() < 7 {
                break;
            }
        }
        assert_eq!(seen, held, "each once, in order");
        assert!(left_out.iter().all(|&id| Trie::holds(t.as_ref(), id, None)));
        assert!(!left_out.iter().any(|&id| Trie::holds(t.as_ref(), id, Some(value(id)))), "missing");
        assert!(!held.iter().any(|&id| Trie::holds(t.as_ref(), id, None)), "left over");
        assert!(!held.iter().any(|&id| Trie::holds(t.as_ref(), id, Some(Hash([9; 32])))), "a wrong value");
        assert!(Trie::holds(None, held[0], None) && !Trie::holds(None, held[0], Some(value(held[0]))));

        // Two pairs, one beneath each of the root's children.
        let four = [0x12_u128 << 120, 0x13 << 120, 0x52 << 120, 0x53 << 120].map(ObjectId::from_u128);
        let pair = |n: usize| Trie::new([n, n + 1].map(|i| (four[i], value(four[i])))).expect("two entries");
        let holds = |first: Arc<Trie>| {
            let t = Trie::inner(0, 0, vec![(1, first), (5, pair(2))]);
            four.map(|id| Trie::holds(Some(&t), id, Some(value(id))))
        };
        assert_eq!(holds(pair(0)), [true; 4]);
        let mut stale = Arc::try_unwrap(pair(0)).expect("the only one");
        stale.hash = Hash([9; 32]);
        assert_eq!(holds(Arc::new(stale)), [false, false, true, true], "a stale hash");
        let single = Trie::inner(four[0].to_u128(), 1, vec![(2, Trie::leaf(four[0], value(four[0])))]);
        assert_eq!(holds(single), [false, false, true, true], "one child");
    }

    /// A node is found by any prefix that leads to it, with the nodes above it, and `Empty` where no id lies.
    #[test]
    fn a_node_is_found_by_its_prefix() {
        let ids = [0x12_u128 << 120, 0x13 << 120, 0x5 << 124].map(ObjectId::from_u128);
        let t = Trie::new(ids.map(|id| (id, Hash([3; 32]))));
        let at = |n: &[u8]| Trie::node_at(t.as_ref(), &Nibbles::new(n.to_vec()).expect("nibbles"));
        assert_eq!(at(&[]), t.as_ref().expect("entries").node());
        assert!(
            matches!(at(&[1]), Node::Inner { prefix, children } if prefix.as_slice() == [1] && children.len() == 2)
        );
        assert_eq!(at(&[1, 2, 0]), Node::Leaf { id: ids[0], object_hash: Hash([3; 32]) });
        assert_eq!(at(&[5]), Node::Leaf { id: ids[2], object_hash: Hash([3; 32]) });
        assert_eq!((at(&[2]), at(&[1, 4]), at(&[5, 1])), (Node::Empty, Node::Empty, Node::Empty));
        let mut path = Vec::new();
        let leaf = t.as_ref().unwrap().covering(&Nibbles::of_id(ids[1]), &mut path).expect("there");
        assert_eq!((leaf.prefix(), path.len()), (Nibbles::of_id(ids[1]), 2));
        assert_eq!(Trie::root_hash(None), Node::Empty.hash().unwrap());
        assert_eq!(Trie::node_at(None, &Nibbles::default()), Node::Empty);
    }
}
