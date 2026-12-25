//! What guests have made, and its limits (world-model.md 7.8a). A **guest** here is whoever lacks [`perm::OTHERS`]: they
//! change only what they made themselves, and what they make is counted, so that nobody can fill a domain.
//!
//! - **An object made by a guest has a [`Made`] row:** the cube it was made in, and whether it is a **thing**, one that
//!   stands under nothing its maker made. World logic writes it, no edit does. Its maker is its `Node`'s creator. A thing
//!   made with [`perm::OTHERS`] has none and is counted nowhere.
//! - **The counts are a table of their own** ([`Guests`]), in the root: per maker and per cube. They always say what the
//!   rows say, and change with them ([`World::settle_guests`]), so nothing ever goes over the world to count. They aren't
//!   derived at a join either: a machine may one day hold a cube without everything in it.
//! - **A thing keeps the cube it was made in,** wherever it is carried. Deleting it makes room there.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use pe_core::{MemberKey, ObjectId};
use pe_seams::{GuestLimit, Reason};
use pe_sim::SimStore;

use crate::components::{Made, register_made};
use crate::world::{World, perm};

/// The level of the cubes, 64 m wide.
const CUBE: i32 = 6 - pe_core::coords::CHUNK_EXP;

/// How many things, and how many objects with everything in them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Count {
    pub things: u32,
    pub parts: u32,
}

/// The counts: no row is zero.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Guests {
    pub members: BTreeMap<MemberKey, Count>,
    pub cubes: BTreeMap<[i64; 3], Count>,
}

/// How much one guest may have made, and all of them in one cube.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Limits {
    pub each: Count,
    pub cube: Count,
}

/// The first limit that `now` is past and `had` wasn't as far, if any.
fn past(now: Count, had: Count, most: Count, [things, parts]: [GuestLimit; 2]) -> Option<(GuestLimit, u32)> {
    if now.things > most.things && now.things > had.things {
        return Some((things, most.things));
    }
    (now.parts > most.parts && now.parts > had.parts).then_some((parts, most.parts))
}

const EACH: [GuestLimit; 2] = [GuestLimit::Things, GuestLimit::Parts];
const CUBE_FULL: [GuestLimit; 2] = [GuestLimit::AllThings, GuestLimit::AllParts];

impl Limits {
    pub const DEFAULT: Limits =
        Limits { each: Count { things: 100, parts: 2_000 }, cube: Count { things: 500, parts: 10_000 } };
}

fn step<K: Ord + Copy>(of: &mut BTreeMap<K, Count>, k: K, thing: bool, up: bool) {
    let c = of.entry(k).or_default();
    let by = |n: u32| if up { n.saturating_add(1) } else { n.saturating_sub(1) };
    (c.parts, c.things) = (by(c.parts), if thing { by(c.things) } else { c.things });
    if *c == Count::default() {
        of.remove(&k);
    }
}

impl Guests {
    pub fn is_empty(&self) -> bool {
        self.members.is_empty() && self.cubes.is_empty()
    }

    pub(crate) fn count(&mut self, (maker, made): (MemberKey, Made), up: bool) {
        step(&mut self.members, maker, made.thing != 0, up);
        step(&mut self.cubes, made.cube, made.thing != 0, up);
    }

    /// The table's entries (6.6): a maker's key, or a cube's three coordinates; things and parts.
    pub(crate) fn entries(&self) -> Vec<(Vec<u8>, Vec<u8>)> {
        let count = |c: &Count| [c.things.to_le_bytes(), c.parts.to_le_bytes()].concat();
        let cube = |c: &[i64; 3]| c.iter().flat_map(|x| x.to_be_bytes()).collect();
        let members = self.members.iter().map(|(k, c)| (k.0.to_vec(), count(c)));
        members.chain(self.cubes.iter().map(|(k, c)| (cube(k), count(c)))).collect()
    }

    /// The table from its entries; `None` for any [`Guests::entries`] wouldn't write.
    pub(crate) fn from_entries(entries: &[(&[u8], &[u8])]) -> Option<Guests> {
        let mut out = Guests::default();
        for (k, v) in entries {
            let (things, parts) = v.split_first_chunk::<4>()?;
            let c = Count { things: u32::from_le_bytes(*things), parts: u32::from_le_bytes(parts.try_into().ok()?) };
            if c.parts == 0 || c.things > c.parts {
                return None;
            }
            let new = match k.len() {
                32 => out.members.insert(MemberKey((*k).try_into().ok()?), c).is_none(),
                24 => {
                    let mut at = [0; 3];
                    for (x, b) in at.iter_mut().zip(k.as_chunks().0) {
                        *x = i64::from_be_bytes(*b);
                    }
                    out.cubes.insert(at, c).is_none()
                }
                _ => return None,
            };
            if !new {
                return None;
            }
        }
        Some(out)
    }
}

/// Whose object `id` is and how it is counted; `None` for one that isn't counted, or isn't there.
fn counted(s: &SimStore, id: ObjectId) -> Option<(MemberKey, Made)> {
    s.registry().get(crate::components::ids::MADE)?;
    s.unrecorded(|| s.get::<Made>(id).map(|m| (s.node(id).creator, *m)))
}

/// Whether `id` stands under nothing its maker made.
fn is_thing(s: &SimStore, id: ObjectId) -> bool {
    s.unrecorded(|| {
        let maker = s.node(id).creator;
        s.parent(id).is_none_or(|p| s.node(p).creator != maker)
    })
}

fn cube_at(at: Option<pe_core::Pos>) -> [i64; 3] {
    let far = |x: i128| i64::try_from(x).unwrap_or(if x < 0 { i64::MIN } else { i64::MAX });
    at.and_then(|p| p.cell(CUBE)).map_or([0; 3], |c| c.c.map(far))
}

/// The cube `id` is in: by its topmost object's place, and the one at the origin for one without a place.
fn cube_of(s: &SimStore, id: ObjectId) -> [i64; 3] {
    s.unrecorded(|| cube_at(s.world_transform(crate::content::root_of(s, id)).map(|t| t.pos)))
}

/// Whose the things are that a script makes for an object (7.8a): the object's maker's, so a guest can delete what their
/// script made for them, and it counts as theirs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Giver {
    key: MemberKey,
    /// The object's maker was a guest when they made it.
    guest: bool,
}

impl Giver {
    /// The giver of what a script on `object` makes and changes.
    pub fn of(s: &SimStore, object: ObjectId) -> Giver {
        Giver { key: s.node(object).creator, guest: counted(s, object).is_some() }
    }

    pub(crate) fn is_guest(&self) -> bool {
        self.guest
    }

    /// Whether a script on the object may put player `who` somewhere: a guest's thing moves nobody but that guest.
    pub(crate) fn may_move(&self, who: MemberKey) -> bool {
        !self.guest || who == self.key
    }

    /// Whether what a script does for the object may reach `target`, one of `s`: what the object's maker could change by
    /// hand, so for a guest only what they made themselves.
    pub fn may_change(&self, s: &SimStore, target: ObjectId) -> bool {
        !self.guest || s.node(target).creator == self.key
    }
}

/// What a script asks to make at once: one thing of `parts` objects, at `at`.
#[derive(Clone, Copy, Debug)]
pub struct Making {
    pub at: Option<pe_core::Pos>,
    pub parts: u32,
}

impl Making {
    /// The place a new root with this `Transform` row stands at.
    pub fn place(row: &[u8]) -> Option<pe_core::Pos> {
        bytemuck::try_pod_read_unaligned::<pe_sim::Transform>(row).ok()?.root_pos()
    }
}

impl Guests {
    /// The limit that `what`, made for `by`, would go past, if one, with `made` on top of these counts: what scripts made
    /// in this stage. And whether it comes near one, so that what others made may decide the next.
    pub(crate) fn room(&self, limits: Limits, made: &Guests, by: Giver, what: Making) -> (Option<GuestLimit>, bool) {
        if !by.guest {
            return (None, false);
        }
        let sum = |a: Option<&Count>, b: Option<&Count>| {
            let of = |f: fn(&Count) -> u32| a.map_or(0, f).saturating_add(b.map_or(0, f));
            Count { things: of(|c| c.things), parts: of(|c| c.parts) }
        };
        let cube = cube_at(what.at);
        let each = sum(self.members.get(&by.key), made.members.get(&by.key));
        let all = sum(self.cubes.get(&cube), made.cubes.get(&cube));
        let more = |c: Count| Count { things: c.things.saturating_add(1), parts: c.parts.saturating_add(what.parts) };
        let full = past(more(each), each, limits.each, EACH).or(past(more(all), all, limits.cube, CUBE_FULL));
        let near = |c: Count, most: Count| more(c).things > most.things / 2 || more(c).parts > most.parts / 2;
        (full.map(|f| f.0), near(each, limits.each) || near(all, limits.cube))
    }
}

/// Gives `new`, objects a script just made for `by`, to them, and counts them in `made`.
pub(crate) fn give(s: &mut SimStore, by: Giver, new: &[ObjectId], made: &mut Guests) {
    if by.key.is_logic() {
        return;
    }
    for &id in new {
        let mut n = s.node(id);
        n.creator = by.key;
        s.set_node_record(id, &n);
    }
    if by.guest {
        mark(s, new);
        new.iter().filter_map(|&id| counted(s, id)).for_each(|m| made.count(m, true));
    }
}

/// Marks `new`, objects a guest just made, for counting.
fn mark(s: &mut SimStore, new: &[ObjectId]) {
    for &id in new {
        let made = Made { cube: cube_of(s, id), thing: u8::from(is_thing(s, id)), _pad: [0; 7] };
        register_made(s);
        let put = s.insert(id, made);
        debug_assert!(put.is_ok(), "it was just made: {put:?}");
    }
}

/// Who made a saved object, and the cube a guest made it in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Maker {
    pub key: MemberKey,
    pub guest: Option<[i64; 3]>,
}

impl Maker {
    /// The bytes a home's file has for one, or for none.
    pub(crate) fn bytes(of: Option<&Maker>) -> Vec<u8> {
        let Some(m) = of else { return vec![0] };
        let mut w = vec![1 + u8::from(m.guest.is_some())];
        w.extend_from_slice(&m.key.0);
        m.guest.iter().flatten().for_each(|x| w.extend_from_slice(&x.to_le_bytes()));
        w
    }

    /// Reads [`Maker::bytes`] through `take`, which gives the next bytes. The inner `None` is no maker.
    pub(crate) fn from<'a>(mut take: impl FnMut(usize) -> Option<&'a [u8]>) -> Option<Option<Maker>> {
        let kind = take(1)?[0];
        if kind > 2 {
            return None;
        }
        if kind == 0 {
            return Some(None);
        }
        let key = MemberKey(take(32)?.try_into().ok()?);
        let mut guest = None;
        if kind == 2 {
            let mut cube = [0; 3];
            for x in &mut cube {
                *x = i64::from_le_bytes(take(8)?.try_into().ok()?);
            }
            guest = Some(cube);
        }
        // World logic's own is written as none.
        (!key.is_logic()).then_some(Some(Maker { key, guest }))
    }
}

/// Who made `id`, for a home's file; `None` for world logic.
pub(crate) fn maker_of(s: &SimStore, id: ObjectId) -> Option<Maker> {
    let key = s.node(id).creator;
    (!key.is_logic()).then(|| Maker { key, guest: counted(s, id).map(|(_, m)| m.cube) })
}

impl World {
    /// Gives objects a saved home brought their makers back, and counts those of guests. World logic's, at genesis.
    pub(crate) fn set_makers(&mut self, mut of: BTreeMap<ObjectId, Maker>) {
        of.retain(|&id, _| self.store.exists(id));
        let before = self.store.clone();
        for (&id, m) in &of {
            let mut n = self.store.node(id);
            n.creator = m.key;
            self.store.set_node_record(id, &n);
        }
        for (&id, m) in &of {
            if let Some(cube) = m.guest {
                register_made(&mut self.store);
                let put =
                    self.store.insert(id, Made { cube, thing: u8::from(is_thing(&self.store, id)), _pad: [0; 7] });
                debug_assert!(put.is_ok(), "the object is there: {put:?}");
            }
        }
        self.settle_guests(&before, of.keys().copied());
    }

    pub fn guests(&self) -> &Guests {
        &self.guests
    }

    /// How much guests may make here.
    pub fn guest_limits(&self) -> Limits {
        Limits::DEFAULT
    }

    /// Whether `who` may change what others made.
    pub fn may_change_others(&self, who: MemberKey) -> bool {
        who.is_logic() || self.permits(who, perm::OTHERS)
    }

    /// Marks `new`, objects a guest just made, for counting. For whoever then calls [`World::settle_guests`].
    pub(crate) fn mark_made(&mut self, new: &[ObjectId]) {
        let there: Vec<ObjectId> = new.iter().copied().filter(|&id| self.store.exists(id)).collect();
        mark(&mut self.store, &there);
    }

    /// Whether each of `moved`, hung elsewhere or brought back, is a thing now.
    pub(crate) fn remark_made(&mut self, moved: &[ObjectId]) {
        for &id in moved {
            let Some((_, was)) = counted(&self.store, id) else { continue };
            let thing = u8::from(is_thing(&self.store, id));
            if was.thing != thing {
                let put = self.store.insert(id, Made { thing, ..was });
                debug_assert!(put.is_ok(), "it has the row: {put:?}");
            }
        }
    }

    /// Brings the counts from what `ids` were in `before` to what they are now. Whatever makes, removes or takes over
    /// objects calls it, for all of those; the counts are `before`'s till then.
    pub(crate) fn settle_guests(&mut self, before: &SimStore, ids: impl IntoIterator<Item = ObjectId>) {
        let ids: BTreeSet<ObjectId> = ids.into_iter().collect();
        let mut g: Option<Guests> = None;
        for id in ids {
            let (was, now) = (counted(before, id), counted(&self.store, id));
            if was == now {
                continue;
            }
            let g = g.get_or_insert_with(|| (*self.guests).clone());
            if let Some(m) = now {
                g.count(m, true);
            }
            if let Some(m) = was {
                g.count(m, false);
            }
        }
        if let Some(g) = g {
            self.guests = Arc::new(g);
        }
    }

    /// [`World::settle_guests`] for what `fp` says was made, removed, hung elsewhere or written since `before`.
    pub(crate) fn settle_made(&mut self, before: &SimStore, fp: &crate::Footprint) {
        let moved: Vec<ObjectId> = fp.reparented.iter().map(|r| r.0).chain(fp.created.iter().copied()).collect();
        self.remark_made(&moved);
        self.settle_guests(
            before,
            moved.into_iter().chain(fp.removed.iter().copied()).chain(fp.rows.iter().map(|r| r.0)),
        );
    }

    /// The counts as the rows say them: for a check on the kept ones.
    pub fn guests_anew(&self) -> Guests {
        let mut g = Guests::default();
        if self.store.registry().get(crate::components::ids::MADE).is_some() {
            for (id, _) in self.store.iter::<Made>() {
                counted(&self.store, id).into_iter().for_each(|m| g.count(m, true));
            }
        }
        g
    }

    /// The limit that `who`, a guest, went past since `before`, if one: an edit that makes nothing more passes even past
    /// it. Only the cubes of what `fp` made or hung elsewhere are looked at: no other's count grew.
    pub(crate) fn past_guest_limit(&self, before: &World, who: MemberKey, fp: &crate::Footprint) -> Option<Reason> {
        let limits = self.guest_limits();
        let over = |now, had, most, which| {
            past(now, had, most, which).map(|(which, limit)| Reason::GuestLimit { which, limit })
        };
        let (now, had) = (&self.guests, &before.guests);
        if Arc::ptr_eq(now, had) {
            return None;
        }
        let of = |g: &Guests| g.members.get(&who).copied().unwrap_or_default();
        over(of(now), of(had), limits.each, EACH).or_else(|| {
            let ids = fp.created.iter().copied().chain(fp.reparented.iter().map(|r| r.0));
            let cubes: BTreeSet<[i64; 3]> = ids.filter_map(|id| counted(&self.store, id)).map(|m| m.1.cube).collect();
            let of = |g: &Guests, k| g.cubes.get(k).copied().unwrap_or_default();
            cubes.iter().find_map(|k| over(of(now, k), of(had, k), limits.cube, CUBE_FULL))
        })
    }
}
