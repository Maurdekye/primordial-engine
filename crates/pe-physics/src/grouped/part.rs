//! A part of a grouped image as bytes, for another machine that has most of the state already: a repair asks for the
//! objects that differ, and puts the donor's in place of its own ([`GroupedImage::part`], [`GroupedImage::with_part`]).
//!
//! **What makes the result right is its hash,** never the bytes themselves: the caller compares
//! [`GroupedImage::physics_hash`] with the signed one before any world takes the image. Reading a part and hashing what
//! comes out cope with any bytes; a world doesn't ([`box3d_rust::group_bytes`]). The hash holds every value a restore goes
//! by, but for a mesh back's name, which passes only on a mesh saved right before another.

use std::collections::BTreeSet;
use std::sync::{Arc, OnceLock};

use box3d_rust::group::{GroupRef, GroupShape};
use box3d_rust::group_bytes::{
    Geometries, GroupOrder, put_bytes, read_body, read_geometry, read_group, take_bytes, write_body, write_geometry,
    write_group,
};
use box3d_rust::id_free::read_world_record;
use box3d_rust::recording::{GeometryRegistry, RecBuffer, SnapReader};
use box3d_rust::shape::ShapeGeometry;
use box3d_rust::solver_set::FIRST_SLEEPING_SET;

use pe_core::ids::ObjectId;

use super::{GroupedImage, SavedGroup, SavedStatic};
use crate::error::PhysicsError;
use crate::group::BodyGroup;
use crate::player::PlayerState;
use crate::world::{BACK_NAME, JointKey, JointKind};

const MAGIC: u32 = 0x5045_4750; // "PEGP"
const VERSION: u32 = 1;

/// Why [`GroupedImage::with_part`] refused a part.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PartError {
    /// The part doesn't say what became of these objects, which touch some it does (static ones it leans on included):
    /// ask for them too.
    NotClosed(Vec<ObjectId>),
    /// The bytes are no part of a state with these settings.
    Bad(PhysicsError),
}

impl std::fmt::Display for PartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PartError::NotClosed(ids) => write!(f, "the part leaves out {} objects that belong to it", ids.len()),
            PartError::Bad(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for PartError {}

impl From<PhysicsError> for PartError {
    fn from(e: PhysicsError) -> PartError {
        PartError::Bad(e)
    }
}

fn bad(why: &'static str) -> PhysicsError {
    PhysicsError::BadImage(why)
}

fn put_id(buf: &mut RecBuffer, id: ObjectId) {
    buf.append(&id.to_u128().to_le_bytes());
}

fn take_id(r: &mut SnapReader<'_>) -> ObjectId {
    let mut b = [0; 16];
    r.copy_bytes(&mut b);
    ObjectId::from_u128(u128::from_le_bytes(b))
}

fn put_count(buf: &mut RecBuffer, n: usize) {
    buf.append_u32(u32::try_from(n).expect("a count of what one world holds"));
}

/// Ids in rising order, each once, none of them [`ObjectId::NONE`].
fn take_ids(r: &mut SnapReader<'_>) -> Option<Vec<ObjectId>> {
    take_any_order(r).filter(|ids| ids.windows(2).all(|w| w[0] < w[1]))
}

/// Ids, each once, none of them [`ObjectId::NONE`], in whatever order.
fn take_any_order(r: &mut SnapReader<'_>) -> Option<Vec<ObjectId>> {
    let ids: Vec<ObjectId> = (0..r.count(16)).map(|_| take_id(r)).collect();
    let mut once = BTreeSet::new();
    (r.ok && ids.iter().all(|id| !id.is_none() && once.insert(*id))).then_some(ids)
}

fn put_ids(buf: &mut RecBuffer, ids: &[ObjectId]) {
    put_count(buf, ids.len());
    ids.iter().for_each(|&id| put_id(buf, id));
}

fn write_saved(buf: &mut RecBuffer, g: &BodyGroup, registry: &mut GeometryRegistry) -> Option<()> {
    // The group has its static bodies and its joints as Box3D's slots go: the same group elsewhere has them otherwise.
    let in_order = |n: usize, of: &dyn Fn(usize) -> u128| {
        let mut all: Vec<usize> = (0..n).collect();
        all.sort_by_key(|&at| of(at));
        all
    };
    let by_id = in_order(g.statics.len(), &|s| g.statics[s].to_u128());
    let joints = in_order(g.joints.len(), &|j| u128::from(g.joints[j].0.0));
    let mut statics = vec![0; by_id.len()];
    by_id.iter().enumerate().for_each(|(to, &from)| statics[from] = to);
    put_ids(buf, &g.objects);
    put_ids(buf, &by_id.iter().map(|&s| g.statics[s]).collect::<Vec<_>>());
    write_group(buf, &g.image, &GroupOrder { statics: &statics, joints: &joints }, registry)?;
    for &(key, kind) in joints.iter().map(|&j| &g.joints[j]) {
        buf.append_u64(key.0);
        buf.append_u8(kind as u8);
    }
    put_count(buf, g.players.len());
    for (id, state) in &g.players {
        put_id(buf, *id);
        buf.append(&state.bytes());
    }
    Some(())
}

/// Whether every shape's name is one pe-physics gives: none, or that of a mesh's back, a mesh made right after its front. A
/// body's shapes are saved newest first, so the front is the next one here. The hash leaves names out.
fn named_well(shapes: &[GroupShape]) -> bool {
    let mesh = |s: &GroupShape| matches!(s.shape.geometry, ShapeGeometry::Mesh { .. });
    shapes.iter().enumerate().all(|(n, s)| {
        let front = || shapes.get(n + 1).is_some_and(|f| f.name.is_empty() && mesh(f));
        s.name.is_empty() || (s.name == BACK_NAME && mesh(s) && front())
    })
}

fn read_saved(r: &mut SnapReader<'_>, geometry: &Geometries, step: u64) -> Option<SavedGroup> {
    // A group lists its static bodies in the order of the world it was saved from.
    let (objects, statics) = (take_ids(r)?, take_any_order(r)?);
    let mut image = read_group(r, geometry, statics.len(), step)?;
    if objects.is_empty() || image.bodies.len() != objects.len() || !image.bodies.iter().all(|b| named_well(&b.shapes))
    {
        return None;
    }
    // Every static named is one it touches, so none can be missing from a world for nothing.
    let mut touched = vec![false; statics.len()];
    let ends = image.contacts.iter().flat_map(|c| [c.a.0, c.b.0]).chain(image.joints.iter().flat_map(|j| [j.a, j.b]));
    for end in ends {
        if let GroupRef::Static(s) = end {
            touched[s] = true;
        }
    }
    if touched.contains(&false) {
        return None;
    }
    let mut joints = Vec::with_capacity(image.joints.len());
    for _ in &image.joints {
        joints.push((JointKey(r.u64()), JointKind::from_u8(r.u8())?));
    }
    let mut players = Vec::new();
    for _ in 0..r.count(16 + PlayerState::BYTES as i32) {
        let (id, state) = (take_id(r), PlayerState::take(r.bytes(PlayerState::BYTES)?)?);
        objects.binary_search(&id).ok()?;
        players.push((id, state));
    }
    if !r.ok || !players.windows(2).all(|w| w[0].0 < w[1].0) {
        return None;
    }
    for (id, b) in objects.iter().zip(&mut image.bodies) {
        for (n, s) in (1..).zip(&mut b.shapes) {
            s.shape.canonical_key = (id.to_u128(), n);
        }
    }
    let asleep = image.bodies.iter().all(|b| b.body.set_index >= FIRST_SLEEPING_SET);
    let group = BodyGroup { objects, statics, joints, players, image };
    Some(SavedGroup {
        members: group.objects.clone(),
        asleep,
        marked: group.any_moved(),
        bytes: group.bytes(),
        digests: OnceLock::new(),
        rows: OnceLock::new(),
        group,
    })
}

/// What a part holds.
struct Part {
    world: Vec<u8>,
    state: box3d_rust::id_free::WorldRecordState,
    /// Asked for, and not in the donor's state.
    gone: Vec<ObjectId>,
    statics: Vec<(ObjectId, SavedStatic)>,
    /// By least member.
    groups: Vec<SavedGroup>,
}

impl Part {
    /// `own` is the reader's own world record.
    fn read(bytes: &[u8], own: &[u8]) -> Result<Part, PhysicsError> {
        let mut r = SnapReader::new(bytes);
        if (r.u32(), r.u32()) != (MAGIC, VERSION) {
            return Err(bad("not a part of a state in this version"));
        }
        let world = take_bytes(&mut r).ok_or(bad("a part cut short"))?.to_vec();
        let state = read_world_record(&world, own).ok_or(bad("a part of a state with other settings"))?;
        let part = Part::rest(&mut r, world, state).filter(|_| r.ok && r.cursor() == bytes.len());
        let part = part.ok_or(bad("a part that holds no state"))?;
        // Each object once, whatever it is.
        let mut named = BTreeSet::new();
        let mut keys = BTreeSet::new();
        if !part.named().all(|id| named.insert(id))
            || !part.groups.iter().flat_map(|g| &g.group.joints).all(|(key, _)| keys.insert(*key))
        {
            return Err(bad("a part that holds something twice"));
        }
        Ok(part)
    }

    fn rest(r: &mut SnapReader<'_>, world: Vec<u8>, state: box3d_rust::id_free::WorldRecordState) -> Option<Part> {
        let geometry = read_geometry(r)?;
        let gone = take_ids(r)?;
        let mut statics = Vec::new();
        for _ in 0..r.count(16) {
            let id = take_id(r);
            let body = read_body(r, &geometry, true)?;
            if id.is_none() || !named_well(&body.shapes) {
                return None;
            }
            let marked = body.shapes.iter().any(|s| s.moved);
            statics.push((
                id,
                SavedStatic { marked, digest: OnceLock::new(), row: OnceLock::new(), built: OnceLock::new(), body },
            ));
        }
        let mut groups = Vec::new();
        for _ in 0..r.count(16) {
            groups.push(read_saved(r, &geometry, state.step)?);
        }
        Some(Part { world, state, gone, statics, groups })
    }

    /// Every object it says something about.
    fn named(&self) -> impl Iterator<Item = ObjectId> + '_ {
        let statics = self.statics.iter().map(|(id, _)| *id);
        self.gone.iter().copied().chain(statics).chain(self.groups.iter().flat_map(|g| g.members.iter().copied()))
    }
}

#[cfg(feature = "test-util")]
impl GroupedImage {
    /// Test-only: this state, its group of `id` keeping the digests which that body's group has in `other`, as a damaged
    /// copy of that group would. `None` where either has no such group.
    pub fn with_digests_of(&self, id: ObjectId, other: &GroupedImage) -> Option<GroupedImage> {
        let mine = self.group_of(id)?;
        Some(self.with_damaged(mine, other.group_of(id)?, mine.group.clone()))
    }

    /// Test-only: this state, its group of `id` naming a static body that no world has, so none takes it. It keeps its
    /// digests. `None` where it has no such group.
    pub fn with_broken_group(&self, id: ObjectId) -> Option<GroupedImage> {
        let mine = self.group_of(id)?;
        let mut group = mine.group.clone();
        group.statics.push(ObjectId::NONE);
        Some(self.with_damaged(mine, mine, group))
    }

    /// `group` in place of `mine`, with `digests`' digests.
    fn with_damaged(&self, mine: &SavedGroup, digests: &SavedGroup, group: BodyGroup) -> GroupedImage {
        let wrong = SavedGroup {
            members: mine.members.clone(),
            asleep: mine.asleep,
            marked: mine.marked,
            bytes: mine.bytes,
            digests: OnceLock::from(digests.digests().to_vec()),
            rows: OnceLock::new(),
            group,
        };
        let mut damaged = self.clone();
        damaged.groups.replace(&BTreeSet::from([mine.members[0]]), vec![Arc::new(wrong)]);
        damaged
    }
}

impl GroupedImage {
    /// The part of this state that says what `ids` are, moving or static, as bytes: the groups that hold them, the static
    /// bodies among them, and which of them this state doesn't have; with the geometry their shapes use and the world's own
    /// record. Refused off the canonical rules, where there is no hash to compare the result with.
    pub fn part(&self, ids: &[ObjectId]) -> Result<Vec<u8>, PhysicsError> {
        let world = self.world.as_ref().ok_or(PhysicsError::InvalidValue("a part off the canonical rules"))?;
        let (mut leasts, mut statics, mut gone) = (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
        for &id in ids.iter().filter(|id| !id.is_none()) {
            if let Some(least) = self.groups.least_of(id) {
                leasts.insert(least);
            } else if self.statics.contains_key(&id) {
                statics.insert(id);
            } else {
                gone.insert(id);
            }
        }
        // The bodies name the geometry by its place, so they are written first and put behind it.
        let (mut registry, mut bodies) = (GeometryRegistry::new(), RecBuffer::new());
        put_ids(&mut bodies, &gone.into_iter().collect::<Vec<_>>());
        put_count(&mut bodies, statics.len());
        let compound = PhysicsError::InvalidValue("a part with a compound shape");
        for id in &statics {
            put_id(&mut bodies, *id);
            write_body(&mut bodies, &self.statics[id].body, &mut registry).ok_or(compound.clone())?;
        }
        put_count(&mut bodies, leasts.len());
        for least in &leasts {
            write_saved(&mut bodies, &self.groups[least].group, &mut registry).ok_or(compound.clone())?;
        }
        let mut out = RecBuffer::new();
        out.append_u32(MAGIC);
        out.append_u32(VERSION);
        put_bytes(&mut out, world);
        write_geometry(&mut out, &registry);
        out.append(&bodies.data);
        Ok(out.data)
    }

    /// This state with another machine's [`Self::part`] in place of its own: the objects the part names are as it has
    /// them, or gone, and the step is the part's. Everything else stays, and stays shared with this image. A group or a
    /// static that comes out as it was stays this image's own.
    ///
    /// **The result is unchecked**: compare its [`Self::physics_hash`] with the signed one before a world takes it. A
    /// static the part takes away may still have one of this image's groups leaning on it, for one: that group differs
    /// in the signed state too, so a walk that asked for all that differs has it in the part.
    pub fn with_part(&self, bytes: &[u8]) -> Result<GroupedImage, PartError> {
        let own = self.world.as_ref().ok_or(PhysicsError::InvalidValue("a part off the canonical rules"))?;
        let part = Part::read(bytes, own)?;
        let named: BTreeSet<ObjectId> = part.named().collect();
        // This image's groups with an object of the part go whole, so the part has to say what became of each member.
        let replaced: BTreeSet<ObjectId> = named.iter().filter_map(|&id| self.groups.least_of(id)).collect();
        let mut missing: BTreeSet<ObjectId> =
            replaced.iter().flat_map(|l| &self.groups[l].members).copied().filter(|m| !named.contains(m)).collect();

        let mut statics = self.statics.clone();
        let mut same_statics = true;
        let given: BTreeSet<ObjectId> = part.statics.iter().map(|(id, _)| *id).collect();
        for id in named.difference(&given) {
            same_statics &= statics.remove(id).is_none();
        }
        for (id, new) in part.statics {
            if statics.get(&id).is_none_or(|was| was.digest(id) != new.digest(id)) {
                statics.insert(id, Arc::new(new));
                same_statics = false;
            }
        }
        let leaned_on = part.groups.iter().flat_map(|g| &g.group.statics);
        missing.extend(leaned_on.filter(|s| !statics.contains_key(s)).copied());
        if !missing.is_empty() {
            return Err(PartError::NotClosed(missing.into_iter().collect()));
        }

        let new = (part.groups.into_iter())
            .map(|g| match self.groups.get(&g.members[0]) {
                Some(was) if was.members == g.members && was.digests() == g.digests() => Arc::clone(was),
                _ => Arc::new(g),
            })
            .collect();
        let mut groups = self.groups.clone();
        groups.replace(&replaced, new);
        // The part has no lists: what stays keeps its own ([`GroupedImage::with_waits`] adds what came beside it).
        let went = named.iter().filter(|id| groups.least_of(**id).is_none() && !statics.contains_key(id));
        let waits = super::both_waits(self.waits.as_ref(), went, None);
        Ok(GroupedImage {
            step: part.state.step,
            // Equal generations mean equal statics, in this process: other statics need one of their own.
            statics_gen: if same_statics { self.statics_gen } else { crate::world::fresh_gen() },
            // Nobody noted which bodies came or went from here to there, so no world may think it knows.
            bodies_gen: crate::world::fresh_gen(),
            inv_h: part.state.inv_h,
            inv_dt: part.state.inv_dt,
            end_events: part.state.end_events,
            statics,
            groups,
            couplings: None,
            waits,
            world: Some(part.world),
            last_tree: self.last_tree.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BodyDesc, BodyKind, Geometry, Mesh, PhysicsConfig, PhysicsWorld, ShapeDesc};

    /// The name of a mesh's back passes as a world saves it, and nowhere else: the hash doesn't tell one that a donor put
    /// on another shape. Red with the front looked for before the back: a body with such a mesh is refused.
    #[test]
    fn a_back_s_name_passes_only_beside_its_front() {
        let corners = [[-2.0, 0.0, -2.0], [2.0, 0.0, -2.0], [2.0, 0.0, 2.0], [-2.0, 0.0, 2.0]];
        let mesh = Mesh::new(&corners, &[[0, 3, 2], [0, 2, 1]]).unwrap();
        let shapes = [
            Geometry::Box { half_extents: [0.4; 3] },
            Geometry::Mesh { mesh, scale: [1.0; 3], both_sides: true },
            Geometry::Sphere { center: [0.0; 3], radius: 0.3 },
        ];
        let sheet = shapes.into_iter().fold(BodyDesc::new(BodyKind::Static, [0.0; 3]), |b, shape| {
            b.with_shape(ShapeDesc::new(shape).with_density(0.0))
        });
        let id = ObjectId::from_u128(7);
        let mut pw = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
        pw.add_body(id, &sheet).unwrap();
        let (image, _) = pw.save_grouped(None).unwrap();
        let saved = &image.statics[&id].body.shapes;
        let at = saved.iter().position(|s| s.name == BACK_NAME).expect("a back");
        assert_eq!(saved.len(), 4);
        assert!(named_well(saved), "as the world saved it");
        let changed = |change: &dyn Fn(&mut Vec<GroupShape>)| {
            let mut shapes = saved.clone();
            change(&mut shapes);
            named_well(&shapes)
        };
        assert!(!changed(&|s| drop(s.remove(at + 1))), "without its front");
        assert!(!changed(&|s| s.truncate(at + 1)), "nothing after it");
        assert!(!changed(&|s| s.swap(at, at + 1)), "the front first");
        assert!(!changed(&|s| s[at + 1].name = BACK_NAME.into()), "two backs");
        assert!(!changed(&|s| s[at].name = "a back".into()), "another name");
        for other in (0..4).filter(|n| ![at, at + 1].contains(n)) {
            assert!(!changed(&|s| s[other].name = BACK_NAME.into()), "on a box or a ball");
        }
    }
}
