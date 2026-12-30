//! A sorted map by [`ObjectId`] whose copies share what they have in common ([`IdMap`]): what a saved state is made of,
//! so that saving, going back and comparing cost what changed and never what the world holds (Isolation Invariance).
//!
//! It is a binary radix tree over an id's bits, from the highest. Up to [`LEAF_ROWS`] rows are one leaf; more are split at
//! the first bit in which their ids differ. [`BITS`] levels of splits lie together in one node (a branch), and the
//! branches are cut at fixed places of the id (bits 0 and 1, bits 2 and 3, and so on), whatever was skipped above. So:
//! - **the shape follows from the set of ids alone**, never from the order of the edits: two maps with the same ids
//!   have the same nodes, on every machine;
//! - **an edit makes new nodes on its own path only**, a branch it adds near the root included (the cuts below stay);
//! - **the depth is at most 64**, whatever ids there are (made to share a prefix included: a branch goes straight to the
//!   bits that differ);
//! - **a clone is one pointer**; an edit copies one leaf and the branches above it, and only while a clone shares them;
//! - **a comparison** ([`IdMap::diff`]) passes over every node the two maps share.
//!
//! Each node keeps the sum of its rows ([`Row::Sum`]), so a total is O(1) and the rows of a rare kind are found without
//! a walk over the others ([`IdMap::visit_if`]).
//!
//! The tree itself is [`IdTree`], over any layout of a leaf's rows ([`Leaf`]). [`IdMap`] is the usual one, values of one
//! type; a table whose rows are bytes of a size known only when the program runs brings its own.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::fmt;
use std::iter::FusedIterator;
use std::sync::Arc;

use crate::ids::ObjectId;

/// The most rows a leaf holds.
pub const LEAF_ROWS: usize = 16;
/// The levels of splits one branch holds: only a question of speed. The leaves, and so what a hash over the split tree
/// would cover, follow from [`LEAF_ROWS`] alone.
pub const BITS: u32 = 2;
/// The children a branch can have.
pub const FAN: usize = 1 << BITS;
/// The places a branch can sit at.
const PLACES: u32 = 128 / BITS;
const _: () = assert!(BITS >= 1 && 128 % BITS == 0);

/// What [`IdMap`] keeps for each node: a sum over its rows. `add` is associative with `default` as its zero; the rows
/// are summed in id order.
pub trait Sum: Copy + Default {
    fn add(self, other: Self) -> Self;
}

impl Sum for () {
    fn add(self, (): ()) {}
}

/// A value of an [`IdMap`].
pub trait Row: Clone {
    type Sum: Sum;
    /// This row's part of its nodes' sums.
    fn sum(&self) -> Self::Sum;
    /// Whether the two are the same value, for [`IdMap::diff`]: cheap (for an `Arc`, the same allocation). False for
    /// equal values is allowed: the row is then reported.
    fn same(&self, other: &Self) -> bool;
}

impl Row for ObjectId {
    type Sum = ();
    fn sum(&self) {}
    fn same(&self, other: &Self) -> bool {
        self == other
    }
}

/// A value rows share by an [`Arc`]: what [`Row`] asks of it, for the crate that has the type (it can't implement [`Row`] for
/// an `Arc` itself). Two rows are the same if they are one allocation.
pub trait ArcRow {
    type Sum: Sum;
    /// As [`Row::sum`].
    fn sum(&self) -> Self::Sum;
}

impl<K, V> ArcRow for BTreeMap<K, V> {
    type Sum = ();
    fn sum(&self) {}
}

impl<L: Leaf> ArcRow for IdTree<L> {
    type Sum = ();
    fn sum(&self) {}
}

impl<T: ArcRow> Row for Arc<T> {
    type Sum = T::Sum;
    fn sum(&self) -> T::Sum {
        T::sum(self)
    }
    fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(self, other)
    }
}

/// `IdMap<()>` is a set of ids.
impl Row for () {
    type Sum = ();
    fn sum(&self) {}
    fn same(&self, (): &()) -> bool {
        true
    }
}

/// A hash.
impl Row for [u8; 32] {
    type Sum = ();
    fn sum(&self) {}
    fn same(&self, other: &Self) -> bool {
        self == other
    }
}

/// How the rows of a leaf lie in memory, in id order: a `Vec` of ids and values ([`IdMap`]), or a layout of the user's
/// own. The tree decides which rows go together, whatever the layout; it calls these with places in range only.
pub trait Leaf: Clone {
    type Sum: Sum;
    /// A row's value, as it is read.
    type Ref<'a>: Copy
    where
        Self: 'a;
    /// A row's value, to be put in.
    type New<'a>;
    /// What putting a row in or taking one out gives back of the row that was there. The default stands for none.
    type Old: Default;

    /// A leaf of one row.
    fn one(id: ObjectId, value: Self::New<'_>) -> Self;
    fn rows(&self) -> usize;
    fn id(&self, i: usize) -> &ObjectId;
    fn value(&self, i: usize) -> Self::Ref<'_>;
    /// The place of `id`'s row, or the one it would go to.
    fn find(&self, id: ObjectId) -> Result<usize, usize>;
    fn replace(&mut self, i: usize, value: Self::New<'_>) -> Self::Old;
    fn insert(&mut self, i: usize, id: ObjectId, value: Self::New<'_>);
    fn remove(&mut self, i: usize) -> Self::Old;
    /// Takes out the rows from place `i` on.
    fn split_off(&mut self, i: usize) -> Self;
    /// Adds copies of `other`'s rows, whose ids all come after these.
    fn append(&mut self, other: &Self);
    /// Gives back memory it doesn't need: it was cut from a larger one and stays as it is for now.
    fn fit(&mut self);

    /// A row's part of its nodes' sums, as [`Row::sum`].
    fn sum(value: Self::Ref<'_>) -> Self::Sum;
    /// Whether the two are the same value, as [`Row::same`].
    fn same(a: Self::Ref<'_>, b: Self::Ref<'_>) -> bool;
    /// If both have rows of the same ids and the layout can tell faster than row by row which of them aren't the same: tells
    /// `f` their places, in order, and returns `true`. Otherwise `false`, with nothing told.
    fn differ(_a: &Self, _b: &Self, _f: &mut dyn FnMut(usize)) -> bool {
        false
    }
}

impl<V: Row> Leaf for Vec<(ObjectId, V)> {
    type Sum = V::Sum;
    type Ref<'a>
        = &'a V
    where
        Self: 'a;
    type New<'a> = V;
    type Old = Option<V>;

    fn one(id: ObjectId, value: V) -> Self {
        vec![(id, value)]
    }
    fn rows(&self) -> usize {
        self.len()
    }
    fn id(&self, i: usize) -> &ObjectId {
        &self[i].0
    }
    fn value(&self, i: usize) -> &V {
        &self[i].1
    }
    fn find(&self, id: ObjectId) -> Result<usize, usize> {
        self.binary_search_by_key(&id, |(i, _)| *i)
    }
    fn replace(&mut self, i: usize, value: V) -> Option<V> {
        Some(std::mem::replace(&mut self[i].1, value))
    }
    fn insert(&mut self, i: usize, id: ObjectId, value: V) {
        Vec::insert(self, i, (id, value));
    }
    fn remove(&mut self, i: usize) -> Option<V> {
        Some(Vec::remove(self, i).1)
    }
    fn split_off(&mut self, i: usize) -> Self {
        Vec::split_off(self, i)
    }
    fn append(&mut self, other: &Self) {
        self.extend_from_slice(other);
    }
    fn fit(&mut self) {
        self.shrink_to_fit();
    }
    fn sum(value: &V) -> V::Sum {
        value.sum()
    }
    fn same(a: &V, b: &V) -> bool {
        a.same(b)
    }
}

type Kids<L> = [Option<Arc<Node<L>>>; FAN];

#[derive(Clone)]
enum Node<L: Leaf> {
    /// 1 to [`LEAF_ROWS`] rows, in id order.
    Leaf { rows: L, sum: L::Sum },
    /// More than [`LEAF_ROWS`] rows, not all with the same digit at `at`; before it their ids agree (`head`, the rest 0).
    Branch(Branch<L>),
}

#[derive(Clone)]
struct Branch<L: Leaf> {
    at: u32,
    head: u128,
    /// Each child at the first digit it covers. A child of more than [`LEAF_ROWS`] rows covers one digit. A leaf covers
    /// the whole part it stands for in the splits (half of the digits, a quarter, down to one): the largest whose rows
    /// fit, never all of them.
    kids: Kids<L>,
    /// For each digit where its child sits in `kids`; its own place where nothing covers it.
    cover: [u8; FAN],
    len: usize,
    sum: L::Sum,
}

/// `id`'s digit at `at` (0 is the highest).
fn digit(id: u128, at: u32) -> usize {
    ((id >> (BITS * (PLACES - 1 - at))) & (FAN as u128 - 1)) as usize
}

/// `id` with every digit from `at` on 0.
fn head(id: u128, at: u32) -> u128 {
    if at == 0 { 0 } else { id & (u128::MAX << (BITS * (PLACES - at))) }
}

/// The first digit in which two ids that aren't equal differ.
fn split(a: u128, b: u128) -> u32 {
    (a ^ b).leading_zeros() / BITS
}

thread_local! {
    static VISITS: Cell<u64> = const { Cell::new(0) };
    static LOOKED: Cell<u64> = const { Cell::new(0) };
}

fn visit() {
    VISITS.with(|v| v.set(v.get() + 1));
}

/// How many nodes this thread's [`IdMap`]s have walked over or copied so far, in every map: for tests that a cost
/// doesn't follow the map's size. Look-ups by id aren't among them, so work that looks up every row one by one shows only
/// in [`looked`].
#[doc(hidden)]
pub fn visits() -> u64 {
    VISITS.with(Cell::get)
}

/// How many nodes this thread's look-ups by id ([`IdTree::get`] and [`IdTree::contains_key`]) have passed so far, in every
/// map: [`visits`] leaves them out.
#[doc(hidden)]
pub fn looked() -> u64 {
    LOOKED.with(Cell::get)
}

fn sum_rows<L: Leaf>(rows: &L) -> L::Sum {
    (0..rows.rows()).fold(L::Sum::default(), |s, i| s.add(L::sum(rows.value(i))))
}

/// The place in `rows` of the first one whose digit at `at` is `d` or more.
fn first_from<L: Leaf>(rows: &L, at: u32, d: usize) -> usize {
    let (mut lo, mut hi) = (0, rows.rows());
    while lo < hi {
        let mid = (lo + hi) / 2;
        if digit(rows.id(mid).to_u128(), at) < d { lo = mid + 1 } else { hi = mid }
    }
    lo
}

impl<L: Leaf> Branch<L> {
    /// A branch with no children yet.
    fn new(at: u32, head: u128) -> Branch<L> {
        let (kids, cover) = (std::array::from_fn(|_| None), std::array::from_fn(|d| d as u8));
        Branch { at, head, kids, cover, len: 0, sum: L::Sum::default() }
    }

    fn total(&mut self) {
        (self.len, self.sum) = (0, L::Sum::default());
        for k in self.kids.iter().flatten() {
            self.len += k.len();
            self.sum = self.sum.add(Node::sum(k));
        }
    }

    fn put(&mut self, from: usize, wide: usize, kid: Node<L>) {
        self.kids[from] = Some(Arc::new(kid));
        self.cover[from..from + wide].fill(from as u8);
    }

    /// The child at `from`, which covers `wide` digits, goes.
    fn clear(&mut self, from: usize, wide: usize) -> Option<Arc<Node<L>>> {
        for d in from..from + wide {
            self.cover[d] = d as u8;
        }
        self.kids[from].take()
    }

    /// How many digits the child at `from` covers.
    fn width(&self, from: usize) -> usize {
        self.cover[from..].iter().take_while(|&&c| usize::from(c) == from).count()
    }

    /// Rows (in id order) for the digits `from..from + wide`, which nothing covers: one leaf, or split until they fit.
    fn place(&mut self, mut rows: L, from: usize, wide: usize) {
        if rows.rows() == 0 {
            return;
        }
        if rows.rows() <= LEAF_ROWS || wide == 1 {
            return self.put(from, wide, Node::build(rows));
        }
        let mid = from + wide / 2;
        let high = rows.split_off(first_from(&rows, self.at, mid));
        self.place(rows, from, wide / 2);
        self.place(high, mid, wide / 2);
    }

    /// A first row for a digit nothing covers: a leaf over the largest part around it, short of the whole, with no child.
    /// (The part twice as large holds more than a leaf's rows, or one leaf would cover it already.)
    fn first(&mut self, d: usize, id: ObjectId, value: L::New<'_>) {
        let (mut from, mut wide) = (d, 1);
        while wide * 2 < FAN {
            let up = from & !(wide * 2 - 1);
            if self.kids[up..up + wide * 2].iter().any(Option::is_some) {
                break;
            }
            (from, wide) = (up, wide * 2);
        }
        self.put(from, wide, Node::leaf(L::one(id, value)));
    }

    /// After a row went from the child at `from`, over `wide` digits: the parts around it, short of the whole, whose rows
    /// now fit one leaf become one.
    fn join(&mut self, mut from: usize, mut wide: usize) {
        while wide * 2 < FAN {
            (from, wide) = (from & !(wide * 2 - 1), wide * 2);
            let part = &self.kids[from..from + wide];
            if part.iter().flatten().map(|k| k.len()).sum::<usize>() > LEAF_ROWS {
                return;
            }
            let rows = rows_of(part);
            for d in from..from + wide {
                (self.kids[d], self.cover[d]) = (None, d as u8);
            }
            if let Some(rows) = rows {
                self.put(from, wide, Node::leaf(rows));
            }
        }
    }
}

/// The rows below `kids`, in id order, as one leaf's; `None` if there are none.
fn rows_of<L: Leaf>(kids: &[Option<Arc<Node<L>>>]) -> Option<L> {
    fn add<L: Leaf>(kids: &[Option<Arc<Node<L>>>], out: &mut Option<L>) {
        for k in kids.iter().flatten() {
            visit();
            match (&**k, &mut *out) {
                (Node::Leaf { rows, .. }, Some(all)) => all.append(rows),
                (Node::Leaf { rows, .. }, None) => *out = Some(rows.clone()),
                (Node::Branch(b), _) => add(&b.kids, out),
            }
        }
    }
    let mut out = None;
    add(kids, &mut out);
    out
}

impl<L: Leaf> Node<L> {
    fn len(&self) -> usize {
        match self {
            Node::Leaf { rows, .. } => rows.rows(),
            Node::Branch(b) => b.len,
        }
    }

    fn sum(&self) -> L::Sum {
        match self {
            Node::Leaf { sum, .. } => *sum,
            Node::Branch(b) => b.sum,
        }
    }

    fn leaf(rows: L) -> Node<L> {
        let sum = sum_rows(&rows);
        Node::Leaf { rows, sum }
    }

    /// The node of `rows` (in id order, no id twice, at least one).
    fn build(mut rows: L) -> Node<L> {
        visit();
        if rows.rows() <= LEAF_ROWS {
            rows.fit();
            return Node::leaf(rows);
        }
        let first = rows.id(0).to_u128();
        let at = split(first, rows.id(rows.rows() - 1).to_u128());
        let mut b = Branch::new(at, head(first, at));
        let high = rows.split_off(first_from(&rows, at, FAN / 2));
        b.place(rows, 0, FAN / 2);
        b.place(high, FAN / 2, FAN / 2);
        b.total();
        Node::Branch(b)
    }

    fn get(&self, id: ObjectId) -> Option<L::Ref<'_>> {
        let key = id.to_u128();
        let (mut node, mut passed) = (self, 1);
        let found = loop {
            match node {
                Node::Leaf { rows, .. } => break rows.find(id).ok().map(|i| rows.value(i)),
                Node::Branch(b) => match b.kids[usize::from(b.cover[digit(key, b.at)])].as_deref() {
                    Some(k) => (node, passed) = (k, passed + 1),
                    None => break None,
                },
            }
        };
        LOOKED.with(|n| n.set(n.get() + passed));
        found
    }

    /// The leaf with `id`'s row, which is there, and the row's place in it: to write the row in place.
    fn leaf_mut(mut node: &mut Arc<Node<L>>, id: ObjectId) -> (&mut L, usize) {
        loop {
            visit();
            match Arc::make_mut(node) {
                Node::Leaf { rows, .. } => {
                    let i = rows.find(id).expect("the id is there");
                    return (rows, i);
                }
                Node::Branch(b) => {
                    let from = usize::from(b.cover[digit(id.to_u128(), b.at)]);
                    node = b.kids[from].as_mut().expect("the id is there");
                }
            }
        }
    }

    /// [`IdTree::leaves_mut`] below `node`; `n` ids come before these.
    fn leaves_mut(mut node: &mut Arc<Node<L>>, ids: &[ObjectId], n: usize, f: &mut impl FnMut(usize, &mut L, usize)) {
        let sums = size_of::<L::Sum>() != 0;
        loop {
            visit();
            match Arc::make_mut(node) {
                Node::Leaf { rows, sum } => {
                    for (k, id) in ids.iter().enumerate() {
                        if let Ok(i) = rows.find(*id) {
                            f(n + k, rows, i);
                        }
                    }
                    if sums {
                        *sum = sum_rows(rows);
                    }
                    return;
                }
                Node::Branch(b) => {
                    let to = |id: &ObjectId| usize::from(b.cover[digit(id.to_u128(), b.at)]);
                    let (Some(first), Some(last)) = (ids.first(), ids.last()) else { return };
                    // The ids of this branch, all for one child: down, without a call, if there's nothing to do on the way up.
                    if !sums && head(first.to_u128(), b.at) == b.head && head(last.to_u128(), b.at) == b.head {
                        let from = to(first);
                        if from == to(last) {
                            let Some(k) = &mut b.kids[from] else { return };
                            node = k;
                            continue;
                        }
                    }
                    // Ids that aren't this branch's have no row in it.
                    let begin = ids.partition_point(|id| head(id.to_u128(), b.at) < b.head);
                    let end = ids.partition_point(|id| head(id.to_u128(), b.at) <= b.head);
                    let mut at = begin;
                    while at < end {
                        let from = to(&ids[at]);
                        let next = at + ids[at..end].partition_point(|id| to(id) <= from);
                        if let Some(k) = &mut b.kids[from] {
                            Node::leaves_mut(k, &ids[at..next], n + at, f);
                        }
                        at = next;
                    }
                    if sums {
                        b.sum = b.kids.iter().flatten().fold(L::Sum::default(), |s, k| s.add(Node::sum(k)));
                    }
                    return;
                }
            }
        }
    }

    fn insert(node: &mut Arc<Node<L>>, id: ObjectId, value: L::New<'_>) -> L::Old {
        visit();
        let key = id.to_u128();
        // An id that leaves this branch's ids before `at`: a branch above it, where they differ. This one stays as it is.
        if let Node::Branch(b) = &**node
            && head(key, b.at) != b.head
        {
            let at = split(key, b.head);
            let mut up = Branch::new(at, head(key, at));
            up.kids[digit(b.head, at)] = Some(Arc::clone(node));
            up.first(digit(key, at), id, value);
            up.total();
            *node = Arc::new(Node::Branch(up));
            return L::Old::default();
        }
        let (old, full) = match Arc::make_mut(node) {
            Node::Leaf { rows, sum } => {
                let old = match rows.find(id) {
                    Ok(i) => rows.replace(i, value),
                    Err(i) => {
                        rows.insert(i, id, value);
                        L::Old::default()
                    }
                };
                let full = (rows.rows() > LEAF_ROWS).then(|| rows.split_off(0));
                if full.is_none() {
                    *sum = sum_rows(rows);
                }
                (old, full)
            }
            Node::Branch(b) => {
                let d = digit(key, b.at);
                let from = usize::from(b.cover[d]);
                let old = match &mut b.kids[from] {
                    None => {
                        b.first(d, id, value);
                        L::Old::default()
                    }
                    Some(k) => {
                        // A full leaf over several digits is split in this branch.
                        let splits = matches!(&**k, Node::Leaf { rows, .. }
                            if rows.rows() == LEAF_ROWS && rows.find(id).is_err());
                        let wide = if splits { b.width(from) } else { 1 };
                        if wide > 1 {
                            visit();
                            let mut rows = rows_of(&b.kids[from..=from]).expect("a full leaf");
                            rows.insert(rows.find(id).expect_err("seen above"), id, value);
                            b.clear(from, wide);
                            b.place(rows, from, wide);
                            L::Old::default()
                        } else {
                            Node::insert(b.kids[from].as_mut().expect("seen above"), id, value)
                        }
                    }
                };
                b.total();
                (old, None)
            }
        };
        if let Some(rows) = full {
            *node = Arc::new(Node::build(rows));
        }
        old
    }

    /// Takes out `id`, which is there. The node may be left with no rows: the caller drops it then.
    fn remove(node: &mut Arc<Node<L>>, id: ObjectId) -> L::Old {
        visit();
        let (old, instead) = match Arc::make_mut(node) {
            Node::Leaf { rows, sum } => {
                let old = rows.remove(rows.find(id).expect("the id is there"));
                *sum = sum_rows(rows);
                (old, None)
            }
            Node::Branch(b) => {
                let from = usize::from(b.cover[digit(id.to_u128(), b.at)]);
                let wide = b.width(from);
                let k = b.kids[from].as_mut().expect("the id is there");
                let old = Node::remove(k, id);
                if k.len() == 0 {
                    b.clear(from, wide);
                }
                b.join(from, wide);
                b.total();
                let mut left = b.kids.iter().flatten();
                let instead = if b.len <= LEAF_ROWS {
                    rows_of(&b.kids).map(|rows| Arc::new(Node::leaf(rows)))
                } else if let (Some(only), None) = (left.next(), left.next()) {
                    Some(Arc::clone(only))
                } else {
                    None
                };
                (old, instead)
            }
        };
        if let Some(n) = instead {
            *node = n;
        }
        old
    }

    /// Every row, in id order.
    fn each<'a>(&'a self, f: &mut dyn FnMut(ObjectId, L::Ref<'a>)) {
        visit();
        match self {
            Node::Leaf { rows, .. } => (0..rows.rows()).for_each(|i| f(*rows.id(i), rows.value(i))),
            Node::Branch(b) => b.kids.iter().flatten().for_each(|k| k.each(f)),
        }
    }

    fn visit_if<'a>(&'a self, want: &dyn Fn(&L::Sum) -> bool, f: &mut dyn FnMut(ObjectId, L::Ref<'a>)) {
        if !want(&self.sum()) {
            return;
        }
        visit();
        match self {
            Node::Leaf { rows, .. } => {
                (0..rows.rows()).filter(|&i| want(&L::sum(rows.value(i)))).for_each(|i| f(*rows.id(i), rows.value(i)))
            }
            Node::Branch(b) => b.kids.iter().flatten().for_each(|k| k.visit_if(want, f)),
        }
    }

    fn iter(&self) -> Iter<'_, L> {
        let mut it = Iter { left: self.len(), ..Iter::default() };
        it.enter(self);
        it.settle();
        it
    }
}

/// [`IdMap::diff`]'s reader: a row's id and its value in each map.
type Differs<'f, 'a, L> = dyn FnMut(ObjectId, Option<<L as Leaf>::Ref<'a>>, Option<<L as Leaf>::Ref<'a>>) + 'f;

fn diff<'a, L: Leaf>(a: Option<&'a Arc<Node<L>>>, b: Option<&'a Arc<Node<L>>>, f: &mut Differs<'_, 'a, L>) {
    let (na, nb) = match (a, b) {
        (None, None) => return,
        (Some(a), None) => return a.each(&mut |id, v| f(id, Some(v), None)),
        (None, Some(b)) => return b.each(&mut |id, v| f(id, None, Some(v))),
        (Some(a), Some(b)) => (a, b),
    };
    if Arc::ptr_eq(na, nb) {
        return;
    }
    visit();
    let (x, y) = match (&**na, &**nb) {
        (Node::Branch(x), Node::Branch(y)) => (x, y),
        // What a step that moved a few things leaves behind, again and again: a leaf and its copy.
        (Node::Leaf { rows: x, .. }, Node::Leaf { rows: y, .. }) => return merge_leaves(x, y, f),
        // A leaf on one side: at most [`LEAF_ROWS`] rows of the other can be the same, so the walk is over what differs.
        _ => return merge(na.iter(), nb.iter(), f),
    };
    if (x.at, x.head) == (y.at, y.head) {
        let mut d = 0;
        while d < FAN {
            // The larger of the two parts that begin here; the smaller ones of the other branch lie inside it.
            let (wx, wy) = (x.width(d), y.width(d));
            let w = wx.max(wy);
            let (kx, ky) = (&x.kids[d..d + w], &y.kids[d..d + w]);
            if kx[1..].iter().chain(&ky[1..]).all(Option::is_none) {
                diff(kx[0].as_ref(), ky[0].as_ref(), f);
            } else {
                // A leaf over the whole part on one side, or nothing: again the walk is over what differs.
                merge(Iter::over(kx), Iter::over(ky), f);
            }
            d += w;
        }
    } else if x.at < y.at && head(y.head, x.at) == x.head {
        // `b` lies whole at one digit of `a`.
        let at = usize::from(x.cover[digit(y.head, x.at)]);
        for (d, k) in x.kids.iter().enumerate() {
            diff(k.as_ref(), b.filter(|_| d == at), f);
        }
    } else if y.at < x.at && head(x.head, y.at) == y.head {
        let at = usize::from(y.cover[digit(x.head, y.at)]);
        for (d, k) in y.kids.iter().enumerate() {
            diff(a.filter(|_| d == at), k.as_ref(), f);
        }
    } else if x.head < y.head {
        diff(a, None, f);
        diff(None, b, f);
    } else {
        diff(None, b, f);
        diff(a, None, f);
    }
}

/// [`merge`] of two leaves, without what an [`Iter`] does at each row to know where it stands in a tree.
fn merge_leaves<'a, L: Leaf>(x: &'a L, y: &'a L, f: &mut Differs<'_, 'a, L>) {
    if L::differ(x, y, &mut |i| f(*x.id(i), Some(x.value(i)), Some(y.value(i)))) {
        return;
    }
    let (nx, ny) = (x.rows(), y.rows());
    let (mut i, mut j) = (0, 0);
    while i < nx && j < ny {
        let (a, b) = (*x.id(i), *y.id(j));
        if a == b {
            let (va, vb) = (x.value(i), y.value(j));
            if !L::same(va, vb) {
                f(a, Some(va), Some(vb));
            }
            (i, j) = (i + 1, j + 1);
        } else if a < b {
            f(a, Some(x.value(i)), None);
            i += 1;
        } else {
            f(b, None, Some(y.value(j)));
            j += 1;
        }
    }
    (i..nx).for_each(|i| f(*x.id(i), Some(x.value(i)), None));
    (j..ny).for_each(|j| f(*y.id(j), None, Some(y.value(j))));
}

/// [`diff`] row by row.
fn merge<'a, L: Leaf>(mut ia: Iter<'a, L>, mut ib: Iter<'a, L>, f: &mut Differs<'_, 'a, L>) {
    loop {
        match (ia.peek().map(|(id, _)| *id), ib.peek().map(|(id, _)| *id)) {
            (None, None) => return,
            (x, y) if x == y => {
                let ((&id, va), (_, vb)) = (ia.next().expect("peeked"), ib.next().expect("peeked"));
                if !L::same(va, vb) {
                    f(id, Some(va), Some(vb));
                }
            }
            (x, y) if y.is_none_or(|y| x.is_some_and(|x| x < y)) => {
                let (&id, v) = ia.next().expect("peeked");
                f(id, Some(v), None);
            }
            _ => {
                let (&id, v) = ib.next().expect("peeked");
                f(id, None, Some(v));
            }
        }
    }
}

/// A sorted map by object id whose clones share what they have in common ([module docs](self)).
pub type IdMap<V> = IdTree<Vec<(ObjectId, V)>>;

/// The tree under [`IdMap`], over leaves of any layout ([module docs](self)).
#[derive(Clone)]
pub struct IdTree<L: Leaf> {
    root: Option<Arc<Node<L>>>,
}

impl<L: Leaf> Default for IdTree<L> {
    fn default() -> IdTree<L> {
        IdTree { root: None }
    }
}

impl<L: Leaf> IdTree<L> {
    pub fn new() -> IdTree<L> {
        IdTree::default()
    }

    /// The tree of `rows`: any number of them, in id order, no id twice.
    pub fn of(rows: L) -> IdTree<L> {
        debug_assert!((1..rows.rows()).all(|i| rows.id(i - 1) < rows.id(i)), "in id order, no id twice");
        IdTree { root: (rows.rows() > 0).then(|| Arc::new(Node::build(rows))) }
    }

    pub fn len(&self) -> usize {
        self.root.as_ref().map_or(0, |n| n.len())
    }

    pub fn is_empty(&self) -> bool {
        self.root.is_none()
    }

    /// The sum of every row. O(1).
    pub fn sum(&self) -> L::Sum {
        self.root.as_ref().map_or_else(L::Sum::default, |n| Node::sum(n))
    }

    pub fn get(&self, id: &ObjectId) -> Option<L::Ref<'_>> {
        self.root.as_ref()?.get(*id)
    }

    pub fn contains_key(&self, id: &ObjectId) -> bool {
        self.get(id).is_some()
    }

    /// How many rows come before `id`, whether it has one or not.
    pub fn rank(&self, id: &ObjectId) -> usize {
        let key = id.to_u128();
        let (mut before, mut node) = (0, self.root.as_deref());
        while let Some(n) = node {
            visit();
            match n {
                Node::Leaf { rows, .. } => return before + rows.find(*id).unwrap_or_else(|at| at),
                Node::Branch(b) if head(key, b.at) > b.head => return before + b.len,
                Node::Branch(b) if head(key, b.at) < b.head => return before,
                Node::Branch(b) => {
                    let from = usize::from(b.cover[digit(key, b.at)]);
                    before += b.kids[..from].iter().flatten().map(|k| k.len()).sum::<usize>();
                    node = b.kids[from].as_deref();
                }
            }
        }
        before
    }

    /// The row with `n` rows before it.
    pub fn nth(&self, mut n: usize) -> Option<(&ObjectId, L::Ref<'_>)> {
        let mut node = self.root.as_deref()?;
        loop {
            visit();
            match node {
                Node::Leaf { rows, .. } => return (n < rows.rows()).then(|| (rows.id(n), rows.value(n))),
                Node::Branch(b) => {
                    node = b.kids.iter().flatten().find(|k| {
                        let here = n < k.len();
                        n -= if here { 0 } else { k.len() };
                        here
                    })?;
                }
            }
        }
    }

    /// Sets `id`'s row, and gives the one it replaces.
    pub fn insert(&mut self, id: ObjectId, value: L::New<'_>) -> L::Old {
        match &mut self.root {
            Some(n) => Node::insert(n, id, value),
            None => {
                self.root = Some(Arc::new(Node::leaf(L::one(id, value))));
                L::Old::default()
            }
        }
    }

    /// [`IdTree::leaf_mut`] for many rows at once: gives `f`, for each of `ids` (rising, none twice) that has a row, its
    /// place in `ids`, the leaf and the row's place there. One pass over the tree, so what the rows have in common of their
    /// ways is gone, copied and summed once. The leaf's ids must stay as they are. An id without a row is passed over, but
    /// the leaf it would be in may be copied.
    pub fn leaves_mut(&mut self, ids: &[ObjectId], mut f: impl FnMut(usize, &mut L, usize)) {
        debug_assert!(ids.windows(2).all(|w| w[0] < w[1]), "rising, none twice");
        if let Some(root) = self.root.as_mut().filter(|_| !ids.is_empty()) {
            Node::leaves_mut(root, ids, 0, &mut f);
        }
    }

    /// Takes `id`'s row out. Copies nothing if it has none.
    pub fn remove(&mut self, id: &ObjectId) -> L::Old {
        if !self.contains_key(id) {
            return L::Old::default();
        }
        let root = self.root.as_mut().expect("it has the id");
        let old = Node::remove(root, *id);
        if root.len() == 0 {
            self.root = None;
        }
        old
    }

    /// The rows, in id order.
    pub fn iter(&self) -> Iter<'_, L> {
        self.root.as_ref().map_or_else(Iter::default, |n| n.iter())
    }

    /// The rows whose ids come after `id`, in id order, for a walk that goes on where it stopped. Costs the depth to begin.
    pub fn iter_after(&self, id: ObjectId) -> Iter<'_, L> {
        let mut it = self.iter();
        if it.seek(id).is_some() {
            it.next();
        }
        it
    }

    pub fn keys(&self) -> impl Iterator<Item = &ObjectId> {
        self.iter().map(|(id, _)| id)
    }

    pub fn values(&self) -> impl Iterator<Item = L::Ref<'_>> {
        self.iter().map(|(_, v)| v)
    }

    /// Whether the two are one map: the same nodes, so nothing differs. False for equal maps built apart.
    pub fn ptr_eq(&self, other: &IdTree<L>) -> bool {
        match (&self.root, &other.root) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        }
    }

    /// Gives `f` every row only one of the two maps has, and every row whose values aren't the same ([`Row::same`]), in
    /// id order: its id, its value here and its value in `other`. What the maps share is passed over, so between a map
    /// and one edited from a clone of it this costs what the edits touched.
    pub fn diff<'a>(
        &'a self,
        other: &'a IdTree<L>,
        mut f: impl FnMut(ObjectId, Option<L::Ref<'a>>, Option<L::Ref<'a>>),
    ) {
        diff(self.root.as_ref(), other.root.as_ref(), &mut f);
    }

    /// Gives `f`, in id order, the rows whose sum `want` holds for, asking each node first. `want` must hold for a sum
    /// whenever it holds for a part of it ("some row is of this kind").
    pub fn visit_if<'a>(&'a self, want: impl Fn(&L::Sum) -> bool, mut f: impl FnMut(ObjectId, L::Ref<'a>)) {
        if let Some(n) = &self.root {
            n.visit_if(&want, &mut f);
        }
    }

    /// The nodes with their digit, head and ids, for tests that the shape follows from the ids.
    #[cfg(test)]
    fn shape(&self) -> String {
        fn go<L: Leaf>(n: &Node<L>, out: &mut String) {
            match n {
                Node::Leaf { rows, .. } => {
                    out.push_str(&format!(
                        "[{:?}]",
                        (0..rows.rows()).map(|i| rows.id(i).to_u128()).collect::<Vec<_>>()
                    ));
                }
                Node::Branch(b) => {
                    out.push_str(&format!("({} {:x} {} {:?}:", b.at, b.head, b.len, b.cover));
                    for (d, k) in b.kids.iter().enumerate().filter_map(|(d, k)| Some((d, k.as_ref()?))) {
                        out.push_str(&format!(" {d}"));
                        go(k, out);
                    }
                    out.push(')');
                }
            }
        }
        let mut out = String::new();
        if let Some(n) = &self.root {
            go(n, &mut out);
        }
        out
    }
}

impl<L: Leaf<Sum = ()>> IdTree<L> {
    /// The leaf with `id`'s row and the row's place in it, to write its value in place; `None`, with nothing copied, if
    /// there is none. The leaf's ids must stay as they are. Only where nodes keep no sum, which a write would leave
    /// behind.
    pub fn leaf_mut(&mut self, id: &ObjectId) -> Option<(&mut L, usize)> {
        if !self.contains_key(id) {
            return None;
        }
        Some(Node::leaf_mut(self.root.as_mut()?, *id))
    }
}

impl<V: Row> IdMap<V> {
    /// Sets the rows of many ids (rising, none twice). Those that replace a row go in together, so what their ways through
    /// the tree have in common is gone, copied and summed once.
    pub fn insert_all(&mut self, rows: impl IntoIterator<Item = (ObjectId, V)>) {
        let (ids, mut new): (Vec<ObjectId>, Vec<Option<V>>) = rows.into_iter().map(|(id, v)| (id, Some(v))).unzip();
        self.leaves_mut(&ids, |k, leaf, i| {
            if let Some(v) = new[k].take() {
                leaf[i].1 = v;
            }
        });
        for (id, v) in ids.into_iter().zip(new) {
            if let Some(v) = v {
                self.insert(id, v);
            }
        }
    }
}

impl<V: Row> FromIterator<(ObjectId, V)> for IdMap<V> {
    /// In any order; of rows with the same id the last one stays.
    fn from_iter<I: IntoIterator<Item = (ObjectId, V)>>(rows: I) -> IdMap<V> {
        let mut rows: Vec<(ObjectId, V)> = rows.into_iter().collect();
        if !rows.windows(2).all(|w| w[0].0 < w[1].0) {
            rows = rows.into_iter().collect::<std::collections::BTreeMap<_, _>>().into_iter().collect();
        }
        IdTree::of(rows)
    }
}

impl<V: Row> std::ops::Index<&ObjectId> for IdMap<V> {
    type Output = V;
    fn index(&self, id: &ObjectId) -> &V {
        self.get(id).expect("no row with this id")
    }
}

impl<V: Row + fmt::Debug> fmt::Debug for IdMap<V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map().entries(self.iter()).finish()
    }
}

impl<'a, L: Leaf> IntoIterator for &'a IdTree<L> {
    type Item = (&'a ObjectId, L::Ref<'a>);
    type IntoIter = Iter<'a, L>;
    fn into_iter(self) -> Iter<'a, L> {
        self.iter()
    }
}

/// [`IdMap::iter`]'s rows. It stands at one row, or at the end ([`Iter::peek`]), and can jump ahead ([`Iter::seek`]).
#[derive(Clone)]
pub struct Iter<'a, L: Leaf> {
    /// The way down to the leaf it is in.
    way: Vec<Level<'a, L>>,
    /// The leaf, and the place in it of the row it stands at.
    leaf: Option<(&'a L, usize)>,
    left: usize,
}

/// One branch on an [`Iter`]'s way down.
#[derive(Clone)]
struct Level<'a, L: Leaf> {
    /// `None` for a part of a branch ([`Iter::over`]), which nothing seeks in.
    branch: Option<&'a Branch<L>>,
    kids: &'a [Option<Arc<Node<L>>>],
    /// The next child to go to.
    next: usize,
}

impl<L: Leaf> Default for Iter<'_, L> {
    fn default() -> Self {
        Iter { way: Vec::new(), leaf: None, left: 0 }
    }
}

impl<'a, L: Leaf> Iter<'a, L> {
    fn over(kids: &'a [Option<Arc<Node<L>>>]) -> Iter<'a, L> {
        let left = kids.iter().flatten().map(|k| k.len()).sum();
        let mut it = Iter { way: vec![Level { branch: None, kids, next: 0 }], leaf: None, left };
        it.settle();
        it
    }

    fn enter(&mut self, node: &'a Node<L>) {
        visit();
        match node {
            Node::Leaf { rows, .. } => self.leaf = Some((rows, 0)),
            Node::Branch(b) => self.way.push(Level { branch: Some(b), kids: &b.kids, next: 0 }),
        }
    }

    /// Past the end of a leaf: on to the next one.
    fn settle(&mut self) {
        while self.leaf.is_none_or(|(rows, i)| i == rows.rows()) {
            self.leaf = None;
            let Some(level) = self.way.last_mut() else { return };
            match level.kids.get(level.next) {
                Some(kid) => {
                    level.next += 1;
                    if let Some(k) = kid {
                        self.enter(k);
                    }
                }
                None => {
                    self.way.pop();
                }
            }
        }
    }

    /// The row it stands at, which [`Iterator::next`] gives.
    pub fn peek(&self) -> Option<(&'a ObjectId, L::Ref<'a>)> {
        self.leaf.map(|(rows, i)| (rows.id(i), rows.value(i)))
    }

    /// Goes ahead to the first row of `id` or of a later one, and gives the value if it is `id`'s. The rows before it are
    /// passed for good, so ids are asked for in rising order. It costs the way through the tree from here to there, not
    /// the rows between.
    pub fn seek(&mut self, id: ObjectId) -> Option<L::Ref<'a>> {
        let key = id.to_u128();
        loop {
            // In this leaf, or past all of it.
            if let Some((rows, i)) = self.leaf {
                let to = rows.find(id).unwrap_or_else(|to| to).max(i);
                self.left -= to - i;
                if to < rows.rows() {
                    self.leaf = Some((rows, to));
                    return Some((rows.id(to), rows.value(to))).filter(|(at, _)| **at == id).map(|(_, v)| v);
                }
                self.leaf = None;
            }
            let level = self.way.last_mut()?;
            let from = level.next;
            level.next = match level.branch {
                Some(b) if head(key, b.at) == b.head => from.max(usize::from(b.cover[digit(key, b.at)])),
                Some(b) if head(key, b.at) > b.head => FAN,
                _ => from,
            };
            self.left -= level.kids[from..level.next].iter().flatten().map(|k| k.len()).sum::<usize>();
            match level.kids.get(level.next) {
                Some(kid) => {
                    level.next += 1;
                    if let Some(k) = kid {
                        self.enter(k);
                    }
                }
                None => {
                    self.way.pop();
                }
            }
        }
    }
}

impl<'a, L: Leaf> Iterator for Iter<'a, L> {
    type Item = (&'a ObjectId, L::Ref<'a>);

    fn next(&mut self) -> Option<Self::Item> {
        let at = self.peek()?;
        self.left -= 1;
        if let Some((_, i)) = &mut self.leaf {
            *i += 1;
        }
        self.settle();
        Some(at)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.left, Some(self.left))
    }
}

impl<L: Leaf> ExactSizeIterator for Iter<'_, L> {}
impl<L: Leaf> FusedIterator for Iter<'_, L> {}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    struct Total {
        rows: u64,
        value: u64,
        rare: u64,
    }

    impl Sum for Total {
        fn add(self, o: Total) -> Total {
            Total { rows: self.rows + o.rows, value: self.value + o.value, rare: self.rare + o.rare }
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct V(u64);

    impl Row for V {
        type Sum = Total;
        fn sum(&self) -> Total {
            Total { rows: 1, value: self.0, rare: u64::from(self.0.is_multiple_of(97)) }
        }
        fn same(&self, other: &V) -> bool {
            self == other
        }
    }

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f);
            let x = self.0 ^ (self.0 >> 33);
            x.wrapping_mul(0xff51_afd7_ed55_8ccd) >> 17
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    /// Four kinds of ids: spread as hashes are, small numbers, a long shared prefix with the difference in the last
    /// digits, and one chosen to branch at every digit (each id leaves the longest one a digit later).
    fn id(kind: usize, r: &mut Rng) -> ObjectId {
        ObjectId::from_u128(match kind {
            0 => (u128::from(r.below(600)).wrapping_mul(0x9e37_79b9_7f4a_7c15_f39c_c060_5ced_c835)) | 1,
            1 => u128::from(r.below(900)) + 1,
            2 => (0xabcd_ef01_2345_6789_u128 << 64) | (u128::from(r.below(3)) << 60) | u128::from(r.below(200)),
            _ => {
                let at = r.below(u64::from(PLACES)) as u32;
                head(u128::MAX, at)
                    | (u128::from(r.below(FAN as u64 - 1)) << (BITS * (PLACES - 1 - at)))
                    | u128::from(r.below(2))
            }
        })
    }

    fn check(map: &IdMap<V>, truth: &BTreeMap<ObjectId, V>) {
        assert_eq!(map.len(), truth.len());
        assert!(map.iter().map(|(a, b)| (*a, *b)).eq(truth.iter().map(|(a, b)| (*a, *b))), "the same rows in id order");
        assert_eq!(map.iter().len(), truth.len());
        let (first, last) = (ObjectId::from_u128(0), ObjectId::from_u128(u128::MAX));
        let places = truth.keys().step_by(7).copied();
        for at in places
            .flat_map(|i| [-1i128, 0, 1].map(|d| ObjectId::from_u128(i.to_u128().wrapping_add_signed(d))))
            .chain([first, last])
        {
            let after = truth.range((std::ops::Bound::Excluded(at), std::ops::Bound::Unbounded));
            assert!(map.iter_after(at).map(|(a, b)| (*a, *b)).eq(after.clone().map(|(a, b)| (*a, *b))), "after {at:?}");
            assert_eq!(map.iter_after(at).len(), after.count());
        }
        assert_eq!(map.sum(), truth.values().fold(Total::default(), |s, v| s.add(v.sum())));
        let fresh: IdMap<V> = truth.iter().map(|(a, b)| (*a, *b)).collect();
        assert_eq!(map.shape(), fresh.shape(), "the shape follows from the ids, not from the edits");
        let mut rare = Vec::new();
        map.visit_if(|s| s.rare > 0, |id, v| rare.push((id, *v)));
        assert!(rare.into_iter().eq(truth.iter().filter(|(_, v)| v.0.is_multiple_of(97)).map(|(a, b)| (*a, *b))));
    }

    fn differs(a: &IdMap<V>, b: &IdMap<V>) -> Vec<(ObjectId, Option<V>, Option<V>)> {
        let mut out = Vec::new();
        a.diff(b, |id, x, y| out.push((id, x.copied(), y.copied())));
        out
    }

    fn truly(a: &BTreeMap<ObjectId, V>, b: &BTreeMap<ObjectId, V>) -> Vec<(ObjectId, Option<V>, Option<V>)> {
        let ids: std::collections::BTreeSet<ObjectId> = a.keys().chain(b.keys()).copied().collect();
        ids.into_iter().map(|i| (i, a.get(&i).copied(), b.get(&i).copied())).filter(|(_, x, y)| x != y).collect()
    }

    #[test]
    fn it_is_the_map_its_edits_say_and_its_shape_follows_from_the_ids() {
        for kind in 0..5 {
            let mut r = Rng(7 + kind as u64);
            let (mut map, mut truth) = (IdMap::new(), BTreeMap::new());
            let mut kept: Vec<(IdMap<V>, BTreeMap<ObjectId, V>)> = Vec::new();
            let mut most = 0;
            for round in 0..60 {
                // It grows, shrinks to nearly nothing and grows again.
                let adds = if (round / 10) % 2 == 0 { 8 } else { 2 };
                for _ in 0..r.below(60) {
                    let i = id(if kind == 4 { r.below(4) as usize } else { kind }, &mut r);
                    if r.below(10) < adds {
                        let v = V(r.below(1000));
                        assert_eq!(map.insert(i, v), truth.insert(i, v));
                    } else {
                        assert_eq!(map.remove(&i), truth.remove(&i));
                    }
                    assert_eq!(map.get(&i), truth.get(&i));
                }
                most = most.max(truth.len());
                check(&map, &truth);
                kept.push((map.clone(), truth.clone()));
            }
            assert!(most > 100, "kind {kind}: {most}");
            for (m, t) in &kept {
                check(m, t);
            }
            for i in 0..kept.len() {
                for j in [i, (i + 1) % kept.len(), r.below(kept.len() as u64) as usize] {
                    let ((a, ta), (b, tb)) = (&kept[i], &kept[j]);
                    assert_eq!(differs(a, b), truly(ta, tb), "kind {kind}: {i} against {j}");
                    let apart: IdMap<V> = tb.iter().map(|(x, y)| (*x, *y)).collect();
                    assert_eq!(differs(a, &apart), truly(ta, tb), "and with no node shared");
                }
            }
            for i in truth.keys() {
                map.remove(i);
            }
            assert!(map.is_empty() && map.iter().next().is_none());
        }
    }

    /// Every look-up by id counts, and nothing else does.
    #[test]
    fn a_look_up_counts_the_nodes_it_passes() {
        let map: IdMap<V> = (1..=500u128).map(|n| (ObjectId::from_u128(n), V(1))).collect();
        let (walked, from) = (visits(), looked());
        assert!(map.contains_key(&ObjectId::from_u128(7)) && map.get(&ObjectId::from_u128(900)).is_none());
        let passed = looked() - from;
        assert!((2..=20).contains(&passed) && visits() == walked, "{passed}");
        let (rows, from) = (map.iter().count(), looked());
        assert_eq!((rows, looked()), (500, from), "a walk isn't a look-up");
    }

    /// The point of it: an edit of a clone, the comparison after it, and the search for a rare row walk as many nodes in
    /// a map of 64,000 rows as in one of 250, but for the tree's depth.
    #[test]
    fn an_edit_and_a_comparison_dont_follow_the_size() {
        let cost = |n: u64| {
            let ids: Vec<ObjectId> = (1..=n)
                .map(|i| ObjectId::from_u128(u128::from(i).wrapping_mul(0x9e37_79b9_7f4a_7c15_f39c_c060_5ced_c835)))
                .collect();
            let map: IdMap<V> = ids.iter().map(|&i| (i, V(1))).collect();
            let from = visits();
            let mut edited = map.clone();
            edited.insert(ids[3], V(97));
            edited.remove(&ids[5]);
            assert_eq!(differs(&map, &edited).len(), 2);
            let mut rare = 0;
            edited.visit_if(|s| s.rare > 0, |_, _| rare += 1);
            assert_eq!((rare, edited.sum().value), (1, n - 2 + 97));
            visits() - from
        };
        let (small, large) = (cost(250), cost(64_000));
        assert!(small >= 4 && large <= small + 4 * 10, "{small} nodes at 250 rows, {large} at 64,000");
    }

    /// About 300 ids made to branch at every digit: the deepest tree there is, and an edit walks no more than its levels.
    #[test]
    fn chosen_ids_cant_make_it_deep() {
        let mut map = IdMap::new();
        for at in 0..PLACES {
            for d in 0..FAN as u128 - 1 {
                let id = head(u128::MAX, at) | (d << (BITS * (PLACES - 1 - at)));
                map.insert(ObjectId::from_u128(id), V(1));
                map.insert(ObjectId::from_u128(id ^ 1), V(1));
            }
        }
        map.insert(ObjectId::from_u128(u128::MAX), V(1));
        assert!(map.len() > 250, "{}", map.len());
        let from = visits();
        map.insert(ObjectId::from_u128(u128::MAX), V(2));
        let walked = visits() - from;
        assert!((u64::from(PLACES) / 2..=u64::from(PLACES) + 1).contains(&walked), "{walked}");
    }

    /// The same rows put in and taken out in many orders are the same tree, node for node.
    #[test]
    fn the_order_of_the_edits_leaves_no_trace() {
        for kind in 0..4 {
            let mut r = Rng(90 + kind as u64);
            let rows: BTreeMap<ObjectId, V> = (0..150).map(|n| (id(kind, &mut r), V(n))).collect();
            let shape = rows.iter().map(|(a, b)| (*a, *b)).collect::<IdMap<V>>().shape();
            for _ in 0..40 {
                let extra: Vec<ObjectId> = (0..r.below(120)).map(|_| id(kind, &mut r)).collect();
                let mut order: Vec<(ObjectId, V)> =
                    rows.iter().map(|(a, b)| (*a, *b)).chain(extra.iter().map(|&i| (i, V(5)))).collect();
                for i in (1..order.len()).rev() {
                    order.swap(i, r.below(i as u64 + 1) as usize);
                }
                let mut map = IdMap::new();
                for (i, v) in order {
                    map.insert(i, v);
                }
                for i in extra.iter().filter(|i| !rows.contains_key(i)) {
                    map.remove(i);
                }
                assert_eq!(map.shape(), shape, "kind {kind}");
            }
        }
    }

    /// One row over the limit splits a leaf, and taking it out joins it again; a branch left with one child gives way to
    /// it.
    #[test]
    fn it_splits_and_joins_at_the_limit() {
        let at = |n: u128| ObjectId::from_u128(n + 1);
        let mut map: IdMap<V> = (0..LEAF_ROWS as u128).map(|n| (at(n), V(0))).collect();
        assert!(matches!(map.root.as_deref(), Some(Node::Leaf { .. })));
        map.insert(at(LEAF_ROWS as u128), V(0));
        assert!(matches!(map.root.as_deref(), Some(Node::Branch(_))));
        map.remove(&at(3));
        assert!(matches!(map.root.as_deref(), Some(Node::Leaf { rows, .. }) if rows.len() == LEAF_ROWS));
        map.insert(at(3), V(0));
        let deep = map.shape();
        let far = ObjectId::from_u128(u128::MAX);
        map.insert(far, V(0));
        assert!(matches!(map.root.as_deref(), Some(Node::Branch(Branch { at: 0, .. }))));
        map.remove(&far);
        assert_eq!(map.shape(), deep);
    }

    /// An edit makes new nodes on its path only, a new branch near the root included: every other node is the same `Arc`.
    #[test]
    fn an_edit_shares_every_node_off_its_path() {
        fn nodes(n: &Arc<Node<Vec<(ObjectId, V)>>>, out: &mut std::collections::BTreeSet<usize>) {
            out.insert(Arc::as_ptr(n) as usize);
            if let Node::Branch(b) = &**n {
                b.kids.iter().flatten().for_each(|k| nodes(k, out));
            }
        }
        let of = |m: &IdMap<V>| {
            let mut out = std::collections::BTreeSet::new();
            nodes(m.root.as_ref().expect("rows"), &mut out);
            out
        };
        for kind in 0..4 {
            let mut r = Rng(400 + kind as u64);
            let map: IdMap<V> = (0..400).map(|n| (id(kind, &mut r), V(n))).collect();
            let was = of(&map);
            let outside = [ObjectId::from_u128(1 << 127), ObjectId::from_u128(3 << 90), ObjectId::from_u128(5)];
            for i in (0..200).map(|_| id(kind, &mut r)).chain(outside) {
                for out in [false, true] {
                    let mut edited = map.clone();
                    let from = visits();
                    if out {
                        edited.remove(&i);
                    } else {
                        edited.insert(i, V(1));
                    }
                    // A split or a join makes the leaves of one branch anew beside the path.
                    let (walked, new) = ((visits() - from) as usize, of(&edited).difference(&was).count());
                    assert!(new <= walked + FAN, "kind {kind}, {i:?}: {new} new nodes, {walked} walked");
                }
            }
        }
    }

    /// A walk that jumps ahead gives what a search from the top gives, and stands at the next row, whatever the ids.
    #[test]
    fn a_walk_that_jumps_finds_the_same_rows() {
        for kind in 0..4 {
            let mut r = Rng(700 + kind as u64);
            let truth: BTreeMap<ObjectId, V> = (0..300).map(|n| (id(kind, &mut r), V(n))).collect();
            let map: IdMap<V> = truth.iter().map(|(a, b)| (*a, *b)).collect();
            for wanted in [1, 3, 40, 400] {
                let mut ask: Vec<ObjectId> = (0..wanted).map(|_| id(kind, &mut r)).collect();
                ask.extend([ObjectId::from_u128(0), ObjectId::from_u128(3 << 100)]);
                ask.sort_unstable();
                let mut walk = map.iter();
                // The last row given by `next`: passed for good.
                let mut given = None;
                for i in ask {
                    let n = map.rank(&i);
                    assert_eq!((n, map.nth(n)), (truth.range(..i).count(), truth.range(i..).next()));
                    let rest = || truth.range(i..).filter(|(at, _)| Some(**at) > given);
                    assert_eq!(walk.seek(i), truth.get(&i).filter(|_| Some(i) > given), "kind {kind}, {i:?}");
                    assert_eq!(walk.peek(), rest().next());
                    assert_eq!(walk.len(), rest().count());
                    assert!(walk.clone().eq(rest()));
                    if r.below(4) == 0 {
                        let next = rest().next();
                        assert_eq!(walk.next(), next);
                        given = next.map(|(at, _)| *at).or(given);
                    }
                }
                assert_eq!(walk.seek(ObjectId::from_u128(u128::MAX)), None);
            }
        }
    }

    /// The rows of a few among many cost those few.
    #[test]
    fn a_jump_passes_over_what_lies_between() {
        let ids: Vec<ObjectId> = (1..=64_000u128).map(ObjectId::from_u128).collect();
        let map: IdMap<V> = ids.iter().map(|&i| (i, V(1))).collect();
        let from = visits();
        let mut walk = map.iter();
        for n in [5, 30_000, 63_999] {
            assert_eq!(walk.seek(ids[n]), Some(&V(1)));
        }
        assert!(visits() - from < 3 * 20, "{}", visits() - from);
    }

    /// A row written in place, in a clone: only the clone has it.
    #[test]
    fn a_row_written_in_place_stays_in_its_own_copy() {
        #[derive(Clone, Copy, Debug, PartialEq)]
        struct Plain(u64);
        impl Row for Plain {
            type Sum = ();
            fn sum(&self) {}
            fn same(&self, other: &Plain) -> bool {
                self == other
            }
        }
        let at = |n: u128| ObjectId::from_u128(n);
        let map: IdMap<Plain> = (1..=500u128).map(|n| (at(n), Plain(0))).collect();
        let mut edited = map.clone();
        assert!(
            edited.leaf_mut(&at(501)).is_none() && edited.ptr_eq(&map),
            "nothing copied for a row that isn't there"
        );
        let (leaf, i) = edited.leaf_mut(&at(77)).expect("it is there");
        leaf[i].1 = Plain(9);
        assert_eq!((edited.get(&at(77)), map.get(&at(77))), (Some(&Plain(9)), Some(&Plain(0))));
        let mut found = Vec::new();
        map.diff(&edited, |id, _, _| found.push(id));
        assert_eq!(found, [at(77)]);
    }

    #[test]
    fn the_nth_row_is_the_one_a_walk_comes_to() {
        for kind in 0..4 {
            let mut r = Rng(900 + kind as u64);
            let map: IdMap<V> = (0..500).map(|n| (id(kind, &mut r), V(n))).collect();
            assert!(map.iter().enumerate().all(|(n, row)| map.nth(n) == Some(row)), "kind {kind}");
            assert_eq!(map.nth(map.len()), None);
        }
        assert_eq!(IdMap::<V>::new().nth(0), None);
    }

    /// Many rows set together are the rows set one by one, sums and shape included, and a copy keeps its own.
    #[test]
    fn many_rows_set_together_are_the_rows_set_one_by_one() {
        for kind in 0..4 {
            let mut r = Rng(1300 + kind as u64);
            let truth: BTreeMap<ObjectId, V> = (0..300).map(|n| (id(kind, &mut r), V(n))).collect();
            let map: IdMap<V> = truth.iter().map(|(a, b)| (*a, *b)).collect();
            for wanted in [0, 1, 3, 40, 400] {
                // Some of the rows, some new ones, and the first and last id there can be.
                let mut set: BTreeMap<ObjectId, V> = (0..wanted).map(|n| (id(kind, &mut r), V(1_000 + n))).collect();
                for n in 0..wanted {
                    let (at, _) = map.nth(r.below(map.len() as u64) as usize).expect("a row");
                    set.insert(*at, V(2_000 + n));
                }
                set.extend([0, u128::MAX].map(|n| (ObjectId::from_u128(n), V(3))));
                let (mut together, mut now) = (map.clone(), truth.clone());
                together.insert_all(set.iter().map(|(a, b)| (*a, *b)));
                now.extend(set);
                check(&together, &now);
                check(&map, &truth);
            }
            let mut none = IdMap::new();
            none.insert_all(truth.iter().map(|(a, b)| (*a, *b)));
            check(&none, &truth);
        }
    }

    /// Each node is gone to once, however many of the rows lie below it.
    #[test]
    fn rows_set_together_go_to_each_node_once() {
        let ids: Vec<ObjectId> = (1..=1_000u128).map(ObjectId::from_u128).collect();
        let mut map: IdMap<V> = ids.iter().map(|&i| (i, V(1))).collect();
        let nodes = {
            let from = visits();
            map.iter().for_each(drop);
            visits() - from
        };
        let from = visits();
        map.insert_all(ids.iter().map(|&i| (i, V(2))));
        assert_eq!(visits() - from, nodes);
    }

    /// Many rows written in one pass are the rows one write each gives, whatever the ids, and a copy keeps its own.
    #[test]
    fn many_rows_written_in_one_pass_are_the_rows_written_one_by_one() {
        let leaf = |m: &IdMap<ObjectId>| m.iter().map(|(a, b)| (*a, *b)).collect::<Vec<_>>();
        for kind in 0..4 {
            let mut r = Rng(1200 + kind as u64);
            let rows: IdMap<ObjectId> = (0..300).map(|_| id(kind, &mut r)).map(|i| (i, i)).collect();
            let was = leaf(&rows);
            for wanted in [0, 1, 3, 40, 400] {
                // Some of the rows, and ids that have none.
                let mut ask: Vec<ObjectId> = (0..wanted).map(|_| id(kind, &mut r)).collect();
                ask.extend((0..wanted).map(|_| rows.nth(r.below(rows.len() as u64) as usize).expect("a row").0));
                ask.extend([ObjectId::from_u128(0), ObjectId::from_u128(3 << 100), ObjectId::from_u128(u128::MAX)]);
                ask.sort_unstable();
                ask.dedup();
                let (mut once, mut each) = (rows.clone(), rows.clone());
                let new = |k: usize| ObjectId::from_u128(k as u128 + 7);
                let mut seen = Vec::new();
                once.leaves_mut(&ask, |k, leaf, i| {
                    assert_eq!(leaf[i].0, ask[k]);
                    leaf[i].1 = new(k);
                    seen.push(k);
                });
                assert!(seen.iter().copied().eq((0..ask.len()).filter(|&k| rows.contains_key(&ask[k]))), "kind {kind}");
                for &k in &seen {
                    each.insert(ask[k], new(k));
                }
                assert_eq!(leaf(&once), leaf(&each), "kind {kind}, {wanted}");
                assert_eq!(leaf(&rows), was, "the copy it was made from is as it was");
            }
        }
    }

    /// A row written with the value it had, in an unshared copy of its leaf: no difference.
    #[test]
    fn a_row_written_with_its_old_value_is_no_difference() {
        let map: IdMap<V> = (1..=500u128).map(|n| (ObjectId::from_u128(n), V(n as u64))).collect();
        let mut again = map.clone();
        for n in [7u128, 8, 300] {
            again.insert(ObjectId::from_u128(n), V(n as u64));
        }
        assert!(!map.ptr_eq(&again));
        assert!(differs(&map, &again).is_empty());
        again.insert(ObjectId::from_u128(8), V(0));
        assert_eq!(differs(&map, &again), [(ObjectId::from_u128(8), Some(V(8)), Some(V(0)))]);
    }
}
