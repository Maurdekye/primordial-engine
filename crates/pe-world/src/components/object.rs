//! What an object looks like, what of it is solid and how it moves (world-model.md 3.2b), each a component of its own:
//! [`Renderer`], [`Collider`] and [`RigidBody`], and a material's two, [`Material`] and [`Standard`]. None of them stands
//! in for another: a renderer never draws the collider, and a collider with no renderer is invisible.
//!
//! Zero is not a component's natural state: a row of zeros is switched off, and a surface of zeros is black. A row given in
//! part is filled from `Default` ([`default_row`]).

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
/// descendants that have no `RigidBody` of their own. Switched off, none of them is solid, it moves with its parent, and
/// it still keeps its parts from joining a body above.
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
    /// The density of a body whose author gives none (kg/m^3): the templates' (`preset::TEMPLATE_DENSITY`).
    pub const DEFAULT_DENSITY: f32 = 300.0;

    /// The default body of `kind`: [`Body::default_of`]'s values, switched on.
    pub const fn default_of(kind: u32) -> RigidBody {
        RigidBody::from_old(&Body::default_of(kind), RigidBody::DEFAULT_DENSITY)
    }

    /// A body as it was before it had a density and a switch.
    pub const fn from_old(b: &Body, density: f32) -> RigidBody {
        RigidBody {
            kind: b.kind,
            friction: b.friction,
            restitution: b.restitution,
            linear_damping: b.linear_damping,
            angular_damping: b.angular_damping,
            rolling_resistance: b.rolling_resistance,
            gravity_scale: b.gravity_scale,
            density,
            bullet: b.bullet,
            may_sleep: b.may_sleep,
            grabbable: b.grabbable,
            active: 1,
        }
    }

    /// The field index of the first field an edit may not write, if any: 0 an unknown kind.
    pub fn invalid_field(&self) -> Option<u32> {
        (self.kind > body_kind::DYNAMIC).then_some(0)
    }
}

impl Default for RigidBody {
    fn default() -> Self {
        RigidBody::default_of(body_kind::DYNAMIC)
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
    /// The shader's asset id; zero is the built-in one, whose inputs are [`Standard`]. Nothing else is accepted yet.
    pub shader: [u8; 32],
    /// [`blend`].
    pub blend: u32,
    /// Draws the back of each triangle too.
    pub both_sides: u8,
    pub _pad: [u8; 3],
}

impl Material {
    /// The field index of the first field an edit may not write, if any: 0 a shader other than the built-in one, 1 an
    /// unknown blend.
    pub fn invalid_field(&self) -> Option<u32> {
        if self.shader != [0; 32] {
            return Some(0);
        }
        (self.blend > blend::BLENDED).then_some(1)
    }
}

impl Component for Material {
    const ID: ComponentId = ids::MATERIAL;
    const NAME: &'static str = "Material";
    fn fields() -> Vec<FieldDesc> {
        fields![Material;
            "shader": shader, Hash, 1;
            "blend": blend, U32, 1;
            "both_sides": both_sides, Bool, 1;
            "_pad": _pad, U8, 3;
        ]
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

/// The row a component starts from when its author gives only some fields: `Default`'s, for the components whose zeros
/// mean something else. `None` for the others, which start at zero.
pub fn default_row(c: ComponentId) -> Option<Vec<u8>> {
    fn of<T: Component + Default>() -> Option<Vec<u8>> {
        Some(bytemuck::bytes_of(&T::default()).to_vec())
    }
    match c {
        ids::RENDERER => of::<Renderer>(),
        ids::COLLIDER => of::<Collider>(),
        ids::RIGID_BODY => of::<RigidBody>(),
        ids::STANDARD => of::<Standard>(),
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
            let row = default_row(d.id()).unwrap_or_else(|| vec![0; d.size()]);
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
        assert_eq!(Material { shader: [1; 32], ..Material::default() }.invalid_field(), Some(0));
        assert_eq!(Standard { flags: 7, ..Standard::default() }.invalid_field(), None);
        assert_eq!(Standard { flags: 8, ..Standard::default() }.invalid_field(), Some(Standard::FLAGS));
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
