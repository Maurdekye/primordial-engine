//! What an object looks like, what of it is solid and how it moves (world-model.md 3.2b), each a component of its own:
//! [`Renderer`], [`Collider`] and [`RigidBody`], and a material's two, [`Material`] and [`Standard`]. None of them stands
//! in for another: a renderer never draws the collider, and a collider with no renderer is invisible.
//!
//! Zero is not a component's natural state: a row of zeros is switched off, and a surface of zeros is black. A row given in
//! part is filled from `Default` ([`default_row`]).

use std::collections::BTreeMap;
use std::sync::LazyLock;

use super::*;

/// The built-in meshes ([`Renderer::mesh`]): every machine has them, so naming one needs no bytes in an edit (3.4). Their
/// bytes are only a name; the renderer knows how each is made. [`Renderer::size`] gives their dimensions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BuiltinMesh {
    /// `size` is the half extents.
    Box,
    /// `size[0]` is the radius.
    Sphere,
    /// `size[0]` is the radius, `size[1]` the half length of the segment along the local y axis.
    Capsule,
    /// A flat rectangle on the local XY plane, its face toward +Z. `size[0]` and `size[1]` are half its width and height.
    Flat,
}

/// Each built-in mesh, its bytes and their reference. The bytes are frozen: saves name them.
static BUILTIN: LazyLock<[(BuiltinMesh, &'static [u8], BlobRef); 4]> = LazyLock::new(|| {
    use BuiltinMesh::{Box, Capsule, Flat, Sphere};
    let all: [(BuiltinMesh, &'static [u8]); 4] =
        [(Box, b"pe.mesh.box"), (Sphere, b"pe.mesh.sphere"), (Capsule, b"pe.mesh.capsule"), (Flat, b"pe.mesh.flat")];
    all.map(|(m, b)| (m, b, BlobRef::of(b)))
});

impl BuiltinMesh {
    pub fn blob(self) -> BlobRef {
        BUILTIN.iter().find(|b| b.0 == self).expect("every one is listed").2
    }

    /// The built-in mesh `r` names, if it names one.
    pub fn named(r: &BlobRef) -> Option<BuiltinMesh> {
        BUILTIN.iter().find(|b| b.2 == *r).map(|b| b.0)
    }

    /// The bytes of the built-in mesh whose hash is `hash`.
    pub(crate) fn bytes(hash: &[u8; 32]) -> Option<&'static [u8]> {
        BUILTIN.iter().find(|b| b.2.hash == *hash).map(|b| b.1)
    }

    /// The mesh that draws a [`shape_kind`] primitive of the same `size`.
    pub fn of_shape(kind: u32) -> Option<BuiltinMesh> {
        match kind {
            shape_kind::BOX => Some(BuiltinMesh::Box),
            shape_kind::SPHERE => Some(BuiltinMesh::Sphere),
            shape_kind::CAPSULE => Some(BuiltinMesh::Capsule),
            _ => None,
        }
    }
}

/// The kind ([`shape_kind`]) and size an object has in a list or on a map: how it is drawn, or else its collider's. A flat
/// mesh counts as a box of no depth.
pub fn outline(drawn: Option<&Renderer>, solid: Option<&Collider>) -> Option<(u32, [f32; 3])> {
    let drawn = drawn.filter(|r| !r.mesh.is_none()).map(|r| match BuiltinMesh::named(&r.mesh) {
        Some(BuiltinMesh::Box) => (shape_kind::BOX, r.size),
        Some(BuiltinMesh::Sphere) => (shape_kind::SPHERE, r.size),
        Some(BuiltinMesh::Capsule) => (shape_kind::CAPSULE, r.size),
        Some(BuiltinMesh::Flat) => (shape_kind::BOX, [r.size[0], r.size[1], 0.0]),
        None => (shape_kind::MESH, r.size),
    });
    drawn.or_else(|| solid.map(|c| (c.kind, c.size)))
}

/// Whether an object is there at all (3.2c). Off, it and everything under it behave as though they didn't exist
/// ([`crate::switch`]). An object without one is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
pub struct Active {
    pub on: u8,
    pub _pad: [u8; 7],
    /// The object's components that are off though it is on, each as the two halves of its id, the low one first; in
    /// ascending order, and zeros after the last. Not the ones with a switch of their own ([`Active::own_switch`]).
    pub off: [u64; 2 * Active::MOST],
}

impl Active {
    /// The most components one object can have listed as off.
    pub const MOST: usize = 16;

    /// The components listed as off.
    pub fn listed(&self) -> impl Iterator<Item = ComponentId> + '_ {
        let ids = self.off.as_chunks::<2>().0.iter().map(|h| ComponentId(u128::from(h[0]) | u128::from(h[1]) << 64));
        ids.take_while(|c| c.0 != 0)
    }

    pub fn lists(&self, c: ComponentId) -> bool {
        self.listed().any(|x| x == c)
    }

    /// This with exactly `off` listed; `None` for more than [`Active::MOST`] or one that can't be ([`Active::listable`]).
    pub fn listing(self, off: impl IntoIterator<Item = ComponentId>) -> Option<Active> {
        let off: std::collections::BTreeSet<ComponentId> = off.into_iter().collect();
        if off.len() > Active::MOST || !off.iter().all(|&c| Active::listable(c)) {
            return None;
        }
        let mut a = Active { off: [0; 2 * Active::MOST], ..self };
        for (h, c) in a.off.as_chunks_mut::<2>().0.iter_mut().zip(off) {
            (h[0], h[1]) = (c.0 as u64, (c.0 >> 64) as u64);
        }
        Some(a)
    }

    /// Whether `c` has an `active` field of its own.
    pub fn own_switch(c: ComponentId) -> bool {
        [ids::RENDERER, ids::COLLIDER, ids::RIGID_BODY].contains(&c)
    }

    /// Whether `c` can be listed: a script's component, or one of the engine's that an edit may take off an object and that
    /// has no switch of its own. A protection can't: what is off stays protected (7.8).
    pub fn listable(c: ComponentId) -> bool {
        const NEVER: [ComponentId; 14] = [
            ComponentId(0),
            ComponentId::NODE,
            ComponentId::TRANSFORM,
            ids::BODY_STATE,
            ids::HAND,
            ids::PLAYER,
            ids::PLAYER_NAME,
            ids::PROTECTION,
            ids::LIMITS,
            ids::ACCESS,
            ids::INVITED,
            ids::ACTIVE,
            ids::SCRIPTS_HELD,
            ids::MADE,
        ];
        !NEVER.contains(&c) && !Active::own_switch(c)
    }

    /// The field index of the first field an edit may not write, if any: 2 a list that isn't as [`Active::listing`] writes
    /// it.
    pub fn invalid_field(&self) -> Option<u32> {
        (self.listing(self.listed()) != Some(*self)).then_some(2)
    }
}

impl Default for Active {
    fn default() -> Self {
        Active { on: 1, _pad: [0; 7], off: [0; 2 * Active::MOST] }
    }
}

impl Component for Active {
    const ID: ComponentId = ids::ACTIVE;
    const NAME: &'static str = "Active";
    fn fields() -> Vec<FieldDesc> {
        fields![Active;
            "on": on, Bool, 1;
            "_pad": _pad, U8, 7;
            "off": off, U64, 2 * Active::MOST as u32;
        ]
    }
}

/// How an object is drawn (3.2b): one mesh with one material.
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
#[repr(C)]
pub struct Renderer {
    /// A stored mesh or a built-in one ([`BuiltinMesh`]); [`BlobRef::NONE`] draws nothing.
    pub mesh: BlobRef,
    /// An object with a [`Material`]. Empty means this object's own; with none there either, plain grey.
    pub material: ObjectId,
    /// A built-in mesh's dimensions. For a stored one, the half extents of its bounds: they serve the stand-in and
    /// culling, and stretch nothing.
    pub size: [f32; 3],
    pub active: u8,
    /// Whether it casts a shadow.
    pub shadows: u8,
    pub _pad: [u8; 2],
}

impl Default for Renderer {
    fn default() -> Self {
        Renderer { mesh: BlobRef::NONE, material: ObjectId::NONE, size: [0.5; 3], active: 1, shadows: 1, _pad: [0; 2] }
    }
}

impl Component for Renderer {
    const ID: ComponentId = ids::RENDERER;
    const NAME: &'static str = "Renderer";
    fn fields() -> Vec<FieldDesc> {
        let f = fields![Renderer;
            "mesh": mesh, BlobRef, 1;
            "material": material, ObjectRef, 1;
            "size": size, F32, 3, "m";
            "active": active, Bool, 1;
            "shadows": shadows, Bool, 1;
            "_pad": _pad, U8, 2;
        ];
        takes(f, &[("mesh", LinkType::Mesh), ("material", LinkType::Material)])
    }
}

/// A solid shape at the object's own transform (3.2b). It stops things only with a [`RigidBody`] on its object or above it.
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
#[repr(C)]
pub struct Collider {
    /// The triangle mesh or the convex hull, for those kinds.
    pub mesh: BlobRef,
    /// [`shape_kind`].
    pub kind: u32,
    /// As [`shape_kind`] says for each kind.
    pub size: [f32; 3],
    /// Its own density, if `own_density` is on; otherwise its body's counts.
    pub density: f32,
    pub own_density: u8,
    pub active: u8,
    pub _pad: [u8; 2],
}

impl Default for Collider {
    fn default() -> Self {
        Collider {
            mesh: BlobRef::NONE,
            kind: shape_kind::BOX,
            size: [0.5; 3],
            density: RigidBody::DEFAULT_DENSITY,
            own_density: 0,
            active: 1,
            _pad: [0; 2],
        }
    }
}

impl Collider {
    /// The field index of the first field an edit may not write, if any: 1 an unknown kind.
    pub fn invalid_field(&self) -> Option<u32> {
        (!(shape_kind::BOX..=shape_kind::HULL).contains(&self.kind)).then_some(1)
    }

    /// The density that counts, on a body of density `body` (kg/m^3).
    pub fn density_on(&self, body: f32) -> f32 {
        if self.own_density != 0 { self.density } else { body }
    }

    /// The collider row `row` with a density of its own, `density`.
    pub(crate) fn weighing(row: &[u8], density: f32) -> Vec<u8> {
        let c: Collider = bytemuck::pod_read_unaligned(row);
        bytemuck::bytes_of(&Collider { density, own_density: 1, ..c }).to_vec()
    }
}

impl Component for Collider {
    const ID: ComponentId = ids::COLLIDER;
    const NAME: &'static str = "Collider";
    fn fields() -> Vec<FieldDesc> {
        let f = fields![Collider;
            "mesh": mesh, SimBlobRef, 1;
            "kind": kind, U32, 1;
            "size": size, F32, 3, "m";
            "density": density, F32, 1, "kg/m^3";
            "own_density": own_density, Bool, 1;
            "active": active, Bool, 1;
            "_pad": _pad, U8, 2;
        ];
        takes(f, &[("mesh", LinkType::CollisionMesh)])
    }
}

/// How an object moves (3.2b), the component named `Body`: its solid parts are its own [`Collider`] and those of its
/// descendants that have no `RigidBody` of their own. Switched off it counts as absent ([`RigidBody::on`]), so its parts
/// belong to the body above, if there is one.
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
#[repr(C)]
pub struct RigidBody {
    /// [`body_kind`].
    pub kind: u32,
    pub friction: f32,
    pub restitution: f32,
    pub linear_damping: f32,
    pub angular_damping: f32,
    pub rolling_resistance: f32,
    pub gravity_scale: f32,
    /// Of every part without one of its own.
    pub density: f32,
    pub bullet: u8,
    pub may_sleep: u8,
    pub grabbable: u8,
    pub active: u8,
}

impl RigidBody {
    /// The density of a body whose author gives none (kg/m^3): the templates' (`preset::TEMPLATE_DENSITY`), so a
    /// shape made through the API weighs what a spawned one does (api.md 5.3).
    pub const DEFAULT_DENSITY: f32 = 300.0;

    /// The game's default body (user: "everything is physics enabled by default"; api.md 5.3): what a solid object made
    /// through the API or a script gets unless its author turns physics off ([`crate::default_body`]), and what the
    /// templates carry. A body given in part is filled from it.
    pub const DYNAMIC_DEFAULT: RigidBody = RigidBody {
        kind: body_kind::DYNAMIC,
        friction: 0.6,
        restitution: 0.0,
        linear_damping: 0.1,
        angular_damping: 0.3,
        rolling_resistance: 0.05,
        gravity_scale: 1.0,
        density: RigidBody::DEFAULT_DENSITY,
        bullet: 0,
        may_sleep: 1,
        grabbable: 1,
        active: 1,
    };

    /// The default static body: a mesh's (a mesh has no mass, and never collides with another mesh), and the
    /// presets' floors, walls and course. It collides and never moves, so it has no gravity or damping, and it isn't
    /// grabbable (@coordinator-opus).
    pub const STATIC_DEFAULT: RigidBody = RigidBody {
        kind: body_kind::STATIC,
        linear_damping: 0.0,
        angular_damping: 0.0,
        rolling_resistance: 0.0,
        gravity_scale: 0.0,
        may_sleep: 0,
        grabbable: 0,
        ..RigidBody::DYNAMIC_DEFAULT
    };

    /// The default for a body of `kind`: [`RigidBody::STATIC_DEFAULT`] for a static one, otherwise
    /// [`RigidBody::DYNAMIC_DEFAULT`] with that kind.
    pub const fn default_of(kind: u32) -> RigidBody {
        if kind == body_kind::STATIC {
            RigidBody::STATIC_DEFAULT
        } else {
            RigidBody { kind, ..RigidBody::DYNAMIC_DEFAULT }
        }
    }

    /// `id`'s body, if it has one and both are switched on. Whatever asks whether an object has a body asks this: one that is
    /// off behaves in every way as if it weren't there.
    pub fn on(store: &pe_sim::SimStore, id: ObjectId) -> Option<&RigidBody> {
        crate::switch::get_on::<RigidBody>(store, id)
    }

    /// `id`'s body, if it has one whose own switch is on: whether its object is there doesn't matter to what a part weighs.
    fn own(store: &pe_sim::SimStore, id: ObjectId) -> Option<&RigidBody> {
        store.get::<RigidBody>(id).filter(|b| b.active != 0)
    }

    /// The density of the body that a part right under `id` belongs to, if there is one: `id`'s, or of the next above.
    pub(crate) fn density_at(store: &pe_sim::SimStore, id: ObjectId) -> Option<f32> {
        RigidBody::own(store, id).map(|b| b.density).or_else(|| RigidBody::density_above(store, id))
    }

    /// The density of the body `id` is under, if it is under one.
    fn density_above(store: &pe_sim::SimStore, id: ObjectId) -> Option<f32> {
        let mut at = store.parent(id);
        while let Some(x) = at {
            if let Some(b) = RigidBody::own(store, x) {
                return Some(b.density);
            }
            at = store.parent(x);
        }
        None
    }

    /// Those of `top` and what is under it whose colliders weigh what a body above `top` says, with that body's density.
    /// Somewhere else they would weigh what they find there, so what copies or takes `top` out writes it on each of them
    /// ([`Collider::weighing`]). Empty when `top` has a body itself or is under none.
    pub(crate) fn weighed_from_above(store: &pe_sim::SimStore, top: ObjectId) -> BTreeMap<ObjectId, f32> {
        let mut found = BTreeMap::new();
        if RigidBody::own(store, top).is_some() {
            return found;
        }
        let Some(density) = RigidBody::density_above(store, top) else { return found };
        let mut stack = vec![top];
        while let Some(x) = stack.pop() {
            if store.get::<Collider>(x).is_some_and(|c| c.own_density == 0) {
                found.insert(x, density);
            }
            stack.extend(store.children(x).filter(|&c| RigidBody::own(store, c).is_none()));
        }
        found
    }

    /// The field index of the first field an edit may not write, if any: 0 an unknown kind.
    pub fn invalid_field(&self) -> Option<u32> {
        (self.kind > body_kind::DYNAMIC).then_some(0)
    }
}

impl Default for RigidBody {
    fn default() -> Self {
        RigidBody::DYNAMIC_DEFAULT
    }
}

impl Component for RigidBody {
    const ID: ComponentId = ids::RIGID_BODY;
    const NAME: &'static str = "Body";
    fn fields() -> Vec<FieldDesc> {
        fields![RigidBody;
            "kind": kind, U32, 1;
            "friction": friction, F32, 1;
            "restitution": restitution, F32, 1;
            "linear_damping": linear_damping, F32, 1, "1/s";
            "angular_damping": angular_damping, F32, 1, "1/s";
            "rolling_resistance": rolling_resistance, F32, 1;
            "gravity_scale": gravity_scale, F32, 1;
            "density": density, F32, 1, "kg/m^3";
            "bullet": bullet, Bool, 1;
            "may_sleep": may_sleep, Bool, 1;
            "grabbable": grabbable, Bool, 1;
            "active": active, Bool, 1;
        ]
    }
}

/// [`Material::blend`].
pub mod blend {
    /// Alpha counts for nothing.
    pub const SOLID: u32 = 0;
    /// Below the shader's cutoff nothing is drawn, above it all is.
    pub const CUTOUT: u32 = 1;
    /// Alpha mixes it with what is behind.
    pub const BLENDED: u32 = 2;
}

/// What a surface looks like (3.2b): the shader, whose inputs are the fields of another component on the same object, and
/// what the engine must know about any shader. Any number of renderers may name one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
pub struct Material {
    /// The shader's asset id (7.9c), whose inputs are its component on the same object; zero is the built-in one, whose
    /// inputs are [`Standard`]. An id the world has no shader for draws as the built-in one, like a link to nothing.
    pub shader: [u8; 32],
    /// [`blend`].
    pub blend: u32,
    /// Draws the back of each triangle too.
    pub both_sides: u8,
    pub _pad: [u8; 3],
}

impl Material {
    /// The field index of the first field an edit may not write, if any: 1 an unknown blend.
    pub fn invalid_field(&self) -> Option<u32> {
        (self.blend > blend::BLENDED).then_some(1)
    }
}

impl Component for Material {
    const ID: ComponentId = ids::MATERIAL;
    const NAME: &'static str = "Material";
    fn fields() -> Vec<FieldDesc> {
        let f = fields![Material;
            "shader": shader, Hash, 1;
            "blend": blend, U32, 1;
            "both_sides": both_sides, Bool, 1;
            "_pad": _pad, U8, 3;
        ];
        takes(f, &[("shader", LinkType::Shader)])
    }
}

/// [`Standard::flags`](super::Standard::flags)' bits; every other bit is 0.
pub mod standard_flags {
    /// The normal map's green points down, as some tools write it.
    pub const GREEN_DOWN: u32 = 1;
    /// Pixels stay sharp up close instead of blurring together.
    pub const SHARP: u32 = 2;
    /// Past its edges a map repeats its last pixel instead of starting again.
    pub const CLAMP: u32 = 4;
    /// Every defined bit.
    pub const ALL: u32 = GREEN_DOWN | SHARP | CLAMP;
}

/// The built-in shader's inputs (3.2b). A number multiplies its map; an empty map counts as white.
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
#[repr(C)]
pub struct Standard {
    pub color_map: BlobRef,
    pub normal_map: BlobRef,
    /// Its green.
    pub roughness_map: BlobRef,
    /// Its blue.
    pub metalness_map: BlobRef,
    /// Its red.
    pub occlusion_map: BlobRef,
    pub emissive_map: BlobRef,
    /// Linear RGBA. Alpha counts only for a material that is cutout or blended.
    pub color: [f32; 4],
    pub emissive: [f32; 3],
    pub roughness: f32,
    pub metalness: f32,
    /// 1 is as the map says.
    pub normal_strength: f32,
    pub occlusion_strength: f32,
    /// For a cutout material: below this alpha nothing is drawn.
    pub cutoff: f32,
    /// How often every map repeats across the mesh's coordinates.
    pub tile: [f32; 2],
    /// How far every map is moved, in its own widths and heights.
    pub offset: [f32; 2],
    /// [`standard_flags`].
    pub flags: u32,
    /// Shows the colour as it is, whatever light falls on it.
    pub unlit: u8,
    pub _pad: [u8; 3],
}

impl Default for Standard {
    fn default() -> Self {
        Standard {
            color_map: BlobRef::NONE,
            normal_map: BlobRef::NONE,
            roughness_map: BlobRef::NONE,
            metalness_map: BlobRef::NONE,
            occlusion_map: BlobRef::NONE,
            emissive_map: BlobRef::NONE,
            color: [1.0; 4],
            emissive: [0.0; 3],
            roughness: 0.5,
            metalness: 0.0,
            normal_strength: 1.0,
            occlusion_strength: 1.0,
            cutoff: 0.5,
            tile: [1.0; 2],
            offset: [0.0; 2],
            flags: 0,
            unlit: 0,
            _pad: [0; 3],
        }
    }
}

impl Standard {
    /// The index of `flags` in the fields.
    pub const FLAGS: u32 = 15;

    /// The field index of the first field an edit may not write, if any: [`Self::FLAGS`] an undefined flag.
    pub fn invalid_field(&self) -> Option<u32> {
        (self.flags & !standard_flags::ALL != 0).then_some(Self::FLAGS)
    }
}

impl Component for Standard {
    const ID: ComponentId = ids::STANDARD;
    const NAME: &'static str = "Standard";
    fn fields() -> Vec<FieldDesc> {
        let f = fields![Standard;
            "color_map": color_map, BlobRef, 1;
            "normal_map": normal_map, BlobRef, 1;
            "roughness_map": roughness_map, BlobRef, 1;
            "metalness_map": metalness_map, BlobRef, 1;
            "occlusion_map": occlusion_map, BlobRef, 1;
            "emissive_map": emissive_map, BlobRef, 1;
            "color": color, F32, 4;
            "emissive": emissive, F32, 3;
            "roughness": roughness, F32, 1;
            "metalness": metalness, F32, 1;
            "normal_strength": normal_strength, F32, 1;
            "occlusion_strength": occlusion_strength, F32, 1;
            "cutoff": cutoff, F32, 1;
            "tile": tile, F32, 2;
            "offset": offset, F32, 2;
            "flags": flags, U32, 1;
            "unlit": unlit, Bool, 1;
            "_pad": _pad, U8, 3;
        ];
        let maps = ["color_map", "normal_map", "roughness_map", "metalness_map", "occlusion_map", "emissive_map"];
        takes(colours(f, &["color", "emissive"]), &maps.map(|m| (m, LinkType::Texture2D)))
    }
}

/// The row a component starts from when its author gives only the fields `given` names: `Default`'s, for the components
/// whose zeros mean something else. `None` for the others, which start at zero.
///
/// A number multiplies its map, so a map given without its number starts that number at 1: it shows as it is.
pub fn default_row(c: ComponentId, given: impl Fn(&str) -> bool) -> Option<Vec<u8>> {
    fn row<T: Component>(v: T) -> Option<Vec<u8>> {
        Some(bytemuck::bytes_of(&v).to_vec())
    }
    match c {
        ids::RENDERER => row(Renderer::default()),
        ids::COLLIDER => row(Collider::default()),
        ids::RIGID_BODY => row(RigidBody::default()),
        ids::ACTIVE => row(Active::default()),
        ids::STANDARD => {
            let mut s = Standard::default();
            if given("roughness_map") {
                s.roughness = 1.0;
            }
            if given("metalness_map") {
                s.metalness = 1.0;
            }
            if given("emissive_map") {
                s.emissive = [1.0; 3];
            }
            row(s)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Their layouts, which saves will freeze: described exactly, every link typed, and their defaults valid rows.
    #[test]
    fn an_object_s_components_are_described_as_they_are() {
        let all = [Renderer::desc(), Collider::desc(), RigidBody::desc(), Material::desc(), Standard::desc()];
        let sizes: Vec<_> = all.iter().map(|d| (d.id().0, d.name(), d.size())).collect();
        let want =
            [(26, "Renderer", 72), (27, "Collider", 64), (28, "Body", 36), (29, "Material", 40), (30, "Standard", 312)];
        assert_eq!(sizes, want);
        for d in &all {
            assert!(
                d.fields().iter().all(|f| f.is_link() == f.link.is_some()),
                "{}: every link says what it takes",
                d.name()
            );
            let row = default_row(d.id(), |_| false).unwrap_or_else(|| vec![0; d.size()]);
            assert_eq!(d.invalid_field(&row), None, "{}", d.name());
        }
        assert_eq!(Standard::desc().fields()[Standard::FLAGS as usize].name, "flags");
    }

    #[test]
    fn each_names_the_field_an_edit_may_not_write() {
        assert_eq!(
            [0, 1, 5, 6].map(|kind| Collider { kind, ..Collider::default() }.invalid_field()),
            [Some(1), None, None, Some(1)]
        );
        assert_eq!(
            [0, 2, 3].map(|kind| RigidBody { kind, ..RigidBody::default() }.invalid_field()),
            [None, None, Some(0)]
        );
        assert_eq!(
            [0, 2, 3].map(|blend| Material { blend, ..Material::default() }.invalid_field()),
            [None, None, Some(1)]
        );
        assert_eq!(Material { shader: [1; 32], ..Material::default() }.invalid_field(), None);
        assert_eq!(Standard { flags: 7, ..Standard::default() }.invalid_field(), None);
        assert_eq!(Standard { flags: 8, ..Standard::default() }.invalid_field(), Some(Standard::FLAGS));
    }

    /// A map given without its number shows: the numbers multiply the maps (@shader-lang).
    #[test]
    fn a_map_given_alone_shows_as_it_is() {
        let with = |map: &str| {
            let row = default_row(ids::STANDARD, |f| f == map).unwrap();
            let s: Standard = bytemuck::pod_read_unaligned(&row);
            (s.roughness, s.metalness, s.emissive[0])
        };
        assert_eq!(["", "color_map"].map(with), [(0.5, 0.0, 0.0); 2]);
        assert_eq!(
            ["roughness_map", "metalness_map", "emissive_map"].map(with),
            [(1.0, 0.0, 0.0), (0.5, 1.0, 0.0), (0.5, 0.0, 1.0)]
        );
    }

    #[test]
    fn a_part_weighs_what_its_body_says_unless_it_has_its_own_density() {
        let c = Collider { density: 700.0, ..Collider::default() };
        assert_eq!([c.density_on(50.0), Collider { own_density: 1, ..c }.density_on(50.0)], [50.0, 700.0]);
    }

    /// Every machine has the built-in meshes from the start.
    #[test]
    fn a_built_in_mesh_is_in_every_store() {
        let store = crate::BlobStore::default();
        for m in [BuiltinMesh::Box, BuiltinMesh::Sphere, BuiltinMesh::Capsule, BuiltinMesh::Flat] {
            let r = m.blob();
            assert_eq!(BuiltinMesh::named(&r), Some(m));
            assert_eq!(store.get(&r).map(|b| BlobRef::of(&b)), Some(r));
            assert!(store.get_by_hash(&r.hash).is_some());
            assert!(!crate::inline::is_carried(&r, false), "no change brings it");
        }
        assert_eq!(BuiltinMesh::of_shape(shape_kind::MESH), None);
    }
}
