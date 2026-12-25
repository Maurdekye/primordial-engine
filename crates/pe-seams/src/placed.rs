//! Where a node is in the tree of a domain's objects by cell (world-model.md 6.2), and which nodes are below it: the same
//! walk for whoever compares two trees, serves one or checks what it was sent.

use std::collections::BTreeSet;

use pe_core::coords::CellKey;

use crate::cubes::{TOP_LEVEL, cube_at, octant_of};
use crate::entry::DomainId;
use crate::ids::{Hash, Hasher, ObjectId};
use crate::replica::{LeafKey, Nibbles, Node, Tree, TreePath, object_hash};

/// (S2 v1.43) A place in the tree by cell. Whatever isn't there is answered with [`Node::Empty`].
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Placed {
    /// Its root, [`Node::Placed`].
    Root,
    /// The node with everything in this cube, [`Node::Cube`]: the largest one that lies in it.
    Cubes(CellKey),
    /// What lies in this cell, [`Node::Cell`].
    Cell(CellKey),
    /// A node of the trie over the things in this cell, by their ids. A leaf there names a [`Node::Thing`] by its hash.
    Things { cell: CellKey, prefix: Nibbles },
    /// A node of the trie over the marks of what went in this cell ([`GONE`]), by the ids of the objects.
    Gone { cell: CellKey, prefix: Nibbles },
    /// This thing, whichever cell it lies in: so one that only moved is compared with itself, and none of its parts are
    /// fetched.
    Thing(ObjectId),
    /// A node of the trie over this thing's parts.
    Parts { thing: ObjectId, prefix: Nibbles },
    /// A node of the trie over the objects that have no place.
    Nowhere(Nibbles),
    /// A node of the trie over the rows that name no object there is, of this table, whose rows go with their object.
    Left { table: u8, prefix: Nibbles },
}

/// The table of the marks that removed objects leave: pe-world's tombstones. Each hangs in the cell where its object lay, or
/// with the rows that name no object there is if that lay in none. So whoever has the cell's hash and this branch can prove
/// that a thing went, whatever else they have.
pub const GONE: u8 = 6;

/// In place of a table's index, a domain's physics: the hash of a static body, by its object, and that of a group of moving
/// bodies, by its least member ([`TreePath::Statics`](crate::TreePath::Statics), [`TreePath::Groups`](crate::TreePath::Groups)).
/// Each is one row, the object's id as its key and the hash as its value.
pub const STATICS: u8 = 254;
pub const GROUPS: u8 = 255;

/// A record of [`LeafKey::Placed`]: `the length u64 of the object's own record ‖ it ‖ how many tables u8`, then for each table
/// with rows that name it, in order, `its index u8 ‖ the length u64 of the table's record of them ‖ it`.
pub fn record(own: &[u8], rows: &[(u8, Vec<u8>)]) -> Vec<u8> {
    let mut out = (own.len() as u64).to_le_bytes().to_vec();
    out.extend_from_slice(own);
    out.push(rows.len() as u8);
    for (table, rows) in rows {
        out.push(*table);
        out.extend_from_slice(&(rows.len() as u64).to_le_bytes());
        out.extend_from_slice(rows);
    }
    out
}

/// Tables' records, each with its table's index.
pub type Rows<'a> = Vec<(u8, &'a [u8])>;

/// The object's own record and the tables' in a [`record`]; `None` for one that isn't put together so.
pub fn read_record(bytes: &[u8]) -> Option<(&[u8], Rows<'_>)> {
    fn long<'a>(b: &mut &'a [u8]) -> Option<&'a [u8]> {
        let (n, rest) = b.split_first_chunk::<8>()?;
        let (one, rest) = rest.split_at_checked(usize::try_from(u64::from_le_bytes(*n)).ok()?)?;
        *b = rest;
        Some(one)
    }
    let mut b = bytes;
    let own = long(&mut b)?;
    let (&n, rest) = b.split_first()?;
    b = rest;
    let mut rows = Rows::new();
    for _ in 0..n {
        let (&table, rest) = b.split_first()?;
        b = rest;
        if rows.last().is_some_and(|(last, _)| *last >= table) {
            return None;
        }
        rows.push((table, long(&mut b)?));
    }
    b.is_empty().then_some((own, rows))
}

/// The hash of a table's record of the rows that name one object: `BLAKE3-derive("pe.table.rows") ‖ index u8 ‖ record`.
pub fn rows_hash(table: u8, record: &[u8]) -> Hash {
    let mut h = Hasher::new("pe.table.rows");
    h.write_u8(table).write(record);
    h.finish()
}

/// An object's leaf from its own record's hash and those of the rows that name it, by table in order: its own alone if there
/// are none, or `BLAKE3-derive("pe.obj.rows") ‖ own ‖ how many u8 ‖ each table's index u8 and hash`.
pub fn leaf_hash(own: Hash, rows: &[(u8, Hash)]) -> Hash {
    if rows.is_empty() {
        return own;
    }
    let mut h = Hasher::new("pe.obj.rows");
    h.write_hash(&own).write_u8(rows.len() as u8);
    for (table, rows) in rows {
        h.write_u8(*table).write_hash(rows);
    }
    h.finish()
}

/// The leaf that a record is under, from its bytes alone. `None` for one that is no leaf of a trie, a table's or the config's,
/// and for one that isn't put together right.
pub fn leaf_of(key: &LeafKey, bytes: &[u8]) -> Option<Node> {
    let (id, object_hash) = match key {
        LeafKey::Object(id) => (*id, object_hash(bytes)),
        LeafKey::Placed(id) => {
            let (own, rows) = read_record(bytes)?;
            let rows: Vec<_> = rows.into_iter().map(|(table, rows)| (table, rows_hash(table, rows))).collect();
            (*id, leaf_hash(object_hash(own), &rows))
        }
        LeafKey::Rows { table, id } => (*id, rows_hash(*table, bytes)),
        LeafKey::Table(_) | LeafKey::Physics(_) | LeafKey::Config => return None,
    };
    Some(Node::Leaf { id, object_hash })
}

/// Whether `proof`, the nodes from below a domain's down to the one above it, shows that the domain's tree by cell, whose root
/// it is named by, has this record: each node names the next by its hash, and the last names the record's leaf, or is the thing
/// it is the record of.
pub fn proves(root: Hash, proof: &[std::sync::Arc<Node>], key: &LeafKey, bytes: &[u8]) -> bool {
    let Some(leaf) = leaf_of(key, bytes) else { return false };
    let (Some(first), Some(last)) = (proof.first(), proof.last()) else { return false };
    let named = |above: &Node, h: Option<Hash>| h.is_some_and(|h| names(above, h));
    first.hash() == Some(root)
        && proof.windows(2).all(|w| named(&w[0], w[1].hash()))
        && match (&**last, &leaf) {
            (Node::Thing { id, own, .. }, Node::Leaf { id: of, object_hash }) if id == of => own == object_hash,
            (last, leaf) => named(last, leaf.hash()),
        }
}

fn names(above: &Node, h: Hash) -> bool {
    match above {
        Node::Placed { cells, nowhere, left } => *cells == h || *nowhere == h || left.iter().any(|(_, l)| *l == h),
        Node::Cube(n) => n.cell == Some(h) || n.children.iter().any(|(_, c)| *c == h),
        Node::Cell { things, gone } => *things == h || *gone == h,
        Node::Inner { children, .. } => children.iter().any(|(_, c)| *c == h),
        Node::Leaf { object_hash, .. } => *object_hash == h,
        Node::Thing { parts, .. } => *parts == h,
        Node::World { .. } | Node::Tables(_) | Node::Domain { .. } | Node::Physics { .. } | Node::Empty => false,
    }
}

impl Placed {
    /// The path of the cubes' root.
    fn all_cubes() -> Placed {
        Placed::Cubes(CellKey { level: TOP_LEVEL, c: [0; 3] })
    }

    /// The nodes below `node`, which was found here, each with the hash it is named by. Where `node` says that there's nothing,
    /// there is no node.
    pub fn below(&self, node: &Node) -> Vec<(Placed, Hash)> {
        let empty = Node::Empty.hash().expect("it has one");
        let mut below = self.named(node);
        below.retain(|(_, h)| *h != empty);
        below
    }

    fn named(&self, node: &Node) -> Vec<(Placed, Hash)> {
        let start = Nibbles::default;
        match (self, node) {
            (Placed::Root, Node::Placed { cells, nowhere, left }) => {
                let left = left.iter().map(|(table, h)| (Placed::Left { table: *table, prefix: start() }, *h));
                [(Placed::all_cubes(), *cells), (Placed::Nowhere(start()), *nowhere)].into_iter().chain(left).collect()
            }
            (Placed::Cubes(_), Node::Cube(n)) => {
                let cell = n.cell.map(|h| (Placed::Cell(n.cube), h));
                let child = |(o, h): &(u8, Hash)| Some((Placed::Cubes(cube_at(&n.cube, *o)?), *h));
                cell.into_iter().chain(n.children.iter().filter_map(child)).collect()
            }
            (Placed::Cell(cell), Node::Cell { things, gone }) => {
                let cell = *cell;
                vec![
                    (Placed::Things { cell, prefix: start() }, *things),
                    (Placed::Gone { cell, prefix: start() }, *gone),
                ]
            }
            (Placed::Things { .. }, Node::Leaf { id, object_hash }) => vec![(Placed::Thing(*id), *object_hash)],
            (Placed::Thing(_), Node::Thing { id, parts, .. }) => {
                vec![(Placed::Parts { thing: *id, prefix: start() }, *parts)]
            }
            (_, Node::Inner { prefix, children }) => {
                let child = |(n, h): &(u8, Hash)| Some((self.with_prefix(prefix.child(*n)?)?, *h));
                children.iter().filter_map(child).collect()
            }
            _ => Vec::new(),
        }
    }

    /// Whether a node with the right hash may stand here: a node of the kind that does, that lies in what was asked for. So
    /// a way down ends, whoever sent it.
    pub fn takes(&self, node: &Node) -> bool {
        match (self, node) {
            (Placed::Root, Node::Placed { .. })
            | (Placed::Cell(_), Node::Cell { .. })
            | (Placed::Cubes(_), Node::Empty) => true,
            (Placed::Cubes(cube), Node::Cube(n)) => n.cube == *cube || octant_of(cube, &n.cube).is_some(),
            (Placed::Thing(t), Node::Thing { id, .. }) => t == id,
            _ => self.prefix().is_some_and(|asked| match node {
                Node::Inner { prefix, .. } => prefix.starts_with(asked),
                Node::Leaf { id, .. } => Nibbles::of_id(*id).starts_with(asked),
                Node::Empty => true,
                _ => false,
            }),
        }
    }

    /// The place in its trie, of a path into one.
    pub fn prefix(&self) -> Option<&Nibbles> {
        match self {
            Placed::Things { prefix, .. }
            | Placed::Gone { prefix, .. }
            | Placed::Parts { prefix, .. }
            | Placed::Nowhere(prefix)
            | Placed::Left { prefix, .. } => Some(prefix),
            Placed::Root | Placed::Cubes(_) | Placed::Cell(_) | Placed::Thing(_) => None,
        }
    }

    /// Another place in the same trie; `None` where this isn't one in a trie.
    pub fn with_prefix(&self, prefix: Nibbles) -> Option<Placed> {
        match self {
            Placed::Things { cell, .. } => Some(Placed::Things { cell: *cell, prefix }),
            Placed::Gone { cell, .. } => Some(Placed::Gone { cell: *cell, prefix }),
            Placed::Parts { thing, .. } => Some(Placed::Parts { thing: *thing, prefix }),
            Placed::Nowhere(_) => Some(Placed::Nowhere(prefix)),
            Placed::Left { table, .. } => Some(Placed::Left { table: *table, prefix }),
            Placed::Root | Placed::Cubes(_) | Placed::Cell(_) | Placed::Thing(_) => None,
        }
    }
}

impl Placed {
    /// The record that `node`, found here, says there is: an object's, or rows'.
    pub fn record_at(&self, node: &Node) -> Option<LeafKey> {
        match (self, node) {
            (Placed::Thing(_), Node::Thing { id, .. })
            | (Placed::Parts { .. } | Placed::Nowhere(_), Node::Leaf { id, .. }) => Some(LeafKey::Placed(*id)),
            (Placed::Gone { .. }, Node::Leaf { id, .. }) => Some(LeafKey::Rows { table: GONE, id: *id }),
            (Placed::Left { table, .. }, Node::Leaf { id, .. }) => Some(LeafKey::Rows { table: *table, id: *id }),
            _ => None,
        }
    }

    /// Where `node`, found here, really is: further down than what was asked for, where nothing else lies between.
    pub fn exactly(&self, node: &Node) -> Placed {
        match node {
            Node::Cube(n) => Some(Placed::Cubes(n.cube)),
            Node::Inner { prefix, .. } => self.with_prefix(prefix.clone()),
            Node::Leaf { id, .. } => self.with_prefix(Nibbles::of_id(*id)),
            _ => None,
        }
        .unwrap_or_else(|| self.clone())
    }

    /// Whether everything here lies in `other`, as far as the paths alone say: a cube or a cell in a larger cube, or a prefix
    /// of the same trie.
    pub fn lies_in(&self, other: &Placed) -> bool {
        match (self, other) {
            (Placed::Cubes(a) | Placed::Cell(a), Placed::Cubes(b)) => a == b || octant_of(b, a).is_some(),
            _ => match (self.prefix(), other.prefix()) {
                (Some(a), Some(b)) => a.starts_with(b) && self.with_prefix(b.clone()).as_ref() == Some(other),
                _ => self == other,
            },
        }
    }
}

/// Every leaf of `tree` that has a record: the config, each table, and each domain's objects. Physics has none; it
/// travels as the whole image (S2 `Tree::export`). `None` if a
/// node is missing or not the kind its path names: a tree the replica holds is whole, so that is no state to save.
pub fn all_keys(tree: &dyn Tree) -> Option<Vec<LeafKey>> {
    let Some(Node::World { domains, .. }) = tree.node(&TreePath::World) else {
        return None;
    };
    let mut keys = vec![LeafKey::Config];
    let Some(Node::Tables(tables)) = tree.node(&TreePath::Tables) else {
        return None;
    };
    for (i, h) in tables.iter().enumerate() {
        // Its rows go with the objects they name.
        if *h != Hash::ZERO {
            keys.push(LeafKey::Table(u8::try_from(i).ok()?));
        }
    }
    for (d, _) in &domains {
        objects_under(tree, *d, Nibbles::default(), &mut keys)?;
    }
    Some(keys)
}

/// The objects under `prefix`, depth first in nibble order. The depth is at most 32 nibbles.
fn objects_under(tree: &dyn Tree, domain: DomainId, prefix: Nibbles, keys: &mut Vec<LeafKey>) -> Option<()> {
    match tree.node(&TreePath::Objects { domain, prefix })? {
        Node::Inner { prefix, children } => {
            for (n, _) in children {
                objects_under(tree, domain, prefix.child(n)?, keys)?;
            }
        }
        Node::Leaf { id, .. } => keys.push(LeafKey::Object(id)),
        Node::Empty => {}
        Node::Placed { .. } => {
            let mut stack = vec![Placed::Root];
            while let Some(at) = stack.pop() {
                let node = tree.node(&TreePath::Placed { domain, at: at.clone() })?;
                keys.extend(at.record_at(&node));
                stack.extend(at.below(&node).into_iter().map(|(b, _)| b));
            }
        }
        _ => return None,
    }
    Some(())
}

/// The records two trees by cell of one domain differ in, or that only one of them has. Only what has another hash in the
/// other is walked, on both sides, so it costs what differs: a thing that is in another cell is compared with itself. What either walk
/// finds the same in both is left out, though the other walk may have come to it by another way: with something beside it on one side
/// only, a thing hangs elsewhere in the tree.
pub fn differing(mine: &dyn Tree, theirs: &dyn Tree, domain: DomainId) -> BTreeSet<LeafKey> {
    let mut same = BTreeSet::new();
    let mut leaves = |of: &dyn Tree, other: &dyn Tree| {
        let node = |t: &dyn Tree, at: &Placed| t.node(&TreePath::Placed { domain, at: at.clone() });
        let (mut leaves, mut stack) = (BTreeSet::new(), vec![Placed::Root]);
        while let Some(at) = stack.pop() {
            let Some(here) = node(of, &at) else { continue };
            if let Some(key) = at.record_at(&here) {
                let (Node::Thing { own: hash, .. } | Node::Leaf { object_hash: hash, .. }) = here else { continue };
                leaves.insert((key, hash));
            }
            for (at, h) in at.below(&here) {
                match node(other, &at).filter(|n| n.hash() == Some(h)) {
                    Some(n) => same.extend(at.record_at(&n)),
                    None => stack.push(at),
                }
            }
        }
        leaves
    };
    let (a, b) = (leaves(mine, theirs), leaves(theirs, mine));
    a.symmetric_difference(&b).map(|(key, _)| *key).filter(|key| !same.contains(key)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cubes::CubeNode;

    fn cube(level: i32, c: [i128; 3]) -> CellKey {
        CellKey { level, c }
    }

    /// The path a cube node gives for each of its children is the one its child is found by, on both sides of zero and from
    /// the one that holds everything down to the smallest level there is.
    #[test]
    fn a_cube_s_child_is_asked_for_in_its_octant() {
        for outer in [cube(TOP_LEVEL, [0; 3]), cube(5, [-3, 0, 7]), cube(0, [0, -1, 0]), cube(-59, [1, 2, -9])] {
            let children = (0..8).map(|o| (o, Hash([o; 32]))).collect();
            let node = Node::Cube(CubeNode { cube: outer, cell: None, children });
            let below = Placed::Cubes(outer).below(&node);
            assert_eq!(below.len(), 8);
            for (o, (at, hash)) in (0..8).zip(below) {
                let Placed::Cubes(inner) = at else { panic!("{at:?}") };
                assert_eq!((octant_of(&outer, &inner), hash), (Some(o), Hash([o; 32])));
            }
        }
        assert_eq!(cube_at(&cube(pe_core::coords::MIN_LEVEL, [0; 3]), 0), None, "nothing is smaller");
        assert_eq!(cube_at(&cube(3, [i128::MAX; 3]), 1), None, "no such cube: refused, no overflow");
    }

    /// A node that lies elsewhere than where it was asked for, or is of another kind, isn't taken there, though its hash is
    /// the right one. Red with any of them taken.
    #[test]
    fn a_node_is_taken_only_where_it_belongs() {
        let at = |c| Node::Cube(CubeNode { cube: c, cell: Some(Hash([1; 32])), children: Vec::new() });
        let (here, inside, beside) = (cube(4, [2, 0, 0]), cube(1, [16, 3, 7]), cube(1, [15, 3, 7]));
        assert!(Placed::Cubes(here).takes(&at(here)) && Placed::Cubes(here).takes(&at(inside)));
        assert!(!Placed::Cubes(here).takes(&at(beside)), "beside it");
        assert!(!Placed::Cubes(inside).takes(&at(here)), "larger than what was asked for: a way down without an end");
        let id = ObjectId::from_u128;
        let thing = Node::Thing { id: id(7), own: Hash([1; 32]), from_above: Vec::new(), parts: Hash([2; 32]) };
        assert!(Placed::Thing(id(7)).takes(&thing) && !Placed::Thing(id(8)).takes(&thing));
        assert!(!Placed::Thing(id(7)).takes(&Node::Empty), "a thing that was named is there");
        let parts = Placed::Parts { thing: id(7), prefix: Nibbles::new(vec![1]).expect("a nibble") };
        assert!(!parts.takes(&Node::Leaf { id: id(7), object_hash: Hash([1; 32]) }) && !parts.takes(&thing));
        assert!(parts.takes(&Node::Leaf { id: id(1 << 124), object_hash: Hash([1; 32]) }));
    }

    /// A record is read as it was put together, and any other bytes are refused: cut off, with something behind it, or with its
    /// tables out of order. Its leaf changes with every part of it.
    #[test]
    fn a_record_with_its_rows_reads_back() {
        let id = ObjectId::from_u128(7);
        let rows = vec![(4u8, vec![1, 2, 3]), (9, vec![4])];
        let bytes = record(b"own", &rows);
        let read = read_record(&bytes).expect("reads");
        assert_eq!(read, (&b"own"[..], vec![(4, &[1, 2, 3][..]), (9, &[4][..])]));
        for n in 0..bytes.len() {
            assert_eq!(read_record(&bytes[..n]), None, "cut off at {n}");
        }
        assert_eq!(read_record(&[&bytes[..], &[0]].concat()), None, "something behind it");
        assert_eq!(read_record(&record(b"own", &[(9, vec![4]), (4, vec![1])])), None, "out of order");
        let leaf = |own: &[u8], rows: &[(u8, Vec<u8>)]| leaf_of(&LeafKey::Placed(id), &record(own, rows));
        assert_eq!(leaf(b"own", &[]), leaf_of(&LeafKey::Object(id), b"own"), "without rows, its own");
        let other = [
            leaf(b"own", &[]),
            leaf(b"one", &rows),
            leaf(b"own", &rows[..1]),
            leaf(b"own", &[(4, vec![1, 2, 3]), (10, vec![4])]),
        ];
        assert!(other.iter().all(|l| *l != leaf(b"own", &rows)));
    }

    /// What lies in what, by the paths alone.
    #[test]
    fn a_path_lies_in_a_larger_one() {
        let nib = |v: &[u8]| Nibbles::new(v.to_vec()).expect("nibbles");
        let (big, small, other) = (cube(4, [2, 0, 0]), cube(1, [16, 3, 7]), cube(1, [15, 3, 7]));
        for a in [Placed::Cubes(small), Placed::Cell(small), Placed::Cell(big)] {
            assert!(a.lies_in(&Placed::Cubes(big)) && !a.lies_in(&Placed::Cubes(other)));
        }
        assert!(!Placed::Cubes(small).lies_in(&Placed::Cell(small)), "a cube holds more than its cell");
        let parts = |t: u128, p: &[u8]| Placed::Parts { thing: ObjectId::from_u128(t), prefix: nib(p) };
        assert!(parts(1, &[3, 4]).lies_in(&parts(1, &[3])) && !parts(1, &[3]).lies_in(&parts(1, &[3, 4])));
        let (things, gone) =
            (Placed::Things { cell: big, prefix: nib(&[3]) }, Placed::Gone { cell: big, prefix: nib(&[3]) });
        assert!(gone.lies_in(&gone.with_prefix(nib(&[])).expect("a trie")) && !gone.lies_in(&things));
        assert!(!parts(1, &[3, 4]).lies_in(&parts(2, &[3])) && !parts(1, &[3]).lies_in(&Placed::Nowhere(nib(&[3]))));
    }
}
