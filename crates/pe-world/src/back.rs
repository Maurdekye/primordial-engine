//! Putting a place back to how a saved version has it (world-model.md 7.8c): what an admin's machine writes for it, from the world as it
//! is and the version.
//!
//! - **What the version has comes back as it was,** if it isn't still so here: whole things, brought by an edit
//!   ([`crate::edit::Op::Bring`]) and called back from everywhere else in the same frame ([`crate::called`]). One that is here just as
//!   the version has it isn't touched, so a pile that nobody moved stands on.
//! - **In portions,** each with its call. None needs the one before it to be final, so whoever signs them waits for nobody. Whatever
//!   ends it halfway, every thing is as it was before or as the version has it. The rest is worked out anew then, from the world as it
//!   is ([`Back::of`] again), and pressing once more does it too.
//! - **What touches or is linked in the version is one portion,** or the top of a tower would be there before its foot.
//! - **What was made since goes,** also what was made elsewhere and brought here, and what the version's side had removed: at the
//!   end, but what overlaps a thing that comes back goes with that portion, or the two would throw each other apart. If it overlaps things of
//!   two portions, they are one: had the first been refused afterwards, the second would stand in it.
//! - **What is older and isn't in the version stays:** somebody brought it here from elsewhere.
//! - **What somebody holds and isn't in the version stays,** and so do players' bodies.
//! - **What hangs on something that goes, and stays itself,** stays where it is, without a parent.

use std::collections::{BTreeMap, BTreeSet};

use pe_core::coords::{CellKey, MAX_LEVEL, cell_size};
use pe_core::{ObjectId, Pos};
use pe_sim::{ComponentId, Node, Transform};

use crate::components::{BlobRef, Protection};
use crate::content::{empty, object_rows, row_at_rest};
use crate::edit::{MAX_OPS, Op, Row, Target, Transaction};
use crate::here::{CellState, Found, Here, Known};
use crate::inline;
use crate::saved_scripts::row_fits;
use crate::script::is_kept_for_it;
use crate::world::World;

/// About how many bytes of rows and blobs a portion has at the most, unless what belongs together has more.
const PORTION: usize = 64 << 10;
/// About how many bytes it has at the most where something made since joins two: one entry has to carry it.
const MOST: usize = pe_seams::MAX_PAYLOAD / 4 * 3;
/// A cell up to this wide, m, counts with everything smaller in it: what was made since may lie in one that nobody had anything in.
const WITH_SMALLER: f64 = 128.0;

/// What comes back at once: the edit, and what its author's [`crate::Input::Calls`] behind it names, for the same frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Portion {
    pub edit: Transaction,
    pub ids: Vec<ObjectId>,
    pub cells: Vec<CellKey>,
}

/// What it takes, as the world is now. Nothing if the place is as the version has it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Back {
    pub portions: Vec<Portion>,
    /// What takes out the rest of what goes, once there are no more portions.
    pub goes: Vec<Transaction>,
    /// How many things come back, and how many objects go in all.
    pub back: usize,
    pub gone: usize,
    /// How many things stay though they were made since: somebody protects them, and something older hangs in them that nobody else may
    /// take out (7.8).
    pub stuck: usize,
    /// How many rows of scripts are left out: the domain doesn't have that script any more, or in another form.
    pub skipped: usize,
}

/// The place, and what of a version isn't in its objects.
#[derive(Clone, Copy, Debug)]
pub struct Place<'a> {
    pub cells: &'a [CellKey],
    /// The domain's step at which the version's side parted from the others ([`World::steps`]).
    pub parted: u64,
    /// What that side had removed.
    pub removed: &'a [ObjectId],
    /// The piles in the version, by their things: each with what it stands on.
    pub piles: &'a [Vec<ObjectId>],
}

impl Place<'_> {
    fn has(&self, cells: &BTreeSet<CellKey>, c: CellKey) -> bool {
        let wide = |c: &CellKey| cell_size(c.level).is_some_and(|m| m <= WITH_SMALLER);
        cells.contains(&c)
            || std::iter::successors(Some(c), |c| Some(c.parent())).take_while(wide).any(|c| cells.contains(&c))
    }

    /// The objects of `w` that lie in it, with everything below them, also what is in a folder, but for the domain's own (`w`'s settings and
    /// floor) and players' bodies.
    fn objects(&self, w: &World) -> BTreeSet<ObjectId> {
        let cells: BTreeSet<CellKey> = self.cells.iter().copied().collect();
        let (s, places) = (w.store(), w.places());
        let own = w.with_all_below(crate::preset::home::scenery_ids());
        let here = s.objects().filter(|&x| places.cell(x).is_some_and(|c| self.has(&cells, c)));
        let all = w.with_all_below(here.collect::<Vec<_>>());
        all.into_iter().filter(|&x| !own.contains(&x) && of_no_body(w, x)).collect()
    }
}

/// Whether `x` has a protection of its own.
fn protects(s: &pe_sim::SimStore, x: ObjectId) -> bool {
    s.get::<Protection>(x).is_some()
}

/// Whether `x` is no player's body or hand, and in none.
fn of_no_body(w: &World, x: ObjectId) -> bool {
    std::iter::successors(Some(x), |&a| w.store().parent(a)).all(|a| w.placed_by_logic(a).is_none())
}

impl Back {
    /// What it takes for `now` to have in `place` what `was` has there, the version opened as a world of its own. It goes over all
    /// of both worlds, for whoever asks for it.
    pub fn of(now: &World, was: &World, place: &Place<'_>) -> Back {
        Back::of_rest(now, was, place, &BTreeSet::new(), false)
    }

    /// [`Back::of`] but for the things `over`, which came back already, or can't, or can't go: they are left as they are by now.
    /// Something falls, a script moves it or somebody takes it, and it would be brought again and again, and nothing after it ever.
    /// `apart`: whatever needn't go together is an edit of its own, to find the one that is refused.
    pub fn of_rest(now: &World, was: &World, place: &Place<'_>, over: &BTreeSet<ObjectId>, apart: bool) -> Back {
        let mut out = Back::default();
        let (want, here) = (place.objects(was), place.objects(now));
        let (ws, ns) = (was.store(), now.store());
        // In a part: whoever puts a version back has the place.
        let held: BTreeSet<ObjectId> = now.claims.keys().map(|&x| now.unit_of(x)).collect();
        let is_held = |x: ObjectId| held.contains(&now.unit_of(x));
        let was_places = was.places();

        // The things that aren't as they were, each with what brings it.
        let mut things: BTreeMap<ObjectId, Vec<Op>> = BTreeMap::new();
        let mut called: BTreeMap<ObjectId, ObjectId> = BTreeMap::new();
        let tops = want.iter().copied().filter(|&x| ws.parent(x).is_none_or(|p| !want.contains(&p)));
        for top in tops {
            let all: Vec<ObjectId> = ws.subtree(top).into_iter().filter(|x| want.contains(x)).collect();
            // Under a group that lies elsewhere, if that is still there.
            let under = ws.parent(top).filter(|&p| ns.exists(p) && !here.contains(&p));
            // Nobody puts anything into a group that somebody protects but its owner (7.8): from there it comes back by itself.
            let put = under.filter(|&p| now.protected_by(p).is_none());
            let wants = |x: ObjectId, under: Option<ObjectId>| {
                let (mut rows, skipped) = rows_of(was, now, x);
                // Where it stood, also if the group has moved since or isn't there any more.
                let frame = |w: &World| ws.parent(top).and_then(|p| w.store().world_transform(p));
                if x == top
                    && (frame(was) != frame(now) || under.is_none() && ws.parent(x).is_some())
                    && let Some(t) = ws.world_transform(x)
                    && let Some(r) = rows.iter_mut().find(|r| r.component == ComponentId::TRANSFORM)
                {
                    let group = under.and_then(|p| ns.world_transform(p));
                    r.bytes = bytemuck::bytes_of(&t.local_in(group.as_ref())).to_vec();
                }
                (rows, skipped)
            };
            let parent = |x: ObjectId, under| if x == top { under } else { ws.parent(x) };
            let as_it_was = |x: ObjectId, under| {
                let (a, b) = (ws.node(x), ns.node(x));
                here.contains(&x)
                    && ns.parent(x) == parent(x, under)
                    && (parent(x, under).is_none() || a.place == b.place)
                    && a.creator == b.creator
                    && !is_held(x)
                    && same_rows(&wants(x, under).0, &rows_of(now, now, x).0)
            };
            if all.iter().any(|x| over.contains(x))
                || [under, put].iter().any(|&u| all.iter().all(|&x| as_it_was(x, u)))
            {
                continue;
            }
            let ops = all.iter().map(|&x| {
                let (n, (rows, skipped)) = (ws.node(x), wants(x, put));
                out.skipped += skipped;
                let index = parent(x, put).map(|_| n.place);
                let parent = parent(x, put).map_or(Target::Root, Target::Existing);
                Op::Bring { id: x, parent, index, creator: n.creator, made: n.made, rows }
            });
            things.insert(top, ops.collect());
            called.extend(all.into_iter().map(|x| (x, top)));
        }
        out.back = things.len();

        let removed: BTreeSet<ObjectId> = place.removed.iter().copied().collect();
        // One that was made in the very second of the parting is in the version, or was removed there.
        let parted = Node::made_at(place.parted).max(1);
        let goes =
            |x: ObjectId| !want.contains(&x) && (removed.contains(&x) || ns.node(x).made >= parted) && !is_held(x);
        let left = |x: ObjectId| std::iter::successors(Some(x), |&a| ns.parent(a)).any(|a| over.contains(&a));
        let mut gone: BTreeSet<ObjectId> = here.iter().copied().filter(|&x| goes(x) && !left(x)).collect();
        // Nobody but its owner takes out of a protected thing what others made.
        let stuck: Vec<ObjectId> = (gone.iter().copied())
            .filter(|&x| now.protected_by(x).is_some())
            .filter(|&x| ns.children(x).any(|c| !gone.contains(&c) && !called.contains_key(&c) && !protects(ns, c)))
            .collect();
        for x in stuck {
            let top = std::iter::successors(Some(x), |&a| ns.parent(a).filter(|p| gone.contains(p))).last();
            let Some(top) = top.filter(|t| gone.contains(t)) else { continue };
            ns.subtree(top).iter().for_each(|x| {
                gone.remove(x);
            });
            out.stuck += 1;
        }
        out.gone = gone.len();
        let stays = |x: &ObjectId| !gone.contains(x) && !called.contains_key(x);
        // What comes back out of a protected one is out of it once it is there. Until then that one can't go.
        let waits = |top: ObjectId| {
            let mut all = ns.subtree(top).into_iter().filter(|x| called.contains_key(x));
            all.any(|x| now.protected_by(x).is_some() && !protects(ns, x))
        };
        let mut going: BTreeMap<ObjectId, Vec<Op>> = BTreeMap::new();
        for &top in gone.iter().filter(|&&x| ns.parent(x).is_none_or(|p| !gone.contains(&p)) && !waits(x)) {
            let loose = |x: &ObjectId| stays(x) && ns.parent(*x).is_some_and(|p| !stays(&p));
            let loose = ns.subtree(top).into_iter().filter(loose);
            let mut ops: Vec<Op> = loose
                .map(|x| Op::Reparent { id: Target::Existing(x), parent: Target::Root, index: None, keep_world: true })
                .collect();
            // What hangs on it and comes back is taken out by what brings it, which may be another portion.
            let back = ns.subtree(top).into_iter().filter(|x| called.contains_key(x));
            let back = back.filter(|&x| ns.parent(x).is_some_and(|p| gone.contains(&p)));
            ops.extend(back.map(|x| Op::Reparent {
                id: Target::Existing(x),
                parent: Target::Root,
                index: None,
                keep_world: true,
            }));
            ops.push(Op::Delete { id: Target::Existing(top) });
            going.insert(top, ops);
        }

        let mut batch = Batch::default();
        let mut portion = |batch: &mut Batch| {
            let Some(edit) = batch.end(was, now) else { return };
            let ids: BTreeSet<ObjectId> = edit
                .ops
                .iter()
                .filter_map(|op| match op {
                    Op::Bring { id, .. } => Some(*id),
                    _ => None,
                })
                .collect();
            let cells: BTreeSet<CellKey> = ids.iter().filter_map(|x| was_places.cell(*x)).collect();
            let cells = cells.into_iter().take(crate::called::MOST_CELLS).collect();
            out.portions.push(Portion { edit, ids: ids.into_iter().collect(), cells });
        };
        // What comes back together, and what has to go before.
        let mut parts: Vec<Together> = Vec::new();
        let mut goes_with: BTreeMap<ObjectId, usize> = BTreeMap::new();
        for together in groups(was, &things, &called, place.piles) {
            let spheres: Vec<_> = together.iter().flat_map(|x| was.bounds(*x)).collect();
            let meets = |x: &ObjectId| {
                let near = |(p, r): &(Pos, f64)| {
                    spheres.iter().any(|(q, s)| (*p - *q).0.iter().map(|d| d * d).sum::<f64>() < (r + s) * (r + s))
                };
                now.bounds(*x).iter().any(near)
            };
            let first: Vec<ObjectId> = going.keys().copied().filter(meets).collect();
            let ops: Vec<Op> = together.iter().flat_map(|x| things.remove(x).unwrap_or_default()).collect();
            let mut its = Together { size: size(&ops, now), brings: ops, goes: Vec::new() };
            let others: BTreeSet<usize> = first.iter().filter_map(|x| goes_with.get(x).copied()).collect();
            for x in first.into_iter().filter(|x| !goes_with.contains_key(x)) {
                its.size += size(&going[&x], now);
                its.goes.push(x);
            }
            // Only where they'd be too much for one entry the first of them alone takes out what both meet.
            for k in others.into_iter().filter(|_| !apart) {
                if parts[k].size + its.size <= MOST && parts[k].brings.len() + its.brings.len() <= MAX_OPS / 2 {
                    its.join(std::mem::take(&mut parts[k]));
                }
            }
            goes_with.extend(its.goes.iter().map(|x| (*x, parts.len())));
            parts.push(its);
        }
        for part in parts {
            let mut ops: Vec<Op> = part.goes.iter().flat_map(|x| going.remove(x).unwrap_or_default()).collect();
            ops.extend(part.brings);
            if batch.is_full_with(&ops, now, apart) {
                portion(&mut batch);
            }
            batch.take(ops, now);
        }
        portion(&mut batch);
        for ops in going.into_values() {
            if batch.is_full_with(&ops, now, apart) {
                out.goes.extend(batch.end(was, now));
            }
            batch.take(ops, now);
        }
        out.goes.extend(batch.end(was, now));
        out
    }

    /// Whether the place is as the version has it already.
    pub fn is_empty(&self) -> bool {
        self.portions.is_empty() && self.goes.is_empty()
    }
}

/// A row to compare: where a body has rolled to by less than this, m, it lies as it did.
const LIES: f64 = 1e-3;

fn same_rows(a: &[Row], b: &[Row]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(a, b)| {
            let lies = || {
                let of = |r: &Row| bytemuck::try_pod_read_unaligned::<Transform>(&r.bytes).ok();
                let (Some(p), Some(q)) = (of(a), of(b)) else { return false };
                let near = (0..3).all(|k| (p.pos[k] - q.pos[k]).abs() < LIES);
                let turned = (0..4).all(|k| (p.rot[k] - q.rot[k]).abs() < LIES as f32);
                near && turned && Transform { pos: q.pos, rot: q.rot, ..p } == q
            };
            let same = || row_at_rest(a.component, &a.bytes) == row_at_rest(b.component, &b.bytes);
            a.component == b.component && (same() || a.component == ComponentId::TRANSFORM && lies())
        })
}

impl World {
    /// (`regions/101`) The edit that puts things where they are here, also for whoever has them otherwise: each of `all` with whether some may not have it at all, so that it is brought whole, with all that hangs on it.
    /// The first of them, as many as fit in one entry, and at least one. Gives which those are too. What isn't here is passed over.
    pub fn puts_as_here(&self, all: &[(ObjectId, bool)]) -> (Vec<ObjectId>, Option<Transaction>) {
        let s = self.store();
        let brings = |y: ObjectId| {
            let (n, (rows, _)) = (s.node(y), rows_of(self, self, y));
            let parent = s.parent(y);
            let index = parent.map(|_| n.place);
            let parent = parent.map_or(Target::Root, Target::Existing);
            Op::Bring { id: y, parent, index, creator: n.creator, made: n.made, rows }
        };
        let (mut batch, mut out) = (Batch::default(), Vec::new());
        for &(x, whole) in all.iter().filter(|(x, _)| s.exists(*x)) {
            let ops: Vec<Op> = match s.get::<pe_sim::Transform>(x) {
                _ if whole => s.subtree(x).into_iter().map(brings).collect(),
                Some(t) => vec![Op::SetRow { id: Target::Existing(x), row: Row::of(t) }],
                None => continue,
            };
            if batch.is_full_with(&ops, self, false) {
                break;
            }
            batch.take(ops, self);
            out.push(x);
        }
        (out, batch.end(self, self))
    }
}

/// The rows of `x` as a saved home has them, in the order of their components, those of scripts too that `now` has in the same form;
/// and how many of a script it hasn't. One that was changed since has other components, and nobody can write the old ones (7.9): if `x`
/// has those now, it keeps them as they are.
fn rows_of(w: &World, now: &World, x: ObjectId) -> (Vec<Row>, usize) {
    let own = object_rows(w, x, None).map(|r| r.0).unwrap_or_default();
    let mut rows: Vec<Row> = own.into_iter().map(|(component, bytes)| Row { component, instance: 0, bytes }).collect();
    let mut skipped = 0;
    let mut changed: BTreeSet<crate::script::AssetId> = BTreeSet::new();
    let scripts = |d: &&pe_sim::ComponentDesc| d.id().0 >= ComponentId::FIRST_USER && !is_kept_for_it(d.name());
    for d in w.store().registry().iter().filter(scripts) {
        let Some(row) = w.store().get_raw(d.id(), x) else { continue };
        let fits = |n: &pe_sim::ComponentDesc| n.schema_hash() == d.schema_hash() && row_fits(n, row);
        match now.superseded(d.id()).is_ok() && now.store().registry().get(d.id()).is_some_and(fits) {
            true => rows.push(Row { component: d.id(), instance: 0, bytes: row.to_vec() }),
            false => {
                skipped += 1;
                changed.extend(now.script_ids.get(&d.id()));
            }
        }
    }
    for d in now.store().registry().iter().filter(scripts).filter(|_| !changed.is_empty()) {
        let its = now.script_ids.get(&d.id()).is_some_and(|a| changed.contains(a));
        let Some(row) = now.store().get_raw(d.id(), x).filter(|_| its) else { continue };
        if rows.iter().all(|r| r.component != d.id()) {
            rows.push(Row { component: d.id(), instance: 0, bytes: row.to_vec() });
        }
    }
    rows.sort_by_key(|r| r.component);
    (rows, skipped)
}

/// The things of `things` that come back together, each group in order: those of one pile, those that are linked, and one that
/// stands on another. `called`: the thing each object belongs to.
fn groups(
    was: &World,
    things: &BTreeMap<ObjectId, Vec<Op>>,
    called: &BTreeMap<ObjectId, ObjectId>,
    piles: &[Vec<ObjectId>],
) -> Vec<Vec<ObjectId>> {
    let s = was.store();
    let mut first: BTreeMap<ObjectId, ObjectId> = things.keys().map(|&x| (x, x)).collect();
    fn of(first: &BTreeMap<ObjectId, ObjectId>, mut x: ObjectId) -> ObjectId {
        while first[&x] != x {
            x = first[&x];
        }
        x
    }
    let mut join = |a: ObjectId, b: ObjectId| {
        let (Some(&a), Some(&b)) = (called.get(&a), called.get(&b)) else { return };
        let (a, b) = (of(&first, a), of(&first, b));
        first.insert(a.max(b), a.min(b));
    };
    for p in piles {
        let mut there = p.iter().copied().filter(|x| called.contains_key(x));
        if let Some(a) = there.next() {
            there.for_each(|b| join(a, b));
        }
    }
    for &x in called.keys() {
        for d in s.registry().iter().filter(|d| d.id() != ComponentId::NODE) {
            if let Some(row) = s.get_raw(d.id(), x) {
                crate::links::links(d, row).for_each(|y| join(x, y));
            }
        }
    }
    let mut out: BTreeMap<ObjectId, Vec<ObjectId>> = BTreeMap::new();
    for &x in things.keys() {
        out.entry(of(&first, x)).or_default().push(x);
    }
    out.into_values().collect()
}

/// What has to be in one portion: what brings its things, and the tops of what goes before, as it overlaps them.
#[derive(Default)]
struct Together {
    brings: Vec<Op>,
    goes: Vec<ObjectId>,
    /// About how many bytes both take.
    size: usize,
}

impl Together {
    fn join(&mut self, other: Together) {
        self.brings.extend(other.brings);
        self.goes.extend(other.goes);
        self.size += other.size;
    }
}

/// The edit that is being filled.
#[derive(Default)]
struct Batch {
    ops: Vec<Op>,
    bytes: usize,
}

/// About how many bytes `ops` take in an entry for `now`, with the blobs that travel along.
fn size(ops: &[Op], now: &World) -> usize {
    let rows = |op: &Op| match op {
        Op::Bring { rows, .. } => rows.iter().map(|r| r.bytes.len() + 32).sum::<usize>() + 96,
        _ => 64,
    };
    let blobs = inline::introduced(now.store().registry(), &Transaction { ops: ops.to_vec(), ..empty() });
    ops.iter().map(rows).sum::<usize>() + blobs.iter().map(|b| b.len as usize + 4).sum::<usize>()
}

impl Batch {
    fn is_full_with(&self, ops: &[Op], now: &World, apart: bool) -> bool {
        !self.ops.is_empty() && (apart || self.bytes + size(ops, now) > PORTION || self.ops.len() + ops.len() > MAX_OPS)
    }

    fn take(&mut self, ops: Vec<Op>, now: &World) {
        self.bytes += size(&ops, now);
        self.ops.extend(ops);
    }

    /// The edit with all that was taken, if there is any. What a script that was changed since names is in `now`.
    fn end(&mut self, was: &World, now: &World) -> Option<Transaction> {
        let ops = std::mem::take(&mut self.ops);
        self.bytes = 0;
        if ops.is_empty() {
            return None;
        }
        let mut tx = Transaction { ops, ..empty() };
        let blobs = inline::introduced(now.store().registry(), &tx);
        let bytes = |b: &BlobRef| was.blobs().get(b).or_else(|| now.blobs().get(b));
        tx.inline = blobs.iter().filter_map(bytes).map(|b| b.to_vec()).collect();
        tx.inline.sort_by_key(|b| BlobRef::of(b).hash);
        Some(tx)
    }
}

impl crate::WorldSnapshot {
    /// [`Back::of_rest`] of this world.
    pub fn back(&self, was: &World, place: &Place<'_>, over: &BTreeSet<ObjectId>, apart: bool) -> Back {
        Back::of_rest(&self.world, was, place, over, apart)
    }

    /// What `was` has in the place and this world knows to be deleted, in order. Not what was only carried away: whoever puts the place back
    /// to how it is now would take that out where it is.
    pub fn deleted_of(&self, was: &World, place: &Place<'_>) -> Vec<ObjectId> {
        let gone = |x: &ObjectId| matches!(self.world.find(*x), Found::Gone { .. } | Found::Never);
        place.objects(was).into_iter().filter(gone).collect()
    }

    /// Takes over the blobs that `ids` name in `was`: whoever lacks one that no entry carries asks this machine for it.
    pub fn take_blobs(&self, was: &World, ids: &[ObjectId]) {
        for (d, &x) in was.store.registry().iter().flat_map(|d| ids.iter().map(move |x| (d, x))) {
            let Some(row) = was.store.get_raw(d.id(), x) else { continue };
            for (r, _) in crate::content::blobs_of(d, row, |r| was.blobs.get(r)) {
                if let Some(bytes) = was.blobs.get(&r) {
                    self.blobs.put(&bytes);
                }
            }
        }
    }

    /// The place as it is now, as a world with nothing else in it: to keep before it is put back.
    pub fn as_it_is(&self, place: &Place<'_>) -> Result<World, pe_seams::ImportError> {
        let mut w = self.world.part(place.objects(&self.world))?;
        let mut here = Here::only_from(MAX_LEVEL + 1);
        let state = CellState::Whole { since: self.world.frame() };
        place.cells.iter().for_each(|c| here.set(*c, Known { state, within: false }));
        w.set_here(here);
        Ok(w)
    }
}
