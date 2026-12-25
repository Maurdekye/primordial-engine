//! A sorted table in a file that only grows: bytes to bytes, in nodes of about [`FULL`] bytes. A change writes the nodes it
//! concerns and those above them anew behind everything else, and the ones it leaves alone stay where they are. So it
//! costs what changes, and every older root still names the table as it was.
//!
//! - **The home's table of contents is one** (regions, `41-saving-file.md`). It is derived from the saves, so whoever
//!   finds a fault in it ([`TableError::Bad`]) reads those instead.
//! - **A table can come from a stranger.** Each reference has the hash of the node it names, and a node's keys are in
//!   order, start with the one its parent names it by and end before the next. So there are no circles, and no node is
//!   reached twice: a walk ends after at most as many nodes as the table has keys.

use std::io;

use pe_core::Hash;

/// A node is split when it would be larger than this.
const FULL: usize = 4096;
/// A node smaller than this takes in one beside it.
const SMALL: usize = 1024;
/// The most levels of nodes above the leaves. Even with two keys a node that is more than there are numbers.
const DEEP: u8 = 64;

/// The bytes of a file.
pub trait Bytes {
    /// `len` bytes from `at` on. An error where the file has no such bytes.
    fn bytes(&self, at: u64, len: usize) -> io::Result<Vec<u8>>;
}

impl Bytes for Vec<u8> {
    fn bytes(&self, at: u64, len: usize) -> io::Result<Vec<u8>> {
        let from = usize::try_from(at).ok();
        let b = from.and_then(|a| self.get(a..a.checked_add(len)?));
        b.map(<[u8]>::to_vec).ok_or_else(|| io::ErrorKind::UnexpectedEof.into())
    }
}

#[derive(Debug)]
pub enum TableError {
    Io(io::Error),
    /// Something in the table is wrong: the saves have to be read instead.
    Bad,
}

impl From<io::Error> for TableError {
    fn from(e: io::Error) -> TableError {
        // A reference to behind the file's end is the table's fault, not the disk's.
        if e.kind() == io::ErrorKind::UnexpectedEof { TableError::Bad } else { TableError::Io(e) }
    }
}

type Done<T> = Result<T, TableError>;

/// Where a node is, and its hash.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Node {
    at: u64,
    len: u32,
    hash: [u8; 16],
}

/// How long a [`Node`] is as bytes.
const NODE: usize = 8 + 4 + 16;

impl Node {
    fn to_bytes(self) -> Vec<u8> {
        [&self.at.to_le_bytes()[..], &self.len.to_le_bytes(), &self.hash].concat()
    }

    fn from(b: &[u8]) -> Option<Node> {
        let (at, b) = b.split_first_chunk()?;
        let (len, b) = b.split_first_chunk()?;
        Some(Node { at: u64::from_le_bytes(*at), len: u32::from_le_bytes(*len), hash: b.try_into().ok()? })
    }
}

/// A table: its topmost node and how many levels are below that.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Root {
    node: Node,
    level: u8,
}

/// How long a [`Root`] is as bytes.
pub const ROOT: usize = NODE + 1;

impl Root {
    pub fn to_bytes(self) -> Vec<u8> {
        let mut b = self.node.to_bytes();
        b.push(self.level);
        b
    }

    pub fn from(b: &[u8]) -> Option<Root> {
        let (level, node) = b.split_last()?;
        (*level <= DEEP).then_some(Root { node: Node::from(node)?, level: *level })
    }
}

/// A key and what it has: a value in a leaf, a [`Node`] above. A node is named by its first key.
type Entry = (Vec<u8>, Vec<u8>);
/// What to do with a key: give it a value, or take it out.
pub type Edit = (Vec<u8>, Option<Vec<u8>>);

fn shared(a: &[u8], b: &[u8]) -> usize {
    a.iter().zip(b).take_while(|(x, y)| x == y).count()
}

/// What entry `e` takes behind one with the key `before`.
fn size(before: &[u8], e: &Entry) -> usize {
    3 + e.0.len() - shared(before, &e.0) + e.1.len()
}

fn sizes(all: &[Entry]) -> usize {
    all.iter().enumerate().map(|(i, e)| size(if i == 0 { &[] } else { &all[i - 1].0 }, e)).sum()
}

fn encode(level: u8, all: &[Entry]) -> Vec<u8> {
    let mut b = vec![level];
    b.extend_from_slice(&(all.len() as u16).to_le_bytes());
    let mut before: &[u8] = &[];
    for (k, v) in all {
        let s = shared(before, k);
        b.extend_from_slice(&[s as u8, (k.len() - s) as u8, v.len() as u8]);
        b.extend_from_slice(&k[s..]);
        b.extend_from_slice(v);
        before = k;
    }
    b
}

fn decode(bytes: &[u8], level: u8) -> Option<Vec<Entry>> {
    let (head, mut b) = bytes.split_first_chunk::<3>()?;
    if head[0] != level {
        return None;
    }
    let n = usize::from(u16::from_le_bytes([head[1], head[2]]));
    let mut all: Vec<Entry> = Vec::with_capacity(n.min(b.len() / 3));
    for _ in 0..n {
        let (&[s, k, v], rest) = b.split_first_chunk::<3>()?;
        let (own, rest) = rest.split_at_checked(usize::from(k))?;
        let (value, rest) = rest.split_at_checked(usize::from(v))?;
        let before: &[u8] = all.last().map_or(&[], |e| &e.0);
        let key = [before.get(..usize::from(s))?, own].concat();
        if all.last().is_some_and(|e| e.0 >= key) {
            return None;
        }
        all.push((key, value.to_vec()));
        b = rest;
    }
    (b.is_empty() && !all.is_empty()).then_some(all)
}

/// Reads a node on `level` that its parent says starts with the key `first` and whose keys are all below `end`.
fn node(src: &dyn Bytes, n: Node, level: u8, first: Option<&[u8]>, end: Option<&[u8]>) -> Done<Vec<Entry>> {
    // One node is never much longer than FULL; a longer one is nonsense, and nobody should ask for its memory.
    if n.len as usize > FULL + 1024 {
        return Err(TableError::Bad);
    }
    let b = src.bytes(n.at, n.len as usize)?;
    let all = (Hash::plain(&b).0[..16] == n.hash).then(|| decode(&b, level)).flatten().ok_or(TableError::Bad)?;
    let fits = first.is_none_or(|f| all[0].0 == f) && end.is_none_or(|e| all[all.len() - 1].0.as_slice() < e);
    if fits { Ok(all) } else { Err(TableError::Bad) }
}

fn below(all: &[Entry], i: usize) -> Done<Node> {
    Node::from(&all[i].1).ok_or(TableError::Bad)
}

/// A stretch of keys, from the first on and before the second.
pub type Stretch = (Vec<u8>, Vec<u8>);

/// `key` alone.
pub fn only(key: Vec<u8>) -> Stretch {
    let to = [&key[..], &[0]].concat();
    (key, to)
}

/// Calls `f` with every key in one of `wants`, in order, with its value. Those are in order and don't overlap. Each node
/// is read once, however many of them lead there.
pub fn ranges(src: &dyn Bytes, root: Option<Root>, wants: &[Stretch], f: &mut dyn FnMut(&[u8], &[u8])) -> Done<()> {
    debug_assert!(wants.windows(2).all(|w| w[0].1 <= w[1].0));
    let Some(root) = root.filter(|_| !wants.is_empty()) else { return Ok(()) };
    let all = node(src, root.node, root.level, None, None)?;
    walk(src, &all, root.level, None, wants, f)
}

fn walk(
    src: &dyn Bytes,
    all: &[Entry],
    level: u8,
    end: Option<&[u8]>,
    mut wants: &[Stretch],
    f: &mut dyn FnMut(&[u8], &[u8]),
) -> Done<()> {
    let mut i = 0;
    while let Some((from, _)) = wants.first() {
        // The entry that `from` falls to: in a leaf the first from there on, above the last that starts before or there.
        let to = all[i..].partition_point(|e| e.0 < *from) + i;
        i = if level > 0 && all.get(to).is_none_or(|e| e.0 != *from) { to.saturating_sub(1).max(i) } else { to };
        let Some((k, v)) = all.get(i) else { break };
        let end = all.get(i + 1).map(|e| e.0.as_slice()).or(end);
        if level == 0 {
            if *k < wants[0].1 {
                f(k, v);
                i += 1;
            } else {
                wants = &wants[1..];
            }
            continue;
        }
        let n = end.map_or(wants.len(), |e| wants.partition_point(|w| w.0.as_slice() < e));
        // None of them if the first ends before this node, which only a node's first entry can start behind.
        if wants[..n].iter().any(|w| *k < w.1) {
            let under = node(src, below(all, i)?, level - 1, Some(k), end)?;
            walk(src, &under, level - 1, end, &wants[..n], f)?;
        }
        // One that reaches past this node goes on in the next.
        let done = end.map_or(wants.len(), |e| wants.partition_point(|w| w.1.as_slice() <= e));
        wants = &wants[done..];
        i += 1;
        if i == all.len() {
            break;
        }
    }
    Ok(())
}

/// For each of `wants`, which are in the order of their first keys, whether the table has a key in it. Each node is read once
/// at most, and only for those that the keys above it leave open.
pub fn any(src: &dyn Bytes, root: Option<Root>, wants: &[Stretch]) -> Done<Vec<bool>> {
    debug_assert!(wants.windows(2).all(|w| w[0].0 <= w[1].0));
    let mut out = vec![false; wants.len()];
    if let Some(root) = root.filter(|_| !wants.is_empty()) {
        let all = node(src, root.node, root.level, None, None)?;
        any_below(src, &all, root.level, None, &wants.iter().enumerate().collect::<Vec<_>>(), &mut out)?;
    }
    Ok(out)
}

fn any_below(
    src: &dyn Bytes,
    all: &[Entry],
    level: u8,
    end: Option<&[u8]>,
    mut wants: &[(usize, &Stretch)],
    out: &mut [bool],
) -> Done<()> {
    while let Some((_, w)) = wants.first() {
        // Those that begin before the same entry. It names a node by a key that is in it, so what reaches it has one.
        let i = all.partition_point(|e| e.0 < w.0);
        let n = all.get(i).map_or(wants.len(), |e| wants.partition_point(|w| w.1.0 <= e.0));
        let (these, others) = wants.split_at(n);
        wants = others;
        let mut open = Vec::new();
        for &(k, w) in these {
            out[k] = all.get(i).is_some_and(|e| e.0 < w.1);
            if !out[k] && level > 0 && i > 0 {
                open.push((k, w));
            }
        }
        if !open.is_empty() {
            // Only the node before it can have one.
            let end = all.get(i).map(|e| e.0.as_slice()).or(end);
            let under = node(src, below(all, i - 1)?, level - 1, Some(&all[i - 1].0), end)?;
            any_below(src, &under, level - 1, end, &open, out)?;
        }
    }
    Ok(())
}

/// Where new nodes go: it takes each and says where in the file it will be.
pub type Put<'a> = dyn FnMut(Vec<u8>) -> u64 + 'a;

/// The table `root` with `edits` in it, which are in the order of their keys, each key once. `None` is the empty table.
/// Keys and values are at most 255 bytes long.
pub fn edit(src: &dyn Bytes, root: Option<Root>, edits: &[Edit], put: &mut Put<'_>) -> Done<Option<Root>> {
    debug_assert!(edits.windows(2).all(|w| w[0].0 < w[1].0));
    let (mut all, mut level) = match root {
        Some(r) => match edited(src, &node(src, r.node, r.level, None, None)?, r.level, None, edits, put)? {
            Some(all) => (all, r.level),
            None => return Ok(root),
        },
        None => (merged(&[], edits), 0),
    };
    loop {
        match all.len() {
            0 => return Ok(None),
            1 if level > 0 => return Ok(Some(Root { node: below(&all, 0)?, level: level - 1 })),
            _ => all = cut(level, all, put),
        }
        level += 1;
    }
}

fn merged(all: &[Entry], edits: &[Edit]) -> Vec<Entry> {
    let mut out = Vec::with_capacity(all.len() + edits.len());
    let mut old = all.iter().peekable();
    for (k, v) in edits {
        while let Some(e) = old.next_if(|e| e.0 < *k) {
            out.push(e.clone());
        }
        old.next_if(|e| e.0 == *k);
        out.extend(v.iter().map(|v| (k.clone(), v.clone())));
    }
    out.extend(old.cloned());
    out
}

/// What stands below a node after an edit.
enum Under {
    /// A node as it was.
    Kept(Entry),
    /// The entries of what was one, not yet in any.
    Loose(Vec<Entry>),
}

/// The table `root` with every node of it at `from` or later: those before are written again, and those above them. For a file
/// whose beginning goes. A node never names one that is written after it, so only the nodes above the leaves are read, one in
/// about a hundred.
pub fn raise(src: &dyn Bytes, root: Option<Root>, from: u64, put: &mut Put<'_>) -> Done<Option<Root>> {
    let Some(root) = root else { return Ok(None) };
    Ok(Some(Root { node: raised(src, root.node, root.level, None, None, from, put)?, ..root }))
}

fn raised(
    src: &dyn Bytes,
    n: Node,
    level: u8,
    first: Option<&[u8]>,
    end: Option<&[u8]>,
    from: u64,
    put: &mut Put<'_>,
) -> Done<Node> {
    if level == 0 && n.at >= from {
        return Ok(n);
    }
    let mut all = node(src, n, level, first, end)?;
    if level > 0 {
        let mut changed = false;
        for i in 0..all.len() {
            let was = below(&all, i)?;
            let until = all.get(i + 1).map(|e| e.0.as_slice()).or(end);
            let is = raised(src, was, level - 1, Some(&all[i].0), until, from, put)?;
            changed |= is != was;
            all[i].1 = is.to_bytes();
        }
        if !changed && n.at >= from {
            return Ok(n);
        }
    }
    let b = encode(level, &all);
    Ok(Node { hash: std::array::from_fn(|i| Hash::plain(&b).0[i]), len: b.len() as u32, at: put(b) })
}

/// The entries of the node with the entries `all` after `edits`; `None` if they are the same.
fn edited(
    src: &dyn Bytes,
    all: &[Entry],
    level: u8,
    end: Option<&[u8]>,
    edits: &[Edit],
    put: &mut Put<'_>,
) -> Done<Option<Vec<Entry>>> {
    if level == 0 {
        let new = merged(all, edits);
        return Ok((new != all).then_some(new));
    }
    let mut under = Vec::with_capacity(all.len());
    let (mut rest, mut changed) = (edits, false);
    let end_of = |i: usize| all.get(i + 1).map(|e| e.0.as_slice()).or(end);
    for (i, e) in all.iter().enumerate() {
        // What comes before the first key goes into the first node.
        let n = all.get(i + 1).map_or(rest.len(), |next| rest.partition_point(|x| x.0 < next.0));
        let (mine, others) = rest.split_at(n);
        rest = others;
        let new = if mine.is_empty() {
            None
        } else {
            let was = node(src, below(all, i)?, level - 1, Some(&e.0), end_of(i))?;
            edited(src, &was, level - 1, end_of(i), mine, put)?
        };
        changed |= new.is_some();
        under.push(new.map_or_else(|| Under::Kept(e.clone()), Under::Loose));
    }
    if !changed {
        return Ok(None);
    }
    let mut out: Vec<Entry> = Vec::new();
    let mut loose: Vec<Entry> = Vec::new();
    // A kept node's own bounds are checked again, from its key to the next one's.
    let open = |e: &Entry| {
        let i = all.partition_point(|x| x.0 < e.0);
        node(src, below(all, i)?, level - 1, Some(&e.0), end_of(i))
    };
    for u in under {
        match u {
            Under::Loose(l) => loose.extend(l),
            Under::Kept(e) if loose.is_empty() => out.push(e),
            Under::Kept(e) if sizes(&loose) < SMALL => loose.extend(open(&e)?),
            Under::Kept(e) => {
                out.extend(cut(level - 1, std::mem::take(&mut loose), put));
                out.push(e);
            }
        }
    }
    // At the end only a kept one can stand before what is left.
    if !loose.is_empty()
        && sizes(&loose) < SMALL
        && let Some(e) = out.pop()
    {
        let mut both = open(&e)?;
        both.append(&mut loose);
        loose = both;
    }
    out.extend(cut(level - 1, loose, put));
    Ok(Some(out))
}

/// Puts `all` into nodes of about the same size, none much larger than [`FULL`], and gives an entry for each.
fn cut(level: u8, all: Vec<Entry>, put: &mut Put<'_>) -> Vec<Entry> {
    let total = sizes(&all);
    let each = total.div_ceil(total.div_ceil(FULL).max(1));
    let mut out = Vec::new();
    let mut from = 0;
    while from < all.len() {
        let (mut to, mut sum) = (from, 0);
        while to < all.len() && sum < each {
            sum += size(if to == from { &[] } else { &all[to - 1].0 }, &all[to]);
            to += 1;
        }
        let b = encode(level, &all[from..to]);
        let (len, hash) = (b.len() as u32, std::array::from_fn(|i| Hash::plain(&b).0[i]));
        out.push((all[from].0.clone(), Node { at: put(b), len, hash }.to_bytes()));
        from = to;
    }
    out
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::collections::BTreeMap;

    use super::*;

    /// A file, and how many nodes were read from it.
    #[derive(Default)]
    struct File {
        bytes: Vec<u8>,
        reads: Cell<usize>,
    }

    impl Bytes for File {
        fn bytes(&self, at: u64, len: usize) -> io::Result<Vec<u8>> {
            self.reads.set(self.reads.get() + 1);
            self.bytes.bytes(at, len)
        }
    }

    impl File {
        /// [`edit`], and how many bytes and nodes it wrote.
        fn edit(&mut self, root: Option<Root>, edits: &[Edit]) -> (Option<Root>, usize, usize) {
            let (from, mut new, mut nodes) = (self.bytes.len(), Vec::new(), 0);
            let root = edit(self, root, edits, &mut |b| {
                let at = from + new.len();
                new.extend(b);
                nodes += 1;
                at as u64
            });
            self.bytes.append(&mut new);
            (root.expect("a sound table"), self.bytes.len() - from, nodes)
        }

        fn all(&self, root: Option<Root>) -> Done<Vec<Entry>> {
            self.part(root, &[], None)
        }

        fn part(&self, root: Option<Root>, from: &[u8], to: Option<&[u8]>) -> Done<Vec<Entry>> {
            let mut out = Vec::new();
            let to = to.map_or(vec![255; 300], <[u8]>::to_vec);
            ranges(self, root, &[(from.to_vec(), to)], &mut |k, v| out.push((k.to_vec(), v.to_vec())))?;
            Ok(out)
        }
    }

    fn get(f: &File, root: Option<Root>, key: &[u8]) -> Done<Option<Vec<u8>>> {
        let mut found = None;
        ranges(f, root, &[only(key.to_vec())], &mut |_, v| found = Some(v.to_vec()))?;
        Ok(found)
    }

    /// Always the same numbers, without a pattern.
    struct Dice(u64);

    impl Dice {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^ (z >> 31)
        }

        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    fn key(n: u64) -> Vec<u8> {
        [&[3][..], &n.to_be_bytes()].concat()
    }

    fn entries(m: &BTreeMap<Vec<u8>, Vec<u8>>) -> Vec<Entry> {
        m.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
    }

    /// Whatever is put in and taken out, the table holds what a plain sorted map holds, and so does every older root.
    #[test]
    fn a_table_holds_what_a_map_holds() {
        for seed in 0..40 {
            let mut d = Dice(seed);
            let (mut f, mut root, mut map) = (File::default(), None, BTreeMap::new());
            let mut older = Vec::new();
            for round in 0..40 {
                let mut edits = BTreeMap::new();
                // Some rounds take out nearly all of a stretch, so that nodes become small and go.
                let (from, wide) = (d.below(3000), d.below(1500) + 1);
                let (many, out) = (d.below(400), if round % 5 == 4 { 95 } else { 30 });
                for _ in 0..many {
                    let mut k = key(from + d.below(wide));
                    k.extend(vec![7; (k[8] % 5) as usize * 9]);
                    let v = (d.below(100) >= out).then(|| vec![d.next() as u8; d.below(60) as usize]);
                    edits.insert(k, v);
                }
                for (k, v) in &edits {
                    match v {
                        Some(v) => drop(map.insert(k.clone(), v.clone())),
                        None => drop(map.remove(k)),
                    }
                }
                let edits: Vec<Edit> = edits.into_iter().collect();
                root = f.edit(root, &edits).0;
                assert_eq!(f.all(root).unwrap(), entries(&map), "seed {seed}, round {round}");
                assert_eq!(f.edit(root, &edits), (root, 0, 0), "what is there already writes nothing");
                let (a, b) = (key(d.below(4500)), key(d.below(4500)));
                let (a, b) = if a < b { (a, b) } else { (b, a) };
                let part: Vec<Entry> = entries(&map).into_iter().filter(|e| a <= e.0 && e.0 < b).collect();
                assert_eq!(f.part(root, &a, Some(&b)).unwrap(), part);
                assert_eq!(get(&f, root, &a).unwrap(), map.get(&a).cloned());
                // Many at once: single keys and stretches, there or not.
                let mut ends: Vec<u64> = (0..2 * d.below(40)).map(|_| d.below(4600)).collect();
                ends.sort();
                ends.dedup();
                let wants: Vec<Stretch> = ends
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|w| if w[0] % 3 == 0 { only(key(w[0])) } else { (key(w[0]), key(w[1])) })
                    .collect();
                let mut out = Vec::new();
                f.reads.set(0);
                ranges(&f, root, &wants, &mut |k, v| out.push((k.to_vec(), v.to_vec()))).unwrap();
                let part = entries(&map).into_iter().filter(|e| wants.iter().any(|w| w.0 <= e.0 && e.0 < w.1));
                assert_eq!(out, part.collect::<Vec<_>>(), "seed {seed}, round {round}");
                let reads = f.reads.get();
                f.reads.set(0);
                f.all(root).unwrap();
                let whole = f.reads.get();
                assert!(reads <= whole, "no node is read twice");
                // And whether there is anything, also in stretches that lie in one another.
                let mut more = wants.clone();
                more.extend(wants.iter().map(|w| (w.0.clone(), key(4600))));
                more.sort();
                let has = |w: &Stretch| map.range(w.0.clone()..).next().is_some_and(|(k, _)| *k < w.1);
                f.reads.set(0);
                assert_eq!(any(&f, root, &more).unwrap(), more.iter().map(has).collect::<Vec<_>>());
                assert!(f.reads.get() <= whole, "nor here");
                older.push((root, entries(&map)));
            }
            older.iter().for_each(|(r, m)| assert_eq!(f.all(*r).unwrap(), *m));
            // Everything before some place in the file goes, and the table stays as it is.
            let from = d.below(f.bytes.len() as u64 + 1);
            let (at, mut new, mut nodes) = (f.bytes.len(), Vec::new(), 0);
            let raised = raise(&f, root, from, &mut |b| {
                let to = (at + new.len()) as u64;
                new.extend(b);
                nodes += 1;
                to
            });
            let raised = raised.unwrap();
            let mut short = File { bytes: f.bytes.clone(), ..File::default() };
            short.bytes.extend(new);
            short.bytes[..from as usize].fill(0);
            assert_eq!(short.all(raised).unwrap(), entries(&map), "seed {seed}: from {from}");
            let again = raise(&short, raised, from, &mut |_| panic!("nothing is left before that"));
            assert_eq!((again.unwrap(), nodes > 0), (raised, raised != root));
            let gone: Vec<Edit> = map.into_keys().map(|k| (k, None)).collect();
            assert_eq!(f.edit(root, &gone).0, None, "with everything taken out nothing is left");
        }
    }

    /// One change writes a node for each level, however large the table is, and one lookup reads as many.
    #[test]
    fn a_change_costs_its_own_branch() {
        for (n, most) in [(1_000, 2), (100_000, 3), (1_000_000, 4)] {
            let mut f = File::default();
            let all: Vec<Edit> = (0..n).map(|i| (key(i * 2), Some(vec![1; 24]))).collect();
            let (root, bytes, _) = f.edit(None, &all);
            f.reads.set(0);
            let (root, one, nodes) = f.edit(root, &[(key(n + 1), Some(vec![2; 24]))]);
            assert!(nodes <= most + 1 && one <= (most + 1) * FULL, "{n} keys: {nodes} nodes, {one} bytes");
            f.reads.set(0);
            assert_eq!(get(&f, root, &key(n + 1)).unwrap(), Some(vec![2; 24]));
            assert!(f.reads.get() <= most, "{n} keys: {} nodes read", f.reads.get());
            println!("{n} keys: {} KB, one change {one} bytes in {nodes} nodes", bytes / 1024);
        }
    }

    /// Whatever byte of it is wrong, a table is refused or right, and never anything else.
    #[test]
    fn a_damaged_table_is_never_believed() {
        let mut f = File::default();
        let all: Vec<Edit> = (0..600).map(|i| (key(i), Some(vec![i as u8; 9]))).collect();
        let root = f.edit(None, &all).0;
        let right = f.all(root).unwrap();
        assert!(root.unwrap().level > 0);
        for i in 0..f.bytes.len() {
            f.bytes[i] ^= 1 << (i % 8);
            assert!(matches!(f.all(root), Err(TableError::Bad)), "byte {i}");
            f.bytes[i] ^= 1 << (i % 8);
        }
        assert_eq!(f.all(root).unwrap(), right);
        for cut in [0, 1, f.bytes.len() / 2, f.bytes.len() - 1] {
            let short = File { bytes: f.bytes[..cut].to_vec(), ..File::default() };
            assert!(matches!(short.all(root), Err(TableError::Bad)));
        }
    }

    /// A table made to look sound, with right hashes, whose nodes name one another wrongly.
    #[test]
    fn a_crafted_table_is_refused() {
        let mut f = File::default();
        let mut put = |level, all: &[Entry]| {
            let b = encode(level, all);
            let n = Node {
                at: f.bytes.len() as u64,
                len: b.len() as u32,
                hash: std::array::from_fn(|i| Hash::plain(&b).0[i]),
            };
            f.bytes.extend(b);
            n
        };
        let leaf = |ks: &[u64]| -> Vec<Entry> { ks.iter().map(|k| (key(*k), vec![1])).collect() };
        let (a, b) = (put(0, &leaf(&[1, 2, 9])), put(0, &leaf(&[5, 6])));
        let over = |all: &[(u64, Node)]| -> Vec<Entry> { all.iter().map(|(k, n)| (key(*k), n.to_bytes())).collect() };
        let long: Vec<Entry> = (0..700).map(|k| (key(k), vec![0; 9])).collect();
        let mut bad = vec![
            ("one node twice", put(1, &over(&[(1, a), (5, a)])), 1),
            ("another first key", put(1, &over(&[(0, a), (10, b)])), 1),
            ("keys that reach into the next", put(1, &over(&[(1, a), (5, b)])), 1),
            ("a leaf as a node", a, 1),
            ("a node as a leaf", put(1, &over(&[(5, b)])), 0),
            ("keys out of order", put(0, &leaf(&[2, 1])), 0),
            ("a key twice", put(0, &leaf(&[2, 2])), 0),
            ("no keys", put(0, &[]), 0),
            ("no node where one is named", put(1, &leaf(&[1])), 1),
            ("far too long", put(0, &long), 0),
        ];
        let good = put(1, &over(&[(5, b)]));
        bad.push(("behind the end", Node { at: u64::MAX, ..good }, 1));
        let root = |node, level| Some(Root { node, level });
        assert_eq!(f.all(root(good, 1)).unwrap(), leaf(&[5, 6]));
        for (name, node, level) in bad {
            assert!(matches!(f.all(root(node, level)), Err(TableError::Bad)), "{name}");
            let all: Vec<Edit> = [1, 5, 9].map(|k| (key(k), None)).to_vec();
            let _ = edit(&f, root(node, level), &all, &mut |_| 0);
        }
        assert_eq!(Root::from(&root(good, 1).unwrap().to_bytes()), root(good, 1));
        assert_eq!(Root::from(&[9; ROOT - 1]), None);
        assert_eq!(Root::from(&root(good, DEEP + 1).unwrap().to_bytes()), None);
    }
}
