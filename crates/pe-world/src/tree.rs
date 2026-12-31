//! The hash tree (world-model.md 6): object records and leaves, the world tables, the config hash, the canonical
//! path-compressed 16-way trie per domain, and the S2 [`Tree`] calls on a world.
//!
//! The byte-level definitions are 6.6's; every node's hash is `pe_seams::Node::hash`, the one definition. Each object's leaf
//! hash is kept with the object (6.4), and a tree starts from the last one built ([`LastTree`]), so it costs what changed
//! since. A few of the kept entries are checked each time ([`check`]), all of them by [`Tree::verify`].

use pe_core::commit::Hasher;
use pe_core::coords::PosRow;
use pe_core::{Hash, LineId, MemberKey, ObjectId, Pos};
use pe_seams::placed::{GROUPS, STATICS};
use pe_seams::{DomainId, Frame, LeafKey, Mismatch, Nibbles, Node, Placed, Record, Tree, TreePath, Trie};
use pe_sim::{Component, ComponentDesc, ComponentId, FieldKind, RowVersion, SimStore, WorldTransform};

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound;
use std::sync::Arc;

use crate::components::BodyState;
use crate::components::ids;
use crate::putback::Read;
use crate::world::World;

pub(crate) mod cells;
pub(crate) mod stated;
pub(crate) use cells::WITH_OBJECT;
const _: () = assert!(table::TOMBSTONES == pe_seams::placed::GONE);

/// The largest record an edit may leave (6.6, R_max; @coordinator-opus): an object's record or a
/// table's, in bytes. pe-diverge refuses a claimed record longer than this, since a record pulled in pieces can only
/// be checked once whole; pe-world refuses an edit that would take a record past it, as `TooLarge` with this limit.
/// A ceiling far above use: about six full-size copy-then-deletes in one minute reach it in the tombstones table.
pub const MAX_RECORD_BYTES: usize = 256 << 20;

#[cfg(feature = "test-util")]
thread_local! {
    /// A test's lower ceiling, on its own thread only (`test_util::set_record_limit`).
    pub(crate) static RECORD_LIMIT: std::cell::Cell<usize> = const { std::cell::Cell::new(MAX_RECORD_BYTES) };
}

/// The ceiling apply checks: [`MAX_RECORD_BYTES`], or a test's lower one.
pub(crate) fn record_limit() -> usize {
    #[cfg(feature = "test-util")]
    {
        RECORD_LIMIT.with(|c| c.get())
    }
    #[cfg(not(feature = "test-util"))]
    {
        MAX_RECORD_BYTES
    }
}

/// The world tables, in their order in the tables root (6.6): the `LeafKey::Table` index is the position.
pub mod table {
    pub const REGISTRY: u8 = 0;
    pub const LINES: u8 = 1;
    pub const MODULES: u8 = 2;
    pub const GOVERNANCE: u8 = 3;
    pub const CLAIMS: u8 = 4;
    pub const COOLDOWNS: u8 = 5;
    pub const TOMBSTONES: u8 = 6;
    pub const HAND_PACKS: u8 = 7;
    pub const PUSH_WINDOWS: u8 = 8;
    /// Per-player fields (logic.md 7.4): which fields are per-player, and each member's published values.
    pub const FIELD_MODES: u8 = 9;
    pub const FEED: u8 = 10;
    /// Pinned cycle breaks (logic.md 3.5).
    pub const CYCLE_PINS: u8 = 11;
    /// The agreed table of roles (pe-seams' `GovTable::rows`): [`GOVERNANCE`] has the rights it gives each member.
    pub const ROLES: u8 = 12;
    /// How much guests have made (7.8a).
    pub const GUESTS: u8 = 13;
    /// Whose things went, and up to which step (7.8b).
    pub const CLEARED: u8 = 14;
    /// Who is in range of what, and what is known of the end of whoever is gone (3.5b).
    pub const PRESENCE: u8 = 15;
    /// The cells that began without their real state (3.5b).
    pub const STARTED: u8 = 16;
    /// What happened to each object that an action has named (agreement.md 3b).
    pub const HAPPENED: u8 = 17;
    /// Numbers that no table has yet.
    pub const UNUSED: [u8; 0] = [];
    /// What each object looked for and nobody had (3.5c).
    pub const SOUGHT: u8 = 18;
    /// The newest arrival of each member (8.2a).
    pub const ARRIVED: u8 = 19;
    /// Since which step each group has stood still ([`crate::still`]).
    pub const STOPS: u8 = 20;
    /// What admins said of joining histories (3.5d).
    pub const AGREED: u8 = 21;
    /// What was called back from wherever it was, and at which step (7.8c).
    pub const CALLED: u8 = 22;
    /// What was deleted while more might hang on it than anybody could tell, and at which step (7.5a).
    pub const FREED: u8 = 23;
    pub const COUNT: usize = 24;
    /// The tables that count in every root. A later one counts from the first row in it or in one after it, so a world without
    /// any has the root it always had.
    pub const ALWAYS: usize = 15;
}

/// One table: its entries as (key bytes, value bytes), in key order.
type Entries = Vec<(Vec<u8>, Vec<u8>)>;

/// Which object, if any, a world table's row names by its key (L4 (b), re-solve step 4). A masked job takes every
/// piece of root state keyed by a leaf-side object from the replaced history: its record, its links, and the table
/// rows its key names. Every table declares its side in [`TABLE_SIDES`], so a new table can't be copy-side by
/// omission. A row belongs to the object its key names, never to one its value names (a claim's hand, a ground's
/// body, a tombstone's parent): a coupling a value implies is the masked job's join rules' to carry.
#[derive(Clone, Copy, Debug)]
pub enum TableSide {
    /// Rows keyed by an object: the object a row's key names, or `None` for a row that names none (a mode on a whole
    /// component) or a key of another shape.
    Object(fn(&[u8]) -> Option<ObjectId>),
    /// No row of the table names an object.
    NoObject,
}

/// Each world table's side, by its index ([`table`]). The keys are those [`World::table_entries`] writes.
pub const TABLE_SIDES: [TableSide; table::COUNT] = [
    // REGISTRY: a component id.
    TableSide::NoObject,
    // LINES: the branch record.
    TableSide::NoObject,
    // MODULES: a script asset.
    TableSide::NoObject,
    // GOVERNANCE: a member.
    TableSide::NoObject,
    // CLAIMS: the held object.
    TableSide::Object(key_object),
    // COOLDOWNS: member (32) ‖ object.
    TableSide::Object(cooldown_object),
    // TOMBSTONES: the deleted object.
    TableSide::Object(key_object),
    // HAND_PACKS: the hand (a hand pack), or the hand or body then a tag (a body-hand pack, a move, a ground).
    TableSide::Object(key_object),
    // PUSH_WINDOWS: a member.
    TableSide::NoObject,
    // FIELD_MODES: component ‖ field ‖ flag ‖ object: an object's mode when the flag is 1.
    TableSide::Object(mode_object),
    // FEED: object ‖ component ‖ field ‖ member.
    TableSide::Object(key_object),
    // CYCLE_PINS: script asset ‖ component ‖ system and field names.
    TableSide::NoObject,
    // ROLES: a player, or the roles and the matrix.
    TableSide::NoObject,
    // GUESTS: a maker, or a cube. Whatever takes over objects settles it (`World::settle_guests`).
    TableSide::NoObject,
    // CLEARED: a maker.
    TableSide::NoObject,
    // PRESENCE: nothing (the setting), a member, or two (who is gone, and who says so).
    TableSide::NoObject,
    // STARTED: when it was signed.
    TableSide::NoObject,
    // HAPPENED: the object.
    TableSide::Object(key_object),
    // SOUGHT: who looks ‖ for what.
    TableSide::Object(key_object),
    // ARRIVED: a member. The body is in the value.
    TableSide::NoObject,
    // STOPS: the group's least member.
    TableSide::Object(key_object),
    // AGREED: whose history, or a cell.
    TableSide::NoObject,
    // CALLED: an object, wherever it is by now. The row is no part of it: it says so everywhere.
    TableSide::NoObject,
    // FREED: one that is gone, as above.
    TableSide::NoObject,
];

/// The object id in the 16 bytes at `at`, if the key has them.
fn object_at(k: &[u8], at: usize) -> Option<ObjectId> {
    let b: [u8; 16] = k.get(at..at + 16)?.try_into().ok()?;
    Some(ObjectId::from_u128(u128::from_be_bytes(b)))
}

/// A key that starts with the object: claims, tombstones, hand packs (16 bytes, or 17 with a tag) and feed rows.
fn key_object(k: &[u8]) -> Option<ObjectId> {
    object_at(k, 0)
}

/// A cooldown's key: member (32) ‖ object (16).
fn cooldown_object(k: &[u8]) -> Option<ObjectId> {
    if k.len() != 48 {
        return None;
    }
    object_at(k, 32)
}

/// A field mode's key: component (16) ‖ field (2) ‖ flag ‖ object (16); the flag is 1 for an object's mode.
fn mode_object(k: &[u8]) -> Option<ObjectId> {
    if k.len() != 35 || k[18] != 1 {
        return None;
    }
    object_at(k, 19)
}

/// The object a row of table `index` names by its key, if any ([`TABLE_SIDES`]).
pub fn row_object(index: u8, key: &[u8]) -> Option<ObjectId> {
    match (index, TABLE_SIDES.get(index as usize)) {
        (_, Some(TableSide::Object(f))) => f(key),
        (STATICS | GROUPS, _) if key.len() == 16 => object_at(key, 0),
        _ => None,
    }
}

/// One table row as the root hashes it (L4 (b)'s masked root): the table, the row's key bytes and its value bytes as
/// [`World::table_entries`] gives them, or `None` for a row that isn't there. A table's hash takes every row's key
/// and value bytes, so this is what a substitution needs: a hash of the row wouldn't do.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TableRow {
    pub table: u8,
    pub key: Vec<u8>,
    pub value: Option<Vec<u8>>,
}

/// What a take's rows ([`World::take_cut_rows`]) are a delta from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RowsBase {
    /// Nothing: the rows are every object-keyed row (a fresh or imported world, no take before).
    Full,
    /// The take `take` at cut `frame`. A frame alone doesn't name a take: a rollback takes at the same cut frames
    /// again, with other state.
    Since { frame: Frame, take: u64 },
}

/// One take of a history's object-keyed rows at a cut ([`World::take_cut_rows`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CutRows {
    /// This take's id: unique in this process, never state.
    pub take: u64,
    /// What `rows` are a delta from.
    pub base: RowsBase,
    /// The rows, by table then key: a changed or added row with its value, a removed one as `None`.
    pub rows: Vec<TableRow>,
}

/// A history's base ([`World::cut_base_rows`]): the take it came from and every object-keyed row it holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BaseRows {
    pub frame: Frame,
    pub take: u64,
    /// By table then key, each with its value.
    pub rows: Vec<TableRow>,
}

/// The next take's id ([`CutRows::take`]).
static NEXT_TAKE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// The object-keyed tables at a history's last cut (L4 (b) ruling E): the cut's frame and the tables as they were. Not
/// state.
#[derive(Clone, Debug)]
pub(crate) struct CutBase {
    at: Frame,
    take: u64,
    tables: KeptTables,
}

/// The object-keyed tables as they were, sharing what wasn't written since.
#[derive(Clone, Debug)]
struct KeptTables {
    claims: Arc<BTreeMap<ObjectId, crate::world::Claim>>,
    happened: crate::happened::Traces,
    stops: crate::still::Stops,
    sought: crate::sought::Sought,
    tombstones: Arc<crate::stones::Stones>,
    inputs: Arc<crate::input::InputTables>,
    per_player: Arc<crate::per_player::Tables>,
    bodies: Bodies,
    /// A tombstone's rows encode through the registry.
    registry: Arc<pe_sim::Registry>,
}

impl KeptTables {
    fn of(w: &World) -> KeptTables {
        KeptTables {
            claims: w.claims.clone(),
            happened: w.happened.clone(),
            stops: w.stops.clone(),
            sought: w.sought.clone(),
            tombstones: w.tombstones.clone(),
            inputs: w.inputs.clone(),
            per_player: w.per_player.clone(),
            bodies: w.bodies.clone(),
            registry: w.store.registry().clone(),
        }
    }

    fn view(&self) -> ObjectTables<'_> {
        ObjectTables {
            claims: &self.claims,
            happened: &self.happened,
            stops: &self.stops,
            sought: &self.sought,
            tombstones: &self.tombstones,
            inputs: &self.inputs,
            per_player: &self.per_player,
            bodies: &self.bodies,
            registry: &self.registry,
        }
    }
}

/// The hashes of a world's static bodies, and of its groups of moving ones by their least members, as the last
/// [`World::write_physics`] had them: pe-physics' own tries.
#[derive(Clone, Debug, Default)]
pub(crate) struct Bodies {
    pub(crate) statics: Option<Arc<Trie>>,
    pub(crate) groups: Option<Arc<Trie>>,
}

impl Bodies {
    /// Those that `t` stands for, [`STATICS`] or [`GROUPS`].
    pub(crate) fn of(&self, t: u8) -> Option<&Arc<Trie>> {
        match t {
            STATICS => self.statics.as_ref(),
            GROUPS => self.groups.as_ref(),
            _ => None,
        }
    }

    pub(crate) fn set(&mut self, t: u8, id: ObjectId, hash: Option<Hash>) {
        let trie = if t == STATICS { &mut self.statics } else { &mut self.groups };
        *trie = Trie::with(trie.as_ref(), &[(id, hash)]);
    }

    fn entry(&self, t: u8, id: ObjectId) -> Option<(Vec<u8>, Vec<u8>)> {
        Trie::get(self.of(t), id).map(|hash| (id_be(id).to_vec(), hash.0.to_vec()))
    }
}

/// The object-keyed tables ([`TABLE_SIDES`]) of a world, or of its last cut.
#[derive(Clone, Copy)]
struct ObjectTables<'a> {
    claims: &'a Arc<BTreeMap<ObjectId, crate::world::Claim>>,
    happened: &'a crate::happened::Traces,
    stops: &'a crate::still::Stops,
    sought: &'a crate::sought::Sought,
    tombstones: &'a Arc<crate::stones::Stones>,
    inputs: &'a Arc<crate::input::InputTables>,
    per_player: &'a Arc<crate::per_player::Tables>,
    /// No table, but hashed as one by cell ([`STATICS`], [`GROUPS`]).
    bodies: &'a Bodies,
    registry: &'a Arc<pe_sim::Registry>,
}

/// The object-keyed tables' indices, in order.
pub(crate) fn object_tables() -> impl Iterator<Item = u8> {
    (0..table::COUNT as u8).filter(|&t| matches!(TABLE_SIDES[usize::from(t)], TableSide::Object(_)))
}

/// The keys whose values aren't the same in both, or that only one has.
fn differing<K: Ord + Copy, V: PartialEq>(a: &BTreeMap<K, V>, b: &BTreeMap<K, V>) -> impl Iterator<Item = K> {
    let gone = a.keys().filter(|k| !b.contains_key(k)).copied();
    let new = b.iter().filter(|(k, v)| a.get(k) != Some(*v)).map(|(k, _)| *k);
    gone.chain(new)
}

impl ObjectTables<'_> {
    /// `id`'s row of the tombstones table: its tombstone, or the trace that is left of it.
    fn stone_row(&self, id: ObjectId) -> Option<(Vec<u8>, Vec<u8>)> {
        let stone = self.tombstones.get(&id).map(|s| stone_entry(id, s, self.registry));
        stone.or_else(|| self.tombstones.trace(&id).map(|t| (id_be(id).to_vec(), went_bytes(t))))
    }

    /// The rows of table `t` that name `id` by their key, in key order.
    fn rows_of(&self, t: u8, id: ObjectId) -> Entries {
        let mut e: Entries = Vec::new();
        match t {
            table::CLAIMS => e.extend(self.claims.get(&id).map(|c| claim_entry(id, c))),
            table::COOLDOWNS => {
                let of = self.inputs.cooldowns.iter().filter(|((_, o), _)| *o == id);
                e.extend(of.map(|((m, o), u)| cooldown_entry(m, *o, *u)));
            }
            table::TOMBSTONES => e.extend(self.stone_row(id)),
            table::HAND_PACKS => {
                let i = self.inputs;
                e.extend(i.packs.get(&id).map(|p| pack_entry(id, p)));
                e.extend(i.body_packs.get(&id).map(|p| body_pack_entry(id, p)));
                e.extend(i.moves.get(&id).map(|p| move_entry(id, p)));
                e.extend(i.grounds.get(&id).map(|g| ground_entry(id, *g)));
                e.extend(i.fingers.get(&id).map(|s| fingers_entry(id, s)));
            }
            table::FIELD_MODES => e = self.per_player.mode_entries_of(id),
            table::FEED => e = self.per_player.feed_entries_of(id),
            table::HAPPENED => e.extend(self.happened.get(&id).map(|t| trace_entry(id, t))),
            table::STOPS => e.extend(self.stops.get(&id).map(|s| stop_entry(id, s))),
            table::SOUGHT => e.extend(self.sought.get(&id).into_iter().flat_map(|r| sought_entries(id, r))),
            STATICS | GROUPS => e.extend(self.bodies.entry(t, id)),
            _ => {}
        }
        e.sort_unstable();
        e
    }

    /// The objects named by a row of table `t` that isn't the same in both, in id order. It costs what differs, but for
    /// the tables of what players hold and do (claims, cooldowns, packs), which it goes over.
    fn changed_since(&self, before: ObjectTables<'_>, t: u8) -> Vec<ObjectId> {
        let mut out = match t {
            table::CLAIMS if !Arc::ptr_eq(self.claims, before.claims) => {
                differing(before.claims, self.claims).collect()
            }
            table::COOLDOWNS if !Arc::ptr_eq(self.inputs, before.inputs) => {
                differing(&before.inputs.cooldowns, &self.inputs.cooldowns).map(|(_, o)| o).collect()
            }
            // All of them: whether a pose is the same is a question of its bytes (a zero has two).
            table::HAND_PACKS if !Arc::ptr_eq(self.inputs, before.inputs) => [before.inputs, self.inputs]
                .into_iter()
                .flat_map(|i| {
                    let hands = i.packs.keys().chain(i.body_packs.keys()).chain(i.fingers.keys());
                    hands.chain(i.moves.keys()).chain(i.grounds.keys()).copied()
                })
                .collect(),
            table::TOMBSTONES => {
                let mut out = Vec::new();
                before.tombstones.differ(self.tombstones, |id| out.push(id));
                if !Arc::ptr_eq(self.registry, before.registry) {
                    // Their rows are written through it: those of a component it has otherwise may read otherwise.
                    out.extend(self.tombstones.with_any(&self.registry.differ(before.registry)));
                }
                out
            }
            table::FIELD_MODES => self.per_player.modes_changed_since(before.per_player),
            table::FEED => self.per_player.feed.changed_since(&before.per_player.feed),
            table::HAPPENED => {
                let mut out = Vec::new();
                before.happened.diff(self.happened, |id, _, _| out.push(id));
                out
            }
            table::STOPS => {
                let mut out = Vec::new();
                before.stops.diff(self.stops, |id, _, _| out.push(id));
                out
            }
            table::SOUGHT => {
                let mut out = Vec::new();
                before.sought.diff(self.sought, |id, _, _| out.push(id));
                out
            }
            STATICS | GROUPS => {
                let mut out = BTreeSet::new();
                Trie::diff(before.bodies.of(t), self.bodies.of(t), &mut out);
                out.into_iter().collect()
            }
            _ => Vec::new(),
        };
        out.sort_unstable();
        out.dedup();
        out
    }

    /// The rows of table `t`, one of [`BY_OBJECT`], under the leaf `id` ([`leaf_object`]), in key order.
    fn leaf_rows(&self, t: u8, id: ObjectId) -> Entries {
        if t == table::FIELD_MODES && id == ObjectId::NONE {
            return self.per_player.wide_mode_entries();
        }
        self.rows_of(t, id)
    }

    /// The first `most` leaves of table `t` after `after` (from the first with `None`), in id order. It costs those, but for the
    /// cooldowns, which it goes over: they are kept by player.
    fn leaves_after(&self, t: u8, after: Option<ObjectId>, most: usize) -> Vec<ObjectId> {
        fn next<V>(of: &BTreeMap<ObjectId, V>, after: Option<ObjectId>, most: usize) -> impl Iterator<Item = ObjectId> {
            of.range((after.map_or(Bound::Unbounded, Bound::Excluded), Bound::Unbounded)).map(|(&id, _)| id).take(most)
        }
        let first = |all: BTreeSet<ObjectId>| all.into_iter().take(most).collect();
        match t {
            table::CLAIMS => next(self.claims, after, most).collect(),
            table::COOLDOWNS => {
                first(self.inputs.cooldowns.keys().map(|&(_, o)| o).filter(|&o| after.is_none_or(|a| o > a)).collect())
            }
            table::HAND_PACKS => {
                let i = self.inputs;
                let packs = next(&i.packs, after, most).chain(next(&i.body_packs, after, most));
                let moves = next(&i.moves, after, most).chain(next(&i.grounds, after, most));
                first(packs.chain(moves).chain(next(&i.fingers, after, most)).collect())
            }
            table::TOMBSTONES => self.tombstones.ids_after(after).take(most).collect(),
            table::FIELD_MODES => self.per_player.mode_leaves_after(after).take(most).collect(),
            table::FEED => self.per_player.feed_objects_after(after).take(most).collect(),
            table::HAPPENED => {
                let from = after.map_or_else(|| self.happened.iter(), |id| self.happened.iter_after(id));
                from.map(|(&id, _)| id).take(most).collect()
            }
            table::STOPS => {
                let from = after.map_or_else(|| self.stops.iter(), |id| self.stops.iter_after(id));
                from.map(|(&id, _)| id).take(most).collect()
            }
            table::SOUGHT => {
                let from = after.map_or_else(|| self.sought.iter(), |id| self.sought.iter_after(id));
                from.map(|(&id, _)| id).take(most).collect()
            }
            STATICS | GROUPS => Trie::ids_after(self.bodies.of(t), after, most),
            _ => Vec::new(),
        }
    }

    /// The leaves of table `t`, one of [`BY_OBJECT`], that may not be the same in both, in id order.
    fn leaves_changed(&self, before: ObjectTables<'_>, t: u8) -> Vec<ObjectId> {
        let mut out = self.changed_since(before, t);
        if t == table::FIELD_MODES && !self.per_player.same_wide_modes(before.per_player) {
            out.insert(0, ObjectId::NONE);
        }
        out
    }

    /// The rows of the object-keyed tables that differ from `before`: each with its value now, `None` for one only
    /// `before` has. By table then key.
    fn rows_since(&self, before: ObjectTables<'_>) -> Vec<TableRow> {
        let mut out = Vec::new();
        for t in object_tables() {
            for id in self.changed_since(before, t) {
                out.extend(rows_between(t, &before.rows_of(t, id), &self.rows_of(t, id)));
            }
        }
        // A cooldown's and a mode's key doesn't begin with the object.
        out.sort_unstable();
        out
    }

    /// Every row of table `t` that names an object, in key order.
    fn rows(&self, t: u8) -> Entries {
        let mut e: Entries = match t {
            table::CLAIMS => self.claims.iter().map(|(o, c)| claim_entry(*o, c)).collect(),
            table::COOLDOWNS => self.inputs.cooldowns.iter().map(|((m, o), u)| cooldown_entry(m, *o, *u)).collect(),
            table::TOMBSTONES => self.tombstones.ids_after(None).filter_map(|id| self.stone_row(id)).collect(),
            table::HAND_PACKS => {
                // Player bodies' packs (8.2) have 17-byte keys: none in a world without bodies, so its table is the one
                // it always had.
                let i = self.inputs;
                let mut e: Entries = i.packs.iter().map(|(id, p)| pack_entry(*id, p)).collect();
                e.extend(i.body_packs.iter().map(|(id, p)| body_pack_entry(*id, p)));
                e.extend(i.moves.iter().map(|(id, p)| move_entry(*id, p)));
                e.extend(i.grounds.iter().map(|(id, g)| ground_entry(*id, *g)));
                e.extend(i.fingers.iter().map(|(id, s)| fingers_entry(*id, s)));
                e
            }
            table::FIELD_MODES => {
                self.per_player.mode_entries().into_iter().filter(|(k, _)| mode_object(k).is_some()).collect()
            }
            table::FEED => self.per_player.feed_entries(),
            table::HAPPENED => self.happened.iter().map(|(id, t)| trace_entry(*id, t)).collect(),
            table::STOPS => self.stops.iter().map(|(id, s)| stop_entry(*id, s)).collect(),
            table::SOUGHT => self.sought.iter().flat_map(|(id, r)| sought_entries(*id, r)).collect(),
            STATICS | GROUPS => {
                let ids = Trie::ids_after(self.bodies.of(t), None, usize::MAX);
                ids.into_iter().filter_map(|id| self.bodies.entry(t, id)).collect()
            }
            _ => Vec::new(),
        };
        e.sort_unstable();
        e
    }

    /// Every row that names an object, by table then key.
    fn all(&self) -> Vec<TableRow> {
        object_tables()
            .flat_map(|t| self.rows(t).into_iter().map(move |(key, v)| TableRow { table: t, key, value: Some(v) }))
            .collect()
    }
}

fn claim_entry(o: ObjectId, c: &crate::world::Claim) -> (Vec<u8>, Vec<u8>) {
    let mut v = c.hand.to_u128().to_le_bytes().to_vec();
    v.extend_from_slice(&c.member.0);
    v.extend_from_slice(&c.since.0.to_le_bytes());
    v.extend_from_slice(&c.until.0.to_le_bytes());
    (id_be(o).to_vec(), v)
}

fn cooldown_entry(m: &MemberKey, o: ObjectId, until: Frame) -> (Vec<u8>, Vec<u8>) {
    let mut k = m.0.to_vec();
    k.extend_from_slice(&id_be(o));
    (k, until.0.to_le_bytes().to_vec())
}

/// A cell's bytes: its level, and its place on each axis.
fn cell_bytes(out: &mut Vec<u8>, c: &pe_core::coords::CellKey) {
    out.extend_from_slice(&c.level.to_le_bytes());
    c.c.iter().for_each(|x| out.extend_from_slice(&x.to_le_bytes()));
}

const CELL_LEN: usize = 4 + 3 * 16;

/// All of a trace's value, and the start of a tombstone's, which goes on after it.
fn went_bytes(t: &crate::stones::Trace) -> Vec<u8> {
    let mut v = t.by.0.0.to_vec();
    v.extend_from_slice(&t.frame.0.to_le_bytes());
    v.extend_from_slice(&t.ends.0.to_le_bytes());
    v.push(u8::from(t.cell.is_some()));
    t.cell.iter().for_each(|c| cell_bytes(&mut v, c));
    v
}

/// The length of a trace's entry in the table's record, as [`stone_len`].
pub(crate) fn trace_len(t: &crate::stones::Trace) -> usize {
    8 + 16 + 8 + went_len(t.cell.as_ref())
}

fn went_len(cell: Option<&pe_core::coords::CellKey>) -> usize {
    32 + 8 + 8 + 1 + if cell.is_some() { CELL_LEN } else { 0 }
}

/// Keep [`stone_len`] in step with this encoding (6.6, R_max).
fn stone_entry(id: ObjectId, t: &crate::world::Tombstone, reg: &pe_sim::Registry) -> (Vec<u8>, Vec<u8>) {
    let mut v = went_bytes(&crate::stones::Trace { by: t.by, frame: t.frame, ends: t.expires, cell: t.cell });
    v.extend_from_slice(&(t.elsewhere.len() as u32).to_le_bytes());
    t.elsewhere.iter().for_each(|c| cell_bytes(&mut v, c));
    match t.parent {
        None => v.push(0),
        Some(p) => {
            v.push(1);
            v.extend_from_slice(&p.to_u128().to_le_bytes());
        }
    }
    match t.owner {
        None => v.push(0),
        Some(o) => {
            v.push(1);
            v.extend_from_slice(&o.0);
        }
    }
    world_pose_bytes(&mut v, &t.world);
    node_bytes(&mut v, &t.node);
    let mut rows: Vec<_> = t.rows.iter().collect();
    rows.sort_by_key(|(c, ..)| *c);
    v.extend_from_slice(&(rows.len() as u32).to_le_bytes());
    for (c, bytes, rv) in rows {
        v.extend_from_slice(&c.0.to_le_bytes());
        version_bytes(&mut v, rv);
        match reg.get(*c) {
            Some(d) => lp(&mut v, &canonical_row(d, bytes)),
            None => lp(&mut v, bytes),
        }
    }
    // Its per-player field modes (logic.md 7.4), only when it had any, so a tombstone without them
    // has the bytes it always had: a count (at least 1), then each row's key and value bytes.
    crate::per_player::tombstone_modes_bytes(&mut v, &t.modes);
    (id_be(id).to_vec(), v)
}

fn pack_entry(hand: ObjectId, p: &crate::input::Pack) -> (Vec<u8>, Vec<u8>) {
    let mut v = p.stamp.0.to_le_bytes().to_vec();
    v.push(p.hold);
    v.extend_from_slice(&(p.poses.len() as u32).to_le_bytes());
    for q in &p.poses {
        q.pos.encode(&mut v);
        for x in q.rot.iter().chain([&q.grip]) {
            v.extend_from_slice(&x.to_le_bytes());
        }
        v.push(u8::from(q.engaged));
    }
    let sets: Vec<_> = p.poses.iter().map(|q| q.fingers).collect();
    crate::fingers::write_section(&mut v, &sets);
    (id_be(hand).to_vec(), v)
}

fn body_pack_entry(hand: ObjectId, p: &crate::player::Pending<crate::player::BodyHandPose>) -> (Vec<u8>, Vec<u8>) {
    (tagged(hand, crate::player::KEY_BODY_HAND), crate::player::encode_body_pack(p))
}

fn move_entry(body: ObjectId, p: &crate::player::Pending<crate::player::MoveSample>) -> (Vec<u8>, Vec<u8>) {
    (tagged(body, crate::player::KEY_MOVE), crate::player::encode_move_pack(p))
}

fn ground_entry(body: ObjectId, (ground, until): (ObjectId, Frame)) -> (Vec<u8>, Vec<u8>) {
    (tagged(body, crate::player::KEY_GROUND), crate::player::encode_ground(ground, until))
}

fn fingers_entry(hand: ObjectId, s: &crate::fingers::FingerSet) -> (Vec<u8>, Vec<u8>) {
    (tagged(hand, crate::player::KEY_FINGERS), s.to_vec())
}

fn tagged(id: ObjectId, tag: u8) -> Vec<u8> {
    let mut k = id_be(id).to_vec();
    k.push(tag);
    k
}

/// The rows of table `t` that differ from `then` to `now` (both in key order): each with its value in `now`, `None`
/// for one only `then` has. In key order.
fn rows_between(t: u8, then: &[(Vec<u8>, Vec<u8>)], now: &[(Vec<u8>, Vec<u8>)]) -> Vec<TableRow> {
    let then_map: BTreeMap<&[u8], &[u8]> = then.iter().map(|(k, v)| (k.as_slice(), v.as_slice())).collect();
    let now_keys: BTreeSet<&[u8]> = now.iter().map(|(k, _)| k.as_slice()).collect();
    let mut rows = Vec::new();
    for (k, v) in now {
        if then_map.get(k.as_slice()) != Some(&v.as_slice()) {
            rows.push(TableRow { table: t, key: k.clone(), value: Some(v.clone()) });
        }
    }
    for (k, _) in then {
        if !now_keys.contains(k.as_slice()) {
            rows.push(TableRow { table: t, key: k.clone(), value: None });
        }
    }
    rows.sort();
    rows
}

/// `entries` with `rows` of `table` put in: each row's value replaces its key's, `None` removes it. In key order.
fn with_rows(entries: Entries, table: u8, rows: &[TableRow]) -> Entries {
    let mut m: BTreeMap<Vec<u8>, Vec<u8>> = entries.into_iter().collect();
    for r in rows.iter().filter(|r| r.table == table) {
        match &r.value {
            Some(v) => m.insert(r.key.clone(), v.clone()),
            None => m.remove(&r.key),
        };
    }
    m.into_iter().collect()
}

fn lp(out: &mut Vec<u8>, b: &[u8]) {
    out.extend_from_slice(&(b.len() as u64).to_le_bytes());
    out.extend_from_slice(b);
}

/// The row of [`table::HAPPENED`] of `id`: its running hash.
fn trace_entry(id: ObjectId, t: &crate::happened::Trace) -> (Vec<u8>, Vec<u8>) {
    (id_be(id).to_vec(), t.0.0.to_vec())
}

/// The row of [`table::STOPS`] of `id`: the step.
fn stop_entry(id: ObjectId, s: &crate::still::Since) -> (Vec<u8>, Vec<u8>) {
    (id_be(id).to_vec(), s.0.to_le_bytes().to_vec())
}

/// The rows of [`table::SOUGHT`] of `id`: `it ‖ what it looked for`, and the frame since which that isn't found, u64.
fn sought_entries(id: ObjectId, r: &BTreeMap<ObjectId, Frame>) -> impl Iterator<Item = (Vec<u8>, Vec<u8>)> + '_ {
    r.iter().map(move |(what, since)| ([id_be(id), id_be(*what)].concat(), since.0.to_le_bytes().to_vec()))
}

fn id_be(id: ObjectId) -> [u8; 16] {
    id.to_u128().to_be_bytes()
}

/// The field kind a frozen 6.6 code names, if any.
pub(crate) fn kind_of_code(c: u8) -> Option<FieldKind> {
    const ALL: [FieldKind; 18] = [
        FieldKind::U8,
        FieldKind::U16,
        FieldKind::U32,
        FieldKind::U64,
        FieldKind::I8,
        FieldKind::I16,
        FieldKind::I32,
        FieldKind::I64,
        FieldKind::F32,
        FieldKind::F64,
        FieldKind::Bool,
        FieldKind::ObjectRef,
        FieldKind::BlobRef,
        FieldKind::SimBlobRef,
        FieldKind::Pos,
        FieldKind::MemberKey,
        FieldKind::EntryRef,
        FieldKind::Hash,
    ];
    ALL.into_iter().find(|&k| kind_code(k) == c)
}

pub(crate) fn kind_code(k: FieldKind) -> u8 {
    match k {
        FieldKind::U8 => 0,
        FieldKind::U16 => 1,
        FieldKind::U32 => 2,
        FieldKind::U64 => 3,
        FieldKind::I8 => 4,
        FieldKind::I16 => 5,
        FieldKind::I32 => 6,
        FieldKind::I64 => 7,
        FieldKind::F32 => 8,
        FieldKind::F64 => 9,
        FieldKind::Bool => 10,
        FieldKind::ObjectRef => 11,
        FieldKind::BlobRef => 12,
        FieldKind::SimBlobRef => 13,
        FieldKind::Pos => 14,
        FieldKind::MemberKey => 15,
        FieldKind::EntryRef => 16,
        FieldKind::Hash => 17,
    }
}

/// A field's kind byte (6.6, 3.6): the kind's code in the low five bits, its colour space's code (0 for none) in the
/// high three, so a field without a colour space has the byte it always had.
pub(crate) fn field_byte(f: &pe_sim::FieldDesc) -> u8 {
    f.kind_byte(kind_code(f.kind))
}

/// The kind and colour space of a [`field_byte`]; `None` for an unknown kind or space.
pub(crate) fn field_of_byte(b: u8) -> Option<(FieldKind, Option<pe_sim::ColorSpace>)> {
    let (k, space) = pe_sim::FieldDesc::split_kind_byte(b)?;
    Some((kind_of_code(k)?, space))
}

/// A component description's bytes (6.6): `lp(name) ‖ row size ‖ field count ‖ per field, in offset order: lp(name)
/// ‖ kind byte ([`field_byte`]) ‖ offset ‖ count ‖ lp(note)`, the note a link's type or another field's unit. pe-sim keeps fields sorted by offset.
pub(crate) fn desc_bytes(d: &ComponentDesc) -> Vec<u8> {
    let mut b = Vec::new();
    lp(&mut b, d.name().as_bytes());
    b.extend_from_slice(&(d.size() as u32).to_le_bytes());
    b.extend_from_slice(&(d.fields().len() as u32).to_le_bytes());
    for f in d.fields() {
        lp(&mut b, f.name.as_bytes());
        b.push(field_byte(f));
        b.extend_from_slice(&f.offset.to_le_bytes());
        b.extend_from_slice(&f.count.to_le_bytes());
        lp(&mut b, f.note().as_bytes());
    }
    // Only a description with a default says one, so every other one's bytes and hash are what they were.
    b.extend_from_slice(d.default_row().unwrap_or(&[]));
    b
}

/// The schema hash of a component description (6.6), made once for each: `H("pe.schema" ‖ description bytes)`.
pub fn schema_hash(d: &ComponentDesc) -> Hash {
    let make = || Hash::of("pe.schema", &desc_bytes(d)).0;
    let hash = d.hash_once(make);
    debug_assert_eq!(hash, make(), "a description says what it said when it was hashed: {}", d.name());
    Hash(hash)
}

/// A row's canonical bytes (6.3): the stored bytes, each `Pos` field replaced by its canonical encoding (4.5).
fn canonical_row(d: &ComponentDesc, row: &[u8]) -> Vec<u8> {
    if !d.fields().iter().any(|f| f.kind == FieldKind::Pos) {
        return row.to_vec();
    }
    let mut out = Vec::with_capacity(row.len());
    let mut at = 0usize;
    let mut fields: Vec<_> = d.fields().iter().filter(|f| f.kind == FieldKind::Pos).collect();
    fields.sort_by_key(|f| f.offset);
    for f in fields {
        let start = f.offset as usize;
        out.extend_from_slice(&row[at..start]);
        for k in 0..f.count as usize {
            let o = start + k * size_of::<PosRow>();
            let raw = &row[o..o + size_of::<PosRow>()];
            let pos = bytemuck::try_pod_read_unaligned::<PosRow>(raw).ok().and_then(|r| Pos::from_row(r).ok());
            match pos {
                Some(p) => p.encode(&mut out),
                // A stored row passed validation, so this cannot happen; the raw bytes keep the hash total.
                None => out.extend_from_slice(raw),
            }
        }
        at = start + f.count as usize * size_of::<PosRow>();
    }
    out.extend_from_slice(&row[at..]);
    out
}

/// The length of `canonical_row(d, row)`, building it only for a row with a `Pos`, whose encoding is variable.
fn canonical_len(d: &ComponentDesc, row: &[u8]) -> usize {
    if d.fields().iter().any(|f| f.kind == FieldKind::Pos) { canonical_row(d, row).len() } else { row.len() }
}

/// The bytes of [`node_bytes`]: five links, creator, two entries, four `u32`s.
const NODE_LEN: usize = 2 * 16 + 2 * 32 + 3 * 4;
/// The bytes of [`version_bytes`].
const VERSION_LEN: usize = 52;

/// The most an object's record ([`record_in`]) takes with the rows it has, without building it; `None` if it does not
/// exist. Checked against [`MAX_RECORD_BYTES`] after an edit.
///
/// A `BodyState` counts whether or not the object holds one: a new body has none until this machine's next cut, and
/// which cuts it writes is its own affair, so counting the row only where it is would let two machines with one world
/// judge one edit differently. Without the row the record is that much shorter than this.
pub fn record_len(store: &pe_sim::SimStore, id: ObjectId) -> Option<usize> {
    if !store.exists(id) {
        return None;
    }
    let mut n = 16 + NODE_LEN + 4;
    for d in store.registry().iter().filter(|d| d.id() != ComponentId::NODE) {
        let len = match store.get_raw(d.id(), id) {
            Some(row) => canonical_len(d, row),
            None if d.id() == ids::BODY_STATE => d.size(),
            None => continue,
        };
        n += 16 + 32 + 2 + VERSION_LEN + 8 + len;
    }
    Some(n)
}

/// The length of the tombstones table's record (`table_record` of its entries) without building it. Checked against
/// [`MAX_RECORD_BYTES`] after an edit that adds tombstones.
pub fn tombstones_record_len(w: &World) -> usize {
    8 + w.tombstones.entries_len(w.store.registry())
}

/// The same with those of one cell alone, or of none.
pub(crate) fn tombstones_record_len_in(w: &World, cell: Option<&pe_core::coords::CellKey>) -> usize {
    8 + w.tombstones.entries_len_in(w.store.registry(), cell)
}

/// The length of one tombstone's entry in the table's record, its key and both lengths among it.
pub(crate) fn stone_len(reg: &pe_sim::Registry, t: &crate::world::Tombstone) -> usize {
    let mut pose = Vec::new();
    world_pose_bytes(&mut pose, &t.world);
    let mut v = went_len(t.cell.as_ref()) + 4 + t.elsewhere.len() * CELL_LEN;
    v += if t.parent.is_some() { 17 } else { 1 } + pose.len() + NODE_LEN + 4;
    v += if t.owner.is_some() { 33 } else { 1 };
    for (c, bytes, _) in &t.rows {
        v += 16 + VERSION_LEN + 8 + reg.get(*c).map_or(bytes.len(), |d| canonical_len(d, bytes));
    }
    v += crate::per_player::tombstone_modes_len(&t.modes);
    8 + 16 + 8 + v
}

/// A `Node` record's bytes (6.6); keep [`NODE_LEN`] in step: the parent, the place, the creator, the version's entry and op,
/// when it was made, and `apart`. Nothing in it says what the object's siblings or children are.
fn node_bytes(out: &mut Vec<u8>, n: &pe_sim::Node) {
    out.extend_from_slice(&n.parent.to_u128().to_le_bytes());
    out.extend_from_slice(&n.place.to_u128().to_le_bytes());
    out.extend_from_slice(&n.creator.0);
    out.extend_from_slice(&n.version_entry);
    for v in [n.version_op, n.made, n.apart] {
        out.extend_from_slice(&v.to_le_bytes());
    }
}

/// A row version's bytes (6.6): entry, op, tag (52 bytes; pe-sim's padding is not part of it).
fn version_bytes(out: &mut Vec<u8>, v: &RowVersion) {
    out.extend_from_slice(&v.entry);
    out.extend_from_slice(&v.op.to_le_bytes());
    out.extend_from_slice(&v.tag);
}

fn world_pose_bytes(out: &mut Vec<u8>, w: &Option<WorldTransform>) {
    match w {
        None => out.push(0),
        Some(w) => {
            out.push(1);
            w.pos.encode(out);
            for x in w.rot.iter().chain(&w.scale) {
                out.extend_from_slice(&x.to_le_bytes());
            }
        }
    }
}

/// An object's record (6.6) in `store`, from its rows alone; `None` if it does not exist.
/// Keep [`record_len`] in step with this encoding (6.6, R_max).
fn record_in(store: &pe_sim::SimStore, id: ObjectId) -> Option<Vec<u8>> {
    if !store.exists(id) {
        return None;
    }
    let mut b = Vec::new();
    b.extend_from_slice(&id.to_u128().to_le_bytes());
    node_bytes(&mut b, &store.node(id));
    let reg = store.registry();
    let mut rows: Vec<(&ComponentDesc, &[u8], RowVersion)> = Vec::new();
    for d in reg.iter() {
        if d.id() == ComponentId::NODE {
            continue;
        }
        if let Some(row) = store.get_raw(d.id(), id) {
            rows.push((d, row, store.row_version(d.id(), id).unwrap_or(RowVersion::NONE)));
        }
    }
    rows.sort_by_key(|(d, ..)| d.id());
    b.extend_from_slice(&(rows.len() as u32).to_le_bytes());
    for (d, row, v) in rows {
        b.extend_from_slice(&d.id().0.to_le_bytes());
        b.extend_from_slice(&schema_hash(d).0);
        // One instance per component in M1 (3.2's instances come with their slice).
        b.extend_from_slice(&0u16.to_le_bytes());
        version_bytes(&mut b, &v);
        lp(&mut b, &canonical_row(d, row));
    }
    Some(b)
}

/// What [`World::hash_as_said`] is taken under.
const AS_SAID: &str = "pe-world 2026-12-26 a thing as somebody said it is";

/// An object's leaf hash in `store`, from its rows alone.
pub(crate) fn leaf_in(store: &pe_sim::SimStore, id: ObjectId) -> Option<Hash> {
    record_in(store, id).map(|r| pe_seams::object_hash(&r))
}

impl World {
    /// An object's record (6.6), the preimage of its leaf hash; `None` if it does not exist.
    pub fn object_record(&self, id: ObjectId) -> Option<Vec<u8>> {
        record_in(&self.store, id)
    }

    /// A hash of what [`World::same_but_digest`] compares, also of something that isn't here: whether somebody says the same of `x` as before. It never leaves this machine.
    pub(crate) fn hash_as_said(&self, x: ObjectId) -> Hash {
        let mut b = Vec::new();
        if self.store.exists(x) {
            node_bytes(&mut b, &self.store.node(x));
            for (c, row, v) in self.store.object_rows(x) {
                b.extend_from_slice(&c.0.to_le_bytes());
                version_bytes(&mut b, &v);
                // The digest is written only where a root is taken, so the same state can come with it and without it.
                match self.store.get::<BodyState>(x).filter(|_| c == ids::BODY_STATE) {
                    Some(s) => lp(&mut b, bytemuck::bytes_of(&BodyState { digest: [0; 32], ..*s })),
                    None => lp(&mut b, row),
                }
            }
        }
        for t in object_tables() {
            for (key, value) in self.rows_naming(t, x) {
                b.push(t);
                lp(&mut b, &key);
                lp(&mut b, &value);
            }
        }
        Hash::of(AS_SAID, &b)
    }

    /// Those of `cells` in which something else lies than in `was`, each by itself and not with smaller ones. Unlike [`Self::hash_of_each`] it doesn't matter whether a root was taken since. It costs all that
    /// lies there, twice.
    pub fn places_that_differ(
        &self,
        was: &World,
        cells: impl IntoIterator<Item = pe_core::coords::CellKey>,
    ) -> BTreeSet<pe_core::coords::CellKey> {
        // Looked up once: for each place anew it took 160 us.
        let (now, then) = (self.cubes(), was.cubes());
        let differs = |c: &pe_core::coords::CellKey| {
            let [a, b] = [&now, &then].map(|w| w.things_in(&[(*c, false)]));
            a != b || a.iter().any(|x| self.hash_as_said(*x) != was.hash_as_said(*x))
        };
        cells.into_iter().filter(differs).collect()
    }

    /// An object's leaf hash (6.3): `H("pe.obj" ‖ record)`. The cached one (6.4) if no write touched the object since
    /// the last [`World::refresh_tree_cache`], else computed from its rows.
    pub fn object_hash(&self, id: ObjectId) -> Option<Hash> {
        match self.store.cached_hash(id) {
            Some(h) => Some(Hash(h)),
            None => leaf_in(&self.store, id),
        }
    }

    /// Stores the leaf hash of every object written since the last refresh (6.4), so later roots rehash only the
    /// objects written after it. Roots are equal with or without it; it only saves work. pe-replica's call, at cuts.
    /// Returns those objects in id order, each with its leaf hash now, `None` if it no longer exists (every object,
    /// the first time): L4's live leaf log keeps them per cut (re-solve step 4).
    pub fn refresh_tree_cache(&mut self) -> Vec<(ObjectId, Option<Hash>)> {
        let fresh = self.store.refresh_hashes(|s, id| leaf_in(s, id).expect("a live object has a record").0);
        fresh.into_iter().map(|(id, h)| (id, h.map(Hash))).collect()
    }

    /// [`World::root_hash`] with some objects' leaves given (re-solve step 4, L4's masked root): each of `leaves`
    /// (in id order, no repeats) is that object's leaf hash, or its absence for `None`, whatever this world holds for
    /// it; every other object's leaf is this world's.
    pub fn root_hash_with(&self, domain: DomainId, leaves: &[(ObjectId, Option<Hash>)]) -> Hash {
        self.root_hash_with_rows(domain, leaves, &[])
    }

    /// [`World::root_hash_with`] with some table rows given too (L4 (b)): each of `rows` is that row's key and value
    /// bytes, or its absence for `None`, whatever this world's table holds for the key; every other row is this
    /// world's. Only the tables a row names are rebuilt, and each hashes as it always does, so with no rows (or rows
    /// equal to this world's) the root is [`World::root_hash`]'s. Not for a world whose root goes by cell: there the leaves
    /// given would have to say as well which thing and cell each object is in, which may be others than here.
    pub fn root_hash_with_rows(
        &self,
        domain: DomainId,
        leaves: &[(ObjectId, Option<Hash>)],
        rows: &[TableRow],
    ) -> Hash {
        debug_assert!(leaves.windows(2).all(|w| w[0].0 < w[1].0), "leaves in id order, no repeats");
        assert!(
            !self.by_cell || leaves.is_empty() && rows.is_empty(),
            "by cell, a leaf alone doesn't say where it hangs"
        );
        let mut tries = tries_of(self);
        tries.objects = Trie::with(tries.objects.as_ref(), leaves);
        WorldTree::with_tries_rows(Cow::Borrowed(self), domain, tries, rows).root
    }

    /// Every row of the object-keyed tables ([`TABLE_SIDES`]) whose key names one of `ids`, with its value, by table
    /// then key (L4 (b): a leaf-side object's rows at K).
    pub fn table_rows_of(&self, ids: &BTreeSet<ObjectId>) -> Vec<TableRow> {
        let tables = self.object_tables();
        let mut out = Vec::new();
        for t in object_tables() {
            for &id in ids {
                out.extend(tables.rows_of(t, id).into_iter().map(|(key, v)| TableRow {
                    table: t,
                    key,
                    value: Some(v),
                }));
            }
        }
        out.sort_unstable();
        out
    }

    /// Whether table `t`'s rows are hashed with the objects they name, and it has no hash of its own in the tables root: its
    /// place there is all zeros.
    pub(crate) fn table_with_objects(&self, t: u8) -> bool {
        self.by_cell && cells::WITH_OBJECT.contains(&t)
    }

    /// The rows of table `t` that name `id` by their key, in key order; for the zero id, a whole component's modes.
    pub(crate) fn rows_naming(&self, t: u8, id: ObjectId) -> Entries {
        self.object_tables().leaf_rows(t, id)
    }

    fn object_tables(&self) -> ObjectTables<'_> {
        ObjectTables {
            claims: &self.claims,
            happened: &self.happened,
            stops: &self.stops,
            sought: &self.sought,
            tombstones: &self.tombstones,
            inputs: &self.inputs,
            per_player: &self.per_player,
            bodies: &self.bodies,
            registry: self.store.registry(),
        }
    }

    /// The rows of the object-keyed tables that differ between `prev` and this world, two states of one world (L4
    /// (b)'s live log, per cut): each row this world has with another value or `prev` lacks, with its value, and each
    /// row only `prev` has, as `None`. By table then key. Rows that name no object (a whole component's mode) are left
    /// out: they are no leaf-side object's. It lists the rows of the objects that differ, not the tables.
    pub fn object_rows_changed_since(&self, prev: &World) -> Vec<TableRow> {
        self.object_tables().rows_since(prev.object_tables())
    }

    /// Every row of the object-keyed tables ([`TABLE_SIDES`]) whose key names an object, with its value, by table then
    /// key: a full listing, as a take with no base gives.
    pub fn object_rows(&self) -> Vec<TableRow> {
        self.object_tables().all()
    }

    /// Takes this history's object-keyed rows at cut `at` (L4 (b) ruling E: the live root log's rows per cut): the
    /// rows that changed since the last take, then the base becomes the rows now. Each listed row is one whose value
    /// differs from the base's, with its value now, or one only the base has, as `None`; by table then key. A row
    /// written and written back between the takes isn't listed. A world with no base (fresh, imported) lists every
    /// row, as [`RowsBase::Full`]. The base is no state: the root, save bytes and imports don't see it.
    ///
    /// The base travels with the world: a save carries the base of its last take, so after a rollback to it the next
    /// take is a delta from that one, which `base` names by frame and take id. Records may be taken out of frame
    /// order (an owed cut), so a reader rebuilds a row from the record that lists it, else from the take its base
    /// names, never from the record below it in the log.
    pub fn take_cut_rows(&mut self, at: Frame) -> CutRows {
        let old = self.cut_base.take();
        let now = self.object_tables();
        let rows = old.as_deref().map_or_else(|| now.all(), |b| now.rows_since(b.tables.view()));
        let take = NEXT_TAKE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.cut_base = Some(Arc::new(CutBase { at, take, tables: KeptTables::of(self) }));
        let base = old.map_or(RowsBase::Full, |b| RowsBase::Since { frame: b.at, take: b.take });
        CutRows { take, base, rows }
    }

    /// This history's base: the last take's frame and id and every object-keyed row as it held them, or `None` with
    /// no take since the world was made or imported. L4 (b)'s seed: a masked job takes a leaf-side row's value at K
    /// from the base of the live history's world at K (the newest take at or below K), not from that world's live
    /// tables, which may hold a value written after that take and written back before the next.
    pub fn cut_base_rows(&self) -> Option<BaseRows> {
        let b = self.cut_base.as_deref()?;
        Some(BaseRows { frame: b.at, take: b.take, rows: b.tables.view().all() })
    }

    /// Rehashes every object from its rows alone and compares it with its cached leaf (@diverge-eng's R-H3): the
    /// first object whose cached hash differs, as a mismatch at its objects path.
    pub fn verify_tree_cache(&self, domain: DomainId) -> Result<(), Mismatch> {
        for id in self.store.objects() {
            let Some(cached) = self.store.cached_hash(id) else { continue };
            let computed = leaf_in(&self.store, id).expect("a live object has a record");
            if computed.0 != cached {
                let path = TreePath::Objects { domain, prefix: Nibbles::of_id(id) };
                return Err(Mismatch { path: Box::new(path), cached: Hash(cached), computed });
            }
        }
        Ok(())
    }

    /// The config bytes (6.6).
    pub fn config_bytes(&self) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&self.store.seed().to_le_bytes());
        b.extend_from_slice(&self.line.0.0);
        match &self.m1_marker {
            None => b.push(0),
            Some(l) => {
                b.push(1);
                b.extend_from_slice(&l.0.0);
            }
        }
        lp(&mut b, &self.agree_settings);
        b.extend_from_slice(&self.rate.hz().to_le_bytes());
        b.extend_from_slice(&self.depth_limit.to_le_bytes());
        for g in self.gravity {
            b.extend_from_slice(&g.to_le_bytes());
        }
        self.origin.encode(&mut b);
        let s = self.input_settings;
        for v in [s.claim_ms, s.cooldown_ms, s.push_budget, s.reach_mm, s.slack_mm] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        b.push(u8::from(self.blob_shapes));
        b.push(self.player_kind as u8);
        if self.steps_before != 0 {
            b.extend_from_slice(&self.steps_before.to_le_bytes());
        }
        b
    }

    /// The world's line id (6.6, config item 2): all zero until the world has one.
    pub fn line(&self) -> LineId {
        self.line
    }

    /// Continues this world on `line` (F3's n = 2 branch, world-model.md 2.3; @diverge-eng's design v5, L3): the
    /// state stays as it is, and only the config record's line id, so the root, changes. Objects keep the ids they
    /// were made with on the old line. Trusted: called by the replica at the branch's frame, on every machine that
    /// continues the world on the new line, never by an edit.
    pub fn switch_line(&mut self, line: LineId) {
        self.line = line;
    }

    /// Sets pe-agree's settings record (6.6, config item 4): opaque bytes pe-world never parses. Set by the creator at
    /// genesis; later only by an agreed entry at a frame.
    pub fn set_agree_settings(&mut self, bytes: &[u8]) {
        self.agree_settings = Arc::from(bytes);
    }

    /// pe-agree's settings record, as set (empty until then).
    pub fn agree_settings(&self) -> &[u8] {
        &self.agree_settings
    }

    /// Whether table `index` has no entries. It doesn't go over those tables that have a row for each of many objects, whom nobody
    /// may have touched for long.
    fn table_is_empty(&self, index: u8) -> bool {
        match index {
            table::HAPPENED | table::STOPS => self.object_tables().leaves_after(index, None, 1).is_empty(),
            table::CALLED => self.called.is_empty(),
            table::FREED => self.freed.is_empty(),
            _ => self.table_entries(index).is_empty(),
        }
    }

    /// The hash of one of the two tables that may be long though nothing changes in them ([`crate::dated`]): made once. `None` for any other.
    fn dated_hash(&self, index: u8) -> Option<Hash> {
        let make = || flat_hash("pe.table", index, &table_record(&self.table_entries(index)));
        match index {
            table::CALLED => Some(self.called.hash_by(make)),
            table::FREED => Some(self.freed.hash_by(make)),
            _ => None,
        }
    }

    /// The entries of world table `index` (6.6), in key order. An unknown index has none.
    pub fn table_entries(&self, index: u8) -> Vec<(Vec<u8>, Vec<u8>)> {
        let mut e: Entries = Vec::new();
        match index {
            table::REGISTRY => {
                for d in self.store.registry().iter() {
                    let desc = desc_bytes(d);
                    // The registering script asset, zero for an engine component (6.6, slice D).
                    let mut v = self.script_ids.get(&d.id()).copied().unwrap_or([0; 32]).to_vec();
                    v.extend_from_slice(&Hash::of("pe.schema", &desc).0);
                    v.extend_from_slice(&desc);
                    e.push((d.id().0.to_be_bytes().to_vec(), v));
                }
            }
            table::MODULES => {
                // Each asset's current row or idle entry and its pending commit, in asset order (logic.md 6.2a, 6.2c).
                let assets: std::collections::BTreeSet<_> =
                    self.modules.keys().chain(self.idle.keys()).chain(self.pending.keys()).collect();
                for a in assets {
                    let v = crate::script::TableValue {
                        current: self.modules.get(a),
                        idle: self.idle.get(a),
                        pending: self.pending.get(a),
                    };
                    e.push((a.to_vec(), crate::script::modules_value(v)));
                }
            }
            table::GOVERNANCE => {
                for (k, p) in self.members.iter() {
                    e.push((k.0.to_vec(), p.to_le_bytes().to_vec()));
                }
            }
            table::ROLES => e = self.gov.rows(),
            table::CLAIMS
            | table::COOLDOWNS
            | table::TOMBSTONES
            | table::HAND_PACKS
            | table::FEED
            | table::HAPPENED
            | table::SOUGHT
            | table::STOPS => {
                e = self.object_tables().rows(index);
            }
            table::PUSH_WINDOWS => {
                for (m, q) in self.inputs.pushes.iter() {
                    let mut v = (q.len() as u32).to_le_bytes().to_vec();
                    for (f, n) in q {
                        v.extend_from_slice(&f.0.to_le_bytes());
                        v.extend_from_slice(&n.to_bits().to_le_bytes());
                    }
                    e.push((m.0.to_vec(), v));
                }
            }
            // The branch record (F3's n = 2 branch); empty for a world that never branched, as in all of M1's sessions.
            table::LINES => e = self.branch.entries(),
            table::FIELD_MODES => e = self.per_player.mode_entries(),
            table::CYCLE_PINS => e = crate::cycle_pins::entries(&self.cycle_pins),
            table::GUESTS => e = self.guests.entries(),
            table::CLEARED => e = crate::cleared::entries(&self.cleared),
            table::ARRIVED => e = crate::arrive::entries(&self.arrivals),
            table::AGREED => e = crate::agreed::entries(&self.agreed),
            table::CALLED => e = crate::called::entries(&self.called),
            table::FREED => e = crate::freed::entries(&self.freed),
            table::PRESENCE => e = self.present.entries(),
            table::STARTED => e = self.present.started_entries(),
            _ => {}
        }
        e.sort();
        e
    }

    /// The S2 tree of this world as one domain (6.2), computed from the rows and tables now.
    pub fn tree(&self, domain: DomainId) -> WorldTree<'_> {
        WorldTree::new(Cow::Borrowed(self), domain)
    }

    /// [`Self::tree`], owning the state it reads: to keep beside it for as long as it is served.
    pub fn into_tree(self, domain: DomainId) -> WorldTree<'static> {
        WorldTree::new(Cow::Owned(self), domain)
    }

    /// The world root of this world as one domain (6.2). It starts from the last tree built of this world or a clone of it
    /// ([`LastTree`]), so it costs the objects and rows that differ from that one's.
    pub fn root_hash(&self, domain: DomainId) -> Hash {
        self.tree(domain).root
    }

    /// Whether the root goes by cell (6.2a), as it does unless this says otherwise, or by id: for the tests of masked jobs, which
    /// have no root by cell, until both go. The two give one state different roots, so everybody in a session has to have the
    /// same.
    #[doc(hidden)]
    pub fn go_by_cell(&mut self, on: bool) {
        if std::mem::replace(&mut self.by_cell, on) != on {
            self.settle_apart_anew();
        }
    }

    /// Whether it does ([`Self::go_by_cell`]).
    #[doc(hidden)]
    pub fn goes_by_cell(&self) -> bool {
        self.by_cell
    }

    /// The root of this world's objects by cell; `None` unless its root goes by it ([`Self::go_by_cell`]).
    #[doc(hidden)]
    pub fn root_by_cell(&self) -> Option<Hash> {
        tries_of(self).cells.map(|c| c.root())
    }

    /// The things in these cells, and with `true` in every smaller one in them.
    pub(crate) fn in_cells(&self, cells: &[(pe_core::coords::CellKey, bool)]) -> BTreeSet<ObjectId> {
        self.cubes().things_in(cells)
    }

    /// The cells that hold anything and for which `holds`, each with what it holds, hashed, in order. It costs the cubes that
    /// `meets` lets through ([`pe_seams::Cubes::each_in`]).
    pub(crate) fn cells_that_hold(
        &self,
        meets: &dyn Fn(&pe_core::coords::CellKey) -> bool,
        holds: &dyn Fn(&pe_core::coords::CellKey) -> bool,
    ) -> Vec<(pe_core::coords::CellKey, Hash)> {
        self.cubes().that_hold(meets, holds)
    }

    /// What lies in each of `cells`, hashed; zeros where nothing does. It costs these cells and what they lie in, whatever else there is.
    pub fn hash_of_each(&self, cells: &BTreeSet<pe_core::coords::CellKey>) -> BTreeMap<pe_core::coords::CellKey, Hash> {
        use pe_core::coords::{CellKey, MAX_LEVEL};
        let mut around = BTreeSet::new();
        for c in cells {
            let mut c = *c;
            while around.insert(c) && c.level < MAX_LEVEL {
                c = CellKey { level: c.level + 1, c: c.c.map(|v| v >> 1) };
            }
        }
        let found = self.cells_that_hold(&|c| c.level > MAX_LEVEL || around.contains(c), &|c| cells.contains(c));
        let mut out: BTreeMap<CellKey, Hash> = cells.iter().map(|c| (*c, Hash::ZERO)).collect();
        out.extend(found);
        out
    }

    /// The cells there are now, for whoever asks many things of them.
    pub(crate) fn cubes(&self) -> Filled {
        Filled(tries_of(self).cells)
    }

    /// The objects that went in these cells, and with `true` in every smaller one in them, as far as their marks last.
    pub(crate) fn gone_from(&self, cells: &[(pe_core::coords::CellKey, bool)]) -> BTreeSet<ObjectId> {
        let tries = tries_of(self);
        tries.cells.iter().flat_map(|c| cells.iter().flat_map(|(cell, within)| c.gone_of(cell, *within))).collect()
    }

    /// The objects that went from no place, as far as their marks last.
    pub(crate) fn gone_from_nowhere(&self) -> Vec<ObjectId> {
        tries_of(self).cells.map(|c| c.gone_from_nowhere()).unwrap_or_default()
    }

    /// [`Self::root_hash`] with every leaf and node of every trie made anew: the same root, for a check on the kept ones.
    pub fn root_hash_anew(&self, domain: DomainId) -> Hash {
        WorldTree::with_tries_rows(Cow::Borrowed(self), domain, tries_from_rows(self), &[]).root
    }

    /// What the checks of the kept tries and body rows found since this was last asked, in this world and its clones
    /// ([`LastTree`]).
    pub fn take_kept_check(&self) -> KeptCheck {
        std::mem::take(&mut self.last_tree.slot().found)
    }

    /// The next few of the `BodyState` rows, going round, against those of the bodies they are of: `after` lists the bodies
    /// after an id, `held` gives a body's row. Whether all were right; if not, nothing is kept any more ([`LastTree`]).
    pub(crate) fn check_body_rows(
        &self,
        after: &dyn Fn(Option<ObjectId>, usize) -> Vec<ObjectId>,
        held: &dyn Fn(ObjectId) -> Option<BodyState>,
    ) -> bool {
        let mut round = self.last_tree.get(self.digests).round;
        let mut found = KeptCheck::default();
        let [bodies, rows] = &mut round.bodies;
        found.go(
            bodies,
            |at| after(at, ROUND),
            |id| {
                let (want, is) =
                    (held(id).filter(|row| self.store.exists(id) && row.is_finite()), self.store.get::<BodyState>(id));
                want.as_ref().map(bytemuck::bytes_of) == is.map(bytemuck::bytes_of)
            },
        );
        // A row left over, of a body that is gone or has none.
        let after = |at| self.store.rows_after(BodyState::ID, at).map(|(id, _)| id).take(ROUND).collect();
        found.go(rows, after, |id| held(id).is_some());
        !self.last_tree.checked(self.digests, |r| r.bodies = round.bodies, found)
    }

    /// The places in the last tree by cell of a world like this one, with the frame of its state.
    pub(crate) fn places_of_tree(&self) -> Option<(Frame, crate::places::Places)> {
        let last = self.last_tree.get(self.digests).last?;
        Some((last.store.frame(), last.tries.cells.as_ref()?.places().clone()))
    }

    /// Whether rows and tries may be taken from an earlier state's: no check has found a wrong one.
    pub(crate) fn may_keep(&self) -> bool {
        !self.last_tree.slot().off
    }
}

/// A table's record (6.6): `count u64 ‖ lp(key) ‖ lp(value) …`, in key order. Its hash adds the context and index.
pub fn table_record<K: AsRef<[u8]>, V: AsRef<[u8]>>(entries: &[(K, V)]) -> Vec<u8> {
    let mut b = (entries.len() as u64).to_le_bytes().to_vec();
    for (k, v) in entries {
        lp(&mut b, k.as_ref());
        lp(&mut b, v.as_ref());
    }
    b
}

/// A table's hash from its record (6.6): `H("pe.table" ‖ index u8 ‖ record)`, or a tree's over the record's rows by object
/// for the tables of [`BY_OBJECT`]. `None` for a record of one of those that no world has: one that doesn't decode, whose
/// rows aren't in strict key order, or with a key of another shape.
pub fn table_hash(index: u8, record: &[u8]) -> Option<Hash> {
    if BY_OBJECT.contains(&index) {
        let entries = crate::import::table_entries(record)?;
        return Some(table_tree_hash(index, table_trie(index, &entries)?.as_ref()));
    }
    Some(flat_hash("pe.table", index, record))
}

fn flat_hash(context: &'static str, index: u8, bytes: &[u8]) -> Hash {
    let mut h = Hasher::new(context);
    h.write_u8(index).write(bytes);
    h.finish()
}

/// The tables that grow with objects nobody touches. Each is hashed as the canonical trie (6.2) with a leaf for every
/// object a row of it names, so a changed object costs its own rows and the nodes above them. The others grow with members,
/// scripts and what players hold or do, and are hashed whole.
const BY_OBJECT: [u8; 3] = [table::TOMBSTONES, table::FIELD_MODES, table::FEED];

/// The leaf a row of table `index`, one of [`BY_OBJECT`], counts to: the object its key names. A whole component's mode
/// names none and counts to the zero id's, which no object has. `None` for a key of another shape.
fn leaf_object(index: u8, key: &[u8]) -> Option<ObjectId> {
    let (id, named) = match (index, key.len()) {
        (table::TOMBSTONES, 16) | (table::FEED, 66) => (object_at(key, 0)?, true),
        (table::FIELD_MODES, 35) if key[18] < 2 => (object_at(key, 19)?, key[18] == 1),
        _ => return None,
    };
    (named == (id != ObjectId::NONE)).then_some(id)
}

#[cfg(test)]
thread_local! {
    /// The table rows this thread hashed into leaves.
    static ROWS_HASHED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The leaf of these rows of table `index`, all of one object and in key order: `None` for no rows.
fn rows_leaf<K: AsRef<[u8]>, V: AsRef<[u8]>>(index: u8, rows: &[(K, V)]) -> Option<Hash> {
    #[cfg(test)]
    ROWS_HASHED.set(ROWS_HASHED.get() + rows.len() as u64);
    (!rows.is_empty()).then(|| pe_seams::placed::rows_hash(index, &table_record(rows)))
}

/// The trie over all rows of table `index`, one of [`BY_OBJECT`]. `None` as [`table_hash`] has it.
fn table_trie<K: AsRef<[u8]>, V: AsRef<[u8]>>(index: u8, entries: &[(K, V)]) -> Option<Option<Arc<Trie>>> {
    type Pair<'a> = (&'a [u8], &'a [u8]);
    if !entries.windows(2).all(|w| w[0].0.as_ref() < w[1].0.as_ref()) {
        return None;
    }
    let mut by_object: BTreeMap<ObjectId, Vec<Pair<'_>>> = BTreeMap::new();
    for (k, v) in entries {
        by_object.entry(leaf_object(index, k.as_ref())?).or_default().push((k.as_ref(), v.as_ref()));
    }
    Some(Trie::new(by_object.iter().filter_map(|(&id, rows)| Some((id, rows_leaf(index, rows)?)))))
}

fn table_tree_hash(index: u8, trie: Option<&Arc<Trie>>) -> Hash {
    flat_hash("pe.table.tree", index, &Trie::root_hash(trie).0)
}

/// The tries of a world's tree: its objects', and those of the tables of [`BY_OBJECT`], in that order.
#[derive(Clone, Debug, Default)]
struct Tries {
    objects: Option<Arc<Trie>>,
    /// The objects by cell with the rows that name them, in a world whose root goes by cell ([`World::go_by_cell`]). Then
    /// there's no trie of the objects, and none of the tables whose rows go with them.
    cells: Option<cells::Cells>,
    tables: [Option<Arc<Trie>>; BY_OBJECT.len()],
}

/// The last tries built, with what they are of. A world's clones share the place, so a root on another thread, a tree
/// served to a joining player and the next root start from each other's. Any state may come next, an older one too: what
/// differs is found by comparing the two, not from marks.
///
/// There are two of them: one of worlds whose body rows were written for a root, with its digests, and one of worlds the running game wrote them in, with those of the
/// last root they had, or none ([`World::digests`]). The same state differs in the row of every body between the two, resting ones too. From a single one, each root and
/// then the running game's next question would hash everything there is. Which one a world begins from changes nothing but the work.
///
/// Tries made from the last ones are checked in a few places before they are used, going round ([`check`]), and so are the
/// body rows taken from an earlier state ([`World::check_body_rows`]). Once one was wrong nothing is kept here any more and
/// every trie is made anew from the rows: what went wrong once may again, and a wrong root takes its player out of step
/// with the others.
#[derive(Clone, Default)]
pub(crate) struct LastTree(Arc<std::sync::Mutex<Kept>>);

#[derive(Default)]
struct Kept {
    /// As the running game writes the rows, and as a root needs them.
    like: [One; 2],
    /// Since the last [`World::take_kept_check`].
    found: KeptCheck,
    /// A check found something wrong.
    off: bool,
}

/// What is kept for one kind of world. The checks of each go round by themselves: taking turns in one round, they might never look at some entries.
#[derive(Clone, Default)]
struct One {
    last: Option<Arc<KeptTrie>>,
    round: Round,
}

/// How many entries a check looks at of each kind.
const ROUND: usize = 16;

/// Where the checks go on, after which id: what should be there, and what is.
#[derive(Clone, Copy, Debug, Default)]
struct Round {
    objects: [Option<ObjectId>; 2],
    tables: [[Option<ObjectId>; 2]; BY_OBJECT.len()],
    bodies: [Option<ObjectId>; 2],
    cells: cells::At,
}

/// How many kept entries were compared with the rows they stand for, and how many of them were wrong: a fault, though the
/// root given out then was right already.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KeptCheck {
    pub compared: usize,
    pub wrong: usize,
}

impl KeptCheck {
    /// The next ids after `at`, which moves on, or to the start again after the last.
    fn go(
        &mut self,
        at: &mut Option<ObjectId>,
        next: impl FnOnce(Option<ObjectId>) -> Vec<ObjectId>,
        right: impl Fn(ObjectId) -> bool,
    ) {
        let ids = next(*at);
        *at = ids.last().copied().filter(|_| ids.len() == ROUND);
        self.compared += ids.len();
        self.wrong += ids.into_iter().filter(|&id| !right(id)).count();
    }
}

struct KeptTrie {
    store: SimStore,
    tables: KeptTables,
    tries: Tries,
}

impl std::fmt::Debug for LastTree {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LastTree").finish_non_exhaustive()
    }
}

impl LastTree {
    fn slot(&self) -> std::sync::MutexGuard<'_, Kept> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// What is kept for this kind of world. Where nothing is yet, the other kind's tries to begin from: whoever joins gets rows with digests, and their running game
    /// goes on from those.
    fn get(&self, digests: bool) -> One {
        let kept = self.slot();
        let (own, other) = (&kept.like[usize::from(digests)], &kept.like[usize::from(!digests)]);
        One { last: own.last.as_ref().or(other.last.as_ref()).cloned(), round: own.round }
    }

    fn keep(&self, digests: bool, to: KeptTrie) {
        let to = Some(Arc::new(to));
        // What isn't kept is freed with the lock given back.
        let _freed = {
            let mut kept = self.slot();
            if kept.off { to } else { std::mem::replace(&mut kept.like[usize::from(digests)].last, to) }
        };
    }

    fn forget(&self) {
        let _freed = self.slot().like.each_mut().map(|one| one.last.take());
    }

    /// A check went on (`round` notes where) and found this. Whether nothing is kept any more, on what this one found or one
    /// on another thread: then what was made from the last tries can't be trusted either.
    fn checked(&self, digests: bool, round: impl FnOnce(&mut Round), found: KeptCheck) -> bool {
        let (off, _freed) = {
            let mut kept = self.slot();
            round(&mut kept.like[usize::from(digests)].round);
            kept.found.compared += found.compared;
            kept.found.wrong += found.wrong;
            kept.off |= found.wrong > 0;
            let off = kept.off;
            (off, kept.like.each_mut().map(|one| one.last.take_if(|_| off)))
        };
        off
    }
}

/// The cells of a world that hold anything ([`World::cubes`]). Each question to the world itself first looks for what changed since
/// the last one, and checks a few entries of the kept trees.
#[derive(Clone)]
pub(crate) struct Filled(Option<cells::Cells>);

impl Filled {
    fn cubes(&self) -> Option<&Arc<pe_seams::Cubes<cells::Within>>> {
        self.0.as_ref()?.cells.as_ref()
    }

    /// As [`World::cells_that_hold`].
    pub(crate) fn that_hold(
        &self,
        meets: &dyn Fn(&pe_core::coords::CellKey) -> bool,
        holds: &dyn Fn(&pe_core::coords::CellKey) -> bool,
    ) -> Vec<(pe_core::coords::CellKey, Hash)> {
        let mut found = Vec::new();
        pe_seams::Cubes::each_in(self.cubes(), meets, holds, &mut found);
        let mut out: Vec<_> = found.into_iter().map(|(cell, w)| (cell, w.hash)).collect();
        out.sort_unstable();
        out
    }

    /// Of the cells that [`Self::that_hold`] would name, those with the mark of something that went from them.
    pub(crate) fn with_gone(
        &self,
        meets: &dyn Fn(&pe_core::coords::CellKey) -> bool,
        holds: &dyn Fn(&pe_core::coords::CellKey) -> bool,
    ) -> Vec<pe_core::coords::CellKey> {
        let mut found = Vec::new();
        pe_seams::Cubes::each_in(self.cubes(), meets, holds, &mut found);
        found.into_iter().filter(|(_, w)| w.has_gone()).map(|(cell, _)| cell).collect()
    }

    /// How many cells in `cube`, or itself, hold anything, counted up to `most`.
    pub(crate) fn count_in(&self, cube: &pe_core::coords::CellKey, most: usize) -> usize {
        pe_seams::Cubes::cells_in(self.cubes(), cube, most).len()
    }

    /// Whether nothing lies in `cell` on any smaller level.
    pub(crate) fn nothing_smaller(&self, cell: &pe_core::coords::CellKey) -> bool {
        pe_seams::Cubes::nothing_smaller(self.cubes(), cell)
    }

    /// As [`World::in_cells`].
    pub(crate) fn things_in(&self, cells: &[(pe_core::coords::CellKey, bool)]) -> BTreeSet<ObjectId> {
        self.0.iter().flat_map(|c| cells.iter().flat_map(|(cell, within)| c.things_of(cell, *within))).collect()
    }

    /// What lies in this very cell, and what went from it.
    pub(crate) fn named_in(&self, cell: &pe_core::coords::CellKey) -> BTreeSet<ObjectId> {
        let of = |c: &cells::Cells| c.things_of(cell, false).into_iter().chain(c.gone_of(cell, false)).collect();
        self.0.as_ref().map(of).unwrap_or_default()
    }

    /// What `cell` holds, hashed (6.2a); `None` if there is nothing in it.
    pub(crate) fn hash_of(&self, cell: &pe_core::coords::CellKey) -> Option<Hash> {
        self.0.as_ref()?.hash_of(cell)
    }

    /// Whether anything lies in this very cell, not only marks of what went.
    pub(crate) fn holds_things(&self, cell: &pe_core::coords::CellKey) -> bool {
        self.0.as_ref().is_some_and(|c| c.holds_things(cell))
    }

    /// As [`World::gone_in`].
    pub(crate) fn gone_in(&self, cells: &[(pe_core::coords::CellKey, bool)]) -> BTreeSet<ObjectId> {
        self.0.iter().flat_map(|c| cells.iter().flat_map(|(cell, within)| c.gone_of(cell, *within))).collect()
    }

    /// Whether this very cell has the mark of something that went from it.
    pub(crate) fn has_gone(&self, cell: &pe_core::coords::CellKey) -> bool {
        self.0.as_ref().is_some_and(|c| c.has_gone(cell))
    }
}

#[cfg(any(test, feature = "test-util"))]
thread_local! {
    static TAKEN: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// How often this thread has brought the tries of any world up to date. For tests.
#[cfg(any(test, feature = "test-util"))]
#[doc(hidden)]
pub fn taken() -> u64 {
    TAKEN.with(std::cell::Cell::get)
}

/// A world's canonical tries (6.2, 6.6), from the last ones built ([`LastTree`]): only objects and rows written since are
/// looked at.
fn tries_of(world: &World) -> Tries {
    #[cfg(any(test, feature = "test-util"))]
    TAKEN.with(|n| n.set(n.get() + 1));
    // In this order: if another thread's check switches it off in between, what is taken here isn't trusted.
    let One { last, mut round } = world.last_tree.get(world.digests);
    let off = !world.may_keep();
    // Nor from tries whose hashes say something else of a component than this world does.
    let described = |l: &KeptTrie| {
        let (had, has) = (l.store.registry(), world.store.registry());
        Arc::ptr_eq(had, has) || had.iter().all(|d| has.get(d.id()).is_none_or(|now| now == d))
    };
    let last = last.filter(|l| l.tries.cells.is_some() == world.by_cell && described(l));
    let tries = match last {
        None if off => tries_from_rows(world),
        None => tries_anew(world, |id| world.object_hash(id)),
        Some(last) => {
            let leaf = |id| (id, world.store.exists(id).then(|| world.object_hash(id)).flatten());
            let differ = if world.by_cell { Vec::new() } else { world.store.records_differ(&last.store) };
            let changes: Vec<_> = differ.into_iter().map(leaf).collect();
            let (now, before) = (world.object_tables(), last.tables.view());
            let table = |i: usize| {
                let t = BY_OBJECT[i];
                if world.table_with_objects(t) {
                    return None;
                }
                let changed = now.leaves_changed(before, t);
                let changes: Vec<_> = changed.into_iter().map(|id| (id, rows_leaf(t, &now.leaf_rows(t, id)))).collect();
                Trie::with(last.tries.tables[i].as_ref(), &changes)
            };
            let tries = Tries {
                objects: Trie::with(last.tries.objects.as_ref(), &changes),
                cells: world.by_cell.then(|| match &last.tries.cells {
                    Some(cells) => cells.next(&last.store, &last.tables, world),
                    None => cells::Cells::new(world, |id| world.object_hash(id)),
                }),
                tables: std::array::from_fn(table),
            };
            let found = check(world, &tries, &mut round);
            let noted = |r: &mut Round| (r.objects, r.tables, r.cells) = (round.objects, round.tables, round.cells);
            let off = world.last_tree.checked(world.digests, noted, found);
            if off { tries_from_rows(world) } else { tries }
        }
    };
    let kept = KeptTrie { store: world.store.clone(), tables: KeptTables::of(world), tries: tries.clone() };
    world.last_tree.keep(world.digests, kept);
    tries
}

/// The next few entries of each trie against what they stand for in `world`, from where `round` stands: each object's leaf
/// made anew from its rows, and the same of each table by object, with the nodes above them hashed again; and whether what
/// the tries have is there at all, or an entry left over would never be found. It costs the same whatever the world holds.
fn check(world: &World, tries: &Tries, round: &mut Round) -> KeptCheck {
    let mut found = KeptCheck::default();
    if let Some(cells) = &tries.cells {
        cells.check(world, &mut round.cells, &mut found);
    } else {
        let (store, trie) = (&world.store, tries.objects.as_ref());
        let [live, leaves] = &mut round.objects;
        let after = |at| store.rows_after(ComponentId::NODE, at).map(|(id, _)| id).take(ROUND).collect();
        found.go(live, after, |id| Trie::holds(trie, id, leaf_in(store, id)));
        found.go(leaves, |at| Trie::ids_after(trie, at, ROUND), |id| store.exists(id));
    }

    let rows = world.object_tables();
    for ((&t, trie), [named, leaves]) in BY_OBJECT.iter().zip(&tries.tables).zip(&mut round.tables) {
        if world.table_with_objects(t) {
            continue;
        }
        let (trie, leaf) = (trie.as_ref(), |id| rows_leaf(t, &rows.leaf_rows(t, id)));
        found.go(named, |at| rows.leaves_after(t, at, ROUND), |id| Trie::holds(trie, id, leaf(id)));
        found.go(leaves, |at| Trie::ids_after(trie, at, ROUND), |id| !rows.leaf_rows(t, id).is_empty());
    }
    found
}

/// [`tries_of`] with every node and leaf made anew from the rows.
fn tries_from_rows(world: &World) -> Tries {
    tries_anew(world, |id| leaf_in(&world.store, id))
}

/// [`tries_of`] with every node made anew, each object's leaf from `leaf`.
fn tries_anew(world: &World, leaf: impl Fn(ObjectId) -> Option<Hash>) -> Tries {
    let hash = |id| (id, leaf(id).expect("a live object has a record"));
    let table = |i: usize| {
        let t = BY_OBJECT[i];
        if world.table_with_objects(t) {
            return None;
        }
        table_trie(t, &world.table_entries(t)).expect("a world's own rows are in order, each under its key")
    };
    Tries {
        objects: if world.by_cell { None } else { Trie::new(world.store.objects().map(hash)) },
        cells: world.by_cell.then(|| cells::Cells::new(world, &leaf)),
        tables: std::array::from_fn(table),
    }
}

/// pe-world's S2 tree on one world state (6.2, 6.5): built from the rows and tables when made.
pub struct WorldTree<'a> {
    world: Cow<'a, World>,
    domain: DomainId,
    tries: Tries,
    tables: Vec<Hash>,
    config: Hash,
    root: Hash,
}

impl<'a> WorldTree<'a> {
    fn new(world: Cow<'a, World>, domain: DomainId) -> WorldTree<'a> {
        let tries = tries_of(&world);
        WorldTree::with_tries_rows(world, domain, tries, &[])
    }

    /// The tree with `tries` as its tries and `rows` put into its tables ([`World::root_hash_with_rows`]).
    fn with_tries_rows(world: Cow<'a, World>, domain: DomainId, mut tries: Tries, rows: &[TableRow]) -> WorldTree<'a> {
        for (&t, trie) in BY_OBJECT.iter().zip(&mut tries.tables) {
            let leaf = |r: &TableRow| leaf_object(t, &r.key).expect("a row under its table's key");
            let ids: BTreeSet<ObjectId> = rows.iter().filter(|r| r.table == t).map(leaf).collect();
            let with = |id: ObjectId| {
                let given: Vec<TableRow> = rows.iter().filter(|r| r.table == t && leaf(r) == id).cloned().collect();
                (id, rows_leaf(t, &with_rows(world.object_tables().leaf_rows(t, id), t, &given)))
            };
            *trie = Trie::with(trie.as_ref(), &ids.into_iter().map(with).collect::<Vec<_>>());
        }
        let mut late = (table::ALWAYS as u8..table::COUNT as u8).rev();
        let count = late.find(|&i| !world.table_is_empty(i)).map_or(table::ALWAYS as u8, |i| i + 1);
        let tables: Vec<Hash> = (0..count)
            .map(|i| {
                if world.table_with_objects(i) {
                    return Hash::ZERO;
                }
                if let Some(at) = BY_OBJECT.iter().position(|&t| t == i) {
                    return table_tree_hash(i, tries.tables[at].as_ref());
                }
                let more = rows.iter().any(|r| r.table == i);
                if let Some(hash) = (!more).then(|| world.dated_hash(i)).flatten() {
                    return hash;
                }
                let entries = world.table_entries(i);
                let entries = if more { with_rows(entries, i, rows) } else { entries };
                flat_hash("pe.table", i, &table_record(&entries))
            })
            .collect();
        let config = Hash::of("pe.config", &world.config_bytes());
        let mut t = WorldTree { world, domain, tries, tables, config, root: Hash::ZERO };
        t.root = t.world_node().hash().expect("one domain is in order");
        t
    }

    fn objects_root(&self) -> Hash {
        self.tries.cells.as_ref().map_or_else(|| Trie::root_hash(self.tries.objects.as_ref()), |c| c.root())
    }

    fn domain_node(&self) -> Node {
        Node::Domain { domain: self.domain, objects: self.objects_root(), physics: self.world.physics_global }
    }

    fn tables_node(&self) -> Node {
        Node::Tables(self.tables.clone())
    }

    fn world_node(&self) -> Node {
        Node::World {
            frame: self.world.frame(),
            config: self.config,
            tables: self.tables_node().hash().expect("tables hash"),
            domains: vec![(self.domain, self.domain_node().hash().expect("a domain hashes"))],
        }
    }

    fn objects_node(&self, prefix: &Nibbles) -> Node {
        match &self.tries.cells {
            // Its root says that the objects go by cell, and where to go on.
            Some(cells) if prefix.is_empty() => cells.node(&Placed::Root),
            Some(_) => Node::Empty,
            None => Trie::node_at(self.tries.objects.as_ref(), prefix),
        }
    }
}

impl Tree for WorldTree<'_> {
    fn root(&self) -> Hash {
        self.root
    }

    fn frame(&self) -> Frame {
        self.world.frame()
    }

    fn node(&self, path: &TreePath) -> Option<Node> {
        match path {
            TreePath::World => Some(self.world_node()),
            TreePath::Tables => Some(self.tables_node()),
            TreePath::Domain(d) => (*d == self.domain).then(|| self.domain_node()),
            TreePath::Objects { domain, prefix } => (*domain == self.domain).then(|| self.objects_node(prefix)),
            // pe-physics's: the world has only what they come to.
            TreePath::Physics(_) | TreePath::Statics { .. } | TreePath::Groups { .. } => None,
            TreePath::Placed { domain, at } => {
                self.tries.cells.as_ref().filter(|_| *domain == self.domain).map(|c| c.node(at))
            }
        }
    }

    fn export(&self, keys: &[LeafKey]) -> Vec<Record> {
        let mut out = Vec::new();
        let (world, tables, domain) =
            (Arc::new(self.world_node()), Arc::new(self.tables_node()), Arc::new(self.domain_node()));
        for &key in keys {
            match key {
                LeafKey::Object(id) => {
                    let Some(bytes) = self.world.object_record(id) else { continue };
                    let mut path = Vec::new();
                    let Some(trie) = &self.tries.objects else { continue };
                    if trie.covering(&Nibbles::of_id(id), &mut path).is_none() {
                        continue;
                    }
                    let mut proof = vec![world.clone(), domain.clone()];
                    proof.extend(path.iter().map(|t| Arc::new(t.node())));
                    out.push(Record { key, bytes: bytes.into(), proof });
                }
                LeafKey::Table(i) if (i as usize) < table::COUNT => {
                    let bytes = table_record(&self.world.table_entries(i));
                    out.push(Record { key, bytes: bytes.into(), proof: vec![world.clone(), tables.clone()] });
                }
                LeafKey::Config => {
                    out.push(Record { key, bytes: self.world.config_bytes().into(), proof: vec![world.clone()] });
                }
                LeafKey::Placed(_) | LeafKey::Rows { .. } => {
                    let Some(below) = self.tries.cells.as_ref().and_then(|c| c.proof(&key, &self.world)) else {
                        continue;
                    };
                    let bytes = match key {
                        LeafKey::Rows { table, id } => cells::rows_record(&self.world, table, id),
                        LeafKey::Placed(id) => cells::record(&self.world, id),
                        _ => None,
                    };
                    let Some(bytes) = bytes else { continue };
                    let above = [self.world_node(), self.domain_node()].map(Arc::new);
                    out.push(Record { key, bytes: bytes.into(), proof: above.into_iter().chain(below).collect() });
                }
                LeafKey::Table(_) | LeafKey::Physics(_) => {}
            }
        }
        out
    }

    fn object_hashes(&self, ids: &[ObjectId]) -> Vec<(ObjectId, Option<Hash>)> {
        ids.iter().map(|&id| (id, self.world.object_hash(id))).collect()
    }

    /// Every cached leaf against its rows (6.4), then the tries, whose nodes may be an earlier tree's, against ones made
    /// anew. A wrong one is no longer kept. The other tables and the config are computed fresh for each tree.
    fn verify(&self) -> Result<(), Mismatch> {
        self.world.verify_tree_cache(self.domain)?;
        let anew = tries_anew(&self.world, |id| self.world.object_hash(id));
        let differ = |cached: &Option<Arc<Trie>>, computed: &Option<Arc<Trie>>, path: TreePath| {
            let (cached, computed) = (Trie::root_hash(cached.as_ref()), Trie::root_hash(computed.as_ref()));
            if cached == computed {
                return Ok(());
            }
            self.world.last_tree.forget();
            Err(Mismatch { path: Box::new(path), cached, computed })
        };
        let prefix = Nibbles::new(Vec::new()).expect("no nibbles");
        let by_cell = |t: &Tries| t.cells.as_ref().map(|c| c.root());
        if let (Some(cached), Some(computed)) = (by_cell(&self.tries), by_cell(&anew))
            && cached != computed
        {
            self.world.last_tree.forget();
            let path = Box::new(TreePath::Placed { domain: self.domain, at: Placed::Root });
            return Err(Mismatch { path, cached, computed });
        }
        differ(&self.tries.objects, &anew.objects, TreePath::Objects { domain: self.domain, prefix })?;
        self.tries.tables.iter().zip(&anew.tables).try_for_each(|(a, b)| differ(a, b, TreePath::Tables))
    }

    /// The blobs these leaves need (3.4; S2 v1.8), as far as this machine has the bytes, in ascending order of hash:
    /// the inline-class blobs an object's rows reference, and every tombstone's kept rows when the tombstones table is
    /// among the keys; and the source archives the modules table names when it is among them (logic.md 4.1a), so a
    /// joiner can build the world's scripts.
    fn export_blobs(&self, keys: &[LeafKey]) -> Vec<bytes::Bytes> {
        let id = |k: &LeafKey| match k {
            LeafKey::Object(id) | LeafKey::Placed(id) | LeafKey::Rows { table: table::TOMBSTONES, id } => Some(*id),
            _ => None,
        };
        let ids: Vec<ObjectId> = keys.iter().filter_map(id).collect();
        let tombstones = keys.contains(&LeafKey::Table(table::TOMBSTONES));
        let mut refs: std::collections::BTreeSet<_> =
            crate::inline::state_refs(&self.world, &ids, tombstones).into_keys().collect();
        if keys.contains(&LeafKey::Table(table::MODULES)) {
            refs.extend(crate::inline::archive_refs(&self.world));
        }
        (refs.iter()).filter_map(|r| self.world.blobs().get(r)).map(|b| bytes::Bytes::copy_from_slice(&b)).collect()
    }
}

/// What differs between two states of a world (the single-pass merge's two-merge case, divergence.md 9.2;
/// @coordinator-opus): when a merge's base is below an earlier merge's landing A1, W2 gets a put-back of
/// exactly what changed between O2 just before A1 and `S_A1`. [`World::changed_since`] finds it by the hash tree.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StateDiff {
    /// The objects that differ, in id order, live in either state: a leaf only one state has or whose record differs
    /// (rows, versions, its parent and place), and every
    /// object an object-keyed table entry differs for (a claim, a cooldown, a tombstone, a hand or body pack or move,
    /// a field-mode row or a feed value).
    pub objects: Vec<ObjectId>,
    /// The records that differ, for the put-back (`put_back(from, &reads, &[])` makes `before` into `self`'s state
    /// for them): an object only one state has (`Exists`: brought back whole, or removed), else each row whose bytes
    /// or version differ and the `Node` row when its record or links differ; and every table row that differs, by its
    /// key (@coordinator-opus: tables count as rows): a registered component, a module row, a role, a
    /// claim, a cooldown, a tombstone (as `Exists`), a hand, body or move pack, a push window, a field mode, a feed
    /// value.
    pub reads: Vec<Read>,
    /// The world tables (6.6 indices) that differ and have no keyed record: only the lines table (the branch
    /// record), which a put-back never copies [I]; the caller decides.
    pub tables: Vec<u8>,
    /// The config differs (6.6).
    pub config: bool,
    /// The domain's `physics_global` record differs (replica.md 3.4).
    pub physics_global: bool,
}

impl StateDiff {
    /// Nothing differs but, perhaps, the frame.
    pub fn is_empty(&self) -> bool {
        self.objects.is_empty()
            && self.reads.is_empty()
            && self.tables.is_empty()
            && !self.config
            && !self.physics_global
    }
}

impl World {
    /// What differs between `before` and `self` (the frame is not compared): the objects whose records do, and the tables' rows.
    /// It goes by what was written between the two, not by a tree, so it is the same whichever way the root goes
    /// ([`Self::go_by_cell`]) and costs what differs. The tables other than [`BY_OBJECT`] are compared by entry.
    pub fn changed_since(&self, before: &World) -> StateDiff {
        let differ = self.store.records_differ(&before.store).into_iter();
        let mut objects: BTreeSet<ObjectId> =
            differ.filter(|&x| self.object_record(x) != before.object_record(x)).collect();
        let mut reads = BTreeSet::new();
        for &x in &objects {
            let (was, is) = (before.store.exists(x), self.store.exists(x));
            if was != is {
                reads.insert(Read::Exists(x));
                continue;
            }
            if !is {
                continue;
            }
            if bytemuck::bytes_of(&before.store.node(x)) != bytemuck::bytes_of(&self.store.node(x)) {
                reads.insert(Read::Row(x, ComponentId::NODE));
            }
            let comps: BTreeSet<ComponentId> =
                before.store.object_rows(x).into_iter().chain(self.store.object_rows(x)).map(|(c, ..)| c).collect();
            for c in comps {
                let row = |w: &World| w.store.get_raw(c, x).map(|b| (b.to_vec(), w.store.row_version(c, x)));
                if row(before) != row(self) {
                    reads.insert(Read::Row(x, c));
                }
            }
        }
        let mut tables = Vec::new();
        for i in 0..table::COUNT as u8 {
            let (a, b) = if BY_OBJECT.contains(&i) {
                let ids = self.object_tables().leaves_changed(before.object_tables(), i);
                let of = |w: &World| {
                    let mut e: Entries = ids.iter().flat_map(|&id| w.rows_naming(i, id)).collect();
                    e.sort_unstable();
                    e
                };
                (of(before), of(self))
            } else {
                (before.table_entries(i), self.table_entries(i))
            };
            if a == b {
                continue;
            }
            let mut whole = false;
            for key in changed_keys(&a, &b) {
                if let Some(o) = row_object(i, key) {
                    objects.insert(o);
                }
                match table_read(i, key) {
                    Some(r) => {
                        reads.insert(r);
                    }
                    None => whole = true,
                }
            }
            if whole {
                tables.push(i);
            }
        }
        StateDiff {
            objects: objects.into_iter().collect(),
            reads: reads.into_iter().collect(),
            tables,
            config: before.config_bytes() != self.config_bytes(),
            physics_global: before.physics_global != self.physics_global,
        }
    }
}

/// The keys whose entries differ between two tables in key order: in one only, or with another value.
fn changed_keys<'e>(a: &'e Entries, b: &'e Entries) -> Vec<&'e [u8]> {
    let (mut i, mut j, mut out) = (0, 0, Vec::new());
    while i < a.len() || j < b.len() {
        match (a.get(i), b.get(j)) {
            (Some(x), Some(y)) if x.0 == y.0 => {
                if x.1 != y.1 {
                    out.push(x.0.as_slice());
                }
                i += 1;
                j += 1;
            }
            (Some(x), Some(y)) if x.0 < y.0 => {
                out.push(x.0.as_slice());
                i += 1;
            }
            (Some(_) | None, Some(y)) => {
                out.push(y.0.as_slice());
                j += 1;
            }
            (Some(x), None) => {
                out.push(x.0.as_slice());
                i += 1;
            }
            (None, None) => unreachable!("the loop runs while either has an entry"),
        }
    }
    out
}

/// The keyed record an entry of table `index` is, from its 6.6 key bytes; `None` for the lines table (or a key that
/// doesn't decode, which a world's own table never has).
fn table_read(index: u8, key: &[u8]) -> Option<Read> {
    let id = |b: &[u8]| -> Option<ObjectId> { Some(ObjectId::from_u128(u128::from_be_bytes(b.try_into().ok()?))) };
    let comp = |b: &[u8]| -> Option<ComponentId> { Some(ComponentId(u128::from_be_bytes(b.try_into().ok()?))) };
    let k32 = |b: &[u8]| -> Option<[u8; 32]> { b.try_into().ok() };
    let member = |b: &[u8]| k32(b).map(pe_core::MemberKey);
    Some(match index {
        table::REGISTRY => Read::Registry(comp(key)?),
        table::MODULES => Read::Module(k32(key)?),
        table::GOVERNANCE => Read::Member(member(key)?),
        table::ROLES if key == pe_seams::RULES_KEY => Read::Roles,
        table::ROLES => Read::Member(member(key)?),
        table::PUSH_WINDOWS => Read::Push(member(key)?),
        table::CLAIMS => Read::Claim(id(key)?),
        table::TOMBSTONES | table::HAPPENED | table::STOPS => Read::Exists(id(key)?),
        table::SOUGHT if key.len() == 32 => Read::Exists(id(&key[..16])?),
        table::COOLDOWNS if key.len() == 48 => Read::Cooldown(member(&key[..32])?, id(&key[32..])?),
        table::HAND_PACKS => match key.len() {
            16 => Read::Pack(id(key)?, 0),
            17 => Read::Pack(id(&key[..16])?, key[16]),
            _ => return None,
        },
        table::FIELD_MODES if key.len() == 35 => Read::Mode(crate::per_player::ModeKey {
            component: comp(&key[..16])?,
            field: u16::from_be_bytes([key[16], key[17]]),
            object: match key[18] {
                1 => Some(id(&key[19..35])?),
                _ => None,
            },
        }),
        table::FEED if key.len() == 66 => Read::Feed(crate::per_player::FeedKey {
            object: id(&key[..16])?,
            component: comp(&key[16..32])?,
            field: u16::from_be_bytes([key[32], key[33]]),
            member: member(&key[34..66])?,
        }),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 6.6 freezes the field-kind numbers; pe-sim's declaration order is the same today. A reordered or extended
    /// `FieldKind` fails here, not silently in a root.
    #[test]
    fn kind_numbers_are_frozen() {
        use FieldKind::*;
        let all = [
            U8, U16, U32, U64, I8, I16, I32, I64, F32, F64, Bool, ObjectRef, BlobRef, SimBlobRef, Pos, MemberKey,
            EntryRef, Hash,
        ];
        for (i, k) in all.into_iter().enumerate() {
            assert_eq!(kind_code(k), i as u8, "{k:?}");
            assert_eq!(k as u8, i as u8, "pe-sim's FieldKind order moved: {k:?}");
        }
    }
}

#[cfg(test)]
mod table_row_tests {
    //! L4 (b): table sides, a leaf-side object's rows, rows changed between two states, rows copied from another state
    //! and the root with rows given.
    use super::*;
    use crate::input::{HandPose, Pack};
    use crate::per_player::{FeedKey, FeedValue, Mode, ModeKey, ModeRow, Selector};
    use crate::player::{BodyHandPose, MoveSample, Pending};
    use crate::{BlobStore, Claim};
    use pe_core::{EntryRef, Frame, MemberKey};

    const D: DomainId = DomainId(7);
    const M: MemberKey = MemberKey([3; 32]);

    /// A ball pit, and three of its balls.
    fn pit() -> (World, [ObjectId; 3]) {
        let w = crate::preset::ball_pit(5, BlobStore::default(), Pos::ORIGIN);
        let balls = ["Ball 0", "Ball 1", "Ball 2"].map(|n| crate::preset::find(&w, n).unwrap());
        (w, balls)
    }

    /// A row in every object-keyed table naming `o` (a ground on `on`), and a whole component's mode, which names none.
    pub(super) fn rows_for(w: &mut World, o: ObjectId, on: ObjectId, n: u64) {
        let claim = Claim { hand: ObjectId::NONE, member: M, since: Frame(n), until: Frame(n + 30) };
        w.set_claim(o, claim).unwrap();
        let t = Arc::make_mut(&mut w.inputs);
        t.cooldowns.insert((M, o), Frame(n + 40));
        let pose = HandPose { pos: Pos::ORIGIN, rot: [0.0, 0.0, 0.0, 1.0], grip: 0.5, engaged: true, fingers: None };
        t.packs.insert(o, Pack { stamp: Frame(n), poses: vec![pose], hold: 2 });
        t.grounds.insert(o, (on, Frame(n + 9)));
        let hand = BodyHandPose {
            offset: pe_core::Offset([0.1, 0.0, 0.0]),
            rot: [0.0, 0.0, 0.0, 1.0],
            grip: 0.5,
            engaged: true,
            fingers: None,
        };
        t.body_packs.insert(o, Pending { stamp: Frame(n), items: vec![hand], hold: 1 });
        let sample = MoveSample { head_rot: [0.0, 0.0, 0.0, 1.0], tracked: true, ..MoveSample::default() };
        t.moves.insert(o, Pending { stamp: Frame(n), items: vec![sample], hold: 1 });
        let stone = crate::apply::tombstone_of(&w.store, o, EntryRef(Hash([n as u8; 32])), Frame(n), Frame(n + 99));
        Arc::make_mut(&mut w.tombstones).insert(o, stone);
        w.happened.insert(o, crate::happened::Trace(pe_seams::Short([n as u8; 16])));
        w.stops.insert(o, crate::still::Since(n));
        w.sought.insert(o, Arc::new(BTreeMap::from([(on, Frame(n))])));
        let pp = Arc::make_mut(&mut w.per_player);
        let c = crate::components::ids::STANDARD;
        pp.modes.insert(
            ModeKey { component: c, field: 0, object: Some(o) },
            ModeRow { mode: Mode::Decoupled, selector: Selector::Latest },
        );
        pp.modes.insert(
            ModeKey { component: c, field: 1, object: None },
            ModeRow { mode: Mode::Decoupled, selector: Selector::Any },
        );
        pp.feed.insert(
            FeedKey { object: o, component: c, field: 0, member: M },
            FeedValue { value: vec![n as u8; 16], frame: Frame(n), index: 1 },
        );
    }

    fn ids(v: &[ObjectId]) -> BTreeSet<ObjectId> {
        v.iter().copied().collect()
    }

    /// `rows` naming `of` only.
    fn naming(rows: Vec<TableRow>, of: ObjectId) -> Vec<TableRow> {
        rows.into_iter().filter(|r| row_object(r.table, &r.key) == Some(of)).collect()
    }

    /// A take with no base lists every row; then each take lists what changed since the last one, names that take, and
    /// leaves the root alone. A row written and written back between two takes isn't listed; a removed row is `None`.
    #[test]
    fn cut_rows_list_every_row_first_then_what_changed_since_the_last_take() {
        let (mut w, [a, b, c]) = pit();
        rows_for(&mut w, a, b, 1);
        let root = w.root_hash(D);
        let first = w.take_cut_rows(Frame(8));
        assert_eq!(first.base, RowsBase::Full, "no base: every row");
        assert_eq!(first.rows, w.object_rows());
        assert_eq!(first.rows, w.table_rows_of(&ids(&[a])), "a's rows are the pit's only object-keyed rows");
        assert_eq!(w.root_hash(D), root, "the base is no state");
        let second = w.take_cut_rows(Frame(16));
        assert_eq!((second.base, second.rows), (RowsBase::Since { frame: Frame(8), take: first.take }, vec![]));
        assert_ne!(second.take, first.take);
        // Written and written back: the table is a new copy, its rows are the last take's.
        Arc::make_mut(&mut w.inputs).cooldowns.insert((M, c), Frame(99));
        Arc::make_mut(&mut w.inputs).cooldowns.remove(&(M, c));
        let third = w.take_cut_rows(Frame(24));
        assert_eq!((third.base, third.rows), (RowsBase::Since { frame: Frame(16), take: second.take }, vec![]));
        // c's rows added, a's claim removed.
        let before = w.clone();
        rows_for(&mut w, c, b, 2);
        Arc::make_mut(&mut w.claims).remove(&a);
        let mut want = w.table_rows_of(&ids(&[c]));
        let claim = before.table_rows_of(&ids(&[a])).into_iter().find(|r| r.table == table::CLAIMS).unwrap();
        want.push(TableRow { value: None, ..claim });
        want.sort();
        let fourth = w.take_cut_rows(Frame(32));
        assert_eq!(fourth.base, RowsBase::Since { frame: Frame(24), take: third.take });
        assert_eq!(fourth.rows, want);
        assert_eq!(w.object_rows_changed_since(&before), want, "the same rows as the diff between the two states");
        let base = w.cut_base_rows().unwrap();
        assert_eq!((base.frame, base.take, base.rows), (Frame(32), fourth.take, w.object_rows()));
    }

    /// A save carries its history's base: after a rollback to it, the next take is a delta from the save's last take,
    /// with none of the abandoned history's rows. A save made at a cut frame before that cut's take names the take
    /// before, and its rows really are the delta from that one; the take there again gets an id of its own.
    #[test]
    fn a_rollback_takes_its_own_history_s_delta_and_names_its_base() {
        let (mut w, [a, b, c]) = pit();
        let t0 = w.take_cut_rows(Frame(0));
        assert_eq!((t0.base, t0.rows.len()), (RowsBase::Full, 0));
        rows_for(&mut w, a, b, 1);
        let before_take = w.clone();
        let at8 = w.take_cut_rows(Frame(8));
        assert_eq!(at8.base, RowsBase::Since { frame: Frame(0), take: t0.take });
        assert_eq!(at8.rows, w.table_rows_of(&ids(&[a])));
        let saved = w.clone();
        rows_for(&mut w, b, a, 2);
        assert_eq!(naming(w.take_cut_rows(Frame(16)).rows, a), vec![], "the abandoned history writes b only");
        // Roll back to the save at 8 (made after 8's take) and take another history.
        let mut w = saved.clone();
        rows_for(&mut w, c, a, 3);
        let other = w.take_cut_rows(Frame(16));
        assert_eq!(other.base, RowsBase::Since { frame: Frame(8), take: at8.take });
        assert_eq!(other.rows, w.table_rows_of(&ids(&[c])), "none of b's rows");
        // Roll back to a save at 8 made before 8's take: the take there names 0's and lists a's rows again.
        let mut w = before_take.clone();
        let again = w.take_cut_rows(Frame(8));
        assert_eq!((again.base, again.rows), (at8.base, at8.rows));
        assert_ne!(again.take, at8.take, "another take at the same frame");
    }

    /// An imported world has no base, even when the world it was imported into had one: its first take lists every row.
    #[test]
    fn an_imported_world_lists_every_row_at_its_first_take() {
        let (mut w, [a, b, _]) = pit();
        rows_for(&mut w, a, b, 1);
        let _ = w.take_cut_rows(Frame(8));
        let t = w.tree(D);
        let keys = pe_seams::all_keys(&t).expect("whole");
        let imp = pe_seams::CutImport {
            cut: pe_seams::Cut {
                at: pe_seams::CutRef { line: w.line(), height: 0, frame: w.frame() },
                heads: Vec::new(),
            },
            target_root: t.root(),
            records: t.export(&keys),
            absent: Vec::new(),
            physics: Some(pe_seams::PhysicsImage {
                domain: D,
                frame: w.frame(),
                global: w.physics_global(),
                bytes: bytes::Bytes::new(),
            }),
            blobs: t.export_blobs(&keys),
        };
        let mut got = w.import(D, &imp).expect("the import");
        assert_eq!(got.root_hash(D), w.root_hash(D));
        assert_eq!(got.cut_base_rows(), None, "no base after an import");
        let first = got.take_cut_rows(Frame(8));
        assert_eq!((first.base, first.rows), (RowsBase::Full, w.object_rows()));
    }

    /// The seed (ruling E): a row changed after one take and back before the next, with K between them. The world at K
    /// holds the changed value live, but its base holds the value at the take below K, which is what the next take
    /// diffs against: that take lists nothing, so seeding from K's live tables would leave the changed value in place.
    #[test]
    fn the_seed_at_k_is_the_base_s_row_not_k_s_live_row() {
        let (mut w, [a, b, _]) = pit();
        rows_for(&mut w, a, b, 1);
        let t8 = w.take_cut_rows(Frame(8)).take;
        let at_take = w.table_rows_of(&ids(&[a]));
        Arc::make_mut(&mut w.inputs).cooldowns.insert((M, a), Frame(77));
        let k = w.clone();
        assert_ne!(k.table_rows_of(&ids(&[a])), at_take, "K's live row is the changed one");
        let seed = k.cut_base_rows().unwrap();
        assert_eq!((seed.frame, seed.take, naming(seed.rows, a)), (Frame(8), t8, at_take.clone()), "K's base");
        Arc::make_mut(&mut w.inputs).cooldowns.insert((M, a), Frame(41));
        assert_eq!(w.table_rows_of(&ids(&[a])), at_take, "written back");
        let t16 = w.take_cut_rows(Frame(16));
        assert_eq!((t16.base, t16.rows), (RowsBase::Since { frame: Frame(8), take: t8 }, vec![]));
        assert_eq!(naming(w.cut_base_rows().unwrap().rows, a), at_take);
    }

    /// A tombstone's rows encode through the registry, so a take re-reads the tombstones when the registry changed,
    /// though the tombstones table didn't: a component registered between two takes gives a row of it held in a
    /// tombstone its canonical bytes, and the take lists that tombstone (fable's Low on de77bfb00).
    #[test]
    fn a_registry_change_relists_the_tombstones_it_re_encodes() {
        let (mut w, [a, b, _]) = pit();
        rows_for(&mut w, a, b, 1);
        let spot = ComponentId(0x5907_7E57);
        let at = Pos::ORIGIN.checked_add(pe_core::Offset([1.0, 2.0, 3.0])).unwrap().to_row();
        let row = (spot, bytemuck::bytes_of(&at).to_vec(), RowVersion::default());
        Arc::make_mut(&mut w.tombstones).change(&a, |t| t.rows.push(row)).unwrap();
        let _ = w.take_cut_rows(Frame(8));
        let stone = |w: &World| w.table_rows_of(&ids(&[a])).into_iter().find(|r| r.table == table::TOMBSTONES);
        let before = (stone(&w).unwrap(), w.tombstones.clone());
        let desc = ComponentDesc::new(spot, "Spot", vec![pe_sim::FieldDesc::new("at", FieldKind::Pos, 0, 1)]);
        w.store.register(desc.unwrap()).unwrap();
        assert!(Arc::ptr_eq(&before.1, &w.tombstones), "the tombstones table is untouched");
        let now = stone(&w).unwrap();
        assert_ne!(now, before.0, "the registry gives the held row its canonical bytes");
        let t = w.take_cut_rows(Frame(16));
        assert_eq!(t.rows, vec![now]);
    }

    /// The hash of a component's description is kept with it. A world that gets another registry, with another description of the
    /// same component, has the records and the root of one that never had the first; so has one that goes back to the first, and a copy
    /// with the first is left as it was. Red where a description keeps the hash of the one it was made from, where objects keep theirs
    /// as the registry changes, and where the next tree is made from the last one all the same.
    #[test]
    fn another_description_has_another_hash() {
        let (comp, x) = (ComponentId(0x5907_7E57), ObjectId::from_u128(0xD35C));
        let plain =
            || ComponentDesc::new(comp, "Spot", vec![pe_sim::FieldDesc::new("n", FieldKind::U32, 0, 1)]).unwrap();
        let named =
            || ComponentDesc::new(comp, "Spot", vec![pe_sim::FieldDesc::new("m", FieldKind::U32, 0, 1)]).unwrap();
        let row = 7u32.to_le_bytes();
        // As one that nobody asked yet.
        let world = |d: ComponentDesc| {
            let (mut w, _) = pit();
            w.store.register(d).unwrap();
            w.store.create(x).unwrap();
            w.store.insert_raw(comp, x, &row).unwrap();
            w
        };
        let says = |w: &World| (w.object_record(x).unwrap(), w.object_hash(x), w.root_hash(D));
        let mut w = world(plain());
        let first = says(&w);
        assert_eq!(first, says(&world(plain())));
        let had = w.clone();
        let asked = w.store.registry().get(comp).unwrap().clone();
        for d in [asked.with_default(&row).unwrap(), named(), named().with_default(&row).unwrap()] {
            let anew = world(
                ComponentDesc::new(comp, d.name(), d.fields().to_vec()).unwrap().with_default(&d.new_row()).unwrap(),
            );
            let others = anew.store.registry().iter().filter(|e| e.id() != comp).cloned();
            let other = crate::import::registry_of(others.chain([d])).unwrap();
            w.refresh_tree_cache();
            w.store.set_registry(Arc::new(other)).unwrap();
            assert_eq!(says(&w), says(&anew));
            // In a world this small the check that goes round mends a wrong entry before it shows in the root.
            assert_eq!(w.take_kept_check().wrong, 0, "a kept entry was wrong");
            assert_ne!(says(&w).0, first.0);
            assert_eq!(says(&had), first, "a copy with the first one");
        }
        w.refresh_tree_cache();
        w.store.set_registry(had.store.registry().clone()).unwrap();
        assert_eq!(says(&w), first, "back to the first one");
    }

    /// Every table declares a side, and an object-keyed table's real keys name the object the read sets say.
    #[test]
    fn every_object_keyed_row_names_its_object() {
        let (mut w, [a, b, _]) = pit();
        rows_for(&mut w, a, b, 1);
        let mut seen = BTreeSet::new();
        for t in 0..table::COUNT as u8 {
            for (k, _) in w.table_entries(t) {
                let named = row_object(t, &k);
                let read = table_read(t, &k).and_then(|r| r.object());
                assert_eq!(named, read, "table {t}: the side and the read set agree");
                if let Some(o) = named {
                    assert_eq!(o, a);
                    seen.insert(t);
                }
            }
        }
        let object_keyed: BTreeSet<u8> =
            (0..table::COUNT as u8).filter(|&t| matches!(TABLE_SIDES[t as usize], TableSide::Object(_))).collect();
        assert_eq!(seen, object_keyed, "every object-keyed table has a row naming the object");
        assert_eq!(
            object_keyed,
            [
                table::CLAIMS,
                table::COOLDOWNS,
                table::TOMBSTONES,
                table::HAND_PACKS,
                table::FIELD_MODES,
                table::FEED,
                table::HAPPENED,
                table::SOUGHT,
                table::STOPS
            ]
            .into_iter()
            .collect()
        );
        // The whole component's mode names nothing.
        let whole = w
            .table_entries(table::FIELD_MODES)
            .into_iter()
            .filter(|(k, _)| row_object(table::FIELD_MODES, k).is_none());
        assert_eq!(whole.count(), 1);
    }

    /// No rows given, or rows equal to the world's own, give the root bit for bit; another state's rows give its.
    #[test]
    fn the_root_with_rows_is_the_root_until_a_row_differs() {
        let (mut w, [a, b, c]) = pit();
        w.go_by_cell(false);
        rows_for(&mut w, a, b, 1);
        rows_for(&mut w, c, b, 2);
        let r = w.root_hash(D);
        assert_eq!(w.root_hash_with(D, &[]), r);
        assert_eq!(w.root_hash_with_rows(D, &[], &[]), r);
        let own = w.table_rows_of(&[a, c].into_iter().collect());
        assert_eq!(
            own.len(),
            2 * 12,
            "a row in each of eight object-keyed tables and four in the hand packs (a hand pack, a body-hand pack, a move, a ground), each object"
        );
        assert_eq!(w.root_hash_with_rows(D, &[], &own), r, "its own rows: the same root");

        // Another state: a's rows rewritten, c's gone. Its rows given to the first state give its root.
        let mut x = w.clone();
        Arc::make_mut(&mut x.claims).remove(&c);
        Arc::make_mut(&mut x.inputs).grounds.remove(&c);
        rows_for(&mut x, a, c, 7);
        let mode = ModeKey { component: crate::components::ids::RENDERER, field: 0, object: Some(a) };
        let row = ModeRow { mode: Mode::Decoupled, selector: Selector::Any };
        Arc::make_mut(&mut x.per_player).modes.insert(mode, row);
        let changed = x.object_rows_changed_since(&w);
        assert!(BY_OBJECT.iter().all(|t| changed.iter().any(|r| r.table == *t)), "each table with a tree of its own");
        assert!(changed.iter().all(|r| row_object(r.table, &r.key).is_some()), "only object-keyed rows");
        assert!(changed.iter().any(|r| r.value.is_none()), "the removed rows, as None");
        assert_ne!(x.root_hash(D), r);
        assert_eq!(w.root_hash_with_rows(D, &[], &changed), x.root_hash(D), "the changed rows give the other root");
        assert_ne!(w.root_hash_with_rows(D, &[], &changed[1..]), x.root_hash(D), "one row short: not its root");
        assert!(w.object_rows_changed_since(&w.clone()).is_empty(), "a state shares its tables with its clone");
        assert!(x.object_rows_changed_since(&x).is_empty());
    }

    /// The kept table tries are the ones made anew: after a value, a deleted object and a mode were written, changed and taken
    /// out, a whole component's mode too, for a clone from before (a rollback), and once a component of a deleted object was
    /// described. Red with the whole component's modes or the registry left out of the comparison.
    #[test]
    fn the_kept_tables_are_the_ones_made_anew() {
        let same = |w: &World, what: &str| {
            assert_eq!(w.root_hash(D), w.root_hash_anew(D), "{what}");
            w.tree(D).verify().expect(what);
            // In a world this small the check going round finds and mends any wrong entry before it shows in a root.
            assert_eq!(w.take_kept_check().wrong, 0, "{what}: a kept entry was wrong");
            w.root_hash(D)
        };
        let (mut w, [a, b, c]) = pit();
        let bare = same(&w, "no rows");
        rows_for(&mut w, a, b, 1);
        let one = same(&w, "a's rows, and a whole component's mode");
        let before = w.clone();
        rows_for(&mut w, c, b, 2);
        rows_for(&mut w, a, b, 3);
        assert_ne!(same(&w, "c's too, and a's changed"), one);

        let component = crate::components::ids::STANDARD;
        let wide = ModeKey { component, field: 1, object: None };
        let row = |selector| ModeRow { mode: Mode::Decoupled, selector };
        let mut roots = BTreeSet::from([same(&w, "as it was")]);
        Arc::make_mut(&mut w.per_player).modes.insert(wide, row(Selector::Latest));
        assert!(roots.insert(same(&w, "the component's mode changed")));
        Arc::make_mut(&mut w.per_player).modes.remove(&wide);
        assert!(roots.insert(same(&w, "and gone")));

        let spot = ComponentId(0x5907_7E57);
        let at = Pos::ORIGIN.checked_add(pe_core::Offset([1.0, 2.0, 3.0])).unwrap().to_row();
        let held = (spot, bytemuck::bytes_of(&at).to_vec(), RowVersion::default());
        Arc::make_mut(&mut w.tombstones).change(&a, |t| t.rows.push(held)).unwrap();
        same(&w, "a deleted object with a row nobody described");
        let entry = |w: &World| w.object_tables().leaf_rows(table::TOMBSTONES, a);
        let undescribed = entry(&w);
        let desc = ComponentDesc::new(spot, "Spot", vec![pe_sim::FieldDesc::new("at", FieldKind::Pos, 0, 1)]);
        w.store.register(desc.unwrap()).unwrap();
        assert_ne!(entry(&w), undescribed, "it now has the bytes its description says");
        same(&w, "and described");

        assert_eq!(same(&before, "a rollback"), one);
        for id in [a, c] {
            Arc::make_mut(&mut w.tombstones).remove(&id);
            Arc::make_mut(&mut w.per_player).drop_object(id);
        }
        same(&w, "all of it gone");
        let tables = |w: &World| w.tree(D).tables;
        let (now, none) = (tables(&w), tables(&pit().0));
        assert!(BY_OBJECT.iter().all(|&t| now[usize::from(t)] == none[usize::from(t)]), "as if never there");
        assert_ne!(bare, one);
    }

    /// A kept entry is spoiled by hand, an object's or a table's: wrong, missing or left over. The check finds it within one
    /// round, the root given out then is right already, no tree is kept after it, and it's counted once. Red with an entry's
    /// kind left out of the check.
    #[test]
    fn a_wrong_kept_entry_is_found_and_no_tree_is_kept_after_it() {
        let nobody = ObjectId::from_u128(77 << 64);
        let wrong = Some(Hash([9; 32]));
        // Which trie (`None`: the objects'), whether the entry is one that is there, and what it becomes.
        let kinds = [None, Some(0), Some(1), Some(2)];
        for (at, there, to) in kinds.into_iter().flat_map(|k| [(k, true, wrong), (k, true, None), (k, false, wrong)]) {
            let (mut w, [a, b, c]) = pit();
            w.go_by_cell(false);
            rows_for(&mut w, a, b, 1);
            rows_for(&mut w, c, b, 2);
            // More of each than one check looks at, so that finding it may take a full round.
            for n in 0..40_u128 {
                let id = ObjectId::from_u128((n + 1) << 100 | 5);
                w.store.create(id).unwrap();
                rows_for(&mut w, id, b, 3);
            }
            let right = w.root_hash_anew(D);
            for _ in 0..40 {
                assert_eq!(w.root_hash(D), right);
            }
            let clean = w.take_kept_check();
            assert!(clean.compared > 4 * 40 && clean.wrong == 0, "{clean:?}");
            assert_eq!(w.take_kept_check(), KeptCheck::default(), "each counted once");

            let last = w.last_tree.get(false).last.expect("kept");
            let mut tries = last.tries.clone();
            let trie = at.map_or(&mut tries.objects, |i: usize| &mut tries.tables[i]);
            *trie = Trie::with(trie.as_ref(), &[(if there { c } else { nobody }, to)]);
            w.last_tree.keep(false, KeptTrie { store: last.store.clone(), tables: KeptTables::of(&w), tries });
            let found = (0..100).find(|_| {
                let root = w.root_hash(D);
                let found = w.take_kept_check().wrong > 0;
                assert_eq!(root == right, found, "wrong until it's found, and right with it");
                found
            });
            assert!(found.is_some(), "{at:?}, {there}, {to:?}: not found");
            assert!(w.last_tree.get(false).last.is_none() && !w.may_keep(), "no longer kept");
            assert_eq!(
                (w.clone().root_hash(D), w.last_tree.get(false).last.is_none()),
                (right, true),
                "nor after the next"
            );
            assert_eq!(w.take_kept_check(), KeptCheck::default(), "nothing kept, nothing to check");
        }
    }

    /// Body rows taken from an earlier state's are compared with the bodies: a wrong one, one missing and one of no body are
    /// each found within one round, and from then on the rows are to be written whole. Red with either half of the check left
    /// out.
    #[test]
    fn a_wrong_kept_body_row_is_found() {
        let id = |n: u32| ObjectId::from_u128(u128::from(n + 1) << 100 | 5);
        let row = |n: u32| BodyState { sleep_time: n as f32, ..BodyState::default() };
        // Bodies 0 to 39, objects 0 to 49.
        let held = |i: ObjectId| (0..40).find(|&n| id(n) == i).map(row);
        let after = |at: Option<ObjectId>, most: usize| -> Vec<ObjectId> {
            (0..40).map(id).filter(|&i| at.is_none_or(|a| i > a)).take(most).collect()
        };
        let mut w = World::new(0, BlobStore::default());
        (0..50).for_each(|n| w.store.create(id(n)).unwrap());
        w.write_physics(&(0..40).map(|n| (id(n), row(n))).collect::<Vec<_>>(), Hash([1; 32]));
        for _ in 0..5 {
            let mut next = w.clone();
            assert!(next.write_physics_since(&w, &[], Hash([1; 32]), &after, &held));
        }
        let clean = w.take_kept_check();
        assert!(clean.compared >= 2 * 40 && clean.wrong == 0, "{clean:?}");
        for (n, to) in [(33, Some(row(1))), (33, None), (45, Some(row(1)))] {
            let mut last = w.clone();
            last.last_tree = LastTree::default();
            match to {
                Some(row) => last.store.insert(id(n), row).unwrap(),
                None => drop(last.store.remove_raw(BodyState::ID, id(n))),
            }
            let mut next = last.clone();
            let mut write = || next.write_physics_since(&last, &[], Hash([1; 32]), &after, &held);
            assert!((0..4).any(|_| !write()), "body {n}, {to:?}: not found");
            assert_eq!(last.take_kept_check().wrong, 1);
            assert!(!write(), "from then on they are written whole");
        }
    }

    /// (Isolation Invariance) One object's new value hashes its own rows and the nodes above it, however many objects have
    /// values. Red with a table's trie built anew, or its rows gone over.
    #[test]
    fn a_changed_row_hashes_its_object_and_the_nodes_above_it_alone() {
        let hashed = |n: u64| {
            let id = |i: u64| {
                ObjectId::from_u128(u128::from_le_bytes(Hash::of("t", &i.to_le_bytes()).0[..16].try_into().unwrap()))
            };
            let value = |i: u64, v: u8| {
                let key = FeedKey { object: id(i), component: crate::components::ids::RENDERER, field: 0, member: M };
                (key, FeedValue { value: vec![v; 4], frame: Frame(1), index: 1 })
            };
            let mut w = World::new(0, BlobStore::default());
            for i in 0..n {
                w.store.create(id(i)).unwrap();
                let (k, v) = value(i, 1);
                Arc::make_mut(&mut w.per_player).feed.insert(k, v);
            }
            let was = w.root_hash(D);
            let counts = || (pe_seams::trie::nodes_hashed(), ROWS_HASHED.get());
            let before = counts();
            let (k, v) = value(7, 2);
            Arc::make_mut(&mut w.per_player).feed.insert(k, v);
            assert_ne!(w.root_hash(D), was);
            let after = counts();
            (after.0 - before.0, after.1 - before.1)
        };
        let ((few, rows), (many, rows_of_many)) = (hashed(256), hashed(8_192));
        // And those the check looks at, as many whatever the world holds.
        assert_eq!((rows, rows_of_many), (1 + ROUND as u64, 1 + ROUND as u64));
        assert!(few >= 2 && many <= few + 3, "{few} nodes among 256 objects, {many} among 8,192");
    }

    /// A table's record gives the hash the tree has, and one no world has gives none: rows out of order, a row twice, a key
    /// of another shape, an object row for the zero id, a byte too many. Red with a row for the zero id let through.
    #[test]
    fn a_table_s_record_gives_its_hash_or_none() {
        let (mut w, [a, b, c]) = pit();
        w.go_by_cell(false);
        rows_for(&mut w, a, b, 1);
        rows_for(&mut w, c, b, 2);
        let tables = w.tree(D).tables;
        for t in 0..table::COUNT as u8 {
            let entries = w.table_entries(t);
            match tables.get(usize::from(t)) {
                Some(h) => assert_eq!(table_hash(t, &table_record(&entries)), Some(*h), "table {t}"),
                None => assert!(entries.is_empty() && usize::from(t) >= table::ALWAYS, "table {t}"),
            }
        }
        for t in BY_OBJECT {
            let good = w.table_entries(t);
            assert!(good.len() >= 2, "table {t} has rows");
            let refused =
                |rows: Entries, why: &str| assert_eq!(table_hash(t, &table_record(&rows)), None, "{t}: {why}");
            refused(good.iter().rev().cloned().collect(), "out of order");
            refused(vec![good[0].clone(), good[0].clone()], "a row twice");
            let long = [&good[0].0[..], &[0]].concat();
            refused(vec![(long, good[0].1.clone())], "a longer key");
            // Of the modes, one of an object's: a whole component's has the zero id by right.
            let of_object = |k: &[u8]| leaf_object(t, k) != Some(ObjectId::NONE);
            let mut zero = good.iter().rfind(|r| of_object(&r.0)).expect("an object's row").0.clone();
            let at = if t == table::FIELD_MODES { 19 } else { 0 };
            zero[at..at + 16].fill(0);
            refused(vec![(zero, Vec::new())], "an object's row for the zero id");
            assert_eq!(table_hash(t, &[&table_record(&good)[..], &[0]].concat()), None, "{t}: a byte too many");
        }
    }

    /// Copying some objects' rows from another state gives that state's rows for them and keeps every other row.
    #[test]
    fn copied_rows_are_the_other_states_for_those_objects_only() {
        let (mut w, [a, b, c]) = pit();
        rows_for(&mut w, a, b, 1);
        rows_for(&mut w, c, b, 2);
        let mut x = w.clone();
        rows_for(&mut x, a, c, 7);
        Arc::make_mut(&mut x.claims).remove(&c);
        rows_for(&mut x, b, a, 8);
        let mut y = w.clone();
        y.copy_table_rows_from(&x, &[a, c]).unwrap();
        let ac: BTreeSet<ObjectId> = [a, c].into_iter().collect();
        assert_eq!(y.table_rows_of(&ac), x.table_rows_of(&ac), "a's and c's rows are the other state's");
        let bset: BTreeSet<ObjectId> = [b].into_iter().collect();
        assert_eq!(y.table_rows_of(&bset), w.table_rows_of(&bset), "b's rows stay");
        // Every row that names no object is untouched.
        for t in 0..table::COUNT as u8 {
            let other = |v: Vec<(Vec<u8>, Vec<u8>)>| {
                v.into_iter().filter(|(k, _)| row_object(t, k).is_none()).collect::<Vec<_>>()
            };
            assert_eq!(other(y.table_entries(t)), other(w.table_entries(t)), "table {t}");
        }
        // With b copied too, it is the other state's root (records equal, tables now equal).
        y.copy_table_rows_from(&x, &[b]).unwrap();
        assert_eq!(y.root_hash(D), x.root_hash(D));
        // Nothing to copy changes nothing.
        let before = y.root_hash(D);
        y.copy_table_rows_from(&x, &[]).unwrap();
        assert_eq!(y.root_hash(D), before);
    }

    /// It reads and writes nothing of the other objects, however many have rows: theirs stay where they are in memory. Red
    /// with a table put together anew from all of its rows.
    #[test]
    fn copied_rows_leave_the_others_where_they_are() {
        let (mut w, [a, b, c]) = pit();
        let none = w.clone();
        for (n, o) in [a, b, c].into_iter().enumerate() {
            rows_for(&mut w, o, a, n as u64);
        }
        let mut x = w.clone();
        rows_for(&mut x, a, c, 7);
        let mut y = w.clone();
        y.copy_table_rows_from(&x, &[a]).unwrap();
        let stone = |w: &World, o| Arc::as_ptr(w.tombstones.get(&o).expect("a tombstone"));
        assert_ne!(y.table_rows_of(&ids(&[a])), w.table_rows_of(&ids(&[a])), "a's are others now");
        for o in [b, c] {
            assert_eq!(stone(&y, o), stone(&w, o), "not made anew");
        }
        // What is found by component goes by the rows as they are now.
        let named = |w: &World| w.per_player.objects_with(&[crate::components::ids::STANDARD]);
        assert!([a, b, c].into_iter().all(|o| y.per_player.fits(o)));
        assert_eq!(named(&y), ids(&[a, b, c]));
        y.copy_table_rows_from(&none, &[a]).unwrap();
        assert_eq!((y.table_rows_of(&ids(&[a])), named(&y)), (Vec::new(), ids(&[b, c])), "a has none any more");
    }
}

#[cfg(test)]
mod unit_tests {
    use super::*;
    use crate::components::{Collider, engine_registry, ids};
    use pe_sim::{Component, FieldDesc};

    /// The root that starts from the last tree is the one made anew: after a write, a new object and one gone, for a clone
    /// taken before them (a rollback), and on both sides once the two have parted. Red with a change left out of the
    /// comparison.
    #[test]
    fn a_root_from_the_last_tree_is_the_one_made_anew() {
        let domain = DomainId(0);
        let same = |w: &World, what: &str| {
            assert_eq!(w.root_hash(domain), w.root_hash_anew(domain), "{what}");
            w.tree(domain).verify().expect(what);
            // In a world this small the check going round finds and mends any wrong entry before it shows in a root.
            assert_eq!(w.take_kept_check().wrong, 0, "{what}: a kept entry was wrong");
        };
        let id = |n: u128| ObjectId::from_u128(n << 96 | n);
        let mut w = World::new(0, crate::world::BlobStore::default());
        same(&w, "no object");
        for n in 1..40 {
            w.store.create(id(n)).unwrap();
            w.store.insert(id(n), pe_sim::Transform::at(Pos::ORIGIN)).unwrap();
        }
        same(&w, "40 objects");
        let before = w.clone();
        w.store.get_mut::<pe_sim::Transform>(id(7)).unwrap().scale = [2.0; 3];
        same(&w, "a write");
        assert_ne!(w.root_hash(domain), before.root_hash(domain));
        w.store.destroy(id(9)).unwrap();
        w.store.create(id(50)).unwrap();
        same(&w, "one gone, one new");
        same(&before, "a rollback");
        w.refresh_tree_cache();
        same(&w, "the other line again");
        let mut other = before;
        other.store.get_mut::<pe_sim::Transform>(id(3)).unwrap().scale = [3.0; 3];
        same(&other, "a third line");
        same(&w, "and back");
    }

    /// world-model.md 3.6: the engine's units are in the registry, and a unit is part of the hashed description.
    #[test]
    fn units_are_hashed() {
        let r = engine_registry();
        let units = |c| r.get(c).unwrap().fields().iter().map(|f| (f.name.clone(), f.unit.clone())).collect::<Vec<_>>();
        assert!(units(ids::COLLIDER).contains(&("density".into(), "kg/m^3".into())));
        assert!(units(ComponentId::TRANSFORM).contains(&("pos".into(), "m".into())));
        assert!(units(ids::STANDARD).iter().all(|(_, u)| u.is_empty()));
        let shape = Collider::desc();
        let bare = ComponentDesc::new(
            shape.id(),
            shape.name(),
            shape.fields().iter().map(|f| FieldDesc { unit: String::new(), ..f.clone() }).collect(),
        )
        .unwrap();
        assert_ne!(schema_hash(&shape), schema_hash(&bare));
        let b = desc_bytes(&shape);
        assert!(b.windows(8 + 6).any(|w| w == [&6u64.to_le_bytes()[..], b"kg/m^3"].concat()));
    }
}
