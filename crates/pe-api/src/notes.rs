//! What pe-api says about a change that applies but probably isn't what its author meant (api.md 5.3.2, `notes`): never
//! a refusal. And the density a part keeps when it moves under another body.

use std::collections::{BTreeMap, HashMap};

use bytemuck::Pod;
use pe_core::ObjectId;
use pe_sim::{Component, ComponentId};
use pe_world::WorldSnapshot;
use pe_world::components::{BuiltinMesh, Collider, Renderer, RigidBody, Standard, ids};
use pe_world::edit::{Op, Target};

/// The most objects a look for a renderer visits; past it nothing is said.
const LOOK_MAX: usize = 4096;

/// A change as it goes to the world, and what is known of its objects once it has applied.
pub(crate) struct After<'a> {
    pub snap: &'a WorldSnapshot,
    pub ops: &'a [Op],
    /// Whether an object has a component when the change is done.
    pub has: &'a dyn Fn(Target, ComponentId) -> bool,
    /// The object whose rows it starts from: itself, or what a new one is a copy of.
    pub from: &'a dyn Fn(Target) -> Option<ObjectId>,
    pub name: &'a dyn Fn(Target) -> String,
}

fn index<T: Component>(field: &str) -> u16 {
    T::fields().iter().position(|f| f.name == field).expect("an engine component's own field") as u16
}

fn row<T: Component + Pod>(snap: &WorldSnapshot, o: ObjectId) -> Option<T> {
    bytemuck::try_pod_read_unaligned(snap.raw_row(o, T::ID)?).ok()
}

/// A field a change sets on its own: its object (whether that is a new one), its component and its place in it.
type FieldKey = (u128, bool, ComponentId, u16);

impl After<'_> {
    /// `added`: the objects the change gives a `Collider` by naming it.
    pub(crate) fn notes(&self, added: &[Target]) -> Vec<String> {
        let mut out = Vec::new();
        // Each field the change sets on its own, with its last value.
        let mut set: BTreeMap<FieldKey, (&Target, &[u8])> = BTreeMap::new();
        for op in self.ops {
            if let Op::SetField { id, component, field, value, .. } = op
                && let Some((k, new)) = key(id)
            {
                set.insert((k, new, *component, *field), (id, value));
            }
        }
        for (&(k, new, c, field), &(t, value)) in &set {
            let other = |c: ComponentId, f: u16| set.contains_key(&(k, new, c, f));
            let Some(from) = (self.from)(*t) else { continue };
            if c == ids::COLLIDER && field == index::<Collider>("size") {
                if !other(ids::RENDERER, index::<Renderer>("size")) && self.matched(from, value) {
                    out.push(format!(
                        "Only what is solid of {} was resized. It is still drawn at its old size: set Renderer.size too if \
                         the two should match.",
                        (self.name)(*t)
                    ));
                }
            } else if c == ids::RENDERER && field == index::<Renderer>("size") {
                if !other(ids::COLLIDER, index::<Collider>("size")) && self.matched(from, value) {
                    out.push(format!(
                        "Only what is drawn of {} was resized. It is still solid at its old size: set Collider.size too if \
                         the two should match.",
                        (self.name)(*t)
                    ));
                }
            } else if c == ids::COLLIDER && field == index::<Collider>("density") {
                let own = row::<Collider>(self.snap, from).is_some_and(|c| c.own_density != 0);
                if !own && !other(c, index::<Collider>("own_density")) {
                    out.push(format!(
                        "{}'s Collider.density counts only while own_density is on; its body's density counts now.",
                        (self.name)(*t)
                    ));
                }
            } else if c == ids::STANDARD && value.iter().any(|b| *b != 0) {
                let Some(s) = row::<Standard>(self.snap, from) else { continue };
                let numbers = [
                    ("roughness_map", "roughness", s.roughness == 0.0, "1"),
                    ("metalness_map", "metalness", s.metalness == 0.0, "1"),
                    ("emissive_map", "emissive", s.emissive == [0.0; 3], "\"#ffffff\""),
                ];
                for (map, number, zero, one) in numbers {
                    if zero && field == index::<Standard>(map) && !other(c, index::<Standard>(number)) {
                        out.push(format!(
                            "{}'s {number} is 0, so its {map} changes nothing. Set Standard.{number} to {one} to see the \
                             map as it is.",
                            (self.name)(*t)
                        ));
                    }
                }
            }
        }
        out.extend(self.unseen(added));
        out
    }

    /// Whether `o`'s renderer drew exactly its collider before, and `size` is a new size for one of them.
    fn matched(&self, o: ObjectId, size: &[u8]) -> bool {
        let (Some(c), Some(r)) = (row::<Collider>(self.snap, o), row::<Renderer>(self.snap, o)) else { return false };
        let same = BuiltinMesh::of_shape(c.kind).is_some_and(|m| m.blob() == r.mesh);
        same && c.size == r.size && c.active != 0 && r.active != 0 && bytemuck::bytes_of(&c.size) != size
    }

    /// The objects of `added` that nothing draws: neither themselves nor anything of what they were made as part of.
    fn unseen(&self, added: &[Target]) -> Option<String> {
        let mut parent: HashMap<u32, Target> = HashMap::new();
        let mut below: HashMap<(u128, bool), Vec<Target>> = HashMap::new();
        for op in self.ops {
            if let Op::Create { new, parent: p, .. } | Op::Copy { new, parent: p, .. } = op {
                parent.insert(*new, *p);
                if let Some(k) = key(p) {
                    below.entry(k).or_default().push(Target::New(*new));
                }
            }
        }
        // One answer for everything under the same top, however many parts were added there.
        let mut known: HashMap<Option<(u128, bool)>, bool> = HashMap::new();
        let mut drawn = |t: Target| {
            // The top of what this change made it part of.
            let mut top = t;
            while let Target::New(k) = top
                && let Some(p @ Target::New(_)) = parent.get(&k)
            {
                top = *p;
            }
            *known.entry(key(&top)).or_insert_with(|| {
                let (mut stack, mut seen) = (vec![top], 0);
                while let Some(x) = stack.pop() {
                    seen += 1;
                    if seen > LOOK_MAX || (self.has)(x, ids::RENDERER) {
                        return true;
                    }
                    stack.extend(key(&x).and_then(|k| below.get(&k)).into_iter().flatten().copied());
                    // What a new object is a copy of has the copy's parts.
                    stack.extend((self.from)(x).into_iter().flat_map(|o| self.snap.children(o)).map(Target::Existing));
                }
                false
            })
        };
        let unseen: Vec<Target> = added.iter().copied().filter(|t| !drawn(*t)).collect();
        match unseen[..] {
            [] => None,
            [t] => Some(format!(
                "{} is solid, but nothing draws it, so nobody can see it. Give it a Renderer if it should be seen.",
                (self.name)(t)
            )),
            _ => Some(format!(
                "{} objects are solid, but nothing draws them, so nobody can see them. Give them a Renderer if they \
                 should be seen.",
                unseen.len()
            )),
        }
    }
}

fn key(t: &Target) -> Option<(u128, bool)> {
    match t {
        Target::Existing(o) => Some((o.to_u128(), false)),
        Target::New(k) => Some((u128::from(*k), true)),
        Target::Root => None,
    }
}

/// The writes that keep what the parts of `moved` weigh when it goes under `to`: a collider without a density of its own
/// takes its body's, so under another body a wooden leg would turn to that body's stuff. Nothing if `moved` has a body
/// itself, stays in its body, or goes to one of the same density.
pub(crate) fn keep_density(snap: &WorldSnapshot, moved: ObjectId, to: Target) -> Vec<Op> {
    let has_body = |o: ObjectId| crate::edit::body_on(snap, o).is_some();
    let above = |o: Option<ObjectId>| std::iter::successors(o, |x| snap.parent(*x)).find(|x| has_body(*x));
    let Some(old) = above(snap.parent(moved)).filter(|_| !has_body(moved)) else { return Vec::new() };
    let new = match to {
        Target::Existing(p) => above(Some(p)),
        Target::New(_) | Target::Root => None,
    };
    let density = |o| row::<RigidBody>(snap, o).map(|b| b.density);
    let Some(keep) = density(old).filter(|d| new != Some(old) && new.and_then(density) != Some(*d)) else {
        return Vec::new();
    };
    let (mut ops, mut stack) = (Vec::new(), vec![moved]);
    while let Some(o) = stack.pop() {
        if row::<Collider>(snap, o).is_some_and(|c| c.own_density == 0) {
            let set = |field, value: Vec<u8>| Op::SetField {
                id: Target::Existing(o),
                component: ids::COLLIDER,
                instance: 0,
                field: index::<Collider>(field),
                value,
            };
            ops.extend([set("density", keep.to_le_bytes().to_vec()), set("own_density", vec![1])]);
        }
        stack.extend(snap.children(o).into_iter().filter(|c| !has_body(*c)));
    }
    ops
}
