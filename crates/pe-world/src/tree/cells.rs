//! The state's tree by cell (world-model.md 6.2): the world's objects under the cells they lie in, so that two players
//! can compare the part they share, and a missing branch says that nothing is there.
//!
//! ```text
//! objects  = cells, a tree of cubes ([`Cubes`]) ‖ what has no place, a trie by id
//! cell     = its things, a trie by id ‖ the marks of what went in it, a trie by id
//! thing    = its own leaf ‖ what it has from above it, worked out ‖ its parts, a trie by id
//! a leaf   = the object's record, with the rows of the world's tables that name it
//! ```
//!
//! A cell is enough by itself: nothing above a thing has to be known to step it. A thing that crosses a border moves as
//! one branch, and none of its parts' hashes change.
//!
//! Like the trie by id, it is made from the last one, at the cost of what was written, moved or regrouped since.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use pe_core::coords::CellKey;
use pe_core::idmap::ArcRow;
use pe_core::{Hash, IdMap, ObjectId};
use pe_seams::cubes::Content;
use pe_seams::placed::{GROUPS, STATICS};
use pe_seams::{Cubes, LeafKey, Nibbles, Node, Placed, Trie};
use pe_sim::{ComponentId, SimStore};

use super::{KeptCheck, KeptTables, ObjectTables, ROUND, leaf_in, rows_leaf, table, world_pose_bytes};
use crate::places::{Places, Thing};
use crate::world::World;

/// The tables whose rows are hashed with the object they name, and with nothing else: what players hold and do with it and
/// what each of them sees of it. And with them the hashes of its bodies: its own if it's static, and that of the group it is
/// the least member of. So a cell's hash covers its bodies, and a thing that crosses a border takes its own along. A tombstone
/// names an object that is gone, and hangs in the cell where that lay.
/// Ascending, or no root has a hash ([`Node::hash`]).
pub(crate) const WITH_OBJECT: [u8; 11] = [
    table::CLAIMS,
    table::COOLDOWNS,
    table::TOMBSTONES,
    table::HAND_PACKS,
    table::FIELD_MODES,
    table::FEED,
    table::HAPPENED,
    table::SOUGHT,
    table::STOPS,
    STATICS,
    GROUPS,
];

const _: () = {
    let mut i = 1;
    while i < WITH_OBJECT.len() {
        assert!(WITH_OBJECT[i - 1] < WITH_OBJECT[i], "the tables are in order");
        i += 1;
    }
};

/// A thing's branch.
#[derive(Debug)]
struct ThingNode {
    /// Its own leaf.
    own: Hash,
    parts: Option<Arc<Trie>>,
    hash: Hash,
}

impl ArcRow for ThingNode {
    type Sum = ();
    fn sum(&self) {}
}

impl ThingNode {
    fn new(id: ObjectId, thing: &Thing, own: Hash, parts: Option<Arc<Trie>>) -> ThingNode {
        let mut node = ThingNode { own, parts, hash: Hash::ZERO };
        node.hash = node.node(id, thing).hash().expect("every thing has one");
        node
    }

    /// The thing `id` as it goes to another player.
    fn node(&self, id: ObjectId, thing: &Thing) -> Node {
        let mut from_above = Vec::new();
        world_pose_bytes(&mut from_above, &thing.at);
        from_above.push(u8::from(thing.protector.is_some()));
        from_above.extend(thing.protector.iter().flat_map(|m| m.0));
        from_above.push(u8::from(thing.off));
        Node::Thing { id, own: self.own, from_above, parts: Trie::root_hash(self.parts.as_ref()) }
    }
}

/// What lies in a cell.
#[derive(Clone, Debug)]
pub(super) struct Within {
    things: Option<Arc<Trie>>,
    /// The tombstones of what went in it.
    gone: Option<Arc<Trie>>,
    pub(super) hash: Hash,
}

impl Content for Within {
    fn hash(&self) -> Hash {
        self.hash
    }
}

impl Within {
    /// `None` for a cell with nothing in it.
    fn new(things: Option<Arc<Trie>>, gone: Option<Arc<Trie>>) -> Option<Within> {
        if things.is_none() && gone.is_none() {
            return None;
        }
        let mut within = Within { things, gone, hash: Hash::ZERO };
        within.hash = within.node().hash().expect("every cell has one");
        Some(within)
    }

    pub(super) fn has_gone(&self) -> bool {
        self.gone.is_some()
    }

    fn node(&self) -> Node {
        Node::Cell { things: Trie::root_hash(self.things.as_ref()), gone: Trie::root_hash(self.gone.as_ref()) }
    }
}

/// The tree by cell of one state.
#[derive(Clone, Debug, Default)]
pub(super) struct Cells {
    pub(super) places: Places,
    things: IdMap<Arc<ThingNode>>,
    pub(super) cells: Option<Arc<Cubes<Within>>>,
    /// What has no place in the world: settings, what only groups others somewhere outside it, and the templates.
    pub(super) nowhere: Option<Arc<Trie>>,
    /// Of each of [`WITH_OBJECT`], the rows that name no object there is and hang in no cell, so that no row is in no hash.
    left: [Option<Arc<Trie>>; WITH_OBJECT.len()],
}

/// Changes to a trie, by id.
type Changes = BTreeMap<ObjectId, Option<Hash>>;

fn with(old: Option<&Arc<Trie>>, changes: Changes) -> Option<Arc<Trie>> {
    Trie::with(old, &changes.into_iter().collect::<Vec<_>>())
}

/// An object's leaf: its record's hash, `own` (`None`: no such object), and with it that of the table rows that name it, if there are any.
fn leaf(own: Option<Hash>, tables: &ObjectTables<'_>, x: ObjectId) -> Option<Hash> {
    let own = own?;
    let rows = |t: u8| Some((t, rows_leaf(t, &tables.leaf_rows(t, x))?));
    Some(pe_seams::placed::leaf_hash(own, &WITH_OBJECT.into_iter().filter_map(rows).collect::<Vec<_>>()))
}

/// An object's record with the rows that name it, as [`leaf`] hashes them; `None` for no such object.
pub(crate) fn record(w: &World, x: ObjectId) -> Option<Vec<u8>> {
    let rows = |t: u8| Some((t, rows_record(w, t, x)?));
    Some(pe_seams::placed::record(&w.object_record(x)?, &WITH_OBJECT.into_iter().filter_map(rows).collect::<Vec<_>>()))
}

/// The record of table `t`'s rows that name `x`, or none at all for the zero id; `None` if there are none.
pub(crate) fn rows_record(w: &World, t: u8, x: ObjectId) -> Option<Vec<u8>> {
    let rows = WITH_OBJECT.contains(&t).then(|| w.object_tables().leaf_rows(t, x)).filter(|r| !r.is_empty())?;
    Some(super::table_record(&rows))
}

/// Where a check goes on ([`Cells::check`]).
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct At {
    /// After which object there is, and after which kept one.
    live: Option<ObjectId>,
    kept: Option<ObjectId>,
    /// After which row's object, of each of [`WITH_OBJECT`], and after which kept entry of it.
    left: [[Option<ObjectId>; 2]; WITH_OBJECT.len()],
    /// After which entry of what has no place.
    nowhere: Option<ObjectId>,
    /// Of which thing, after which part.
    part: (Option<ObjectId>, Option<ObjectId>),
    /// In which cell, after which thing, and after which tombstone.
    cell: (Option<CellKey>, Option<ObjectId>),
    gone: (Option<CellKey>, Option<ObjectId>),
}

impl Cells {
    /// `w`'s, with every node made anew, each object's record hashed by `hash`.
    pub fn new(w: &World, hash: impl Fn(ObjectId) -> Option<Hash>) -> Cells {
        let tables = w.object_tables();
        // In a part: the tree of what is here.
        let mut all: BTreeSet<ObjectId> = w.store.objects().collect();
        for t in WITH_OBJECT {
            all.extend(tables.rows(t).iter().filter_map(|(key, _)| super::row_object(t, key)));
        }
        // A whole component's modes name no object.
        all.insert(ObjectId::NONE);
        let mut places = Places::default();
        places.follow(w);
        Cells::default().changed(w, places, all, |_| None, hash)
    }

    /// `w`'s, made from these, which are `before`'s with `kept` as its tables. Any state may come after any other.
    pub fn next(&self, before: &SimStore, kept: &KeptTables, w: &World) -> Cells {
        let (now, before_tables) = (w.object_tables(), kept.view());
        let mut written: BTreeSet<ObjectId> = w.store.records_differ(before).into_iter().collect();
        for t in WITH_OBJECT {
            written.extend(now.leaves_changed(before_tables, t));
        }
        // As a copy of this world may have them already: a place that came in isn't worked out twice.
        let places = w.places_aside();
        self.changed(w, places, written, |x| before_tables.tombstones.cell_of(&x), |x| w.object_hash(x))
    }

    /// `w`'s, where everything belongs as `places` has it and only `written` have another leaf than here, or none, or no longer any
    /// row that named them. `went` gives the cell a tombstone here was in.
    fn changed(
        &self,
        w: &World,
        places: Places,
        mut written: BTreeSet<ObjectId>,
        went: impl Fn(ObjectId) -> Option<CellKey>,
        hash: impl Fn(ObjectId) -> Option<Hash>,
    ) -> Cells {
        let mut now = Cells { places, ..self.clone() };
        let (homes, things) = now.places.differ(&self.places);
        written.extend(homes);

        let tables = w.object_tables();
        let mut own: BTreeMap<ObjectId, Hash> = BTreeMap::new();
        let mut parts: BTreeMap<ObjectId, Changes> = BTreeMap::new();
        let mut nowhere = Changes::new();
        let mut left: [Changes; WITH_OBJECT.len()] = Default::default();
        let mut gone: BTreeMap<CellKey, Changes> = BTreeMap::new();
        // Where an object hangs: in a thing's branch, or where nothing has a place.
        let branch = |p: &Places, x: ObjectId| p.home(x).map(|h| h.thing);
        for x in written {
            let (was, is) = (branch(&self.places, x), branch(&now.places, x));
            let leaf = leaf(hash(x), &tables, x);
            if was != is {
                match was {
                    Some(Some(t)) if t != x => drop(parts.entry(t).or_default().insert(x, None)),
                    Some(None) => drop(nowhere.insert(x, None)),
                    _ => {}
                }
            }
            match (is, leaf) {
                (Some(Some(t)), Some(leaf)) if t == x => drop(own.insert(x, leaf)),
                (Some(Some(t)), leaf) => drop(parts.entry(t).or_default().insert(x, leaf)),
                (Some(None), leaf) => drop(nowhere.insert(x, leaf)),
                (None, _) => {}
            }
            let to = if is.is_none() { tables.tombstones.cell_of(&x) } else { None };
            if let Some(from) = went(x).filter(|from| was.is_none() && Some(*from) != to) {
                gone.entry(from).or_default().insert(x, None);
            }
            for (t, left) in WITH_OBJECT.into_iter().zip(&mut left) {
                let rows = if is.is_none() { rows_leaf(t, &tables.leaf_rows(t, x)) } else { None };
                match to.filter(|_| t == table::TOMBSTONES) {
                    Some(cell) => {
                        gone.entry(cell).or_default().insert(x, rows);
                        left.insert(x, None);
                    }
                    None => drop(left.insert(x, rows)),
                }
            }
        }
        now.nowhere = with(self.nowhere.as_ref(), nowhere);
        for (trie, left) in now.left.iter_mut().zip(left) {
            *trie = with(trie.as_ref(), left);
        }

        let touched: BTreeSet<ObjectId> =
            own.keys().chain(parts.keys()).copied().chain(things).filter(|t| *t != ObjectId::NONE).collect();
        let mut cells: BTreeMap<CellKey, Changes> = BTreeMap::new();
        let mut nodes = Vec::with_capacity(touched.len());
        for t in touched {
            let (was, is) = (self.things.get(&t), now.places.thing(t));
            let node = is.map(|thing| {
                let own = own.get(&t).copied().or_else(|| was.map(|w| w.own));
                let own = own.or_else(|| leaf(hash(t), &tables, t)).expect("a thing is an object");
                let parts = with(was.and_then(|w| w.parts.as_ref()), parts.remove(&t).unwrap_or_default());
                Arc::new(ThingNode::new(t, thing, own, parts))
            });
            let (from, to) = (self.places.thing(t).map(|t| t.cell), is.map(|t| t.cell));
            if let Some(from) = from.filter(|_| from != to) {
                cells.entry(from).or_default().insert(t, None);
            }
            if let (Some(to), Some(node)) = (to, &node)
                && (from != Some(to) || was.map(|w| w.hash) != Some(node.hash))
            {
                cells.entry(to).or_default().insert(t, Some(node.hash));
            }
            match node {
                Some(node) => nodes.push((t, node)),
                None => drop(now.things.remove(&t)),
            }
        }
        now.things.insert_all(nodes);
        let at: BTreeSet<CellKey> = cells.keys().chain(gone.keys()).copied().collect();
        let cells = at.into_iter().map(|cell| {
            let was = Cubes::get(self.cells.as_ref(), &cell);
            let things = with(was.and_then(|w| w.things.as_ref()), cells.remove(&cell).unwrap_or_default());
            let gone = with(was.and_then(|w| w.gone.as_ref()), gone.remove(&cell).unwrap_or_default());
            (cell, Within::new(things, gone))
        });
        now.cells = Cubes::with(self.cells.as_ref(), cells.collect());
        now
    }

    /// The next few entries against what they stand for in `w`, from `at` on, which moves: where each object belongs and its
    /// leaf made anew from its rows, with every node above it hashed again; and whether what is kept is there at all. It
    /// costs the same whatever the world holds.
    pub fn check(&self, w: &World, at: &mut At, found: &mut KeptCheck) {
        let (s, tables) = (&w.store, w.object_tables());
        // In a part: the tree of what is here.
        let after = |at| s.rows_after(ComponentId::NODE, at).map(|(id, _)| id).take(ROUND).collect();
        found.go(&mut at.live, after, |x| {
            let leaf = leaf(leaf_in(s, x), &tables, x);
            self.places.right(w, x)
                && self.left.iter().all(|t| Trie::holds(t.as_ref(), x, None))
                && match self.places.home(x).and_then(|h| h.thing) {
                    None => Trie::holds(self.nowhere.as_ref(), x, leaf),
                    Some(t) if t == x => leaf.is_some_and(|leaf| self.holds(x, leaf)),
                    Some(t) => self.things.get(&t).is_some_and(|t| Trie::holds(t.parts.as_ref(), x, leaf)),
                }
        });
        found.go(&mut at.kept, |at| self.places.after(at, ROUND), |x| s.exists(x));
        let unplaced = |x| self.places.home(x).is_some_and(|h| h.thing.is_none());
        found.go(&mut at.nowhere, |at| Trie::ids_after(self.nowhere.as_ref(), at, ROUND), unplaced);
        for ((t, trie), [named, leaves]) in WITH_OBJECT.into_iter().zip(&self.left).zip(&mut at.left) {
            let (trie, rows) = (trie.as_ref(), |x| rows_leaf(t, &tables.leaf_rows(t, x)));
            let cell = |x| if t == table::TOMBSTONES { w.tombstones.cell_of(&x) } else { None };
            let hangs = |x| match cell(x) {
                Some(c) => self.cell_holds(&c, |c| Trie::holds(c.gone.as_ref(), x, rows(x))),
                None => Trie::holds(trie, x, rows(x)),
            };
            found.go(named, |at| tables.leaves_after(t, at, ROUND), |x| s.exists(x) || hangs(x));
            let belongs = |x| !s.exists(x) && cell(x).is_none() && rows(x).is_some();
            found.go(leaves, |at| Trie::ids_after(trie, at, ROUND), belongs);
        }
        self.check_parts(&mut at.part, found);
        self.check_cells(&mut at.cell, |c| c.things.as_ref(), |x| self.places.thing(x).map(|t| t.cell), found);
        let went = |x| if s.exists(x) { None } else { w.tombstones.cell_of(&x) };
        self.check_cells(&mut at.gone, |c| c.gone.as_ref(), went, found);
    }

    /// Whether the thing `t` has `own` as its leaf, its node is what its parts say, and its cell has it.
    fn holds(&self, t: ObjectId, own: Hash) -> bool {
        let (Some(node), Some(thing)) = (self.things.get(&t), self.places.thing(t)) else { return false };
        node.own == own
            && node.hash == ThingNode::new(t, thing, own, node.parts.clone()).hash
            && self.cell_holds(&thing.cell, |c| Trie::holds(c.things.as_ref(), t, Some(node.hash)))
    }

    /// Whether there is this cell, `it` holds for it, and its hash and those of the cubes around it are right.
    fn cell_holds(&self, cell: &CellKey, it: impl Fn(&Within) -> bool) -> bool {
        Cubes::get(self.cells.as_ref(), cell).is_some_and(|c| {
            it(c) && c.node().hash() == Some(c.hash) && Cubes::holds(self.cells.as_ref(), cell, Some(c.hash))
        })
    }

    /// Whether the parts in each thing's branch belong there, and a small thing counts them right.
    fn check_parts(&self, (thing, part): &mut (Option<ObjectId>, Option<ObjectId>), found: &mut KeptCheck) {
        let mut left = ROUND;
        while left > 0 {
            let next = match *thing {
                None => self.things.iter().next(),
                // The one we are in the middle of, or the next.
                Some(t) if part.is_some() => self.things.get(&t).map(|n| (thing.as_ref().expect("in one"), n)),
                Some(t) => self.things.iter_after(t).next(),
            };
            let Some((&t, node)) = next else {
                (*thing, *part) = (None, None);
                return;
            };
            let parts = Trie::ids_after(node.parts.as_ref(), *part, left);
            let whole = part.is_none() && parts.len() < left;
            let of = |x: &ObjectId| *x != t && self.places.home(*x).is_some_and(|h| h.thing == Some(t));
            found.compared += 1 + parts.len();
            found.wrong += parts.iter().filter(|x| !of(x)).count();
            found.wrong += usize::from(whole && !self.places.counts(t, &parts));
            // With `left` full there may be more of them.
            (*thing, *part) = (Some(t), parts.last().copied().filter(|_| parts.len() == left));
            left -= parts.len().max(1);
        }
    }

    /// Whether what `of` gives of each cell belongs there, by the cell that `lies` gives for each.
    fn check_cells(
        &self,
        (cell, thing): &mut (Option<CellKey>, Option<ObjectId>),
        of: impl Fn(&Within) -> Option<&Arc<Trie>>,
        lies: impl Fn(ObjectId) -> Option<CellKey>,
        found: &mut KeptCheck,
    ) {
        let mut left = ROUND;
        while left > 0 {
            let here = cell.filter(|_| thing.is_some());
            let next = here.or_else(|| Cubes::cells_after(self.cells.as_ref(), *cell, 1).first().copied());
            let Some(at) = next else {
                (*cell, *thing) = (None, None);
                return;
            };
            let within = Cubes::get(self.cells.as_ref(), &at).and_then(&of);
            let things = Trie::ids_after(within, *thing, left);
            found.compared += things.len();
            found.wrong += things.iter().filter(|x| lies(**x) != Some(at)).count();
            (*cell, *thing) = (Some(at), things.last().copied().filter(|_| things.len() == left));
            left -= things.len().max(1);
        }
    }

    #[cfg(test)]
    fn cells_with_marks(&self) -> Vec<CellKey> {
        let all = Cubes::cells_after(self.cells.as_ref(), None, usize::MAX);
        all.into_iter().filter(|c| Cubes::get(self.cells.as_ref(), c).is_some_and(|w| w.gone.is_some())).collect()
    }

    pub fn places(&self) -> &Places {
        &self.places
    }

    /// The things in this cell, and if `within`, in all smaller ones in it.
    pub fn things_of(&self, cell: &CellKey, within: bool) -> Vec<ObjectId> {
        self.all_in(cell, within, |c| c.things.as_ref())
    }

    /// Whether anything lies in this very cell, not only marks of what went.
    pub fn holds_things(&self, cell: &CellKey) -> bool {
        Cubes::get(self.cells.as_ref(), cell).is_some_and(|c| c.things.is_some())
    }

    /// Whether this very cell has the tombstone of anything.
    pub fn has_gone(&self, cell: &CellKey) -> bool {
        Cubes::get(self.cells.as_ref(), cell).is_some_and(|c| c.gone.is_some())
    }

    /// The objects whose tombstones are in this cell, and if `within`, in all smaller ones in it.
    pub fn gone_of(&self, cell: &CellKey, within: bool) -> Vec<ObjectId> {
        self.all_in(cell, within, |c| c.gone.as_ref())
    }

    /// Those whose tombstones are in none.
    pub fn gone_from_nowhere(&self) -> Vec<ObjectId> {
        Trie::ids_after(self.left_of(table::TOMBSTONES), None, usize::MAX)
    }

    fn all_in(
        &self,
        cell: &CellKey,
        within: bool,
        trie: impl for<'a> Fn(&'a Within) -> Option<&'a Arc<Trie>>,
    ) -> Vec<ObjectId> {
        let mut cells = BTreeSet::from([*cell]);
        if within && let Some(all) = self.cells.as_ref().and_then(|t| t.covering(cell, &mut Vec::new())) {
            all.cells(&mut cells);
        }
        let of = |c| Cubes::get(self.cells.as_ref(), c).and_then(&trie);
        cells.iter().flat_map(|c| Trie::ids_after(of(c), None, usize::MAX)).collect()
    }

    /// The thing `t` with all its parts, hashed; `None` if there is no such thing.
    pub fn thing_hash(&self, t: ObjectId) -> Option<Hash> {
        self.things.get(&t).map(|t| t.hash)
    }

    /// What this cell holds, hashed; `None` for nothing.
    pub fn hash_of(&self, cell: &CellKey) -> Option<Hash> {
        Cubes::get(self.cells.as_ref(), cell).map(|c| c.hash)
    }

    pub fn root(&self) -> Hash {
        self.root_node().hash().expect("a root always has one")
    }

    fn root_node(&self) -> Node {
        Node::Placed {
            cells: Cubes::root_hash(self.cells.as_ref()),
            nowhere: Trie::root_hash(self.nowhere.as_ref()),
            left: WITH_OBJECT.into_iter().zip(&self.left).map(|(t, l)| (t, Trie::root_hash(l.as_ref()))).collect(),
        }
    }

    /// The node there, as it goes to another player.
    pub fn node(&self, at: &Placed) -> Node {
        let within = |cell| Cubes::get(self.cells.as_ref(), cell);
        match at {
            Placed::Root => self.root_node(),
            Placed::Cubes(cube) => {
                let node = self.cells.as_ref().and_then(|t| t.covering(cube, &mut Vec::new()));
                node.map_or(Node::Empty, |t| Node::Cube(t.node()))
            }
            Placed::Cell(cell) => within(cell).map_or(Node::Empty, Within::node),
            Placed::Things { cell, prefix } => Trie::node_at(within(cell).and_then(|c| c.things.as_ref()), prefix),
            Placed::Gone { cell, prefix } => Trie::node_at(within(cell).and_then(|c| c.gone.as_ref()), prefix),
            Placed::Thing(t) => match (self.things.get(t), self.places.thing(*t)) {
                (Some(node), Some(thing)) => node.node(*t, thing),
                _ => Node::Empty,
            },
            Placed::Parts { thing, prefix } => {
                Trie::node_at(self.things.get(thing).and_then(|t| t.parts.as_ref()), prefix)
            }
            Placed::Nowhere(prefix) => Trie::node_at(self.nowhere.as_ref(), prefix),
            Placed::Left { table, prefix } => Trie::node_at(self.left_of(*table), prefix),
        }
    }

    fn left_of(&self, table: u8) -> Option<&Arc<Trie>> {
        self.left[WITH_OBJECT.iter().position(|t| *t == table)?].as_ref()
    }

    /// The nodes from the root down to the one above this record of `w`, whose tree this is; `None` if there's no such record.
    pub fn proof(&self, key: &LeafKey, w: &World) -> Option<Vec<Arc<Node>>> {
        let mut proof = vec![self.root_node()];
        // Down a trie, to the node above the leaf of `id`, and that leaf.
        fn down(trie: Option<&Arc<Trie>>, id: ObjectId, proof: &mut Vec<Node>) -> Option<Node> {
            let mut path = Vec::new();
            let leaf = trie?.covering(&Nibbles::of_id(id), &mut path)?;
            proof.extend(path.iter().map(|t| t.node()));
            Some(leaf.node())
        }
        // To a cell, with its own node.
        let to = |cell: &CellKey, proof: &mut Vec<Node>| {
            let mut path = Vec::new();
            let cube = self.cells.as_ref()?.covering(cell, &mut path)?;
            proof.extend(path.iter().chain([&cube]).map(|c| Node::Cube(c.node())));
            let within = Cubes::get(self.cells.as_ref(), cell)?;
            proof.push(within.node());
            Some(within)
        };
        let went = |id| if w.store.exists(id) { None } else { w.tombstones.cell_of(&id) };
        match *key {
            LeafKey::Rows { table, id } => {
                let trie = match went(id).filter(|_| table == table::TOMBSTONES) {
                    Some(cell) => to(&cell, &mut proof)?.gone.as_ref(),
                    None => self.left_of(table),
                };
                drop(down(trie, id, &mut proof)?);
            }
            LeafKey::Placed(id) => match self.places.home(id)?.thing {
                None => drop(down(self.nowhere.as_ref(), id, &mut proof)?),
                Some(t) => {
                    let (node, thing) = (self.things.get(&t)?, self.places.thing(t)?);
                    let things = to(&thing.cell, &mut proof)?.things.as_ref();
                    let leaf = down(things, t, &mut proof)?;
                    proof.extend([leaf, node.node(t, thing)]);
                    if id != t {
                        down(node.parts.as_ref(), id, &mut proof)?;
                    }
                }
            },
            LeafKey::Object(_) | LeafKey::Table(_) | LeafKey::Physics(_) | LeafKey::Config => return None,
        }
        Some(proof.into_iter().map(Arc::new).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::components::{Active, BodyState, Collider, Folder, Protection, RigidBody, body_kind, shape_kind};
    use crate::{BlobStore, GENESIS};
    use pe_core::coords::{Offset, Pos};
    use pe_core::{Frame, MemberKey};
    use pe_seams::{DomainId, Tree};
    use pe_sim::Transform;

    const ME: MemberKey = MemberKey([1; 32]);

    fn oid(n: u128) -> ObjectId {
        ObjectId::from_u128(n)
    }

    fn at(x: f64, z: f64) -> Transform {
        Transform::at(Pos::ORIGIN.checked_add(Offset([x, 0.0, z])).expect("in range"))
    }

    fn anew(w: &World) -> Cells {
        Cells::new(w, |x| w.object_hash(x))
    }

    fn world(objects: u128) -> World {
        let mut w = World::new(1, BlobStore::default());
        w.register_folders();
        for id in 1..=objects {
            w.create(oid(id), None, ME, GENESIS).expect("made");
            w.insert(oid(id), at(id as f64 * 7.0, 0.0)).expect("placed");
        }
        w
    }

    /// Whatever is edited, and between any two states: the tree made from an earlier or a later one is the one made anew, and
    /// two states have the same root here exactly when they do in the tree by id.
    #[test]
    fn two_states_are_equal_by_cell_exactly_when_they_are_by_id() {
        let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = move |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        let by_id = |w: &World| w.root_hash_anew(DomainId(0));
        let physics =
            |w: &World| Hash::of("test", &[STATICS, GROUPS].map(|t| Trie::root_hash(w.bodies.of(t)).0).concat());
        let (mut equal, mut different) = (0, 0);
        for round in 0..6 {
            let mut w = world(25);
            w.physics_global = physics(&w);
            let mut states: Vec<(World, Cells, Hash)> = vec![(w.clone(), anew(&w), by_id(&w))];
            for step in 0..200u64 {
                // Now and then back to an earlier state, and there without another edit every other time, so that equal
                // ones come up.
                let back = (next(12) == 0).then(|| next(states.len() as u64) as usize);
                if let Some(back) = back {
                    w = states[back].0.clone();
                }
                let id = oid(1 + u128::from(next(28)));
                if !w.store.exists(id) && next(3) > 0 {
                    w.create(id, None, ME, GENESIS).expect("made");
                }
                let there = w.store.exists(id);
                match next(13) {
                    _ if back.is_some_and(|back| back % 2 == 0) => {}
                    0 | 1 if there => {
                        let kind = [body_kind::STATIC, body_kind::KINEMATIC, body_kind::DYNAMIC][next(3) as usize];
                        w.insert(id, RigidBody { kind, ..RigidBody::default() }).expect("a body");
                    }
                    2 if there => {
                        let size = [[0.5f32, 4.0, 60.0][next(3) as usize]; 3];
                        w.insert(id, Collider { kind: shape_kind::BOX, size, ..Collider::default() }).expect("a shape");
                    }
                    3 | 4 if there => {
                        // Refused below itself: then nothing changes.
                        let to = oid(1 + u128::from(next(28)));
                        let _ = w.store.set_parent(id, (next(4) > 0).then_some(to), None);
                    }
                    5 if there && next(2) == 0 => w.insert(id, Folder::default()).expect("a folder"),
                    5 => drop(w.store.remove::<Folder>(id)),
                    6 if there => w.insert(id, Protection { owner: ME }).expect("protected"),
                    7 if there && next(3) == 0 => w.store.destroy(id).expect("removed"),
                    7 if there => w.delete_for_test(id, Frame(next(3))),
                    // A mark ends.
                    7 => drop(Arc::make_mut(&mut w.tombstones).remove(&id)),
                    8 | 9 => {
                        // A row that names the object, there or not: how long somebody may not grab it.
                        let of = (MemberKey([next(2) as u8; 32]), id);
                        let cooldowns = &mut Arc::make_mut(&mut w.inputs).cooldowns;
                        match next(3) {
                            0 => drop(cooldowns.remove(&of)),
                            _ => drop(cooldowns.insert(of, Frame(next(3)))),
                        }
                    }
                    // The hash of its body or group, there or not; the root by id has one of them all.
                    10 => {
                        let hash = (next(3) > 0).then(|| Hash([next(3) as u8; 32]));
                        w.bodies.set([STATICS, GROUPS][next(2) as usize], id, hash);
                        w.physics_global = physics(&w);
                    }
                    _ if there => {
                        let (x, z) = (next(9) as f64 * 11.0, next(9) as f64 * 11.0);
                        let t = if w.store.frame_of(id).is_some() { Transform::local([x, 0.0, z]) } else { at(x, z) };
                        // Refused where something below it would be left without a frame: then nothing changes.
                        let _ = w.insert(id, t);
                    }
                    _ => {}
                }
                let (cells, root) = (anew(&w), by_id(&w));
                for n in 0..3 {
                    let other = back.filter(|_| n == 0).unwrap_or(next(states.len() as u64) as usize);
                    let (before, from, other) = &states[other];
                    let made = from.next(&before.store, &KeptTables::of(before), &w);
                    assert_eq!(made.root(), cells.root(), "round {round}, step {step}: made from another state's");
                    let (mut at, mut found) = (At::default(), KeptCheck::default());
                    (0..4).for_each(|_| made.check(&w, &mut at, &mut found));
                    assert!(found.compared > 0 && found.wrong == 0, "round {round}, step {step}: {found:?}");
                    assert_eq!(*other == root, from.root() == cells.root(), "round {round}, step {step}");
                    if *other == root { equal += 1 } else { different += 1 }
                }
                states.push((w.clone(), cells, root));
            }
        }
        assert!(equal > 50 && different > 2000, "{equal} equal pairs, {different} different ones");
    }

    /// A kept entry is spoiled by hand, with every node above it as if it were right: wrong, missing or left over, in each place
    /// there is. The check finds it within a few rounds, the root given out then is right already, and no tree is kept after
    /// it. Red with any of the places left out of the check.
    #[test]
    fn a_wrong_kept_entry_is_found_and_no_tree_is_kept_after_it() {
        const D: DomainId = DomainId(0);
        const BAD: Option<Hash> = Some(Hash([9; 32]));
        let (thing, part) = (oid(7), oid(1_003));
        // The thing's branch as it is with other parts or another leaf, hung into its cell.
        let hang = |c: &mut Cells, own: Option<Hash>, parts: &[(ObjectId, Option<Hash>)]| {
            let (was, at) = (c.things.get(&thing).expect("kept"), c.places.thing(thing).expect("placed").clone());
            let parts = Trie::with(was.parts.as_ref(), parts);
            let node = ThingNode::new(thing, &at, own.unwrap_or(was.own), parts);
            let hash = node.hash;
            c.things.insert_all([(thing, Arc::new(node))]);
            put(c, at.cell, Some(hash));
        };
        fn put(c: &mut Cells, cell: CellKey, thing: Option<Hash>) {
            let was = Cubes::get(c.cells.as_ref(), &cell).cloned().unwrap_or(Within {
                things: None,
                gone: None,
                hash: Hash::ZERO,
            });
            let within = Within::new(Trie::with(was.things.as_ref(), &[(oid(7), thing)]), was.gone);
            c.cells = Cubes::with(c.cells.as_ref(), vec![(cell, within)]);
        }
        // The mark of one that went, in the cell where it lay.
        let mark = |c: &mut Cells, x: u128, to: Option<Hash>| {
            let at = c.cells_with_marks()[0];
            let was = Cubes::get(c.cells.as_ref(), &at).cloned().expect("kept");
            let within = Within::new(was.things, Trie::with(was.gone.as_ref(), &[(oid(x), to)]));
            c.cells = Cubes::with(c.cells.as_ref(), vec![(at, within)]);
        };
        let cell = |c: &Cells, t| c.places.thing(t).expect("placed").cell;
        type Spoil<'a> = Box<dyn Fn(&mut Cells) + 'a>;
        fn case<'a>(what: &'static str, how: impl Fn(&mut Cells) + 'a) -> (&'static str, Spoil<'a>) {
            (what, Box::new(how))
        }
        let kinds: Vec<(&str, Spoil<'_>)> = vec![
            case("a thing's own leaf", |c| hang(c, BAD, &[])),
            case("a part's leaf", |c| hang(c, None, &[(part, BAD)])),
            case("a part is missing", |c| hang(c, None, &[(part, None)])),
            case("a part too many", |c| hang(c, None, &[(oid(8), BAD)])),
            case("a part of nobody's", |c| hang(c, None, &[(oid(5_555), BAD)])),
            case("a thing is missing from its cell", |c| {
                let at = cell(c, thing);
                put(c, at, None)
            }),
            case("a thing in another cell too", |c| {
                let at = cell(c, oid(60));
                put(c, at, BAD)
            }),
            case("one without a place", |c| c.nowhere = Trie::with(c.nowhere.as_ref(), &[(oid(2_003), BAD)])),
            case("one without a place is missing", |c| {
                c.nowhere = Trie::with(c.nowhere.as_ref(), &[(oid(2_003), None)]);
            }),
            case("the mark of one that went", |c| mark(c, 4_003, BAD)),
            case("the mark of one that went is missing", |c| mark(c, 4_003, None)),
            case("the mark of one that is there", |c| mark(c, 7, BAD)),
            case("the mark of nobody", |c| mark(c, 5_555, BAD)),
            case("a thing among them", |c| c.nowhere = Trie::with(c.nowhere.as_ref(), &[(thing, BAD)])),
            case("nobody among them", |c| c.nowhere = Trie::with(c.nowhere.as_ref(), &[(oid(5_555), BAD)])),
        ];
        // Of each kind of row by itself.
        let rows = (0..WITH_OBJECT.len()).flat_map(|n| {
            let left = move |x, to| move |c: &mut Cells| c.left[n] = Trie::with(c.left[n].as_ref(), &[(x, to)]);
            [
                case("a row of one that is gone", left(oid(3_003), BAD)),
                case("a row of one that is gone is missing", left(oid(3_003), None)),
                case("a row of one that is there", left(thing, BAD)),
                case("a row nobody has", left(oid(5_555), BAD)),
            ]
            .map(|(what, spoil)| (format!("{what}, of kind {}", WITH_OBJECT[n]), spoil))
        });
        for (what, spoil) in kinds.into_iter().map(|(what, spoil)| (what.to_string(), spoil)).chain(rows) {
            // More of each than one check looks at, so that finding it may take a full round.
            let mut w = world(60);
            w.insert(thing, RigidBody { kind: body_kind::DYNAMIC, ..RigidBody::default() }).expect("a body");
            for n in 0..40 {
                w.create(oid(1_000 + n), Some(thing), ME, GENESIS).expect("a part");
                w.create(oid(2_000 + n), None, ME, GENESIS).expect("without a place");
                let gone = oid(3_000 + n);
                w.create(gone, None, ME, GENESIS).expect("made");
                crate::tree::table_row_tests::rows_for(&mut w, gone, thing, 1);
                w.store.destroy(gone).expect("and gone, its rows not");
                for t in [STATICS, GROUPS] {
                    w.bodies.set(t, gone, Some(Hash([5; 32])));
                }
            }
            for n in 0..40 {
                w.create(oid(4_000 + n), None, ME, GENESIS).expect("made");
                w.insert(oid(4_000 + n), at(3.0, 0.0)).expect("placed");
                w.delete_for_test(oid(4_000 + n), Frame(9));
            }
            let kept = anew(&w);
            assert_eq!(kept.cells_with_marks().len(), 1);
            assert!(Trie::get(kept.things.get(&thing).expect("a thing").parts.as_ref(), part).is_some());
            assert!(Trie::get(kept.nowhere.as_ref(), oid(2_003)).is_some());
            assert!(kept.left.iter().all(|left| Trie::get(left.as_ref(), oid(3_003)).is_some()));
            let right = w.root_hash_anew(D);
            for _ in 0..20 {
                assert_eq!(w.root_hash(D), right);
            }
            let clean = w.take_kept_check();
            assert!(clean.compared > 200 && clean.wrong == 0, "{clean:?}");

            let last = w.last_tree.get(w.digests).last.expect("kept");
            let mut tries = last.tries.clone();
            spoil(tries.cells.as_mut().expect("by cell"));
            w.last_tree.keep(
                w.digests,
                crate::tree::KeptTrie { store: last.store.clone(), tables: KeptTables::of(&w), tries },
            );
            let found = (0..100).find(|_| {
                let root = w.root_hash(D);
                let found = w.take_kept_check().wrong > 0;
                assert_eq!(root == right, found, "{what}: wrong until it's found, and right with it");
                found
            });
            assert!(found.is_some(), "{what}: not found");
            assert!(w.last_tree.get(w.digests).last.is_none() && !w.may_keep(), "{what}: no longer kept");
            assert_eq!(
                (w.root_hash(D), w.last_tree.get(w.digests).last.is_none()),
                (right, true),
                "{what}: nor after the next"
            );
        }
    }

    /// (Isolation Invariance) A cell's hash says nothing of what is elsewhere; a thing that crosses a border takes its
    /// parts along unhashed.
    #[test]
    fn a_cell_goes_by_what_is_in_it_alone() {
        let mut w = world(0);
        for (id, x) in [(1, 0.0), (2, 1000.0)] {
            w.create(oid(id), None, ME, GENESIS).expect("made");
            w.insert(oid(id), at(x, 0.0)).expect("placed");
            w.insert(oid(id), RigidBody { kind: body_kind::DYNAMIC, ..RigidBody::default() }).expect("a body");
            for part in 0..50 {
                let part = oid(id * 1000 + part);
                w.create(part, Some(oid(id)), ME, GENESIS).expect("made");
            }
        }
        let before = anew(&w);
        let hash = |c: &Cells, x: u128| {
            Cubes::get(c.cells.as_ref(), &c.places.cell(oid(x)).expect("a place")).map(|c| c.hash).expect("a cell")
        };
        let mut moved = w.clone();
        moved.insert(oid(2), at(3000.0, 0.0)).expect("moved");
        let after = before.next(&w.store, &KeptTables::of(&w), &moved);
        assert_eq!(after.root(), anew(&moved).root());
        assert_eq!(hash(&before, 1), hash(&after, 1), "the one that stayed");
        assert_ne!(before.places.cell(oid(2)), after.places.cell(oid(2)));
        let parts = |c: &Cells| c.things.get(&oid(2)).and_then(|t| t.parts.clone()).expect("parts");
        assert!(Arc::ptr_eq(&parts(&before), &parts(&after)), "its parts came along as they were");
    }

    /// (Isolation Invariance) The copy a root is taken of has a digest in every body's row and the running world doesn't, so the two differ in all bodies, resting
    /// ones too. Each starts from the last tree of its own kind: with one thing moved, both cost about the same however many bodies rest elsewhere.
    /// Red with one kept tree for both.
    #[test]
    fn a_root_and_the_running_world_dont_go_over_each_others_rows() {
        const D: DomainId = DomainId(0);
        let hashed = |n: u128| {
            let row = |digest: u8| BodyState { digest: [digest; 32], ..BodyState::default() };
            let rows = |digest: u8| (1..=n).map(|x| (oid(x), row(digest))).collect::<Vec<_>>();
            let after = |at: Option<ObjectId>, most: usize| -> Vec<ObjectId> {
                (1..=n).map(oid).filter(|x| at.is_none_or(|a| *x > a)).take(most).collect()
            };
            let mut w = world(n);
            w.write_motion(&rows(0), Frame(1));
            let mut signed = w.clone();
            signed.write_physics(&rows(7), Hash([1; 32]));
            // Each once, to have something to start from.
            signed.root_hash(D);
            w.cubes();

            let counts = || pe_seams::trie::nodes_hashed() + pe_seams::cubes::cubes_hashed();
            let before = counts();
            for step in 0..3 {
                w.insert(oid(3), at(30.0 + f64::from(step), 0.0)).expect("moved");
                let mut next = w.clone();
                assert!(next.write_physics_since(&signed, &[], Hash([1; 32]), &after, &|_| Some(row(7))));
                next.root_hash(D);
                w.cubes();
                signed = next;
            }
            let count = counts() - before;
            assert_eq!(signed.root_hash(D), signed.root_hash_anew(D));
            assert_eq!(w.root_hash(D), w.root_hash_anew(D));
            assert_eq!(w.take_kept_check().wrong, 0);
            count
        };
        let (few, many) = (hashed(200), hashed(2000));
        assert!(many < 2 * few, "{few} nodes beside 200 bodies, {many} beside 2,000");
    }

    /// (Isolation Invariance) Whoever joins gets rows with digests, and their running game leaves those in: its first question begins from the tree made of them, and
    /// costs about the same however many bodies rest. Red where it begins from nothing.
    #[test]
    fn the_running_game_goes_on_from_the_tree_it_joined_with() {
        const D: DomainId = DomainId(0);
        let hashed = |n: u128| {
            let row = |digest: u8| BodyState { digest: [digest; 32], ..BodyState::default() };
            let rows = |digest: u8| (1..=n).map(|x| (oid(x), row(digest))).collect::<Vec<_>>();
            let mut w = world(n);
            w.write_physics(&rows(7), Hash([1; 32]));
            w.cubes();
            w.write_motion(&rows(0), Frame(1));
            w.insert(oid(3), at(30.0, 0.0)).expect("moved");
            let counts = || pe_seams::trie::nodes_hashed() + pe_seams::cubes::cubes_hashed();
            let before = counts();
            w.cubes();
            let count = counts() - before;
            assert_eq!(w.root_hash(D), w.root_hash_anew(D));
            assert_eq!(w.take_kept_check().wrong, 0);
            count
        };
        let (few, many) = (hashed(200), hashed(2000));
        assert!(many < 2 * few, "joined: {few} nodes beside 200 bodies, {many} beside 2,000");
    }

    /// Two groups become one and part again while no object's row changes: the hash goes from one's leaf to the other's and
    /// back (@engine-architect). A thing that crosses a border takes its group's along, and a body that goes leaves none.
    /// Red with the groups left out, and with those not looked at that a group's hash went from.
    #[test]
    fn a_groups_hash_is_where_its_least_member_is() {
        let mut w = world(0);
        for (id, x) in [(1, 0.0), (2, 1000.0), (3, 2000.0)] {
            w.create(oid(id), None, ME, GENESIS).expect("made");
            w.insert(oid(id), at(x, 0.0)).expect("placed");
            w.insert(oid(id), RigidBody { kind: body_kind::DYNAMIC, ..RigidBody::default() }).expect("a body");
        }
        let with = |w: &World, statics: &[u128], groups: &[(u128, u8)]| {
            let mut w = w.clone();
            let statics = statics.iter().map(|&x| (oid(x), Hash([9; 32])));
            let groups = groups.iter().map(|&(x, h)| (oid(x), Hash([h; 32])));
            w.set_bodies(Trie::new(statics), Trie::new(groups));
            w
        };
        // The cells' hashes, of 1, 2 and 3.
        let of = |c: &Cells| {
            [1, 2, 3].map(|x| {
                let cell = c.places.cell(oid(x)).expect("a place");
                Cubes::get(c.cells.as_ref(), &cell).map(|c| c.hash).expect("a cell")
            })
        };
        let step = |c: &Cells, from: &World, to: &World| {
            let next = c.next(&from.store, &KeptTables::of(from), to);
            assert_eq!(next.root(), anew(to).root());
            next
        };
        let apart = with(&w, &[3], &[(1, 1), (2, 2)]);
        let joined = with(&w, &[3], &[(1, 3)]);
        let first = anew(&apart);
        let one = step(&first, &apart, &joined);
        let (a, b, bare) = (of(&first), of(&one), of(&anew(&w)));
        assert!(a[0] != b[0] && a[1] != b[1] && a[2] == b[2]);
        assert_eq!(b[1], bare[1], "nothing of a group with 2 any more");
        let again = step(&one, &joined, &apart);
        assert_eq!((of(&again), again.root()), (a, first.root()), "apart again, and as before");
        // 2 goes elsewhere, and the static 3 goes for good.
        let mut moved = apart.clone();
        moved.insert(oid(2), at(3000.0, 0.0)).expect("moved");
        let after = step(&first, &apart, &moved);
        assert_eq!(
            after.things.get(&oid(2)).map(|t| t.own),
            first
                .things
                .get(&oid(2))
                .map(|t| t.own)
                .map(|_| { leaf(moved.object_hash(oid(2)), &moved.object_tables(), oid(2)).expect("it is there") })
        );
        let gone = with(&apart, &[], &[(1, 1), (2, 2)]);
        assert_eq!(of(&step(&first, &apart, &gone))[2], bare[2]);
        // One without an object, as the fixed point of a grab, is hashed all the same.
        assert_ne!(step(&first, &apart, &with(&w, &[3, u128::MAX], &[(1, 1), (2, 2)])).root(), first.root());
    }

    /// The walk of whoever takes a world over: from the root down by the paths each node gives, every node has the hash it was
    /// named by and is one that belongs there, and every object comes by exactly once. From another state's tree on, only
    /// what differs is walked: of a thing that moved to another cell itself, and none of its parts.
    #[test]
    fn every_object_is_found_from_the_root_down() {
        const D: DomainId = DomainId(0);
        let path = |at: &Placed| pe_seams::TreePath::Placed { domain: D, at: at.clone() };
        let mut w = world(40);
        w.go_by_cell(true);
        for x in (3..=40).step_by(4) {
            w.insert(oid(x), RigidBody { kind: body_kind::DYNAMIC, ..RigidBody::default() }).expect("a body");
            for part in 0..x / 2 {
                w.create(oid(x * 1000 + part), Some(oid(x)), ME, GENESIS).expect("made");
            }
        }
        // Without a place, and a row about an object that is gone.
        (900..905).for_each(|x| w.create(oid(x), None, ME, GENESIS).expect("made"));
        Arc::make_mut(&mut w.inputs).cooldowns.insert((ME, oid(77_777)), Frame(3));

        // The objects found, the rows left over, and how many nodes were looked at. What `mine` has already isn't.
        let walk = |w: &World, mine: Option<&World>| {
            let (tree, mine) = (w.tree(D), mine.map(|m| m.tree(D)));
            let mut stack = vec![(Placed::Root, w.root_by_cell().expect("kept"))];
            let (mut objects, mut left, mut nodes) = (Vec::new(), Vec::new(), 0);
            while let Some((at, named)) = stack.pop() {
                let have = mine.as_ref().and_then(|m| m.node(&path(&at)));
                if have.and_then(|n| n.hash()) == Some(named) {
                    continue;
                }
                let node = tree.node(&path(&at)).expect("kept");
                assert_eq!(node.hash(), Some(named), "{at:?}");
                assert!(at.takes(&node), "{at:?}: {node:?}");
                nodes += 1;
                match (&at, &node) {
                    (Placed::Thing(_), Node::Thing { id, .. }) => objects.push(*id),
                    (Placed::Parts { .. } | Placed::Nowhere(_), Node::Leaf { id, .. }) => objects.push(*id),
                    (Placed::Left { .. }, Node::Leaf { id, .. }) => left.push(*id),
                    _ => {}
                }
                stack.extend(at.below(&node));
            }
            objects.sort();
            (objects, left, nodes)
        };
        let (objects, left, all) = walk(&w, None);
        assert_eq!(objects, w.store.objects().collect::<Vec<_>>());
        assert_eq!(left, [oid(77_777)]);

        assert_eq!(walk(&w, Some(&w)), (Vec::new(), Vec::new(), 0), "nothing differs");
        let mut moved = w.clone();
        moved.insert(oid(39), at(90_000.0, 0.0)).expect("moved");
        moved.store.destroy(oid(5)).expect("removed");
        let (objects, left, nodes) = walk(&moved, Some(&w));
        assert_eq!((objects, left), (vec![oid(39)], Vec::new()), "its 19 parts are the same");
        assert!(nodes * 4 < all, "{nodes} nodes of {all}");
        assert_eq!(moved.tree(D).node(&path(&Placed::Thing(oid(5)))), Some(Node::Empty), "it's gone");
        let mut without = w.clone();
        without.go_by_cell(false);
        assert_eq!(without.into_tree(D).node(&path(&Placed::Root)), None, "that tree isn't kept");
    }

    /// Of two states, one of which has one thing more, just that one is named, either way round: a thing that is alone in its cell or among
    /// those without a place without it, two beside each other that it stands apart from, and the same among the parts of a thing. Red with
    /// what is the same in both named because one of the two walks comes to it by another way, or doesn't get that far (@chunks-reviewer).
    #[test]
    fn what_gets_a_neighbour_is_not_named_as_different() {
        const D: DomainId = DomainId(0);
        let (x, y, z) = (0x11, 0x12, 0x2000);
        for with in [&[x][..], &[x, y]] {
            for (parent, placed) in [(None, false), (None, true), (Some(oid(1)), false)] {
                let mut w = world(0);
                w.go_by_cell(true);
                w.create(oid(1), None, ME, GENESIS).expect("made");
                w.insert(oid(1), at(5_000.0, 0.0)).expect("placed elsewhere");
                let make = |w: &mut World, id: u128| {
                    w.create(oid(id), parent, ME, GENESIS).expect("made");
                    if placed {
                        w.insert(oid(id), at(0.0, 0.0)).expect("placed");
                    }
                };
                with.iter().for_each(|id| make(&mut w, *id));
                let mut more = w.clone();
                make(&mut more, z);
                for (a, b) in [(&w, &more), (&more, &w)] {
                    let named = pe_seams::placed::differing(&a.tree(D), &b.tree(D), D);
                    assert_eq!(named, [LeafKey::Placed(oid(z))].into(), "{with:?}, {parent:?}, {placed}");
                }
            }
        }
    }

    /// A bare world that takes all records of the tree by cell is that state, the rows of players' tables with it; and a record
    /// with one byte changed, or one that claims to be another object's, is refused.
    #[test]
    fn a_world_is_taken_over_by_cell() {
        const D: DomainId = DomainId(0);
        let mut w = world(12);
        w.go_by_cell(true);
        w.insert(oid(3), RigidBody { kind: body_kind::DYNAMIC, ..RigidBody::default() }).expect("a body");
        w.create(oid(100), Some(oid(3)), ME, GENESIS).expect("a part");
        w.create(oid(900), None, ME, GENESIS).expect("without a place");
        // Of a thing, a part, one without a place and one that is gone.
        for (n, x) in [3, 100, 900, 77_777].into_iter().enumerate() {
            Arc::make_mut(&mut w.inputs).cooldowns.insert((ME, oid(x)), Frame(n as u64));
        }
        // Two that went, one from a cell and one from no place.
        w.create(oid(901), None, ME, GENESIS).expect("without a place");
        [5, 901].into_iter().for_each(|x| w.delete_for_test(oid(x), Frame(9)));
        let tree = w.tree(D);
        let mut keys = vec![LeafKey::Config];
        let Some(Node::Tables(tables)) = tree.node(&pe_seams::TreePath::Tables) else { panic!("tables") };
        keys.extend((0..).zip(&tables).filter(|(_, h)| **h != Hash::ZERO).map(|(t, _)| LeafKey::Table(t)));
        let mut stack = vec![Placed::Root];
        while let Some(at) = stack.pop() {
            let node = tree.node(&pe_seams::TreePath::Placed { domain: D, at: at.clone() }).expect("kept");
            keys.extend(at.record_at(&node));
            stack.extend(at.below(&node).into_iter().map(|b| b.0));
        }
        let records = tree.export(&keys);
        assert_eq!(records.len(), keys.len());
        assert!(keys.contains(&LeafKey::Rows { table: table::COOLDOWNS, id: oid(77_777) }));
        let root = tree.root();
        let genesis = pe_seams::CutRef { line: w.line(), height: 0, frame: w.frame() };
        let import = pe_seams::CutImport {
            cut: pe_seams::Cut { at: genesis, heads: Vec::new() },
            target_root: root,
            blobs: tree.export_blobs(&keys),
            records,
            absent: Vec::new(),
            physics: Some(pe_seams::PhysicsImage {
                domain: D,
                frame: w.frame(),
                global: w.physics_global,
                bytes: Default::default(),
            }),
        };
        let mut bare = World::new(1, BlobStore::default());
        bare.go_by_cell(true);
        let taken = bare.import(D, &import).expect("taken");
        assert_eq!(taken.root_hash(D), root);
        assert_eq!(taken.inputs.cooldowns, w.inputs.cooldowns);
        assert!(taken.tombstones.iter().eq(w.tombstones.iter()) && w.tombstones.len() == 2);

        let of = |key| import.records.iter().position(|r| r.key == key).expect("among them");
        let bad = |change: &dyn Fn(&mut pe_seams::Record), i: usize| {
            let mut import = import.clone();
            change(&mut import.records[i]);
            matches!(bare.import(D, &import), Err(pe_seams::ImportError::BadProof(n)) if n == i)
        };
        let flip = |r: &mut pe_seams::Record| {
            let mut bytes = r.bytes.to_vec();
            *bytes.last_mut().expect("not empty") ^= 1;
            r.bytes = bytes.into();
        };
        let rows = LeafKey::Rows { table: table::COOLDOWNS, id: oid(77_777) };
        let mark = |x| LeafKey::Rows { table: table::TOMBSTONES, id: oid(x) };
        for key in
            [LeafKey::Placed(oid(3)), LeafKey::Placed(oid(100)), LeafKey::Placed(oid(900)), rows, mark(5), mark(901)]
        {
            assert!(bad(&flip, of(key)), "{key:?}: a byte changed");
        }
        assert!(bad(&|r| r.key = LeafKey::Placed(oid(4)), of(LeafKey::Placed(oid(3)))), "another's");
        assert!(bad(&|r| r.proof.truncate(4), of(LeafKey::Placed(oid(100)))), "half a proof");
    }

    /// What a thing has from above it, its place in the world, who alone may edit it and whether it's switched off, is said in
    /// its own cell, though what it hangs on lies in another: whoever has only that cell knows it. Red with any of it left
    /// out of the thing's hash.
    #[test]
    fn a_cell_says_what_its_things_have_from_above() {
        let mut w = world(0);
        w.create(oid(1), None, ME, GENESIS).expect("made");
        w.insert(oid(1), at(0.0, 0.0)).expect("placed");
        w.create(oid(2), Some(oid(1)), ME, GENESIS).expect("made");
        w.insert(oid(2), Transform::local([5_000.0, 0.0, 0.0])).expect("placed");
        w.insert(oid(2), RigidBody { kind: body_kind::DYNAMIC, ..RigidBody::default() }).expect("a body");
        let of = |w: &World, x: u128| {
            let c = anew(w);
            let cell = c.places.cell(oid(x)).expect("a place");
            (cell, Cubes::get(c.cells.as_ref(), &cell).map(|c| c.hash))
        };
        let before = of(&w, 2);
        assert_ne!(of(&w, 1).0, before.0, "the two lie in different cells");
        let mut protected = w.clone();
        protected.insert(oid(1), Protection { owner: ME }).expect("protected");
        let mut moved = w.clone();
        moved.insert(oid(1), at(0.01, 0.0)).expect("moved");
        let mut off = w.clone();
        off.insert(oid(1), Active { on: 0, ..Active::default() }).expect("switched off");
        for (w, what) in [(&protected, "protected"), (&moved, "moved"), (&off, "switched off")] {
            let after = of(w, 2);
            assert_eq!(after.0, before.0, "still in the same cell");
            assert_ne!(after.1, before.1, "what it hangs on was {what}");
        }
    }
}
