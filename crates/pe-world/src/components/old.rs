//! Components that only older saves hold. Nothing registers them: a save's rows are read in these layouts and turned into
//! what replaced them ([`crate::convert`]). Their ids stay taken for good ([`IDS`]).

use super::*;

pub const SHAPE: ComponentId = ComponentId(4);
pub const BODY: ComponentId = ComponentId(5);
pub const APPEARANCE: ComponentId = ComponentId(7);
pub const FILE: ComponentId = ComponentId(19);
pub const PICTURE: ComponentId = ComponentId(21);
/// Every one of them. The list only grows.
pub const IDS: [ComponentId; 5] = [SHAPE, BODY, APPEARANCE, FILE, PICTURE];

/// A collision shape, at the object's own transform (3.2). Mass comes from `density` (kg per cubic metre).
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
#[repr(C)]
pub struct Shape {
    pub kind: u32,
    pub density: f32,
    pub size: [f32; 3],
    pub _pad: u32,
    pub mesh: BlobRef,
}

impl Component for Shape {
    const ID: ComponentId = SHAPE;
    const NAME: &'static str = "Shape";
    fn fields() -> Vec<FieldDesc> {
        let f = fields![Shape;
            "kind": kind, U32, 1;
            "density": density, F32, 1, "kg/m^3";
            "size": size, F32, 3, "m";
            "_pad": _pad, U32, 1;
            "mesh": mesh, SimBlobRef, 1;
        ];
        takes(f, &[("mesh", LinkType::CollisionMesh)])
    }
}

/// A rigid body (3.2): its shapes are its own `Shape` plus those of its descendants without a `Body`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
#[repr(C)]
pub struct Body {
    pub kind: u32,
    pub friction: f32,
    pub restitution: f32,
    pub linear_damping: f32,
    pub angular_damping: f32,
    pub rolling_resistance: f32,
    pub gravity_scale: f32,
    pub bullet: u8,
    pub may_sleep: u8,
    pub grabbable: u8,
    pub _pad: u8,
}

impl Component for Body {
    const ID: ComponentId = BODY;
    const NAME: &'static str = "Body";
    fn fields() -> Vec<FieldDesc> {
        fields![Body;
            "kind": kind, U32, 1;
            "friction": friction, F32, 1;
            "restitution": restitution, F32, 1;
            "linear_damping": linear_damping, F32, 1, "1/s";
            "angular_damping": angular_damping, F32, 1, "1/s";
            "rolling_resistance": rolling_resistance, F32, 1;
            "gravity_scale": gravity_scale, F32, 1;
            "bullet": bullet, Bool, 1;
            "may_sleep": may_sleep, Bool, 1;
            "grabbable": grabbable, Bool, 1;
            "_pad": _pad, U8, 1;
        ]
    }
}

/// How an object is drawn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
#[repr(C)]
pub struct Appearance {
    /// Linear RGBA.
    pub base: [f32; 4],
    pub emissive: [f32; 3],
    pub roughness: f32,
    pub metalness: f32,
    pub _pad: u32,
    pub material: BlobRef,
}

impl Component for Appearance {
    const ID: ComponentId = APPEARANCE;
    const NAME: &'static str = "Appearance";
    fn fields() -> Vec<FieldDesc> {
        let f = fields![Appearance;
            "base": base, F32, 4;
            "emissive": emissive, F32, 3;
            "roughness": roughness, F32, 1;
            "metalness": metalness, F32, 1;
            "_pad": _pad, U32, 1;
            "material": material, BlobRef, 1;
        ];
        colours(f, &["base", "emissive"])
    }
}

/// A file in the world (3.2): an object that carries one, to look at and take a copy of. Its name is the object's
/// [`Name`]. World state like [`Light`], never read by the step.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
#[repr(C)]
pub struct File {
    /// The file's manifest (blobs.md 2a), which names its chunks.
    pub content: BlobRef,
    /// The file's length in bytes, for its icon until the manifest is here; the manifest's own length is what counts.
    pub len: u64,
    /// [`file_kind`].
    pub kind: u32,
    pub _pad: u32,
}

impl Component for File {
    const ID: ComponentId = FILE;
    const NAME: &'static str = "File";
    fn fields() -> Vec<FieldDesc> {
        let f = fields![File;
            "content": content, BlobRef, 1;
            "len": len, U64, 1;
            "kind": kind, U32, 1;
            "_pad": _pad, U32, 1;
        ];
        takes(f, &[("content", LinkType::File)])
    }
}

/// [`Picture::flags`](super::Picture::flags)' bits; every other bit is 0.
pub mod picture_flags {
    /// Seen from behind too, mirrored. Clear, only from the front.
    pub const BOTH_SIDES: u32 = 1;
    /// Every defined bit.
    pub const ALL: u32 = BOTH_SIDES;
}

/// A picture on an object (3.2): drawn on the object's local XY plane, or a box's +Z face, centred, its face toward +Z.
/// World state like [`Light`], never read by the step.
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
#[repr(C)]
pub struct Picture {
    /// The picture file's manifest (blobs.md 2a).
    pub content: BlobRef,
    /// Width and height, metres, both above 0.
    pub size: [f32; 2],
    /// [`picture_flags`].
    pub flags: u32,
    pub _pad: u32,
}

impl Picture {
    /// Whether it was drawn: one with no file, no size or a flag no build knew was not.
    pub fn drew(&self) -> bool {
        let size = self.size.iter().all(|s| s.is_finite() && *s > 0.0);
        !self.content.is_none() && size && self.flags & !picture_flags::ALL == 0 && self._pad == 0
    }
}

impl Component for Picture {
    const ID: ComponentId = PICTURE;
    const NAME: &'static str = "Picture";
    fn fields() -> Vec<FieldDesc> {
        let f = fields![Picture;
            "content": content, BlobRef, 1;
            "size": size, F32, 2, "m";
            "flags": flags, U32, 1;
            "_pad": _pad, U32, 1;
        ];
        takes(f, &[("content", LinkType::Texture2D)])
    }
}
