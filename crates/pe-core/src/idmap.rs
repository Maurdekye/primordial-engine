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

use std::cell::Cell;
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

impl<T: ArcRow> Row for Arc<T> {
    type Sum = T::Sum;
    fn sum(&self) -> T::Sum {
        T::sum(self)
    }
    fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(self, other)
    }
}

type Kids<V> = [Option<Arc<Node<V>>>; FAN];

#[derive(Clone)]
enum Node<V: Row> {
    /// 1 to [`LEAF_ROWS`] rows, in id order.
    Leaf { rows: Vec<(ObjectId, V)>, sum: V::Sum },
    /// More than [`LEAF_ROWS`] rows, not all with the same digit at `at`; before it their ids agree (`head`, the rest 0).
    Branch(Branch<V>),
}

#[derive(Clone)]
struct Branch<V: Row> {
    at: u32,
    head: u128,
    /// Each child at the first digit it covers. A child of more than [`LEAF_ROWS`] rows covers one digit. A leaf covers
    /// the whole part it stands for in the splits (half of the digits, a quarter, down to one): the largest whose rows
    /// fit, never all of them.
    kids: Kids<V>,
    /// For each digit where its child sits in `kids`; its own place where nothing covers it.
    cover: [u8; FAN],
    len: usize,
    sum: V::Sum,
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

/// How many nodes this thread's look-ups by id ([`IdMap::get`] and [`IdMap::contains_key`]) have passed so far, in every map:
/// [`visits`] leaves them out.
#[doc(hidden)]
pub fn looked() -> u64 {
    LOOKED.with(Cell::get)
}

fn sum_rows<V: Row>(rows: &[(ObjectId, V)]) -> V::Sum {
    rows.iter().fold(V::Sum::default(), |s, (_, v)| s.add(v.sum()))
}

impl<V: Row> Branch<V> {
    /// A branch with no children yet.
    fn new(at: u32, head: u128) -> Branch<V> {
        let (kids, cover) = (std::array::from_fn(|_| None), std::array::from_fn(|d| d as u8));
        Branch { at, head, kids, cover, len: 0, sum: V::Sum::default() }
    }

    fn total(&mut self) {
        (self.len, self.sum) = (0, V::Sum::default());
        for k in self.kids.iter().flatten() {
            self.len += k.len();
            self.sum = self.sum.add(k.sum());
        }
    }

    fn put(&mut self, from: usize, wide: usize, kid: Node<V>) {
        self.kids[from] = Some(Arc::new(kid));
        self.cover[from..from + wide].fill(from as u8);
    }

    /// The child at `from`, which covers `wide` digits, goes.
    fn clear(&mut self, from: usize, wide: usize) -> Option<Arc<Node<V>>> {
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
    fn place(&mut self, mut rows: Vec<(ObjectId, V)>, from: usize, wide: usize) {
        if rows.is_empty() {
            return;
        }
        if rows.len() <= LEAF_ROWS || wide == 1 {
            return self.put(from, wide, Node::build(rows));
        }
        let mid = from + wide / 2;
        let at = self.at;
        let high = rows.split_off(rows.partition_point(|(id, _)| digit(id.to_u128(), at) < mid));
        self.place(rows, from, wide / 2);
        self.place(high, mid, wide / 2);
    }

    /// A first row for a digit nothing covers: a leaf over the largest part around it, short of the whole, with no child.
    /// (The part twice as large holds more than a leaf's rows, or one leaf would cover it already.)
    fn first(&mut self, d: usize, id: ObjectId, value: V) {
        let (mut from, mut wide) = (d, 1);
        while wide * 2 < FAN {
            let up = from & !(wide * 2 - 1);
            if self.kids[up..up + wide * 2].iter().any(Option::is_some) {
                break;
            }
            (from, wide) = (up, wide * 2);
        }
        self.put(from, wide, Node::leaf(vec![(id, value)]));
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
            if !rows.is_empty() {
                self.put(from, wide, Node::leaf(rows));
            }
        }
    }
}

/// The rows below `kids`, in id order.
fn rows_of<V: Row>(kids: &[Option<Arc<Node<V>>>]) -> Vec<(ObjectId, V)> {
    let mut rows = Vec::with_capacity(LEAF_ROWS);
    for k in kids.iter().flatten() {
        k.each(&mut |id, v| rows.push((id, v.clone())));
    }
    rows
}

impl<V: Row> Node<V> {
    fn len(&self) -> usize {
        match self {
            Node::Leaf { rows, .. } => rows.len(),
            Node::Branch(b) => b.len,
        }
    }

    fn sum(&self) -> V::Sum {
        match self {
            Node::Leaf { sum, .. } => *sum,
            Node::Branch(b) => b.sum,
        }
    }

    fn leaf(rows: Vec<(ObjectId, V)>) -> Node<V> {
        let sum = sum_rows(&rows);
        Node::Leaf { rows, sum }
    }

    /// The node of `rows` (in id order, no id twice, at least one).
    fn build(mut rows: Vec<(ObjectId, V)>) -> Node<V> {
        visit();
        if rows.len() <= LEAF_ROWS {
            return Node::leaf(rows);
        }
        let first = rows[0].0.to_u128();
        let at = split(first, rows[rows.len() - 1].0.to_u128());
        let mut b = Branch::new(at, head(first, at));
        let high = rows.split_off(rows.partition_point(|(id, _)| digit(id.to_u128(), at) < FAN / 2));
        b.place(rows, 0, FAN / 2);
        b.place(high, FAN / 2, FAN / 2);
        b.total();
        Node::Branch(b)
    }

    fn get(&self, id: ObjectId) -> Option<&V> {
        let key = id.to_u128();
        let (mut node, mut passed) = (self, 1);
        let found = loop {
            match node {
                Node::Leaf { rows, .. } => {
                    break rows.binary_search_by_key(&id, |(i, _)| *i).ok().map(|i| &rows[i].1);
                }
                Node::Branch(b) => match b.kids[usize::from(b.cover[digit(key, b.at)])].as_deref() {
                    Some(k) => (node, passed) = (k, passed + 1),
                    None => break None,
                },
            }
        };
        LOOKED.with(|n| n.set(n.get() + passed));
        found
    }

    fn insert(node: &mut Arc<Node<V>>, id: ObjectId, value: V) -> Option<V> {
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
            return None;
        }
        let (old, full) = match Arc::make_mut(node) {
            Node::Leaf { rows, sum } => {
                let old = match rows.binary_search_by_key(&id, |(i, _)| *i) {
                    Ok(i) => Some(std::mem::replace(&mut rows[i].1, value)),
                    Err(i) => {
                        rows.insert(i, (id, value));
                        None
                    }
                };
                let full = (rows.len() > LEAF_ROWS).then(|| std::mem::take(rows));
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
                        None
                    }
                    Some(k) => {
                        // A full leaf over several digits is split in this branch.
                        let splits = matches!(&**k, Node::Leaf { rows, .. }
                            if rows.len() == LEAF_ROWS && rows.binary_search_by_key(&id, |(i, _)| *i).is_err());
                        let wide = if splits { b.width(from) } else { 1 };
                        if wide > 1 {
                            visit();
                            let mut rows = rows_of(&b.kids[from..=from]);
                            rows.insert(rows.partition_point(|(i, _)| *i < id), (id, value));
                            b.clear(from, wide);
                            b.place(rows, from, wide);
                            None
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
    fn remove(node: &mut Arc<Node<V>>, id: ObjectId) -> V {
        visit();
        let (old, instead) = match Arc::make_mut(node) {
            Node::Leaf { rows, sum } => {
                let i = rows.binary_search_by_key(&id, |(i, _)| *i).expect("the id is there");
                let (_, old) = rows.remove(i);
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
                    Some(Arc::new(Node::leaf(rows_of(&b.kids))))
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
    fn each<'a>(&'a self, f: &mut dyn FnMut(ObjectId, &'a V)) {
        visit();
        match self {
            Node::Leaf { rows, .. } => rows.iter().for_each(|(id, v)| f(*id, v)),
            Node::Branch(b) => b.kids.iter().flatten().for_each(|k| k.each(f)),
        }
    }

    fn visit_if<'a>(&'a self, want: &dyn Fn(&V::Sum) -> bool, f: &mut dyn FnMut(ObjectId, &'a V)) {
        if !want(&self.sum()) {
            return;
        }
        visit();
        match self {
            Node::Leaf { rows, .. } => rows.iter().filter(|(_, v)| want(&v.sum())).for_each(|(id, v)| f(*id, v)),
            Node::Branch(b) => b.kids.iter().flatten().for_each(|k| k.visit_if(want, f)),
        }
    }

    fn iter(&self) -> Iter<'_, V> {
        let mut it = Iter { kids: Vec::new(), rows: [].iter(), left: self.len() };
        it.enter(self);
        it
    }

    /// The rows after `id`'s place.
    fn iter_after(&self, id: ObjectId) -> Iter<'_, V> {
        let key = id.to_u128();
        let mut it = Iter { kids: Vec::new(), rows: [].iter(), left: self.len() };
        let mut node = self;
        loop {
            visit();
            match node {
                Node::Leaf { rows, .. } => {
                    let from = rows.partition_point(|(i, _)| *i <= id);
                    it.left -= from;
                    it.rows = rows[from..].iter();
                    return it;
                }
                Node::Branch(b) => {
                    // An id outside this branch's: all of its rows come before it, or all after.
                    let (from, kid) = if head(key, b.at) == b.head {
                        let d = usize::from(b.cover[digit(key, b.at)]);
                        (d, b.kids[d].as_deref())
                    } else if key > b.head {
                        (FAN, None)
                    } else {
                        it.kids.push(b.kids.iter());
                        return it;
                    };
                    it.left -= b.kids[..from].iter().flatten().map(|k| k.len()).sum::<usize>();
                    it.kids.push(b.kids[(from + 1).min(FAN)..].iter());
                    match kid {
                        Some(k) => node = k,
                        None => return it,
                    }
                }
            }
        }
    }
}

/// [`IdMap::diff`]'s reader: a row's id and its value in each map.
type Differs<'f, 'a, V> = dyn FnMut(ObjectId, Option<&'a V>, Option<&'a V>) + 'f;

fn diff<'a, V: Row>(a: Option<&'a Arc<Node<V>>>, b: Option<&'a Arc<Node<V>>>, f: &mut Differs<'_, 'a, V>) {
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
    let (Node::Branch(x), Node::Branch(y)) = (&**na, &**nb) else {
        // A leaf on one side: at most [`LEAF_ROWS`] rows of the other can be the same, so the walk is over what differs.
        return merge(na.iter(), nb.iter(), f);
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

/// [`diff`] row by row.
fn merge<'a, V: Row>(a: Iter<'a, V>, b: Iter<'a, V>, f: &mut Differs<'_, 'a, V>) {
    let (mut ia, mut ib) = (a.peekable(), b.peekable());
    loop {
        match (ia.peek().map(|(id, _)| **id), ib.peek().map(|(id, _)| **id)) {
            (None, None) => return,
            (x, y) if x == y => {
                let ((&id, va), (_, vb)) = (ia.next().expect("peeked"), ib.next().expect("peeked"));
                if !va.same(vb) {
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
#[derive(Clone)]
pub struct IdMap<V: Row> {
    root: Option<Arc<Node<V>>>,
}

impl<V: Row> Default for IdMap<V> {
    fn default() -> IdMap<V> {
        IdMap { root: None }
    }
}

impl<V: Row> IdMap<V> {
    pub fn new() -> IdMap<V> {
        IdMap::default()
    }

    pub fn len(&self) -> usize {
        self.root.as_ref().map_or(0, |n| n.len())
    }

    pub fn is_empty(&self) -> bool {
        self.root.is_none()
    }

    /// The sum of every row. O(1).
    pub fn sum(&self) -> V::Sum {
        self.root.as_ref().map_or_else(V::Sum::default, |n| n.sum())
    }

    pub fn get(&self, id: &ObjectId) -> Option<&V> {
        self.root.as_ref()?.get(*id)
    }

    pub fn contains_key(&self, id: &ObjectId) -> bool {
        self.get(id).is_some()
    }

    /// Sets `id`'s row, and gives the one it replaces.
    pub fn insert(&mut self, id: ObjectId, value: V) -> Option<V> {
        match &mut self.root {
            Some(n) => Node::insert(n, id, value),
            None => {
                self.root = Some(Arc::new(Node::leaf(vec![(id, value)])));
                None
            }
        }
    }

    /// Takes `id`'s row out. Copies nothing if it has none.
    pub fn remove(&mut self, id: &ObjectId) -> Option<V> {
        if !self.contains_key(id) {
            return None;
        }
        let root = self.root.as_mut()?;
        let old = Node::remove(root, *id);
        if root.len() == 0 {
            self.root = None;
        }
        Some(old)
    }

    /// The rows, in id order.
    pub fn iter(&self) -> Iter<'_, V> {
        self.root.as_ref().map_or_else(|| Iter { kids: Vec::new(), rows: [].iter(), left: 0 }, |n| n.iter())
    }

    /// The rows whose ids come after `id`, in id order, for a walk that goes on where it stopped. Costs the depth to begin.
    pub fn iter_after(&self, id: ObjectId) -> Iter<'_, V> {
        self.root.as_ref().map_or_else(|| Iter { kids: Vec::new(), rows: [].iter(), left: 0 }, |n| n.iter_after(id))
    }

    pub fn keys(&self) -> impl Iterator<Item = &ObjectId> {
        self.iter().map(|(id, _)| id)
    }

    pub fn values(&self) -> impl Iterator<Item = &V> {
        self.iter().map(|(_, v)| v)
    }

    /// The `n`th row in id order, from 0. Costs a walk down, so something that goes round a map a few rows at a time
    /// needn't go over it.
    pub fn nth(&self, mut n: usize) -> Option<(&ObjectId, &V)> {
        let mut node = self.root.as_deref()?;
        loop {
            visit();
            match node {
                Node::Leaf { rows, .. } => return rows.get(n).map(|(id, v)| (id, v)),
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

    /// Whether the two are one map: the same nodes, so nothing differs. False for equal maps built apart.
    pub fn ptr_eq(&self, other: &IdMap<V>) -> bool {
        match (&self.root, &other.root) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        }
    }

    /// Gives `f` every row only one of the two maps has, and every row whose values aren't the same ([`Row::same`]), in
    /// id order: its id, its value here and its value in `other`. What the maps share is passed over, so between a map
    /// and one edited from a clone of it this costs what the edits touched.
    pub fn diff<'a>(&'a self, other: &'a IdMap<V>, mut f: impl FnMut(ObjectId, Option<&'a V>, Option<&'a V>)) {
        diff(self.root.as_ref(), other.root.as_ref(), &mut f);
    }

    /// Gives `f`, in id order, the rows whose sum `want` holds for, asking each node first. `want` must hold for a sum
    /// whenever it holds for a part of it ("some row is of this kind").
    pub fn visit_if<'a>(&'a self, want: impl Fn(&V::Sum) -> bool, mut f: impl FnMut(ObjectId, &'a V)) {
        if let Some(n) = &self.root {
            n.visit_if(&want, &mut f);
        }
    }

    /// The nodes with their digit, head and ids, for tests that the shape follows from the ids.
    #[cfg(test)]
    fn shape(&self) -> String {
        fn go<V: Row>(n: &Node<V>, out: &mut String) {
            match n {
                Node::Leaf { rows, .. } => {
                    out.push_str(&format!("[{:?}]", rows.iter().map(|(id, _)| id.to_u128()).collect::<Vec<_>>()));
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

impl<V: Row> FromIterator<(ObjectId, V)> for IdMap<V> {
    /// In any order; of rows with the same id the last one stays.
    fn from_iter<I: IntoIterator<Item = (ObjectId, V)>>(rows: I) -> IdMap<V> {
        let mut rows: Vec<(ObjectId, V)> = rows.into_iter().collect();
        if !rows.windows(2).all(|w| w[0].0 < w[1].0) {
            rows = rows.into_iter().collect::<std::collections::BTreeMap<_, _>>().into_iter().collect();
        }
        IdMap { root: (!rows.is_empty()).then(|| Arc::new(Node::build(rows))) }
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

impl<'a, V: Row> IntoIterator for &'a IdMap<V> {
    type Item = (&'a ObjectId, &'a V);
    type IntoIter = Iter<'a, V>;
    fn into_iter(self) -> Iter<'a, V> {
        self.iter()
    }
}

/// [`IdMap::iter`]'s rows.
pub struct Iter<'a, V: Row> {
    /// The children still to come, of each branch on the way down.
    kids: Vec<std::slice::Iter<'a, Option<Arc<Node<V>>>>>,
    rows: std::slice::Iter<'a, (ObjectId, V)>,
    left: usize,
}

impl<'a, V: Row> Iter<'a, V> {
    fn over(kids: &'a [Option<Arc<Node<V>>>]) -> Iter<'a, V> {
        let left = kids.iter().flatten().map(|k| k.len()).sum();
        Iter { kids: vec![kids.iter()], rows: [].iter(), left }
    }

    fn enter(&mut self, node: &'a Node<V>) {
        visit();
        match node {
            Node::Leaf { rows, .. } => self.rows = rows.iter(),
            Node::Branch(b) => self.kids.push(b.kids.iter()),
        }
    }
}

impl<'a, V: Row> Iterator for Iter<'a, V> {
    type Item = (&'a ObjectId, &'a V);

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some((id, v)) = self.rows.next() {
                self.left -= 1;
                return Some((id, v));
            }
            match self.kids.last_mut()?.next() {
                Some(Some(k)) => self.enter(k),
                Some(None) => {}
                None => {
                    self.kids.pop();
                }
            }
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.left, Some(self.left))
    }
}

impl<V: Row> ExactSizeIterator for Iter<'_, V> {}
impl<V: Row> FusedIterator for Iter<'_, V> {}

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
        fn nodes(n: &Arc<Node<V>>, out: &mut std::collections::BTreeSet<usize>) {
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
}
