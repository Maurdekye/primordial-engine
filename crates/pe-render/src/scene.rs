//! The scene renderer (render.md 6): one renderer for the window, the headset's eyes and the capture.
//!
//! - **What it draws:** each object's `Renderer`: a built-in unit mesh (sphere, box, capsule), scaled and
//!   instanced, or a stored one, lit by its material; the world's `Light`s that reach the view (lights.rs: up to 256, plus one shadow-casting
//!   directional key light).
//!   A mesh `BlobRef` is drawn as its bounding stand-in (a box inscribed in its bounding sphere) until the blob store
//!   is reachable from pe-render; that is not in M1's S5.
//! - **Camera-relative:** each frame picks an anchor, the first view's camera `Pos`. Instances are written as
//!   `object Pos − anchor Pos` (an f64 difference, then f32) along world axes; each view's matrix carries only its
//!   eye's rotation and small offset from the anchor. So both eyes share one instance upload, and no absolute
//!   coordinate reaches the GPU.
//! - **The cue** (D3, R6): an outline pass (back faces of an inflated shell, alpha-blended) and a ghost pass (the
//!   object at the pose it left, faint), after the opaque draws, in the same render pass.
//! - **Stereo:** one pass per view here. Multiview (Vulkan, both eyes in one pass) comes with pe-xr's
//!   `render_views` (render.md 16, step 3).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, mpsc};

use bytemuck::{Pod, Zeroable};
use glam::{DMat3, DQuat, DVec3, Mat4, Vec3, Vec4};
use pe_seams::idmap::IdMap;
use pe_seams::{Appearance, Blend, FrameView, Material, ObjectId, Pos, Shape, ViewFlags, ViewObject};

use crate::backdrop::{Backdrop, BackdropGpu};
use crate::camera::{Camera, ViewVolume};
use crate::custom::Part;
use crate::display::{DisplayFrame, DrawnObject};
use crate::gpu::GpuContext;
use crate::instances::{Draw, Fitted, Image, Instance, InstanceGpu, LIST_LAYOUT, Pane, Picked, Resting, ShadowBox};
use crate::kept::{Kept, KeptObject};
use crate::light_grid::{MASK_WORDS, MASKS};
use crate::light_limit::{LightMemory, Limits};
use crate::lights::{FEW_LIGHTS, FrameLights, GpuLight, MAX_LIGHTS, ViewLights};
use crate::materials::{Has, Materials};
use crate::own_looks::OwnLooks;
use crate::placements::{Drawn, Placements};
use crate::pose::{WorldPose, offset_vec};
use crate::shaders::{DepthLayout, Layouts, Mapping, ScenePipelines, Shaders, Target, Want};
use crate::simpler::Triangle;
use crate::skin::Foxes;

pub const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
pub(crate) const SHADOW_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
/// One view's uniform slot, a multiple of every adapter's uniform offset alignment (256).
const SLOT: u64 = 1536;

/// A plain grey appearance, for tests and examples ([`pe_seams::Material::PLAIN`]'s).
pub const DEFAULT_APPEARANCE: Appearance =
    Appearance { base_color: [0.7, 0.7, 0.7, 1.0], emissive: [0.0; 3], roughness: 0.6, metalness: 0.0, material: None };

/// The key light and ambient term used when the world defines no directional light.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Environment {
    /// The direction the key light travels, world axes.
    pub key_dir: [f32; 3],
    /// Linear RGB × intensity.
    pub key_color: [f32; 3],
    pub ambient: [f32; 3],
    /// The clear colour, linear RGB: a display colour (it skips the tone map), and the colour of the fog.
    pub sky: [f32; 3],
    /// Half the side of the square the key light's shadow covers, around the anchor, in metres.
    pub shadow_extent: f32,
    /// The fog's density per metre, exponential squared in the distance from the eye (0: no fog). At density `d` a
    /// surface `1/d` metres away is 63 % hidden.
    pub fog_density: f32,
    /// How much of the world the white void still hides, 0 to 1 (render.md 6, the entry): at 1 even the nearest
    /// surface is the sky's colour, at 0 the fog is `fog_density`'s. From 1 to 2 the fog closes past the void, until
    /// nothing at all shows ([`SHUT_DENSITY`]; `crate::fog`). A display effect only, set by the app.
    pub veil: f32,
}

/// The fog density at a veil of 1: a surface 0.5 m from the eye is 63 % hidden, 1.5 m away all of it. So the void
/// is white but for the player's own hands, faint in it, and as the veil lifts the fog's reach (`1 / density`)
/// grows at an even pace in its logarithm, from the hands out to the courtyard and on to the world's fog
/// (captures: at 2 cm the first half of a 4 s reveal showed nothing at all).
pub const VOID_DENSITY: f32 = 2.0;

/// The fog density at a veil of 2, the fog shut (`crate::fog`): less than 1 % of a surface 0.2 m from the eye is left,
/// so a wall beside the player doesn't jump when the world behind the fog changes. At [`VOID_DENSITY`] 85 % is.
pub const SHUT_DENSITY: f32 = 12.0;

impl Environment {
    /// The density the frame draws with: `fog_density` at no veil, [`VOID_DENSITY`] at 1, [`SHUT_DENSITY`] at 2, and
    /// between them evenly in its logarithm, so the fog moves at an even pace to the eye.
    pub fn drawn_fog_density(&self) -> f32 {
        let v = self.veil.clamp(0.0, 2.0);
        if v == 0.0 {
            return self.fog_density.max(0.0);
        }
        if v > 1.0 {
            return (VOID_DENSITY.ln() * (2.0 - v) + SHUT_DENSITY.ln() * (v - 1.0)).exp();
        }
        let base = self.fog_density.max(1e-4);
        (base.ln() * (1.0 - v) + VOID_DENSITY.ln() * v).exp()
    }
}

impl Default for Environment {
    fn default() -> Self {
        Environment {
            key_dir: [-0.4, -1.0, -0.3],
            key_color: [2.6, 2.5, 2.35],
            ambient: [0.16, 0.17, 0.2],
            sky: [0.05, 0.06, 0.08],
            shadow_extent: 12.0,
            fog_density: 0.0,
            veil: 0.0,
        }
    }
}

/// One drawable, posed.
#[derive(Clone, Debug, PartialEq)]
pub struct DrawItem {
    pub id: ObjectId,
    pub pose: WorldPose,
    pub scale: [f32; 3],
    pub shape: Shape,
    pub appearance: Appearance,
    /// The rest of its material, if that is more than the colours (materials.rs).
    pub material: Option<Arc<Material>>,
    pub radius: f32,
    /// An outline (the cue, or a capture's highlight): linear RGBA.
    pub outline: Option<[f32; 4]>,
    /// The cue's ghost: the pose the object left, and its opacity.
    pub ghost: Option<(WorldPose, f32)>,
    /// Whether it casts a shadow.
    pub shadows: bool,
}

/// A light, posed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LightItem {
    /// The object it is on, by which a view knows it from frame to frame. `NONE`: known by its place in the scene.
    pub id: ObjectId,
    pub pose: WorldPose,
    pub light: pe_seams::Light,
}

/// What one frame draws: built from a frame view (simulated poses: the capture) or from the display layer's frame.
#[derive(Clone, Debug, Default)]
pub struct Scene {
    /// The objects that stay from picture to picture (kept.rs), by id. An object is here or in the lists below, never in
    /// both. A reader that keeps the last picture's finds what changed by comparing the two ([`IdMap::diff`]).
    pub kept: IdMap<Kept>,
    pub items: Vec<DrawItem>,
    pub lights: Vec<LightItem>,
    pub environment: Environment,
    /// Drawn after the overlay, so a notice never covers them: the local player's own hands and what they hold
    /// (render.md 8.1). Lit, shadowed and depth-tested like `items`; never a ghost or an outline.
    pub front: Vec<DrawItem>,
    /// Flat textured quads drawn after `items` and before `front`, without the depth test, in order (a later one over
    /// an earlier one): the notices strip (render.md 8.1), the menus' panels and pointers (render.md 8.2).
    pub overlays: Vec<Overlay>,
    /// What objects show on their fronts (faces.rs): lit and depth-tested like the objects they are on.
    pub faces: Vec<crate::faces::FaceItem>,
    /// The players' foxes (render.md 8.5): skinned, lit, shadowed and depth-tested like `items`.
    pub avatars: Vec<crate::skin::AvatarItem>,
    /// The time that players' shaders see, seconds: from 0 to an hour, then from 0 again.
    pub time: f32,
    /// Which part of the world is there: lights go out towards its edge (edge.rs).
    pub edge: crate::edge::Edge,
    /// The lights that came with their place just now and how far each has come up, 0 to 1. Drawn so only where
    /// [`RenderSettings::fades`] is on.
    pub dawning: BTreeMap<ObjectId, f32>,
}

/// The overlay's pixels: RGBA8, sRGB-encoded colour with straight (not premultiplied) alpha, rows top first.
#[derive(Clone, Debug, PartialEq)]
pub struct OverlayImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// A textured surface in the world (render.md 8.1). The renderer uploads `image` again only when the `Arc` changes.
#[derive(Clone, Debug, PartialEq)]
pub struct Overlay {
    pub image: Arc<OverlayImage>,
    /// The centre tangent is the pose's XY plane, X to the right and Y up, front toward +Z.
    pub pose: WorldPose,
    /// Width (arc length on a curved surface) and height, in metres.
    pub size: [f32; 2],
    /// A positive radius curves the surface around a vertical axis this far along local +Z.
    /// The pose remains the centre tangent. None keeps the original flat quad.
    pub radius: Option<f32>,
    /// How much of the world behind it is out of focus, 0 (none) to 1: a soft patch as large as the surface, fading in
    /// from its edges, under every overlay (backdrop.rs).
    pub blur: f32,
}

/// Another player's head (locomotion L4b): a sphere of this radius at the view's head pose, m [I, tuning].
pub const HEAD_RADIUS: f32 = 0.11;
/// The head's look: a warm light grey, so it reads apart from the default grey of the world's objects [I, tuning].
pub const HEAD_APPEARANCE: Appearance = Appearance {
    base_color: [0.82, 0.74, 0.66, 1.0],
    emissive: [0.0; 3],
    roughness: 0.7,
    metalness: 0.0,
    material: None,
};

/// A head's draw item: id [`ObjectId::NONE`], as the hand markers, so no highlight, label or visible-list entry lands
/// on it (it names no object).
fn head_item(pose: WorldPose) -> DrawItem {
    DrawItem {
        id: ObjectId::NONE,
        pose,
        scale: [1.0; 3],
        shape: Shape::Sphere { radius: HEAD_RADIUS },
        appearance: HEAD_APPEARANCE,
        material: None,
        radius: HEAD_RADIUS,
        outline: None,
        ghost: None,
        shadows: true,
    }
}

/// What an object is drawn as, or `None` if it isn't drawn: invisible by default (the user's rule "all things that
/// do not directly render should be invisible by default"; render.md 6). Only a `Renderer` (`ViewObject::drawn`) draws,
/// with its mesh and material, whatever the object's solid shape: a collider alone (a trigger, a hand's push sphere)
/// draws nothing. A hand without a look of its own is part of its player's avatar instead, and draws as the avatar's
/// hand marker ([`crate::avatars::hand_marker`]) wherever no fox covers it (the fox removes it).
fn drawn_look(o: &pe_seams::ViewObject) -> Option<Look> {
    if let Some(d) = &o.drawn {
        return Some(Look {
            shape: d.mesh,
            appearance: appearance_of(&d.material),
            material: (!crate::materials::is_plain(&d.material)).then(|| d.material.clone()),
            radius: d.radius,
            shadows: d.shadows,
            of: d.material.source,
        });
    }
    let (member, _) = o.hand_of?;
    let (shape, appearance) = crate::avatars::hand_marker(&member);
    let largest = o.scale.into_iter().fold(0f32, |a, b| a.max(b.abs()));
    let radius = crate::avatars::HAND_MARKER_RADIUS * largest;
    Some(Look { shape, appearance, material: None, radius, shadows: true, of: None })
}

struct Look {
    shape: Shape,
    appearance: Appearance,
    material: Option<Arc<Material>>,
    /// The bounding sphere's, scaled: the view's, or for a hand the marker's own, whatever the view gives (a bare hand
    /// with no shape has radius 0).
    radius: f32,
    shadows: bool,
    /// The object whose colours these are, by which a player's own values are found ([`crate::own_looks`]).
    of: Option<ObjectId>,
}

/// A material's colours and how it shines, which a player may have their own of. The rest is in [`DrawItem::material`].
fn appearance_of(m: &pe_seams::Material) -> Appearance {
    Appearance {
        base_color: m.color,
        emissive: m.emissive,
        roughness: m.roughness,
        metalness: m.metalness,
        material: None,
    }
}

/// The local player's own body: never drawn, in VR or on the desktop, since the camera is in it (first person;
/// locomotion L4b). Other players' bodies are ordinary objects.
fn own_body(o: &pe_seams::ViewObject) -> bool {
    o.flags.contains(ViewFlags::OWN_BODY)
}

/// The cue's outline colour: a soft white, so it reads on any base colour without flashing.
const CUE_COLOR: [f32; 3] = [0.95, 0.95, 1.0];
/// A capture's highlight (`view_capture`'s `highlight`): a saturated amber, unlike the cue's soft white, linear RGBA.
pub const HIGHLIGHT_COLOR: [f32; 4] = [1.0, 0.45, 0.02, 1.0];

impl Scene {
    /// Outline these objects for a capture (`highlight`, render.md 11). Ids not in the scene are ignored: the
    /// caller reports those, since only it knows whether they exist elsewhere.
    pub fn highlight(&mut self, ids: &[ObjectId]) {
        for it in &mut self.items {
            // Id NONE names no object (the hand markers): never highlighted.
            if !it.id.is_none() && ids.contains(&it.id) {
                it.outline = Some(HIGHLIGHT_COLOR);
            }
        }
    }

    /// The view at its simulated poses, the display layer bypassed: what the world holds (render.md 11).
    pub fn simulated(view: &FrameView) -> Scene {
        let mut s = Scene::default();
        for o in view.objects.iter().filter(|o| !own_body(o)) {
            let pose = WorldPose::of(o);
            if let Some(l) = o.light {
                s.lights.push(LightItem { id: o.id, pose, light: l });
            }
            crate::faces::faces_of(o, pose, o.scale, false, &mut s.faces);
            if let Some(Look { shape, appearance, material, radius, shadows, .. }) = drawn_look(o) {
                s.items.push(DrawItem {
                    id: o.id,
                    pose,
                    scale: o.scale,
                    shape,
                    appearance,
                    material,
                    radius,
                    outline: None,
                    ghost: None,
                    shadows,
                });
            }
        }
        for h in view.heads.iter().filter(|h| !h.own) {
            s.items.push(head_item(WorldPose { pos: h.pos, rot: crate::pose::quat(h.rotation) }));
        }
        s
    }

    /// The view at the display layer's drawn poses, with its cues.
    pub fn displayed(view: &FrameView, frame: &DisplayFrame) -> Scene {
        Scene::displayed_to(view, frame, &OwnLooks::new(), &Placements::default())
    }

    /// [`Scene::displayed`] as the local player sees it: with `own`, their own values of per-player fields, in place of
    /// the shared ones. A field of a component the object lacks draws nothing.
    ///
    /// `placed` moves objects in this picture alone (logic.md 7.5): `frame`, which pointing and touch read, keeps where
    /// they are.
    pub fn displayed_to(view: &FrameView, frame: &DisplayFrame, own: &OwnLooks, placed: &Placements) -> Scene {
        let mut s = Scene::default();
        let placed = placed.resolve(view, frame);
        for d in &frame.all(view) {
            let Some(o) = view.object(d.id) else { continue };
            let Drew { object, front } = Scene::draw(o, d, own, placed.get(&d.id));
            s.push(object, front);
        }
        s.push_heads(frame);
        s
    }

    /// What `o` draws, drawn as `d`: with the local player's own values, and where `moved` puts it.
    pub(crate) fn draw(o: &ViewObject, d: &DrawnObject, own: &OwnLooks, moved: Option<&Drawn>) -> Drew {
        let mut object = KeptObject::default();
        // The own hands and what they hold: never under a notice (render.md 8.1).
        let front = o.flags.contains(ViewFlags::OWN_HAND) || o.flags.contains(ViewFlags::HELD_LOCAL);
        if own_body(o) {
            return Drew { object, front };
        }
        let mine = own.get(&o.id);
        let (pose, factor) = moved.map_or((d.pose, [1.0; 3]), |p| (p.pose, p.scale.as_vec3().to_array()));
        let scale = std::array::from_fn(|k| (o.scale[k] * factor[k]).min(f32::MAX));
        object.light = o.light.map(|l| LightItem { id: o.id, pose, light: mine.map_or(l, |m| m.light(l)) });
        crate::faces::faces_of(o, pose, scale, front, &mut object.faces);
        object.item = drawn_look(o).map(|Look { shape, appearance, material, radius, shadows, of }| {
            // A material's own values show on everything that uses it.
            let own_look = of.and_then(|id| own.get(&id));
            // The own hands and what they hold have neither an outline nor a ghost.
            let cue = d.cue.filter(|_| !front);
            DrawItem {
                id: o.id,
                pose,
                scale,
                shape,
                appearance: own_look.map_or(appearance, |l| l.appearance(appearance)),
                material: match own_look {
                    Some(l) => material.map(|m| l.material(m)),
                    None => material,
                },
                radius: (radius * factor.into_iter().fold(0.0, f32::max)).min(f32::MAX),
                outline: cue.map(|c| [CUE_COLOR[0], CUE_COLOR[1], CUE_COLOR[2], c.outline]),
                // A placed object wasn't drawn where the ghost would be.
                ghost: cue.filter(|c| c.ghost_alpha > 0.0 && moved.is_none()).map(|c| (c.ghost, c.ghost_alpha)),
                shadows,
            }
        });
        Drew { object, front }
    }

    /// Into the lists, rather than [`Scene::kept`].
    pub(crate) fn push(&mut self, object: KeptObject, front: bool) {
        self.lights.extend(object.light);
        self.faces.extend(object.faces);
        if front { &mut self.front } else { &mut self.items }.extend(object.item);
    }

    /// The other players' heads.
    pub(crate) fn push_heads(&mut self, frame: &DisplayFrame) {
        self.items.extend(frame.heads.iter().map(|h| head_item(h.pose)));
    }

    /// The same picture with everything in its lists and nothing kept. This goes over every object drawn.
    pub fn flat(&self) -> Scene {
        let mut s = Scene { kept: IdMap::new(), ..self.clone() };
        for (_, o) in self.kept.iter().filter(|(_, o)| o.passing != crate::kept::Passing::Leaves) {
            s.push(o.clone().take(), false);
        }
        // As they are built from nothing: the first directional light in this order is the key.
        s.lights.sort_by_key(|l| l.id);
        s
    }
}

/// What [`Scene::draw`] gives.
pub(crate) struct Drew {
    pub object: KeptObject,
    /// Drawn with the player's own hands ([`Scene::front`]).
    pub front: bool,
}

/// One view to draw: a camera and the colour target it draws into.
pub struct EyeView<'a> {
    pub camera: Camera,
    pub color: &'a wgpu::TextureView,
    pub format: wgpu::TextureFormat,
    pub size: [u32; 2],
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RenderSettings {
    /// 4 on the desktop; in VR the render scale controller lowers it (render.md 10).
    pub msaa: u32,
    /// The key light's shadow map side (2048 [I]); 0 turns shadows off.
    pub shadow_size: u32,
    /// The outline's width per metre of distance from the eye.
    pub outline_width: f32,
    /// Draw both eyes in one multiview pass where the device can (render.md 5); false forces one pass per eye.
    pub multiview: bool,
    /// The most lights a view is drawn with besides the key light, never more than 256 (lights.rs).
    pub max_lights: u32,
    /// The most lights an average pixel of a view is shaded with besides the key light (light_limit.rs). Lights that
    /// overlap past it fade out, the weakest first; a slow machine can lower it.
    pub max_light_load: u32,
    /// Draw what is far away from simpler models (render.md 6, "Far things"); false draws all of it in full, to compare.
    pub simplify: bool,
    /// What comes into view or leaves it with its place fades ([`crate::kept::Passing`]); false shows or removes it at once.
    pub fades: bool,
}

impl Default for RenderSettings {
    fn default() -> Self {
        RenderSettings {
            msaa: 4,
            shadow_size: 2048,
            outline_width: 0.004,
            multiview: true,
            max_lights: MAX_LIGHTS as u32,
            max_light_load: 16,
            simplify: true,
            fades: false,
        }
    }
}

/// One frame's numbers (render.md 13).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FrameStats {
    pub views: u32,
    pub instances: u32,
    /// Those of them from the kept world, the regions of the world looked into for them, and how many of its records
    /// were written: none while it rests.
    pub kept: u32,
    pub regions: u32,
    pub kept_written: u32,
    /// In how many writes those and the rolling check's went to the card.
    pub kept_writes: u32,
    /// Kept objects the renderer held otherwise than they are, found by its rolling check: each is a bug.
    pub kept_wrong: u32,
    /// It found some a second time, so every picture lists all of them anew.
    pub kept_off: bool,
    /// The triangles of the kept world's items, in each view.
    pub kept_triangles: u64,
    /// The far cells drawn as one simplified model each.
    pub stand_ins: u32,
    /// Skinned avatars drawn (render.md 8.5): one instanced draw for all of them.
    pub avatars: u32,
    pub draws: u32,
    /// The lights shaded with, the key light included: the most in any one view.
    pub lights: u32,
    /// Lights that could reach a view but were left out by its limits ([`RenderSettings::max_light_load`]): the most in
    /// any one view.
    pub lights_left_out: u32,
    /// The lights an average pixel was shaded with, at most, without the key light: the most in any one view, and 0
    /// when there were too few to measure.
    pub light_load: f32,
    pub cpu_record_ms: f64,
    /// Parts of `cpu_record_ms`, for finding a CPU stall in the driver: reading back an earlier frame's GPU time
    /// (`harvest_ms`), building the scene's buffers and overlay textures (`prepare_ms`) and `queue.submit` itself
    /// (`submit_ms`). The rest is recording the passes and finishing the encoder.
    pub harvest_ms: f64,
    pub prepare_ms: f64,
    pub submit_ms: f64,
    /// Overlay images that needed a new texture this frame, and those written into a slot's texture of the same size
    /// (an image already shown is drawn as it is).
    pub overlay_uploads: u32,
    pub overlay_writes: u32,
    /// A GPU time that arrived during this call: an earlier frame's, usually one or two frames back. `None` when no
    /// new reading arrived (each reading is reported once, review L4), and always on an adapter without timestamp
    /// queries. Captures are not timed.
    pub gpu_ms: Option<f64>,
}

/// Frames whose timestamps can be in flight at once. A frame finding its slot still mapping goes untimed.
const TIMER_RING: usize = 3;

/// GPU timestamps around a frame's passes, read back without ever blocking (render.md 10).
struct GpuTimer {
    set: wgpu::QuerySet,
    resolve: wgpu::Buffer,
    slots: Vec<TimerSlot>,
    next: usize,
    frame: u64,
    /// Nanoseconds per timestamp tick.
    period_ns: f64,
    /// The newest reading: (frame number, milliseconds).
    latest: Option<(u64, f64)>,
}

struct TimerSlot {
    buf: wgpu::Buffer,
    /// 0 free, 1 mapping, 2 mapped.
    state: std::sync::Arc<std::sync::atomic::AtomicU8>,
    frame: u64,
}

impl GpuTimer {
    fn new(ctx: &GpuContext) -> Option<GpuTimer> {
        if !ctx.device.features().contains(wgpu::Features::TIMESTAMP_QUERY) {
            return None;
        }
        let d = &ctx.device;
        let set = d.create_query_set(&wgpu::QuerySetDescriptor {
            label: Some("frame timestamps"),
            ty: wgpu::QueryType::Timestamp,
            // One spare: after a pass for both eyes Mesa's software driver (lavapipe, 26.2.4) writes the pass's end
            // twice, the second time into the query after it, and crashed on the last slot's.
            count: 2 * TIMER_RING as u32 + 1,
        });
        let size = wgpu::QUERY_RESOLVE_BUFFER_ALIGNMENT * TIMER_RING as u64;
        let resolve = d.create_buffer(&wgpu::BufferDescriptor {
            label: Some("timestamp resolve"),
            size,
            usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let slots = (0..TIMER_RING)
            .map(|_| TimerSlot {
                buf: d.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("timestamp readback"),
                    size: 16,
                    usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                }),
                state: Default::default(),
                frame: 0,
            })
            .collect();
        Some(GpuTimer {
            set,
            resolve,
            slots,
            next: 0,
            frame: 0,
            period_ns: ctx.queue.get_timestamp_period() as f64,
            latest: None,
        })
    }

    /// Collect every reading that has arrived; never waits. Returns the newest of them.
    fn harvest(&mut self, queue: &wgpu::Queue) -> Option<f64> {
        let before = self.latest;
        use std::sync::atomic::Ordering;
        crate::gpu::tend(queue);
        for s in &mut self.slots {
            if s.state.load(Ordering::Acquire) != 2 {
                continue;
            }
            let ticks: Option<[u64; 2]> =
                s.buf.slice(..).get_mapped_range().ok().map(|d| bytemuck::pod_read_unaligned(&d[..16]));
            s.buf.unmap();
            s.state.store(0, Ordering::Release);
            // An end before the start (a reset counter, or a pass the driver reordered) is no reading.
            let Some(ticks) = ticks else { continue };
            if ticks[1] >= ticks[0] && self.latest.is_none_or(|(f, _)| s.frame > f) {
                self.latest = Some((s.frame, (ticks[1] - ticks[0]) as f64 * self.period_ns / 1e6));
            }
        }
        (self.latest != before).then_some(self.latest).flatten().map(|(_, ms)| ms)
    }

    /// The slot this frame writes, if one is free.
    fn begin(&mut self) -> Option<usize> {
        let i = self.next;
        (self.slots[i].state.load(std::sync::atomic::Ordering::Acquire) == 0).then_some(i)
    }

    fn writes(&self, slot: usize, first: bool, last: bool) -> Option<wgpu::RenderPassTimestampWrites<'_>> {
        (first || last).then(|| wgpu::RenderPassTimestampWrites {
            query_set: &self.set,
            beginning_of_pass_write_index: first.then_some(2 * slot as u32),
            end_of_pass_write_index: last.then_some(2 * slot as u32 + 1),
        })
    }

    fn resolve(&self, enc: &mut wgpu::CommandEncoder, slot: usize) {
        let q = 2 * slot as u32;
        let at = wgpu::QUERY_RESOLVE_BUFFER_ALIGNMENT * slot as u64;
        enc.resolve_query_set(&self.set, q..q + 2, &self.resolve, at);
        enc.copy_buffer_to_buffer(&self.resolve, at, &self.slots[slot].buf, 0, 16);
    }

    /// After the frame's submit: map the slot's readback.
    fn submitted(&mut self, slot: usize) {
        use std::sync::atomic::Ordering;
        self.frame += 1;
        let s = &mut self.slots[slot];
        s.frame = self.frame;
        s.state.store(1, Ordering::Release);
        let state = s.state.clone();
        s.buf
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |r| state.store(if r.is_ok() { 2 } else { 0 }, Ordering::Release));
        self.next = (slot + 1) % TIMER_RING;
    }
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Vertex {
    pos: [f32; 3],
    normal: [f32; 3],
}

/// What a vertex has for a material (materials.rs), in a buffer of its own that nothing plain is drawn with.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Extra {
    uv: [f32; 2],
    /// As [`pe_mesh::DisplayMesh::tangents`]; zeros where there are none.
    tangent: [f32; 4],
    colour: [u8; 4],
}

impl Extra {
    const NONE: Extra = Extra { uv: [0.0; 2], tangent: [0.0; 4], colour: [255; 4] };
}

pub(crate) const EXTRA_LAYOUT: wgpu::VertexBufferLayout<'static> = wgpu::VertexBufferLayout {
    array_stride: std::mem::size_of::<Extra>() as u64,
    step_mode: wgpu::VertexStepMode::Vertex,
    attributes: &wgpu::vertex_attr_array![3 => Float32x2, 4 => Float32x4, 5 => Unorm8x4],
};

/// A mesh to upload: its vertices, what a material needs of each or nothing, and its triangles' corners.
struct Made {
    v: Vec<Vertex>,
    extra: Vec<Extra>,
    i: Vec<u32>,
}

impl Made {
    /// Mirrored, each triangle's winding is reversed, so its front still faces out once a mirroring scale has turned it
    /// over.
    fn wound(mut self, mirrored: bool) -> Made {
        if mirrored {
            self.i.as_chunks_mut::<3>().0.iter_mut().for_each(|t| t.swap(1, 2));
        }
        self
    }
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Globals {
    /// Per view: multiview's two eyes, or `[0]` alone in single-view (scene.wgsl).
    view_proj: [[[f32; 4]; 4]; 2],
    light_vp: [[f32; 4]; 4],
    eye: [[f32; 4]; 2],
    key_dir: [f32; 4],
    key_color: [f32; 4],
    ambient: [f32; 4],
    counts: [u32; 4],
    lights: [GpuLight; FEW_LIGHTS],
    /// The light grid (lit.wgsl), for a view with more lights than those.
    grid: [[f32; 4]; 3],
    grid_slices: [f32; 4],
    grid_at: [u32; 4],
    /// The sky's colour and the fog's drawn density (lit.wgsl, `fog_amount`).
    fog: [f32; 4],
}

const _: () = assert!(std::mem::size_of::<Globals>() as u64 <= SLOT);

/// Which triangles. Each with whether they are mirrored (their winding reversed), for an instance whose scale mirrors it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum MeshKey {
    Sphere(bool),
    Box(bool),
    /// The box drawn for a mesh file that isn't here, or can't be read.
    Bounds,
    /// The unit square in the XY plane: a flat rectangle, and what a face is drawn on (faces.rs).
    Square(bool),
    /// A unit-radius capsule whose half-height is this many 64ths of its radius.
    Capsule(u32, bool),
    /// A mesh blob's own triangles (mesh.rs).
    Blob(pe_seams::BlobRef, bool),
}

/// How long a mesh blob's upload is kept after it was last drawn, counted in the renderer's prepares (every drawn
/// frame, eye pass and capture): about 10 s of frames at 90 Hz, less while captures are drawn too.
const MESH_KEEP_FRAMES: u64 = 900;
/// How many of the uploaded mesh files each frame looks at, to forget the unused.
const MESHES_LOOKED_AT: usize = 16;

/// When each uploaded mesh file was last drawn, by frame.
#[derive(Default)]
struct MeshUse {
    at: BTreeMap<MeshKey, u64>,
    /// The one looked at last.
    last: Option<MeshKey>,
}

impl MeshUse {
    /// Look at the next few, going round, so a frame costs the same however many files the world has. Returns, and
    /// forgets, those not drawn for [`MESH_KEEP_FRAMES`]. `drawn`: whether the kept world draws it, in view or not. One
    /// it stops drawing is kept for that long from when it was last looked at, so for less if there are thousands.
    fn unused(&mut self, now: u64, drawn: impl Fn(&MeshKey) -> bool) -> Vec<MeshKey> {
        use std::ops::Bound::{Excluded, Unbounded};
        let mut stale = Vec::new();
        for _ in 0..self.at.len().min(MESHES_LOOKED_AT) {
            let after = self.last.map_or(Unbounded, Excluded);
            let next = self.at.range((after, Unbounded)).next().or_else(|| self.at.iter().next());
            let Some((&key, &at)) = next else { break };
            self.last = Some(key);
            if drawn(&key) {
                self.at.insert(key, now);
            } else if now - at > MESH_KEEP_FRAMES {
                self.at.remove(&key);
                stale.push(key);
            }
        }
        stale
    }
}

/// How many bytes of mesh blobs one frame reads and uploads itself, so a small mesh is there in the frame that first
/// needs it. The rest go to [`MeshLoader`]: a 16 MiB mesh would hold a frame up for many milliseconds.
const MESH_BYTES_AT_ONCE: usize = 128 << 10;

/// Reads and uploads mesh blobs on a thread of its own. Until one is done, its objects draw as stand-ins.
struct MeshLoader {
    /// To the thread, started by the first mesh; it ends when this is dropped.
    ask: Option<mpsc::Sender<(MeshKey, Arc<[u8]>)>>,
    loaded: (mpsc::Sender<LoadedMesh>, mpsc::Receiver<LoadedMesh>),
    /// Asked for and not back yet.
    waiting: BTreeSet<MeshKey>,
}

type LoadedMesh = (MeshKey, Result<Loaded, crate::mesh::MeshError>);

/// An uploaded mesh, and as it was read, to make its simpler versions from.
type Loaded = (Mesh, crate::mesh::DrawnMesh);

impl MeshLoader {
    fn new() -> MeshLoader {
        MeshLoader { ask: None, loaded: mpsc::channel(), waiting: BTreeSet::new() }
    }

    /// Hands the thread a mesh to load. Gives the bytes back when there is no thread to do it.
    fn load(&mut self, device: &wgpu::Device, key: MeshKey, bytes: Arc<[u8]>) -> Result<(), Arc<[u8]>> {
        let ask = self.ask.get_or_insert_with(|| {
            let (tx, rx) = mpsc::channel::<(MeshKey, Arc<[u8]>)>();
            let (device, back) = (device.clone(), self.loaded.0.clone());
            let run = move || {
                for (key, bytes) in rx {
                    if back.send((key, load_mesh(&device, key, &bytes))).is_err() {
                        return;
                    }
                }
            };
            // Without the thread the receiver is gone, and every send below gives its bytes back.
            let _ = std::thread::Builder::new().name("pe-render meshes".into()).spawn(run);
            tx
        });
        ask.send((key, bytes)).map_err(|mpsc::SendError((_, bytes))| bytes)?;
        self.waiting.insert(key);
        Ok(())
    }
}

/// Reads a mesh blob and uploads it.
fn load_mesh(device: &wgpu::Device, key: MeshKey, bytes: &[u8]) -> Result<Loaded, crate::mesh::MeshError> {
    let read = crate::mesh::read_drawn(bytes)?;
    let has = Has { uv: !read.uv.is_empty(), colours: !read.colours.is_empty() };
    Ok((upload(device, &drawn_vertices(&read, matches!(key, MeshKey::Blob(_, true))), has), read))
}

struct Mesh {
    full: Triangles,
    /// Versions with fewer triangles, for when it is far away, the finest first. Each with how far it is from the full
    /// one at most, as a part of `reach`.
    simpler: Vec<(f32, Triangles)>,
    /// How far its vertices reach from its middle, along each axis and at all.
    extent: Vec3,
    reach: f32,
    /// The middle of the box round it.
    middle: Vec3,
    has: Has,
    /// The average of its own colours, white without.
    tint: [f32; 3],
}

/// A mesh's triangles and simpler versions of them, each with how far it is from the first, as a part of its radius.
type Models = Vec<(f32, Arc<[Triangle]>)>;

/// What was made on the simplifying thread.
enum Simplified {
    Mesh(MeshKey, Vec<(f32, crate::mesh::FlatMesh)>, Models),
    Cell(crate::instances::CellId, crate::far::StandIn),
}

struct Triangles {
    vb: wgpu::Buffer,
    ib: wgpu::Buffer,
    /// How many corners its triangles have, and how many vertices there are.
    n: u32,
    vertices: u32,
    /// Its [`Extra`]s. A mesh without any gets blank ones when a material first needs them.
    extra: Option<wgpu::Buffer>,
}

impl Triangles {
    /// Draw these instances with the pipeline that is set.
    fn draw(&self, rp: &mut wgpu::RenderPass<'_>, instances: std::ops::Range<u32>) {
        rp.set_vertex_buffer(0, self.vb.slice(..));
        rp.set_index_buffer(self.ib.slice(..), wgpu::IndexFormat::Uint32);
        rp.draw_indexed(0..self.n, 0, instances);
    }
}

/// How far a simpler model's surface may lie from the real one's, in pixels.
const UNSEEN_PX: f64 = 0.5;

impl Mesh {
    /// The simplest version that still looks the same when it covers this many pixels from its middle: 0 is the full
    /// one.
    fn version(&self, px: f64) -> u8 {
        self.simpler.iter().take_while(|(off, _)| f64::from(*off) * px <= UNSEEN_PX).count() as u8
    }

    fn triangles(&self, version: u8) -> &Triangles {
        usize::from(version).checked_sub(1).map_or(&self.full, |k| &self.simpler[k].1)
    }
}

/// The overlay's uniform: its anchored model matrix, size included.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct OverlayUniform {
    model: [[f32; 4]; 4],
    // Total angle, strip count, width over height, and how much the world behind it is blurred.
    arc: [f32; 4],
}

/// The overlays' GPU side: the layout and the sampler, and a slot per overlay drawn (the most in one frame so far).
struct OverlayGpu {
    bgl: wgpu::BindGroupLayout,
    layout: wgpu::PipelineLayout,
    /// The blurred patches': the overlays' groups, then the blurred world.
    backdrop_layout: wgpu::PipelineLayout,
    sampler: wgpu::Sampler,
    slots: Vec<OverlaySlot>,
    /// This frame's overlays, in drawing order, as indices into `slots`.
    order: Vec<usize>,
}

/// One overlay's uniform, and the image it shows with its texture and bind group.
struct OverlaySlot {
    vertices: u32,
    /// Whether the world behind it is blurred.
    blur: bool,
    uniform: wgpu::Buffer,
    current: Option<SlotImage>,
}

struct SlotImage {
    image: Arc<OverlayImage>,
    texture: wgpu::Texture,
    bind: wgpu::BindGroup,
}

/// Bind group 1, which every lit pipeline reads (lit.wgsl): the key light's shadow map, and the lights and masks of the
/// views shaded through a light grid.
struct Lighting {
    bgl: wgpu::BindGroupLayout,
    shadow_view: wgpu::TextureView,
    sampler: wgpu::Sampler,
    lights: wgpu::Buffer,
    masks: wgpu::Buffer,
    /// How many views the two buffers have room for.
    views: u64,
    bind: wgpu::BindGroup,
}

/// One view's block of [`Lighting::lights`] and of [`Lighting::masks`], in bytes.
const LIGHTS_BLOCK: u64 = (MAX_LIGHTS * std::mem::size_of::<GpuLight>()) as u64;
const MASKS_BLOCK: u64 = (MASKS * MASK_WORDS * 4) as u64;

struct Targets {
    size: [u32; 2],
    samples: u32,
    format: wgpu::TextureFormat,
    layers: u32,
    sampled_depth: bool,
    msaa_color: Option<wgpu::TextureView>,
    depth: wgpu::TextureView,
    /// Each layer of the depth, as a 2D view (the headset's depth resolve reads them).
    depth_layers: Vec<wgpu::TextureView>,
}

/// The renderer. Owns its GPU resources; a lost context is handled by building a new `Renderer` on the new
/// context (the display layer's state lives outside it, so nothing jumps; render.md 4).
pub struct Renderer {
    ctx: GpuContext,
    settings: RenderSettings,
    layouts: Layouts,
    /// What is made from the shader files (shaders.rs).
    shaders: Shaders,
    /// Makes `shaders` again when a file changes, in a development build that watches them (reload.rs).
    #[cfg(any(test, feature = "shader-reload"))]
    follower: crate::reload::Follower,
    meshes: BTreeMap<MeshKey, Mesh>,
    /// Where mesh blobs are read from (mesh.rs); none until the app sets one, and then meshes draw as stand-ins.
    mesh_source: Option<Arc<dyn crate::mesh::MeshSource>>,
    /// Mesh blobs that can't be read, and why: drawn as stand-ins, never read again.
    bad_meshes: BTreeMap<pe_seams::BlobRef, crate::mesh::MeshError>,
    /// Makes the simpler versions of mesh blobs, and the stand-ins of far cells.
    simplifying: crate::simpler::Background<Simplified>,
    /// The meshes' triangles for those stand-ins, as [`Mesh::simpler`]: the full ones first, then simpler ones.
    models: BTreeMap<MeshKey, Models>,
    started: std::time::Instant,
    clock: Option<std::time::Duration>,
    /// The frame each mesh blob's upload was last drawn in, by frame count.
    mesh_used: MeshUse,
    mesh_loader: MeshLoader,
    /// What is left of [`MESH_BYTES_AT_ONCE`] in this frame.
    mesh_bytes_left: usize,
    frames: u64,
    globals: wgpu::Buffer,
    globals_slots: u64,
    lighting: Lighting,
    instances: InstanceGpu,
    /// The kept world, as far as this renderer has followed it.
    resting: Resting,
    targets: Vec<Targets>,
    backdrop_gpu: BackdropGpu,
    /// The blurred worlds behind the menu, as `targets`, each made when one is first drawn (backdrop.rs).
    backdrops: Vec<Option<Backdrop>>,
    timer: Option<GpuTimer>,
    overlay: OverlayGpu,
    /// The pictures and cards on objects (faces.rs).
    faces: crate::faces::FaceGpu,
    /// The materials beyond plain colours, and what makes their pipelines.
    materials: Materials,
    mapping: Mapping,
    customs: crate::custom::Customs,
    images: crate::images::Images,
    /// The skinned avatars (skin.rs).
    skin: crate::skin::SkinGpu,
    /// Each view's lights in its last frame: the headset's, then the other views' by their place.
    light_memory: Vec<LightMemory>,
    /// Shade every pixel with every light, grid or no grid: the image the grid's must equal.
    #[cfg(test)]
    every_light_everywhere: bool,
    /// Captures remember their lights as a view does, in frames of this length.
    #[cfg(test)]
    capture_frame: Option<std::time::Duration>,
}

impl Lighting {
    fn new(device: &wgpu::Device, shadow_size: u32) -> Lighting {
        let entry = |binding, ty| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty,
            count: None,
        };
        let storage = |size| wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only: true },
            has_dynamic_offset: false,
            min_binding_size: wgpu::BufferSize::new(size),
        };
        let shadow = wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Depth,
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        };
        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("lighting"),
            entries: &[
                entry(0, shadow),
                entry(1, wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Comparison)),
                entry(2, storage(std::mem::size_of::<GpuLight>() as u64)),
                entry(3, storage(4)),
            ],
        });
        let shadow_view = device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("shadow map"),
                size: wgpu::Extent3d { width: shadow_size, height: shadow_size, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: SHADOW_FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
            .create_view(&Default::default());
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("shadow"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            compare: Some(wgpu::CompareFunction::LessEqual),
            ..Default::default()
        });
        let views = 1;
        let buffers = Self::buffers(device, views);
        let bind = Self::bind(device, &bgl, &shadow_view, &sampler, &buffers);
        let (lights, masks) = buffers;
        Lighting { bgl, shadow_view, sampler, lights, masks, views, bind }
    }

    /// The lights' and the masks' buffers, with a block each for `views` views.
    fn buffers(device: &wgpu::Device, views: u64) -> (wgpu::Buffer, wgpu::Buffer) {
        let make = |label, size| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        (make("lights", views * LIGHTS_BLOCK), make("light masks", views * MASKS_BLOCK))
    }

    fn bind(
        device: &wgpu::Device,
        bgl: &wgpu::BindGroupLayout,
        shadow_view: &wgpu::TextureView,
        sampler: &wgpu::Sampler,
        (lights, masks): &(wgpu::Buffer, wgpu::Buffer),
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("lighting"),
            layout: bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(shadow_view) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(sampler) },
                wgpu::BindGroupEntry { binding: 2, resource: lights.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: masks.as_entire_binding() },
            ],
        })
    }

    /// Room for `views` views. Called before any view writes its block: growing starts the buffers afresh.
    fn ensure_views(&mut self, device: &wgpu::Device, views: u64) {
        if views > self.views {
            self.views = views.next_power_of_two();
            let buffers = Self::buffers(device, self.views);
            self.bind = Self::bind(device, &self.bgl, &self.shadow_view, &self.sampler, &buffers);
            (self.lights, self.masks) = buffers;
        }
    }

    /// Upload view `slot`'s lights and masks, if it has a grid.
    fn write(&self, queue: &wgpu::Queue, slot: u64, v: &ViewLights) {
        if let Some(grid) = &v.grid {
            queue.write_buffer(&self.lights, slot * LIGHTS_BLOCK, bytemuck::cast_slice(&v.lights));
            queue.write_buffer(&self.masks, slot * MASKS_BLOCK, bytemuck::cast_slice(&grid.masks));
        }
    }
}

impl Renderer {
    pub fn new(ctx: GpuContext, settings: RenderSettings) -> Renderer {
        let device = &ctx.device;
        let view_size = wgpu::BufferSize::new(std::mem::size_of::<Globals>() as u64).expect("not empty");
        let instances = InstanceGpu::new(device, view_size);
        let globals_bgl = &instances.bgl;
        let lighting = Lighting::new(device, settings.shadow_size.max(1));
        let main_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("scene"),
            bind_group_layouts: &[Some(globals_bgl), Some(&lighting.bgl)],
            immediate_size: 0,
        });
        let shadow_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("shadow"),
            bind_group_layouts: &[Some(globals_bgl)],
            immediate_size: 0,
        });
        let skin = crate::skin::SkinGpu::new(device, globals_bgl, &lighting.bgl, crate::avatar::AvatarAsset::fox());
        let backdrop_gpu = BackdropGpu::new(device);
        let overlay = OverlayGpu::new(device, globals_bgl, &lighting.bgl, &backdrop_gpu.shown);
        let faces = crate::faces::FaceGpu::new(device, globals_bgl, &lighting.bgl);
        let materials = Materials::new(&ctx);
        let mapped = |label, groups: &[Option<&wgpu::BindGroupLayout>]| {
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(label),
                bind_group_layouts: groups,
                immediate_size: 0,
            })
        };
        let groups = crate::custom::Groups { globals: globals_bgl.clone(), lights: lighting.bgl.clone() };
        let customs = crate::custom::Customs::new(&ctx, groups);
        let layouts = Layouts {
            mapped: mapped("material", &[Some(globals_bgl), Some(&lighting.bgl), Some(&materials.bgl)]),
            mapped_shadow: mapped("material shadow", &[Some(globals_bgl), None, Some(&materials.bgl)]),
            scene: main_layout,
            shadow: shadow_layout,
            overlay: overlay.layout.clone(),
            face: faces.layout.clone(),
            backdrop: overlay.backdrop_layout.clone(),
            blur: backdrop_gpu.layout.clone(),
            skin: skin.main_layout.clone(),
            skin_shadow: skin.shadow_layout.clone(),
            depth: DepthLayout::for_depth(device),
        };
        #[cfg(any(test, feature = "shader-reload"))]
        let (follower, source) = crate::reload::Follower::new(crate::reload::watched());
        #[cfg(not(any(test, feature = "shader-reload")))]
        let source = Arc::new(crate::shaders::Sources::default());
        // Under the creation lock: if the race in gpu.rs is FXC's, a compile is where it would bite.
        let compiling = crate::gpu::creation_lock();
        let shaders = Shaders::new(device, &layouts, source);
        drop(compiling);
        let globals_slots = 4;
        let globals = Self::globals_buffer(device, globals_slots);
        let mut meshes = BTreeMap::new();
        for key in [MeshKey::Sphere(false), MeshKey::Box(false), MeshKey::Bounds, MeshKey::Square(false)] {
            meshes.insert(key, built_in(device, key));
        }
        // A tracked hand's bones (hands.rs): every whole-number aspect up to MAX_BONE_ASPECT, made now so the first
        // tracked frame uploads nothing.
        for k in 1..=crate::hands::MAX_BONE_ASPECT {
            meshes.insert(MeshKey::Capsule(k * 64, false), round_mesh(device, k as f32, false));
        }
        Renderer {
            ctx,
            settings,
            layouts,
            shaders,
            #[cfg(any(test, feature = "shader-reload"))]
            follower,
            meshes,
            mesh_source: None,
            bad_meshes: BTreeMap::new(),
            simplifying: Default::default(),
            models: BTreeMap::new(),
            started: std::time::Instant::now(),
            clock: None,
            mesh_used: MeshUse::default(),
            mesh_loader: MeshLoader::new(),
            mesh_bytes_left: MESH_BYTES_AT_ONCE,
            frames: 0,
            globals,
            globals_slots,
            lighting,
            instances,
            resting: Resting::default(),
            targets: Vec::new(),
            backdrop_gpu,
            backdrops: Vec::new(),
            timer: None,
            overlay,
            faces,
            materials,
            mapping: Mapping::default(),
            customs,
            images: Default::default(),
            skin,
            light_memory: Vec::new(),
            #[cfg(test)]
            every_light_everywhere: false,
            #[cfg(test)]
            capture_frame: None,
        }
        .with_timer()
    }

    fn with_timer(mut self) -> Renderer {
        self.timer = GpuTimer::new(&self.ctx);
        self
    }

    /// Follow `hub` instead of the process's own ([`crate::reload::watch`]).
    #[cfg(test)]
    pub(crate) fn follow_hub(&mut self, hub: Arc<crate::reload::Hub>) {
        self.follower = crate::reload::Follower::new(Some(hub)).0;
    }

    #[cfg(test)]
    pub(crate) fn shaders(&self) -> &Shaders {
        &self.shaders
    }

    pub fn context(&self) -> &GpuContext {
        &self.ctx
    }

    pub fn settings(&self) -> &RenderSettings {
        &self.settings
    }

    /// The MSAA sample count from the next frame (the quality ladder, render.md 10). Pipelines and targets per count
    /// are made when first needed.
    pub fn set_msaa(&mut self, samples: u32) {
        self.settings.msaa = samples.max(1);
    }

    fn globals_buffer(device: &wgpu::Device, slots: u64) -> wgpu::Buffer {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("globals"),
            size: slots * SLOT,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    }

    /// The mesh blobs that couldn't be read, and why: each is drawn as its bounding stand-in. For the app to report.
    pub fn unreadable_meshes(&self) -> impl Iterator<Item = (&pe_seams::BlobRef, &crate::mesh::MeshError)> {
        self.bad_meshes.iter()
    }

    /// How many mesh blobs are being read and uploaded beside the frames. Their objects draw as stand-ins until then.
    pub fn meshes_loading(&self) -> usize {
        self.mesh_loader.waiting.len()
    }

    /// Turn [`RenderSettings::simplify`] on or off from the next picture on.
    pub fn set_simplify(&mut self, on: bool) {
        self.settings.simplify = on;
    }

    /// Turn [`RenderSettings::fades`] on or off. What fades just then is there or gone within a moment.
    pub fn set_fades(&mut self, on: bool) {
        self.settings.fades = on;
    }

    /// The clock the fades go by, for a test; `None`: the time since the renderer was made.
    #[doc(hidden)]
    pub fn set_clock(&mut self, now: Option<std::time::Duration>) {
        self.clock = now;
    }

    /// How many simpler models are still being made for far things.
    pub fn simplifying(&self) -> usize {
        self.simplifying.open()
    }

    /// Whether everything is drawn as it will be if nothing changes, but for the average colours of images far away: for
    /// tests, timing and tools that take pictures. A script that never stops changing an image can keep it from ever being
    /// so, so whoever waits for it needs a limit.
    pub fn at_rest(&self) -> bool {
        self.mesh_loader.waiting.is_empty()
            && self.simplifying.open() == 0
            && !self.mapping.busy()
            && !self.customs.busy()
            && !self.images.busy()
            && !self.faces.source.as_ref().is_some_and(|s| self.images.waits(&self.ctx, &**s))
            && (!self.settings.simplify || self.resting.at_rest())
    }

    /// Read mesh blobs from `source` (mesh.rs): the app's blob store. Without one, meshes draw as their stand-ins.
    pub fn set_mesh_source(&mut self, source: Arc<dyn crate::mesh::MeshSource>) {
        self.mesh_source = Some(source);
    }

    /// Get players' shaders from `source` (custom.rs). Without one, things that have such a shader show their plain values.
    pub fn set_custom_source(&mut self, source: Arc<dyn crate::custom::CustomSource>) {
        source.card(&self.ctx.adapter.get_info());
        self.customs.source = Some(source);
    }

    /// Read the images on objects from `source` (faces.rs). Without one, no picture or card is drawn, and of a material its
    /// values alone.
    pub fn set_face_source(&mut self, source: Arc<dyn crate::faces::FaceSource>) {
        self.faces.source = Some(source);
    }

    /// The most memory the images on objects may take on the graphics card together, bytes: 1 GB, or 256 MB on a card that
    /// shares the computer's, unless this says otherwise.
    pub fn set_image_limit(&mut self, bytes: usize) {
        self.images.set_limit(bytes);
    }

    /// What they take now, bytes.
    pub fn image_bytes(&self) -> usize {
        self.images.bytes()
    }

    /// The mesh an item draws with, and the model scale to draw it at, given the item's world scale.
    ///
    /// Each draws at the signed scale, as physics collides with a mesh: a mirroring scale (an odd number of negative axes)
    /// mirrors its picture too, and a flat shape's front is where its own Z axis points. A mirroring scale would turn the
    /// faces inward, so it draws from a copy with its winding reversed.
    fn mesh_for(&mut self, shape: &Shape, radius: f32, scale: [f32; 3]) -> (MeshKey, [f32; 3]) {
        let times = |a: [f32; 3], b: [f32; 3]| [a[0] * b[0], a[1] * b[1], a[2] * b[2]];
        let mirrored = crate::mesh::mirrors(scale);
        let (key, size) = match *shape {
            Shape::Sphere { radius } => (MeshKey::Sphere(mirrored), [radius; 3]),
            Shape::Box { half_extents } => (MeshKey::Box(mirrored), half_extents),
            Shape::Capsule { radius, half_height } => {
                let r = radius.max(1e-6);
                let q = ((half_height / r) * 64.0).round().clamp(0.0, 64.0 * 64.0) as u32;
                (MeshKey::Capsule(q, mirrored), [r; 3])
            }
            Shape::Flat { half_extents: [x, y] } => (MeshKey::Square(mirrored), [2.0 * x, 2.0 * y, 1.0]),
            Shape::Mesh(blob) => {
                let key = MeshKey::Blob(blob, mirrored);
                if self.blob_mesh(key) {
                    self.mesh_used.at.insert(key, self.frames);
                    return (key, scale);
                }
                // The blob's bounding stand-in: a box inscribed in its bounding sphere. `radius` has the world scale
                // in it already (its largest axis), so it is taken back out before the scale is applied once.
                let size = scale.map(f32::abs);
                let largest = size.into_iter().fold(0f32, f32::max).max(1e-12);
                return (MeshKey::Bounds, times(size, [radius / largest / 3f32.sqrt(); 3]));
            }
        };
        self.meshes.entry(key).or_insert_with(|| built_in(&self.ctx.device, key));
        (key, times(scale, size))
    }

    /// Whether this mesh blob is uploaded. If the source has it, a small one is uploaded now and a large one beside the
    /// frames.
    fn blob_mesh(&mut self, key: MeshKey) -> bool {
        let MeshKey::Blob(blob, _) = key else { return false };
        if self.meshes.contains_key(&key) {
            return true;
        }
        if self.bad_meshes.contains_key(&blob) || self.mesh_loader.waiting.contains(&key) {
            return false;
        }
        let Some(mut bytes) = self.mesh_source.as_ref().and_then(|s| s.mesh(&blob)) else { return false };
        match self.mesh_bytes_left.checked_sub(bytes.len()) {
            Some(left) => self.mesh_bytes_left = left,
            None => match self.mesh_loader.load(&self.ctx.device, key, bytes) {
                Ok(()) => return false,
                Err(back) => bytes = back,
            },
        }
        let loaded = load_mesh(&self.ctx.device, key, &bytes);
        self.keep_mesh(key, loaded)
    }

    /// Keeps a loaded mesh, or why it can't be read. Whether it can be drawn.
    fn keep_mesh(&mut self, key: MeshKey, loaded: Result<Loaded, crate::mesh::MeshError>) -> bool {
        match loaded {
            Ok((m, read)) => {
                self.meshes.insert(key, m);
                // Counted from now, so one whose object has gone meanwhile is let go too.
                self.mesh_used.at.insert(key, self.frames);
                self.simplifying.ask(move || {
                    let all = crate::simpler::drawn_triangles(&read);
                    let versions = crate::simpler::versions(&all);
                    let mirrored = matches!(key, MeshKey::Blob(_, true));
                    let model = |mut t: Vec<Triangle>| {
                        t.iter_mut().filter(|_| mirrored).for_each(|t| t.at.swap(1, 2));
                        t.into()
                    };
                    // No stand-in is finer than the first version, if that has the finest grid: then the full model goes.
                    let full = versions.first().is_none_or(|(off, _)| *off > crate::simpler::FINEST);
                    let mut models: Models = full.then(|| (0.0, model(all))).into_iter().collect();
                    models.extend(versions.iter().map(|(off, m)| (*off, model(crate::simpler::flat_triangles(m)))));
                    Simplified::Mesh(key, versions, models)
                });
                true
            }
            Err(e) => {
                if let MeshKey::Blob(blob, _) = key {
                    self.bad_meshes.insert(blob, e);
                }
                false
            }
        }
    }

    /// Takes in the meshes loaded beside the frames, and starts this frame's share of [`MESH_BYTES_AT_ONCE`].
    fn take_loaded_meshes(&mut self) {
        self.mesh_bytes_left = MESH_BYTES_AT_ONCE;
        while let Ok((key, loaded)) = self.mesh_loader.loaded.1.try_recv() {
            self.mesh_loader.waiting.remove(&key);
            self.keep_mesh(key, loaded);
        }
    }

    /// Upload what was made since on the simplifying thread.
    fn take_simplified(&mut self) {
        while let Some(done) = self.simplifying.done() {
            match done {
                Simplified::Mesh(key, versions, models) => {
                    let (MeshKey::Blob(_, mirrored), Some(mesh)) = (key, self.meshes.get_mut(&key)) else { continue };
                    // Freed and uploaded again, it is made twice, and this is the same again.
                    mesh.simpler = versions
                        .into_iter()
                        .map(|(off, m)| (off, triangles(&self.ctx.device, &drawn_vertices(&m.indexed(), mirrored))))
                        .collect();
                    self.models.insert(key, models);
                }
                Simplified::Cell(cell, model) => {
                    let corners = (!model.corners.is_empty()).then(|| {
                        let bytes = bytemuck::cast_slice(&model.corners);
                        crate::gpu::init_buffer(&self.ctx.device, "stand-in", bytes, wgpu::BufferUsages::VERTEX)
                    });
                    self.resting.made(cell, model, corners);
                }
            }
        }
    }

    /// Free mesh blob uploads not drawn for [`MESH_KEEP_FRAMES`] frames, a few looked at in each.
    fn forget_unused_meshes(&mut self) {
        for k in self.mesh_used.unused(self.frames, |k| self.resting.draws(k)) {
            self.meshes.remove(&k);
            self.models.remove(&k);
        }
    }

    fn fitted(&mut self, it: &DrawItem) -> Fitted {
        let (mesh, size) = self.mesh_for(&it.shape, it.radius, it.scale);
        let m = &self.meshes[&mesh];
        let s = Vec3::from(size).abs().as_dvec3();
        // The box round it or the sphere, whichever is smaller.
        let width = f64::from(m.reach) * s.max_element();
        let reach = (m.extent.as_dvec3() * s).length().min(width);
        let missing = match (it.shape, mesh) {
            (Shape::Mesh(blob), MeshKey::Bounds) if !self.bad_meshes.contains_key(&blob) => Some(blob),
            _ => None,
        };
        // The box that stands for a mesh has the material's values, and nothing of its maps.
        let has = if mesh == MeshKey::Bounds { Has::default() } else { m.has };
        let (middle, tint) = (m.middle, m.tint);
        let dress = self.materials.dress(it.material.as_deref(), has, &self.images, &self.customs, self.frames);
        let blend = self.materials.blend(dress.look);
        let custom = it.material.as_ref().and_then(|m| m.custom.as_ref());
        // As far as its shader can move it.
        let moved = if custom.is_some() { f64::from(crate::custom::MOVES_MOST) } else { 0.0 };
        let reach = reach + moved;
        Fitted {
            mesh,
            size,
            reach,
            width,
            missing,
            dress,
            // What is behind a see-through thing is lit through it.
            shadows: it.shadows && blend != Blend::Blended,
            middle,
            alone: blend != Blend::Solid || custom.is_some_and(|c| !c.has_values),
            tint,
            mapped: has.uv,
        }
    }

    /// Bring the kept world on the card up to `kept`, and its stand-ins up to the mesh files that have come. Returns how
    /// many objects the rolling check found wrong, and whether nothing is kept any more because of it.
    fn follow(&mut self, kept: &IdMap<Kept>) -> (u32, bool) {
        let mut resting = std::mem::take(&mut self.resting);
        resting.fades = self.settings.fades;
        resting.rest(self.clock.unwrap_or_else(|| self.started.elapsed()), self);
        resting.follow(kept, &mut |it| self.fitted(it));
        let source = self.mesh_source.clone();
        // Not while it is being loaded: its objects would be put in anew in every picture until then.
        let loading: BTreeSet<_> = (self.mesh_loader.waiting.iter())
            .filter_map(|k| if let MeshKey::Blob(blob, _) = k { Some(*blob) } else { None })
            .collect();
        let has = |blob: &pe_seams::BlobRef| {
            !loading.contains(blob) && source.as_ref().is_some_and(|s| s.mesh(blob).is_some())
        };
        resting.arrivals(has, &mut |it| self.fitted(it));
        let wrong = resting.look_round(&mut |it| self.fitted(it));
        let off = resting.off();
        self.resting = resting;
        (wrong, off)
    }

    fn target_for(&mut self, i: usize, size: [u32; 2], format: wgpu::TextureFormat, samples: u32, want: TargetUse) {
        let fits = self.targets.get(i).is_some_and(|t| {
            t.size == size
                && t.samples == samples
                && t.format == format
                && t.layers == want.layers
                && t.sampled_depth >= want.sampled_depth
        });
        if fits {
            return;
        }
        let device = &self.ctx.device;
        let layers = want.layers;
        let tex = |label, format, samples, usage| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: layers },
                mip_level_count: 1,
                sample_count: samples,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage,
                view_formats: &[],
            })
        };
        let all = |t: &wgpu::Texture| {
            t.create_view(&wgpu::TextureViewDescriptor {
                dimension: Some(if layers > 1 {
                    wgpu::TextureViewDimension::D2Array
                } else {
                    wgpu::TextureViewDimension::D2
                }),
                ..Default::default()
            })
        };
        let depth_usage = if want.sampled_depth {
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING
        } else {
            wgpu::TextureUsages::RENDER_ATTACHMENT
        };
        let depth_tex = tex("depth", DEPTH_FORMAT, samples, depth_usage);
        let t = Targets {
            size,
            samples,
            format,
            layers,
            sampled_depth: want.sampled_depth,
            msaa_color: (samples > 1)
                .then(|| all(&tex("msaa colour", format, samples, wgpu::TextureUsages::RENDER_ATTACHMENT))),
            depth: all(&depth_tex),
            depth_layers: (0..layers).map(|l| layer_view(&depth_tex, l)).collect(),
        };
        while self.targets.len() <= i {
            self.targets.push(Targets {
                size: [0, 0],
                samples: 0,
                format,
                layers: 0,
                sampled_depth: false,
                msaa_color: None,
                depth: t.depth.clone(),
                depth_layers: Vec::new(),
            });
        }
        self.targets[i] = t;
    }

    /// The blurred world behind the menu for target `i`, made when it is first wanted.
    fn backdrop_for(&mut self, i: usize, size: [u32; 2], format: wgpu::TextureFormat, layers: u32) {
        if self.backdrops.len() <= i {
            self.backdrops.resize_with(i + 1, || None);
        }
        if !self.backdrops[i].as_ref().is_some_and(|b| b.fits(size, format, layers)) {
            self.backdrops[i] = Some(Backdrop::new(&self.ctx.device, &self.backdrop_gpu, size, format, layers));
        }
    }

    /// Whether this device can draw both eyes in one pass at `samples` (render.md 5): Vulkan's multiview, and with
    /// MSAA also multisampled array textures. Otherwise one pass per eye (the D3D12 fallback under FXC).
    pub fn multiview_available(&self, samples: u32) -> bool {
        let f = self.ctx.device.features();
        self.settings.multiview
            && f.contains(wgpu::Features::MULTIVIEW)
            && self.ctx.device.limits().max_multiview_view_count >= 2
            && (samples <= 1 || f.contains(wgpu::Features::MULTISAMPLE_ARRAY))
    }

    /// Draw `scene` into every view. One instance upload serves all views. The frame is timed on the GPU where the
    /// adapter allows (`FrameStats::gpu_ms`).
    pub fn render_views(&mut self, scene: &Scene, views: &[EyeView<'_>]) -> FrameStats {
        self.draw(scene, views, true)
    }

    /// [`Renderer::render_views`]. With `timed` false (captures, which run between frames) it is untimed, and picks its
    /// lights without regard to the last frame's.
    pub(crate) fn draw(&mut self, scene: &Scene, views: &[EyeView<'_>], timed: bool) -> FrameStats {
        #[cfg(any(test, feature = "shader-reload"))]
        self.follower.step(&self.ctx.device, &self.layouts, &mut self.shaders);
        let t0 = std::time::Instant::now();
        let fresh = self.timer.as_mut().and_then(|t| t.harvest(&self.ctx.queue));
        let harvested = t0.elapsed();
        let timing = if timed { self.timer.as_mut().and_then(GpuTimer::begin) } else { None };
        let mut stats = FrameStats { views: views.len() as u32, ..Default::default() };
        let Some(first) = views.first() else { return stats };
        // From the first picture of a world that this machine has only a part of.
        self.settings.fades |= scene.edge.is_one;
        let samples = self.settings.msaa.max(1);
        self.take_loaded_meshes();
        self.take_simplified();
        // A capture's scene lists the whole world itself, and says nothing of what the pictures in between keep.
        if timed || !scene.kept.is_empty() {
            self.resting.eye = views.first().map(|v| v.camera.pose.pos);
            (stats.kept_wrong, stats.kept_off) = self.follow(&scene.kept);
        }
        let cameras: Vec<Camera> = views.iter().map(|v| v.camera).collect();
        let sizes: Vec<[u32; 2]> = views.iter().map(|v| v.size).collect();
        let p = self.prepare(scene, first.camera.pose.pos, (&cameras, &sizes), &mut stats);
        stats.harvest_ms = harvested.as_secs_f64() * 1e3;
        stats.prepare_ms = (t0.elapsed() - harvested).as_secs_f64() * 1e3;

        // One uniform slot per view, plus one for the shadow pass.
        let shadow_slot = views.len() as u64;
        self.lighting.ensure_views(&self.ctx.device, shadow_slot);
        self.ensure_slots(shadow_slot + 1);
        let unlit = ViewLights::default();
        self.write_slot(shadow_slot, &self.globals_for(&p, [p.light_vp; 2], [Vec4::ZERO; 2], (0, &unlit), false));
        for (i, v) in views.iter().enumerate() {
            let (vp, eye) = self.view_of(&p, &v.camera);
            let lights = self.view_lights(&p, &[v.camera], (i as u64, timed.then_some(1 + i)), &mut stats);
            self.write_slot(
                i as u64,
                &self.globals_for(&p, [vp; 2], [eye; 2], (i as u64, &lights), !v.format.is_srgb()),
            );
        }
        let blurs = p.blurs && samples > 1;
        for (i, v) in views.iter().enumerate() {
            self.target_for(i, v.size, v.format, samples, TargetUse { layers: 1, sampled_depth: false });
            if blurs {
                self.backdrop_for(i, v.size, v.format, 1);
            }
        }
        for v in views {
            let target = Target { format: v.format, samples, multiview: false, fades: false };
            self.shaders.ensure(&self.ctx.device, &self.layouts, target);
        }
        let targets: Vec<Target> =
            views.iter().map(|v| Target { format: v.format, samples, multiview: false, fades: false }).collect();
        self.map_step(&p, &targets);
        self.note_customs(&p, timed.then_some(fresh));

        let passes = p.shadows as usize + views.len();
        let mut enc =
            self.ctx.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("pe-render") });
        let ts = |k: usize| timing.and_then(|slot| self.timer.as_ref()?.writes(slot, k == 0, k + 1 == passes));
        if p.shadows {
            stats.draws += self.shadow_pass(&mut enc, &p, shadow_slot, ts(0));
        }
        for (i, v) in views.iter().enumerate() {
            let t = &self.targets[i];
            let pass = PassTarget {
                color: t.msaa_color.as_ref().unwrap_or(v.color),
                resolve: t.msaa_color.as_ref().map(|_| v.color),
                depth: &t.depth,
                store_depth: false,
                extent: v.size,
                backdrop: self.backdrops.get(i).and_then(Option::as_ref).filter(|_| blurs),
                pipelines: Target { format: v.format, samples, multiview: false, fades: false },
                encode: !v.format.is_srgb(),
            };
            stats.draws += self.scene_pass(&mut enc, &p, i as u64, &pass, ts(p.shadows as usize + i));
        }
        self.finish(enc, timing, fresh, t0, stats)
    }

    /// Draw `scene` for both eyes of a headset into `target`'s two array layers (render.md 5, xr.md 4.2), and submit.
    ///
    /// - One multiview pass where [`Renderer::multiview_available`], else one pass per eye.
    /// - Only `target.extent` (from the origin) is drawn: the render scale is a viewport, so the swapchain never
    ///   changes size, and the projection layer's `imageRect` must match it.
    /// - With a depth target (`XR_KHR_composition_layer_depth`), reverse-Z depth is written into it, MSAA depth
    ///   resolved to the nearest sample; [`crate::camera::DepthRange::xr_depth_info`] gives the layer's range
    ///   (review L2), from the cameras' unscaled depth range.
    /// - The frame's work ends with the colour image back in COLOR_TARGET and the depth image in
    ///   DEPTH_STENCIL_WRITE, the states OpenXR handed them over in (xr.md 4.2). The runtime's image can be
    ///   released once this returns.
    pub fn render_stereo(&mut self, scene: &Scene, eyes: [Camera; 2], target: &StereoTarget<'_>) -> FrameStats {
        #[cfg(any(test, feature = "shader-reload"))]
        self.follower.step(&self.ctx.device, &self.layouts, &mut self.shaders);
        let t0 = std::time::Instant::now();
        let fresh = self.timer.as_mut().and_then(|t| t.harvest(&self.ctx.queue));
        let harvested = t0.elapsed();
        let timing = self.timer.as_mut().and_then(GpuTimer::begin);
        let mut stats = FrameStats { views: 2, ..Default::default() };
        self.settings.fades |= scene.edge.is_one;
        let samples = self.settings.msaa.max(1);
        let format = target.color.format();
        let size = [target.color.width(), target.color.height()];
        let extent = [target.extent[0].clamp(1, size[0]), target.extent[1].clamp(1, size[1])];
        let multiview = self.multiview_available(samples);
        self.take_loaded_meshes();
        self.take_simplified();
        self.resting.eye = Some(eyes[0].pose.pos);
        (stats.kept_wrong, stats.kept_off) = self.follow(&scene.kept);
        let p = self.prepare(scene, eyes[0].pose.pos, (&eyes, &[extent; 2]), &mut stats);
        stats.harvest_ms = harvested.as_secs_f64() * 1e3;
        stats.prepare_ms = (t0.elapsed() - harvested).as_secs_f64() * 1e3;

        // The headset's depth: drawn into directly when it is single-sampled Depth32Float like ours; otherwise
        // drawn into our own and resolved into it.
        let xr_depth = target.depth;
        let direct_depth = xr_depth.is_some_and(|d| samples == 1 && d.format() == DEPTH_FORMAT);
        let copy_depth = xr_depth.is_some() && !direct_depth;
        let want = TargetUse { layers: if multiview { 2 } else { 1 }, sampled_depth: copy_depth };

        let views: Vec<(Mat4, Vec4)> = eyes.iter().map(|c| self.view_of(&p, c)).collect();
        let encode = !format.is_srgb();
        let scene_slots: u64 = if multiview { 1 } else { 2 };
        let shadow_slot = scene_slots;
        self.ensure_slots(scene_slots + 1);
        let unlit = ViewLights::default();
        self.write_slot(shadow_slot, &self.globals_for(&p, [p.light_vp; 2], [Vec4::ZERO; 2], (0, &unlit), false));
        // Both eyes are one view: the same lights, or a light at the edge would show in one eye alone.
        let lights = self.view_lights(&p, &eyes, (0, Some(0)), &mut stats);
        if multiview {
            let (vps, at) = ([views[0].0, views[1].0], [views[0].1, views[1].1]);
            self.write_slot(0, &self.globals_for(&p, vps, at, (0, &lights), encode));
        } else {
            for (i, (vp, eye)) in views.iter().enumerate() {
                self.write_slot(i as u64, &self.globals_for(&p, [*vp; 2], [*eye; 2], (0, &lights), encode));
            }
        }
        let base = STEREO_TARGETS;
        let blurs = p.blurs && samples > 1;
        for i in 0..scene_slots as usize {
            self.target_for(base + i, size, format, samples, want);
            if blurs {
                self.backdrop_for(base + i, size, format, want.layers);
            }
        }
        let pipelines = Target { format, samples, multiview, fades: false };
        self.shaders.ensure(&self.ctx.device, &self.layouts, pipelines);
        self.map_step(&p, &[pipelines]);
        self.note_customs(&p, Some(fresh));
        let depth_format = xr_depth.map(|d| d.format());
        if let (true, Some(f)) = (copy_depth, depth_format) {
            self.shaders.ensure_depth(&self.ctx.device, &self.layouts, (f, samples > 1));
        }

        let color_layers: Vec<wgpu::TextureView> = (0..2).map(|l| layer_view(target.color, l)).collect();
        let color_array = array_view(target.color);
        let xr_layers: Vec<wgpu::TextureView> =
            xr_depth.map(|d| (0..2).map(|l| layer_view(d, l)).collect()).unwrap_or_default();
        let xr_array = xr_depth.map(array_view);

        // Every pass is inside the timestamp pair, the depth resolves too (review L2, part 2b).
        let passes = p.shadows as usize + scene_slots as usize + if copy_depth { 2 } else { 0 };
        let mut k = 0;
        let mut enc =
            self.ctx.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("pe-render stereo") });
        let ts = |k: usize| timing.and_then(|slot| self.timer.as_ref()?.writes(slot, k == 0, k + 1 == passes));
        if p.shadows {
            stats.draws += self.shadow_pass(&mut enc, &p, shadow_slot, ts(k));
            k += 1;
        }
        // Multiview: one pass over the array; otherwise one pass per eye's layer.
        for (i, layer) in color_layers.iter().enumerate().take(scene_slots as usize) {
            let t = &self.targets[base + i];
            let (color, depth_out) =
                if multiview { (&color_array, xr_array.as_ref()) } else { (layer, xr_layers.get(i)) };
            let pass = PassTarget {
                color: t.msaa_color.as_ref().unwrap_or(color),
                resolve: t.msaa_color.as_ref().map(|_| color),
                depth: if direct_depth { depth_out.expect("direct depth has a target") } else { &t.depth },
                store_depth: direct_depth || copy_depth,
                extent,
                backdrop: self.backdrops.get(base + i).and_then(Option::as_ref).filter(|_| blurs),
                pipelines,
                encode,
            };
            stats.draws += self.scene_pass(&mut enc, &p, i as u64, &pass, ts(k));
            k += 1;
            if let (true, Some(f)) = (copy_depth, depth_format) {
                // Per layer: a multiview pass's depth is resolved layer by layer, as single-layer views.
                let eyes_here: &[usize] = if multiview { &[0, 1] } else { std::slice::from_ref(&i) };
                for &e in eyes_here {
                    let src = &t.depth_layers[if multiview { e } else { 0 }];
                    let how = DepthResolve { format: f, multisampled: samples > 1, extent };
                    self.depth_copy(&mut enc, src, &xr_layers[e], how, ts(k));
                    k += 1;
                    stats.draws += 1;
                }
            }
        }
        // Hand the images back in the states OpenXR gave them (xr.md 4.2).
        let mut back = vec![wgpu::TextureTransition {
            texture: target.color,
            selector: None,
            state: wgpu::TextureUses::COLOR_TARGET,
        }];
        if let Some(d) = xr_depth {
            back.push(wgpu::TextureTransition {
                texture: d,
                selector: None,
                state: wgpu::TextureUses::DEPTH_STENCIL_WRITE,
            });
        }
        enc.transition_resources(std::iter::empty(), back.into_iter());
        self.finish(enc, timing, fresh, t0, stats)
    }

    /// Players' shaders in this picture, and if it is `timed` how long an earlier one took, if that is known: one that is too
    /// slow is turned off (watch.rs).
    fn note_customs(&mut self, p: &Prepared, timed: Option<Option<f64>>) {
        let shader = |l: &u32| self.materials.shader(*l, self.faces.source.as_deref()).map(|(shader, _)| *shader);
        let here = p.custom.iter().filter_map(shader).filter(|s| self.customs.get(s).is_some()).collect();
        if let Some(ms) = timed {
            self.customs.timed(&here, ms);
        }
        self.customs.drew(&here, timed.is_some());
    }

    /// How long the display shows one picture, ms: players' shaders that make pictures take much longer are turned off.
    pub fn set_picture_period(&mut self, ms: f32) {
        self.customs.watch.set_period(ms);
    }

    /// For tests: a picture that the card times counts as if it had taken a millisecond, and `ms` more for each player's
    /// shader it was drawn with. How long a software adapter takes says more about what else the machine is doing.
    #[doc(hidden)]
    pub fn pretend_a_shader_takes(&mut self, ms: f64) {
        self.customs.pretend = Some(ms);
    }

    /// The pipelines for a picture with materials, made beside the frames. Until they are there it shows plain colours.
    fn map_step(&mut self, p: &Prepared, all_targets: &[Target]) {
        // Where a player's shader can't be drawn, a material without maps is.
        let drawn = |n: &u32| {
            let all = |l| all_targets.iter().all(|t| self.customs.draws(l, *t).is_some());
            self.materials.bind(*n).is_some() && self.materials.look(*n).is_none_or(all)
        };
        let mapped = p.dressed || !p.custom.iter().all(drawn);
        // What draws things that fade comes after the rest: until it is there, a thing is there or gone at once.
        let kinds: &[bool] = if self.settings.fades { &[false, true] } else { &[false] };
        let mut wants = Vec::new();
        for (fades, t) in kinds.iter().flat_map(|fades| all_targets.iter().map(|t| (*fades, t.fading(*fades)))) {
            wants.extend(fades.then_some(Want::Fading(t)));
            wants.extend(mapped.then_some(Want::Mapped(t)));
        }
        self.mapping.step(&self.ctx.device, &self.layouts, &mut self.shaders, &wants);
        let mut wanted = Vec::new();
        // What fades last here too, or each shader would take twice as long to appear.
        for fades in kinds.iter().copied() {
            let shown = |l: &&u32| self.materials.shader(**l, self.faces.source.as_deref()).is_some();
            for look in p.custom.iter().filter(shown).filter_map(|l| self.materials.look(*l)) {
                let Some((c, known)) = look.custom.as_ref().and_then(|c| Some((c, c.known(&self.customs)?))) else {
                    continue;
                };
                for part in Part::of(look) {
                    wanted.extend(all_targets.iter().map(|t| (c.shader, (Some(t.fading(fades)), *part))));
                }
                wanted.extend(Part::shadow(look, known.shader.moves, fades).map(|part| (c.shader, (None, part))));
            }
        }
        self.customs.step(&self.ctx.device, self.shaders.source(), &wanted);
    }

    /// Instances, lights and the key light's shadow box for one frame, with the instances uploaded.
    fn prepare(
        &mut self,
        scene: &Scene,
        anchor: Pos,
        (cameras, sizes): (&[Camera], &[[u32; 2]]),
        stats: &mut FrameStats,
    ) -> Prepared {
        // The first directional light is the key; each view picks from the rest (lights.rs).
        let env = scene.environment;
        // A scene that keeps nothing (a capture's) is drawn without what the last one kept.
        let keeps = !scene.kept.is_empty();
        let volumes: Vec<ViewVolume> = cameras.iter().map(Camera::volume).collect();
        let mut reaching = scene.lights.clone();
        if keeps {
            reaching.extend(self.resting.lights_for(&volumes));
            // In the view's order, by id. Stable: those without one keep theirs.
            reaching.sort_by_key(|l| l.id);
        }
        scene.edge.dim(&mut reaching);
        if self.settings.fades && !scene.dawning.is_empty() {
            // Eased, as a light that gets a place in the view (lights.rs).
            for l in &mut reaching {
                l.light.intensity *= scene.dawning.get(&l.id).map_or(1.0, |up| up * up);
            }
        }
        let lights = FrameLights::new(&reaching, anchor);
        let (key_dir, key_color) = lights
            .key
            .unwrap_or_else(|| (Vec3::from(env.key_dir).normalize_or(Vec3::NEG_Y), Vec3::from(env.key_color)));

        // The key light's shadow: an orthographic box around the anchor.
        let e = env.shadow_extent.max(0.1);
        let light_view = glam::camera::rh::view::look_at_mat4(
            -key_dir * (2.0 * e),
            Vec3::ZERO,
            if key_dir.y.abs() > 0.99 { Vec3::X } else { Vec3::Y },
        );
        // wgpu's clip space is glam's DirectX convention: depth 0..1, +Y up.
        let light_vp = glam::camera::rh::proj::directx::orthographic(-e, e, -e, e, 0.0, 4.0 * e) * light_view;
        let shadows = self.settings.shadow_size > 0;
        let mut picked = if keeps {
            let along = key_dir.as_dvec3().normalize();
            let across = along.cross(if key_dir.y.abs() > 0.99 { DVec3::X } else { DVec3::Y }).normalize();
            let half = [e, e, 2.0 * e].map(f64::from);
            let shadow = ShadowBox { anchor, axes: [across, across.cross(along), along], half };
            // Of the sharpest view: a thing 1 m wide covers this many pixels at 1 m.
            let sharp = cameras.iter().zip(sizes).map(|(c, s)| c.sharpness(*s)).fold(0.0, f64::max);
            let simplify = self.settings.simplify;
            let version = |mesh: &MeshKey, look: u32, width: f64| {
                // A mesh file's simpler versions have nothing for a material.
                let whole = !simplify || look != 0 && matches!(mesh, MeshKey::Blob(..));
                if whole { 0 } else { self.meshes[mesh].version(width * sharp) }
            };
            let blends = |look: u32| self.materials.blend(look) == Blend::Blended;
            let shadow = shadows.then_some(&shadow);
            self.resting.pick(&volumes, anchor, shadow, &version, &blends, simplify.then_some(sharp))
        } else {
            Picked::default()
        };

        // A few parts of the next stand-in in each picture.
        if keeps && self.settings.simplify {
            let mut resting = std::mem::take(&mut self.resting);
            if let Some(cell) = resting.next_stand_in(&picked.wanted, self) {
                self.simplifying.ask(move || Simplified::Cell(cell.cell, cell.make()));
            }
            self.resting = resting;
        }

        // Instances, grouped by look and mesh, the plain ones first: opaque, then ghosts, then outlines.
        // Those that cast a shadow apart from those that don't.
        type Groups = BTreeMap<(u32, MeshKey, bool), Vec<Instance>>;
        let mut opaque = Groups::new();
        let mut ghosts = Groups::new();
        let mut outlines = Groups::new();
        let mut front = Groups::new();
        self.frames += 1;
        self.forget_unused_meshes();
        let (looks, rows) = (|k| self.resting.has_look(k), |k| self.resting.has_row(k));
        self.materials.forget_unused(self.frames, &mut self.customs, looks, rows);
        // The see-through ones, which go among the kept world's: each with its instance.
        let mut glass: Vec<(Instance, Pane)> = Vec::new();
        // How long the things of each look are on the screen, wherever the views look.
        let sharp = cameras.iter().zip(sizes).map(|(c, s)| c.sharpness(*s)).fold(0.0, f64::max);
        let mut look_px = std::mem::take(&mut picked.widths);
        stats.avatars =
            self.skin.prepare(&self.ctx.device, &self.ctx.queue, &scene.avatars, anchor, self.settings.fades);
        for (it, is_front) in scene.items.iter().map(|i| (i, false)).chain(scene.front.iter().map(|i| (i, true))) {
            let d = self.fitted(it);
            if d.missing.is_some() && crate::instances::looms(it, &volumes) {
                continue;
            }
            let (mesh, look) = (d.mesh, d.dress.look);
            let inst = |pose: &WorldPose| Instance::at(anchor, pose, d.size).looking(it, d.dress.row);
            let at = inst(&it.pose);
            if look != 0 {
                let away = |c: &Camera| offset_vec(it.pose.pos - c.pose.pos).length();
                let away = cameras.iter().map(away).fold(f64::INFINITY, f64::min);
                let most = look_px.entry(look).or_default();
                *most = most.max(d.width / away.max(d.width));
            }
            if self.materials.blend(look) == Blend::Blended {
                let (middle, entry) = (at.place_of(d.middle), [0; 2]);
                let pane = Pane {
                    at: middle,
                    id: it.id,
                    look,
                    mesh,
                    version: 0,
                    page: None,
                    fades: false,
                    entry,
                    front: is_front,
                };
                glass.push((at, pane));
            } else {
                let group = if is_front { &mut front } else { &mut opaque };
                group.entry((look, mesh, d.shadows)).or_default().push(at);
            }
            if is_front {
                continue;
            }
            // These are drawn plain.
            if let Some((g, alpha)) = &it.ghost {
                let mut g = inst(g);
                g.color[3] = *alpha;
                ghosts.entry((0, mesh, false)).or_default().push(g);
            }
            if let Some(c) = it.outline {
                outlines.entry((0, mesh, false)).or_default().push(Instance { color: c, ..at });
            }
        }
        let mut all: Vec<Instance> = Vec::new();
        let mut ranges: Vec<DrawRange> = Vec::new();
        for (pass, group) in [(0u8, &opaque), (1, &ghosts), (2, &outlines), (3, &front)] {
            for (&(look, mesh, shadows), v) in group {
                let start = all.len() as u32;
                all.extend_from_slice(v);
                ranges.push(DrawRange { pass, look, mesh, shadows, instances: start..all.len() as u32 });
            }
        }
        for (at, mut pane) in glass {
            pane.entry = [all.len() as u32, 0];
            all.push(at);
            picked.panes.push(pane);
        }
        // A width is half of what is seen of a thing.
        look_px.values_mut().for_each(|w| *w *= 2.0 * sharp);
        // Once for both eyes, from between them.
        let eyes = cameras.iter().map(|c| offset_vec(c.pose.pos - anchor)).sum::<DVec3>();
        let both_sides = |look: u32| self.materials.look(look).is_some_and(|l| l.both_sides);
        picked.sort_panes((eyes / cameras.len().max(1) as f64).as_vec3(), both_sides);
        let looks = self.dress_meshes(&picked, &ranges);
        // How long a face's longer side is on the screen, wherever the views look: in the one where it is longest.
        let face_px = |f: &crate::faces::FaceItem| {
            let size = f64::from(f.size[0].max(f.size[1]));
            let of = |(c, s): (&Camera, &[u32; 2])| {
                size * c.sharpness(*s) / offset_vec(f.pose.pos - c.pose.pos).length().max(size / 2.0)
            };
            cameras.iter().zip(sizes).map(of).fold(0.0, f64::max) as f32
        };
        // The faces: an instance each, since each has a texture of its own.
        self.images.begin(self.frames);
        let shaders = looks.iter().filter_map(|l| self.materials.shader(*l, self.faces.source.as_deref()));
        self.customs.ask(&self.ctx.device, shaders);
        let loose = scene.faces.iter().map(|f| (f, 0.0));
        let faces = loose.chain(picked.faces.iter().map(|(f, fade)| (f, *fade)));
        let faces = self.faces.want(&mut self.images, faces, face_px);
        self.materials.want(&mut self.images, self.faces.source.as_deref(), &self.customs, &look_px);
        if let Some(source) = &self.faces.source {
            self.images.settle(&self.ctx, &**source);
        }
        self.materials.prepare(&self.ctx, &self.images, self.faces.source.as_deref(), &self.customs, &looks);
        let faces: Vec<DrawFace> = (self.faces.shown(&self.ctx.device, &self.images, faces).into_iter())
            .map(|(texture, (f, fade))| {
                let both = matches!(f.face.shows, pe_seams::Shows::Picture { both_sides: true, .. });
                all.push(Instance {
                    emissive_rough: [0.0, 0.0, 0.0, FACE_ROUGHNESS],
                    params: [f32::from(u8::from(both)), 0.0, fade, 0.0],
                    ..Instance::at(anchor, &f.pose, [f.size[0], f.size[1], 1.0])
                });
                DrawFace { texture, instance: all.len() as u32 - 1, front: f.front, fades: fade != 0.0 }
            })
            .collect();
        let kept = || picked.view.iter().chain(picked.blended.iter().flatten()).filter(|d| d.page.is_some());
        stats.kept = kept().map(|d| d.list.len() as u32).sum();
        let triangles = |d: &Draw| u64::from(self.meshes[&d.mesh].triangles(d.version).n / 3) * d.list.len() as u64;
        stats.kept_triangles = kept().map(triangles).sum();
        let corners = |(i, _): &(usize, [f32; 4])| self.resting.stand_in(*i).map_or(0, |(_, n)| u64::from(n));
        stats.kept_triangles += picked.far.iter().map(corners).sum::<u64>() / 3;
        stats.stand_ins = picked.far.len() as u32;
        stats.regions = picked.offsets.len() as u32 - 1;
        stats.instances = all.len() as u32 + stats.kept;
        (stats.kept_written, stats.kept_writes) = self.instances.write(&self.ctx, &all, &mut picked, &mut self.resting);
        let overlays = self.prepare_overlays(&scene.overlays, anchor, stats);
        let blurs = self.overlay.order[..overlays].iter().any(|&k| self.overlay.slots[k].blur);
        let custom = |look: &u32| self.materials.look(*look).is_some_and(|l| l.custom.is_some());
        Prepared {
            overlays,
            blurs,
            dressed: looks.iter().any(|l| !custom(l)),
            ranges,
            blended: picked.blended,
            kept: picked.view,
            far: picked.far.iter().map(|(i, _)| *i).collect(),
            kept_shadow: picked.shadow,
            faces,
            anchor,
            light_vp,
            key_dir,
            key_color,
            ambient: Vec3::from(env.ambient),
            sky: env.sky,
            fog_density: env.drawn_fog_density(),
            lights,
            shadows,
            time: scene.time,
            clock: crate::instances::fade_clock(self.resting.now),
            custom: looks.into_iter().filter(custom).collect(),
        }
    }

    /// The looks in a picture, but for the plain one, the meshes drawn with them made ready for a material.
    fn dress_meshes(&mut self, picked: &Picked, ranges: &[DrawRange]) -> BTreeSet<u32> {
        let drawn = picked.view.iter().chain(&picked.shadow).chain(picked.blended.iter().flatten());
        let drawn = drawn.map(|d| (d.look, d.mesh)).chain(ranges.iter().map(|r| (r.look, r.mesh)));
        let mut looks = BTreeSet::new();
        for (look, mesh) in drawn.filter(|(look, _)| *look != 0) {
            looks.insert(look);
            let m = &mut self.meshes.get_mut(&mesh).expect("fitted").full;
            // A mesh with nothing for a material can still be both-sided, say.
            let vertices = m.vertices as usize;
            m.extra.get_or_insert_with(|| {
                let blank = vec![Extra::NONE; vertices];
                let bytes = bytemuck::cast_slice(&blank);
                crate::gpu::init_buffer(&self.ctx.device, "mesh, blank", bytes, wgpu::BufferUsages::VERTEX)
            });
        }
        looks
    }

    /// A camera's view-projection relative to the frame's anchor, and its eye (with the outline width in `w`).
    fn view_of(&self, p: &Prepared, cam: &Camera) -> (Mat4, Vec4) {
        let (view_m, eye) = anchored_view(p.anchor, cam);
        (cam.projection() * view_m, eye.extend(self.settings.outline_width))
    }

    /// The lights a view of `eyes` draws with, counted into `stats` and, when they need a grid, uploaded to the view's
    /// block. `at`: that block, and the view's place in `light_memory`, `None` for a picture on its own.
    fn view_lights(
        &mut self,
        p: &Prepared,
        eyes: &[Camera],
        at: (u64, Option<usize>),
        stats: &mut FrameStats,
    ) -> ViewLights {
        let (slot, place) = at;
        #[cfg(test)]
        let place = place.or(self.capture_frame.map(|_| 0));
        let most = Limits { lights: self.settings.max_lights as usize, load: self.settings.max_light_load };
        if let Some(k) = place.filter(|k| self.light_memory.len() <= *k) {
            self.light_memory.resize_with(k + 1, LightMemory::default);
        }
        let mut memory = place.map(|k| &mut self.light_memory[k]);
        if let Some(m) = &mut memory {
            #[cfg(not(test))]
            m.tick(std::time::Instant::now());
            // A software adapter's frames can take seconds, so a test says how long one is.
            #[cfg(test)]
            m.advance(self.capture_frame.unwrap_or_default());
        }
        let v = p.lights.for_view(eyes, most, memory);
        #[cfg(test)]
        let v = if self.every_light_everywhere { v.everywhere() } else { v };
        stats.lights = stats.lights.max(v.lights.len() as u32 + 1);
        stats.lights_left_out = stats.lights_left_out.max(v.left_out as u32);
        stats.light_load = stats.light_load.max(v.load);
        self.lighting.write(&self.ctx.queue, slot, &v);
        v
    }

    /// One pass's uniforms. `lights`: its view's, and the block they were uploaded to ([`Renderer::view_lights`]).
    fn globals_for(
        &self,
        p: &Prepared,
        view_proj: [Mat4; 2],
        eye: [Vec4; 2],
        lights: (u64, &ViewLights),
        encode_srgb: bool,
    ) -> Globals {
        let (k, c, a) = (p.key_dir, p.key_color, p.ambient);
        let (slot, view) = lights;
        let mut g = Globals {
            view_proj: view_proj.map(|m| m.to_cols_array_2d()),
            light_vp: p.light_vp.to_cols_array_2d(),
            eye: eye.map(|e| e.to_array()),
            key_dir: [k.x, k.y, k.z, if p.shadows { 1.0 } else { 0.0 }],
            key_color: [c.x, c.y, c.z, 0.0],
            ambient: [a.x, a.y, a.z, 0.0],
            // A target without an sRGB format gets the transfer applied in the shader (review L1).
            counts: [view.lights.len() as u32, encode_srgb as u32, p.time.to_bits(), p.clock.to_bits()],
            fog: [p.sky[0], p.sky[1], p.sky[2], p.fog_density],
            ..Globals::zeroed()
        };
        match &view.grid {
            None => g.lights[..view.lights.len()].copy_from_slice(&view.lights),
            Some(grid) => {
                g.grid = grid.place.rows;
                g.grid_slices = [grid.place.scale, grid.place.bias, 0.0, 0.0];
                let words = view.lights.len().div_ceil(32) as u32;
                g.grid_at = [slot as u32 * MAX_LIGHTS as u32, slot as u32 * (MASKS * MASK_WORDS) as u32, words, 0];
            }
        }
        g
    }

    fn ensure_slots(&mut self, needed: u64) {
        if needed > self.globals_slots {
            self.globals_slots = needed.next_power_of_two();
            self.globals = Self::globals_buffer(&self.ctx.device, self.globals_slots);
            self.instances.unbind();
        }
        self.instances.bind(&self.ctx.device, &self.globals);
    }

    fn write_slot(&self, slot: u64, g: &Globals) {
        self.ctx.queue.write_buffer(&self.globals, slot * SLOT, bytemuck::bytes_of(g));
    }

    fn shadow_pass(
        &self,
        enc: &mut wgpu::CommandEncoder,
        p: &Prepared,
        slot: u64,
        ts: Option<wgpu::RenderPassTimestampWrites<'_>>,
    ) -> u32 {
        let mut draws = 0;
        let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("shadow"),
            color_attachments: &[],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &self.lighting.shadow_view,
                depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Store }),
                stencil_ops: None,
            }),
            timestamp_writes: ts,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        rp.set_pipeline(&self.shaders.shadow);
        rp.set_bind_group(0, self.instances.loose(), &[(slot * SLOT) as u32]);
        rp.set_vertex_buffer(1, self.instances.list());
        for r in p.ranges.iter().filter(|r| r.shadows && (r.pass == 0 || r.pass == 3)) {
            self.shadow_draw(&mut rp, (r.look, false), &self.meshes[&r.mesh].full, r.instances.clone());
            draws += 1;
        }
        for d in &p.kept_shadow {
            rp.set_bind_group(0, self.instances.page(d.page), &[(slot * SLOT) as u32]);
            let mesh = self.meshes[&d.mesh].triangles(d.version);
            self.shadow_draw(&mut rp, (d.look, d.fades), mesh, d.list.clone());
            draws += 1;
        }
        // Whole until its pipeline is there.
        let thin = self.shaders.fading.values().next().map_or(&self.shaders.skin_shadow, |f| &f.skin_shadow);
        draws + self.skin.draw_shadow(&mut rp, thin, &self.shaders.skin_shadow)
    }

    /// Draw these into the shadow map, with `look`'s holes if it has any, thinned out if they fade.
    fn shadow_draw(
        &self,
        rp: &mut wgpu::RenderPass<'_>,
        (look, fades): (u32, bool),
        mesh: &Triangles,
        instances: std::ops::Range<u32>,
    ) {
        let own = |l: &crate::materials::Look| {
            let extra = mesh.extra.as_ref()?;
            let bound = self.materials.bind(look);
            // As in `look_draw`: until those that fade are there, it is drawn as ever.
            let either = [fades, false];
            // Any target's: the shadow map is the same for all.
            let holes_of =
                |fades: bool| self.shaders.mapped.iter().find(|(t, _)| t.fades == fades).map(|m| &m.1.shadow);
            let holes = || either.into_iter().filter(|_| l.blend == Blend::Cutout).find_map(holes_of);
            let Some(c) = &l.custom else { return Some((holes()?, bound?, extra)) };
            let theirs = c.known(&self.customs).and_then(|k| {
                let of = |fades| self.customs.pipeline(&c.shader, None, Part::shadow(l, k.shader.moves, fades)?);
                Some((either.into_iter().find_map(of)?, bound?, extra))
            });
            theirs.or_else(|| Some((holes()?, self.materials.blank()?, extra)))
        };
        match self.materials.look(look).and_then(own) {
            Some((pipeline, maps, extra)) => {
                rp.set_pipeline(pipeline);
                rp.set_bind_group(2, maps, &[]);
                rp.set_vertex_buffer(2, extra.slice(..));
            }
            None => {
                let fading = self.shaders.fading.values().next().filter(|_| fades);
                rp.set_pipeline(fading.map_or(&self.shaders.shadow, |f| &f.shadow));
            }
        }
        mesh.draw(rp, instances);
    }

    /// Draw these with `look`, into `t`, which says whether they fade, if it is their `go`. Returns how many draws that
    /// took.
    fn look_draw(
        &self,
        rp: &mut wgpu::RenderPass<'_>,
        t: Target,
        (look, go): (u32, Go),
        mesh: &Triangles,
        instances: std::ops::Range<u32>,
    ) -> u32 {
        // In the order they are drawn. The front sides of a see-through thing alone, or after the back sides.
        let engine_s = |l: &crate::materials::Look, t: Target| -> Option<Vec<&wgpu::RenderPipeline>> {
            let pl = self.shaders.mapped.get(&t)?;
            let k = usize::from(l.both_sides);
            Some(match l.blend {
                Blend::Solid => vec![&pl.solid[k]],
                Blend::Cutout => vec![&pl.cutout[k]],
                Blend::Blended => pl.blended[..=k].iter().rev().collect(),
            })
        };
        // Until those that fade are there, it is drawn as ever.
        let either = [t, t.fading(false)];
        let of = self.materials.look(look).and_then(|l| {
            let bound = self.materials.bind(look);
            // The two of a solid surface with a player's shader.
            let mut in_two = false;
            let (pipelines, group) = if l.custom.is_some() {
                // Not here, broken, or by a player who is hidden: the plain values, as a material without maps has them.
                let theirs = either.iter().find_map(|t| self.customs.draws(l, *t)).zip(bound);
                let plain = || either.iter().find_map(|t| engine_s(l, *t)).zip(self.materials.blank());
                in_two = theirs.is_some() && l.blend == Blend::Solid;
                theirs.or_else(plain)?
            } else {
                either.iter().find_map(|t| engine_s(l, *t)).zip(bound)?
            };
            Some((pipelines, group, mesh.extra.as_ref()?, in_two))
        });
        let in_two = of.as_ref().is_some_and(|o| o.3);
        if in_two == (go == Go::Rest) {
            return 0;
        }
        let Some((mut pipelines, maps, extra, _)) = of else {
            // Plain, or its pipelines are still being made: then its colours are drawn alone.
            let (main, ghost) = match self.shaders.fading.get(&t) {
                Some(pl) => (&pl.main, &pl.ghost),
                None => {
                    let pl = &self.shaders.scene[&t.fading(false)];
                    (&pl.main, &pl.ghost)
                }
            };
            let seen_through = self.materials.blend(look) == Blend::Blended;
            rp.set_pipeline(if seen_through { ghost } else { main });
            mesh.draw(rp, instances);
            return 1;
        };
        match go {
            Go::Rest => {}
            Go::Depth => pipelines.truncate(1),
            Go::Color => drop(pipelines.remove(0)),
        }
        rp.set_bind_group(2, maps, &[]);
        rp.set_vertex_buffer(2, extra.slice(..));
        for pipeline in &pipelines {
            rp.set_pipeline(pipeline);
            mesh.draw(rp, instances.clone());
        }
        pipelines.len() as u32
    }

    /// Draw the far cells' stand-ins. The list and the scene's pipeline are to be set again afterwards.
    fn far_draw(&self, rp: &mut wgpu::RenderPass<'_>, p: &Prepared, pl: &ScenePipelines) -> u32 {
        let mut draws = 0;
        for (k, i) in p.far.iter().enumerate() {
            let Some((corners, n)) = self.resting.stand_in(*i) else { continue };
            if draws == 0 {
                rp.set_pipeline(&pl.far);
                rp.set_vertex_buffer(1, self.instances.places());
            }
            rp.set_vertex_buffer(0, corners.slice(..));
            rp.draw(0..n, k as u32..k as u32 + 1);
            draws += 1;
        }
        if draws > 0 {
            rp.set_vertex_buffer(1, self.instances.list());
        }
        draws
    }

    /// Draw these of the picture's list into `t`, for the view in `slot`, in their order. Bind group 0 has the loose records
    /// again afterwards.
    fn list_draw(&self, rp: &mut wgpu::RenderPass<'_>, draws: &[Draw], slot: u64, t: Target, go: Go) -> u32 {
        let slot = [(slot * SLOT) as u32];
        let mut n = 0;
        if !draws.is_empty() {
            rp.set_vertex_buffer(1, self.instances.list());
        }
        for d in draws {
            rp.set_bind_group(0, self.instances.page(d.page), &slot);
            let mesh = self.meshes[&d.mesh].triangles(d.version);
            n += self.look_draw(rp, t.fading(d.fades), (d.look, go), mesh, d.list.clone());
        }
        if !draws.is_empty() {
            rp.set_bind_group(0, self.instances.loose(), &slot);
        }
        n
    }

    /// Draw the scene: the avatars, the items, the overlays, then the front items. With an overlay that blurs what is
    /// behind it, in two passes: the world up to the overlays, whose blurred picture the second pass draws under them.
    fn scene_pass(
        &self,
        enc: &mut wgpu::CommandEncoder,
        p: &Prepared,
        slot: u64,
        t: &PassTarget<'_>,
        ts: Option<wgpu::RenderPassTimestampWrites<'_>>,
    ) -> u32 {
        let mut draws = 0;
        let pl = &self.shaders.scene[&t.pipelines];
        // The sky is the fog's colour too: on a target the shader encodes for, encode it the same way.
        let sky = if t.encode { p.sky.map(srgb_encode) } else { p.sky };
        let sky = wgpu::Color { r: sky[0] as f64, g: sky[1] as f64, b: sky[2] as f64, a: 1.0 };
        let behind = t.backdrop.zip(pl.backdrop.as_ref().zip(self.shaders.blur.get(&t.pipelines.format)));
        // The frame's first pass writes the timer's start and its last the end: here that may be the two halves.
        let (start, end) = match (&ts, behind) {
            (Some(w), Some(_)) => {
                let half = |begin: Option<u32>, end: Option<u32>| {
                    (begin.is_some() || end.is_some()).then_some(wgpu::RenderPassTimestampWrites {
                        query_set: w.query_set,
                        beginning_of_pass_write_index: begin,
                        end_of_pass_write_index: end,
                    })
                };
                (half(w.beginning_of_pass_write_index, None), half(None, w.end_of_pass_write_index))
            }
            _ => (ts, None),
        };
        {
            let resolve = behind.map_or(t.resolve, |(b, _)| Some(&b.world));
            let mut rp = self.begin_scene(enc, slot, t, (Some(sky), resolve, behind.is_some()), start);
            // The avatars first: opaque, so before anything blended.
            let foxes = if behind.is_some() { Foxes::Others } else { Foxes::All };
            draws += self.skin.draw(&mut rp, &self.shaders.skin[&t.pipelines], foxes);
            draws += self.list_draw(&mut rp, &p.kept, slot, t.pipelines, Go::Rest);
            draws += self.far_draw(&mut rp, p, pl);
            draws += self.items_draw(&mut rp, p, t.pipelines, 0..=0, Go::Rest);
            // After what else is solid, so that it hides them.
            for go in p.goes() {
                draws += self.list_draw(&mut rp, &p.kept, slot, t.pipelines, *go);
                draws += self.items_draw(&mut rp, p, t.pipelines, 0..=0, *go);
            }
            // The faces are opaque too. Last: of two things in the same place the later one shows, and a picture is on what
            // it lies on.
            draws += self.faces_draw(&mut rp, p, t.pipelines, false);
            draws += self.list_draw(&mut rp, &p.blended[0], slot, t.pipelines, Go::Rest);
            draws += self.items_draw(&mut rp, p, t.pipelines, 1..=2, Go::Rest);
            if behind.is_none() {
                draws += self.front_draw(&mut rp, p, slot, t.pipelines);
            }
        }
        if let Some((b, (patch, blur))) = behind {
            b.blur(&self.ctx.queue, enc, blur, t.extent);
            let mut rp = self.begin_scene(enc, slot, t, (None, t.resolve, false), end);
            rp.set_pipeline(patch);
            rp.set_bind_group(3, &b.shown, &[]);
            for &k in &self.overlay.order[..p.overlays] {
                let s = &self.overlay.slots[k];
                let Some(SlotImage { bind, .. }) = s.current.as_ref().filter(|_| s.blur) else { continue };
                rp.set_bind_group(2, bind, &[]);
                rp.draw(0..s.vertices, 0..1);
                draws += 1;
            }
            // Its hands stay sharp, as what they hold does.
            draws += self.skin.draw(&mut rp, &self.shaders.skin[&t.pipelines], Foxes::Own);
            draws += self.front_draw(&mut rp, p, slot, t.pipelines);
        }
        draws
    }

    /// What lies over the world: the overlays, then the front items and their faces, the see-through ones last.
    fn front_draw(&self, rp: &mut wgpu::RenderPass<'_>, p: &Prepared, slot: u64, t: Target) -> u32 {
        let pl = &self.shaders.scene[&t];
        let mut n = self.overlay_draw(rp, p, pl) + self.items_draw(rp, p, t, 3..=3, Go::Rest);
        n += p.goes().iter().map(|go| self.items_draw(rp, p, t, 3..=3, *go)).sum::<u32>();
        n += self.faces_draw(rp, p, t, true);
        n + self.list_draw(rp, &p.blended[1], slot, t, Go::Rest)
    }

    /// Begin a scene pass into `t`, its groups 0 and 1 bound. `clear`: the sky to start from, or `None` to go on from
    /// what is there; `resolve`: where the samples go at its end; `go_on`: another pass goes on from this one.
    fn begin_scene<'e>(
        &self,
        enc: &'e mut wgpu::CommandEncoder,
        slot: u64,
        t: &PassTarget<'_>,
        (clear, resolve, go_on): (Option<wgpu::Color>, Option<&wgpu::TextureView>, bool),
        ts: Option<wgpu::RenderPassTimestampWrites<'_>>,
    ) -> wgpu::RenderPass<'e> {
        let store = |keep: bool| if keep { wgpu::StoreOp::Store } else { wgpu::StoreOp::Discard };
        let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("scene"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: t.color,
                depth_slice: None,
                resolve_target: resolve,
                ops: wgpu::Operations {
                    load: clear.map_or(wgpu::LoadOp::Load, wgpu::LoadOp::Clear),
                    store: store(go_on || resolve.is_none()),
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: t.depth,
                depth_ops: Some(wgpu::Operations {
                    load: clear.map_or(wgpu::LoadOp::Load, |_| wgpu::LoadOp::Clear(0.0)),
                    store: store(go_on || t.store_depth),
                }),
                stencil_ops: None,
            }),
            timestamp_writes: ts,
            occlusion_query_set: None,
            multiview_mask: t.pipelines.multiview.then(|| std::num::NonZeroU32::new(0b11).expect("non-zero")),
        });
        rp.set_viewport(0.0, 0.0, t.extent[0] as f32, t.extent[1] as f32, 0.0, 1.0);
        rp.set_scissor_rect(0, 0, t.extent[0], t.extent[1]);
        rp.set_bind_group(0, self.instances.loose(), &[(slot * SLOT) as u32]);
        rp.set_bind_group(1, &self.lighting.bind, &[]);
        rp
    }

    /// The scene's items of these passes ([`Prepared::ranges`]).
    fn items_draw(
        &self,
        rp: &mut wgpu::RenderPass<'_>,
        p: &Prepared,
        t: Target,
        passes: std::ops::RangeInclusive<u8>,
        go: Go,
    ) -> u32 {
        let mut draws = 0;
        let pl = &self.shaders.scene[&t];
        rp.set_vertex_buffer(1, self.instances.list());
        for DrawRange { pass, look, mesh, instances, .. } in p.ranges.iter().filter(|r| passes.contains(&r.pass)) {
            let mesh = &self.meshes[mesh].full;
            let pipeline = match pass {
                0 | 3 => {
                    draws += self.look_draw(rp, t, (*look, go), mesh, instances.clone());
                    continue;
                }
                1 => &pl.ghost,
                _ => &pl.outline,
            };
            rp.set_pipeline(pipeline);
            mesh.draw(rp, instances.clone());
            draws += 1;
        }
        draws
    }

    /// The faces on the front items, or on the rest.
    fn faces_draw(&self, rp: &mut wgpu::RenderPass<'_>, p: &Prepared, t: Target, front: bool) -> u32 {
        let pl = &self.shaders.scene[&t];
        let fading = self.shaders.fading.get(&t.fading(true));
        let (mut draws, mut fades) = (0, false);
        for f in p.faces.iter().filter(|f| f.front == front) {
            if draws == 0 {
                let m = &self.meshes[&MeshKey::Square(false)].full;
                rp.set_pipeline(&pl.face);
                rp.set_vertex_buffer(0, m.vb.slice(..));
                rp.set_index_buffer(m.ib.slice(..), wgpu::IndexFormat::Uint32);
            }
            if f.fades != fades {
                fades = f.fades;
                rp.set_pipeline(fading.filter(|_| fades).map_or(&pl.face, |f| &f.face));
            }
            rp.set_bind_group(2, crate::faces::FaceGpu::bind(&self.images, f.texture), &[]);
            rp.draw_indexed(0..6, 0, f.instance..f.instance + 1);
            draws += 1;
        }
        draws
    }

    /// The overlays, if this frame has any: after the scene's items, before the front items, in order.
    fn overlay_draw(&self, rp: &mut wgpu::RenderPass<'_>, p: &Prepared, pl: &ScenePipelines) -> u32 {
        let mut draws = 0;
        for &k in &self.overlay.order[..p.overlays] {
            let Some(SlotImage { bind: bg, .. }) = self.overlay.slots[k].current.as_ref() else { continue };
            if draws == 0 {
                rp.set_pipeline(&pl.overlay);
            }
            rp.set_bind_group(2, bg, &[]);
            rp.draw(0..self.overlay.slots[k].vertices, 0..1);
            draws += 1;
        }
        draws
    }

    /// Upload each overlay's model matrix into its slot, and its image when the slot's `Arc` changed. An overlay with
    /// a malformed image is skipped. The count of slots filled, in order.
    /// Gives each overlay a slot, in order, and returns how many there are. An image a slot already shows (the same
    /// `Arc`) is drawn from that slot wherever it is in the list, so an overlay that comes or goes (a cursor, a notice)
    /// moves no other overlay's texture. A new image goes into a free slot whose texture has its size, written in
    /// place, and only otherwise into a new texture: a menu panel that changes its hover rewrites its texture
    /// (friend test 2026-11-26, a slow frame at each hover on NVIDIA 620.73).
    fn prepare_overlays(&mut self, overlays: &[Overlay], anchor: Pos, stats: &mut FrameStats) -> usize {
        let valid: Vec<&Overlay> = overlays
            .iter()
            .filter(|ov| {
                let img = &ov.image;
                img.width > 0 && img.height > 0 && img.rgba.len() as u64 == img.width as u64 * img.height as u64 * 4
            })
            .collect();
        let gpu = &mut self.overlay;
        let (slots, bgl, sampler) = (&mut gpu.slots, &gpu.bgl, &gpu.sampler);
        let mut taken = vec![false; slots.len()];
        let mut assigned: Vec<Option<usize>> = vec![None; valid.len()];
        // The same image a slot already shows.
        for (i, ov) in valid.iter().enumerate() {
            let same = (0..slots.len())
                .find(|&k| !taken[k] && slots[k].current.as_ref().is_some_and(|c| Arc::ptr_eq(&c.image, &ov.image)));
            if let Some(k) = same {
                taken[k] = true;
                assigned[i] = Some(k);
            }
        }
        // A new image: a free slot of its size, written in place; else a free slot or a new one, with a new texture.
        for (i, ov) in valid.iter().enumerate() {
            if assigned[i].is_some() {
                continue;
            }
            let img = &ov.image;
            let sized = (0..slots.len()).find(|&k| {
                !taken[k]
                    && slots[k]
                        .current
                        .as_ref()
                        .is_some_and(|c| c.image.width == img.width && c.image.height == img.height)
            });
            let k = if let Some(k) = sized {
                let cur = slots[k].current.as_mut().expect("a sized slot shows an image");
                write_overlay(&self.ctx.queue, &cur.texture, img);
                cur.image = img.clone();
                stats.overlay_writes += 1;
                k
            } else {
                let k = match (0..slots.len()).find(|&k| !taken[k]) {
                    Some(k) => k,
                    None => {
                        slots.push(OverlayGpu::slot(&self.ctx.device));
                        taken.push(false);
                        slots.len() - 1
                    }
                };
                let (texture, bind) = OverlayGpu::upload(&self.ctx, bgl, sampler, &slots[k].uniform, img);
                slots[k].current = Some(SlotImage { image: img.clone(), texture, bind });
                stats.overlay_uploads += 1;
                k
            };
            taken[k] = true;
            assigned[i] = Some(k);
        }
        self.overlay.order.clear();
        for (ov, k) in valid.iter().zip(assigned) {
            let k = k.expect("every overlay was given a slot");
            // Tessellate the same image in one draw. At 64 strips per radian, the
            // largest chord departs from a metre-radius cylinder by about 31 micrometres.
            let [w, h] = ov.size;
            let (scale, angle, strips) = match ov.radius {
                Some(r) if r.is_finite() && r > 0. => {
                    let angle = w / r;
                    ([r, h, r], angle, (angle * 64.).ceil().clamp(1., 256.) as u32)
                }
                _ => ([w, h, 1.], 0., 1),
            };
            self.overlay.slots[k].vertices = strips * 6;
            let blur = if ov.blur > 0.0 { ov.blur.min(1.0) } else { 0.0 };
            self.overlay.slots[k].blur = blur > 0.0;
            let model = anchored_model(anchor, &ov.pose, scale);
            self.ctx.queue.write_buffer(
                &self.overlay.slots[k].uniform,
                0,
                bytemuck::bytes_of(&OverlayUniform {
                    model: model.to_cols_array_2d(),
                    arc: [angle, strips as f32, w / h, blur],
                }),
            );
            self.overlay.order.push(k);
        }
        self.overlay.order.len()
    }

    /// Resolve one layer of our depth into one layer of the headset's.
    fn depth_copy(
        &self,
        enc: &mut wgpu::CommandEncoder,
        src: &wgpu::TextureView,
        dst: &wgpu::TextureView,
        how: DepthResolve,
        ts: Option<wgpu::RenderPassTimestampWrites<'_>>,
    ) {
        let DepthResolve { format, multisampled, extent } = how;
        let from = &self.layouts.depth[usize::from(multisampled)];
        let bg = self.ctx.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("depth resolve"),
            layout: &from.bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: from.binding,
                resource: wgpu::BindingResource::TextureView(src),
            }],
        });
        let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("depth resolve"),
            color_attachments: &[],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: dst,
                depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(0.0), store: wgpu::StoreOp::Store }),
                stencil_ops: None,
            }),
            timestamp_writes: ts,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        rp.set_viewport(0.0, 0.0, extent[0] as f32, extent[1] as f32, 0.0, 1.0);
        rp.set_scissor_rect(0, 0, extent[0], extent[1]);
        rp.set_pipeline(&self.shaders.depth[&(format, multisampled)]);
        rp.set_bind_group(0, &bg, &[]);
        rp.draw(0..3, 0..1);
    }

    fn finish(
        &mut self,
        mut enc: wgpu::CommandEncoder,
        timing: Option<usize>,
        fresh: Option<f64>,
        t0: std::time::Instant,
        mut stats: FrameStats,
    ) -> FrameStats {
        if let (Some(slot), Some(t)) = (timing, self.timer.as_ref()) {
            t.resolve(&mut enc, slot);
        }
        let commands = enc.finish();
        let submit = std::time::Instant::now();
        self.ctx.queue.submit([commands]);
        stats.submit_ms = submit.elapsed().as_secs_f64() * 1e3;
        if let (Some(slot), Some(t)) = (timing, self.timer.as_mut()) {
            t.submitted(slot);
        }
        stats.gpu_ms = fresh;
        stats.cpu_record_ms = t0.elapsed().as_secs_f64() * 1e3;
        stats
    }
}

/// The targets [`Renderer::render_stereo`] keeps start at this index (below it: the desktop's and captures').
const STEREO_TARGETS: usize = 4;

/// What a set of targets must allow.
#[derive(Clone, Copy)]
struct TargetUse {
    layers: u32,
    /// Our depth is read by the headset's depth resolve.
    sampled_depth: bool,
}

/// How the headset's depth is resolved: its format, whether ours is multisampled, and the drawn extent.
#[derive(Clone, Copy)]
struct DepthResolve {
    format: wgpu::TextureFormat,
    multisampled: bool,
    extent: [u32; 2],
}

/// One scene pass's attachments.
struct PassTarget<'a> {
    color: &'a wgpu::TextureView,
    resolve: Option<&'a wgpu::TextureView>,
    depth: &'a wgpu::TextureView,
    store_depth: bool,
    extent: [u32; 2],
    /// The blurred world, when an overlay of this frame has it behind it.
    backdrop: Option<&'a Backdrop>,
    /// The pipelines it draws with, and so whether it draws both eyes.
    pipelines: Target,
    /// The target's format isn't sRGB, so the shader encodes; the clear colour is encoded the same way.
    encode: bool,
}

/// One face to draw: its texture among the renderer's faces, and its instance.
struct DrawFace {
    texture: usize,
    instance: u32,
    front: bool,
    fades: bool,
}

/// Which of a picture's things a go over them draws. Solid surfaces with a player's shader have two of their own: the
/// depth of all, and then what can be seen of them (custom.rs).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Go {
    Rest,
    Depth,
    Color,
}

/// Instances of one mesh drawn together.
struct DrawRange {
    /// 0 opaque, 1 ghosts, 2 outlines, 3 in front of the overlay.
    pass: u8,
    look: u32,
    mesh: MeshKey,
    /// Whether they cast a shadow.
    shadows: bool,
    instances: std::ops::Range<u32>,
}

/// One frame's shared inputs: instance ranges, lights and the shadow box.
struct Prepared {
    /// Pass 0 opaque, 1 ghosts, 2 outlines, 3 the front items (drawn after the overlay).
    ranges: Vec<DrawRange>,
    /// Something in the picture has a material beyond plain colours.
    dressed: bool,
    /// The see-through things, far to near: in the world, and over the overlays.
    blended: [Vec<Draw>; 2],
    /// What is drawn of the kept world that hides what is behind it, and what of it casts the key light's shadow.
    kept: Vec<Draw>,
    /// The cells drawn as their stand-ins, in the order of their places.
    far: Vec<usize>,
    kept_shadow: Vec<Draw>,
    faces: Vec<DrawFace>,
    /// The overlays' uniforms and textures uploaded, in their slots 0.. in order: draw that many.
    overlays: usize,
    /// One of them blurs the world behind it.
    blurs: bool,
    anchor: Pos,
    light_vp: Mat4,
    key_dir: Vec3,
    key_color: Vec3,
    ambient: Vec3,
    sky: [f32; 3],
    fog_density: f32,
    lights: FrameLights,
    shadows: bool,
    /// [`Scene::time`].
    time: f32,
    /// What the fades go by.
    clock: f32,
    /// The looks in it with a player's shader.
    custom: Vec<u32>,
}

impl Prepared {
    /// The goes after [`Go::Rest`]: none if nothing here has a player's shader.
    fn goes(&self) -> &'static [Go] {
        if self.custom.is_empty() { &[] } else { &[Go::Depth, Go::Color] }
    }
}

/// A headset's swapchain images for one frame (xr.md 4.2): two array layers each, left eye first.
pub struct StereoTarget<'a> {
    /// sRGB colour, wrapped in COLOR_TARGET.
    pub color: &'a wgpu::Texture,
    /// The depth swapchain's image, when the runtime takes depth; wrapped in DEPTH_STENCIL_WRITE.
    pub depth: Option<&'a wgpu::Texture>,
    /// The drawn rectangle, from the origin: the render scale (render.md 10).
    pub extent: [u32; 2],
}

/// One array layer of a texture, as a 2D view.
pub(crate) fn layer_view(t: &wgpu::Texture, layer: u32) -> wgpu::TextureView {
    t.create_view(&wgpu::TextureViewDescriptor {
        dimension: Some(wgpu::TextureViewDimension::D2),
        base_array_layer: layer,
        array_layer_count: Some(1),
        ..Default::default()
    })
}

/// All of a texture's layers as one array view.
pub(crate) fn array_view(t: &wgpu::Texture) -> wgpu::TextureView {
    t.create_view(&wgpu::TextureViewDescriptor {
        dimension: Some(wgpu::TextureViewDimension::D2Array),
        base_array_layer: 0,
        array_layer_count: Some(t.depth_or_array_layers()),
        ..Default::default()
    })
}

/// An object's model matrix relative to the frame's anchor, along world axes: the f64 difference, then f32.
impl OverlayGpu {
    fn new(
        device: &wgpu::Device,
        globals: &wgpu::BindGroupLayout,
        shadow: &wgpu::BindGroupLayout,
        shown: &wgpu::BindGroupLayout,
    ) -> OverlayGpu {
        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("overlay"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: wgpu::BufferSize::new(std::mem::size_of::<OverlayUniform>() as u64),
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        // Groups 0 and 1 as the scene's (the pass binds them), 2 the overlay's.
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("overlay"),
            bind_group_layouts: &[Some(globals), Some(shadow), Some(&bgl)],
            immediate_size: 0,
        });
        let backdrop_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("backdrop patch"),
            bind_group_layouts: &[Some(globals), Some(shadow), Some(&bgl), Some(shown)],
            immediate_size: 0,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("overlay"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        OverlayGpu { bgl, layout, backdrop_layout, sampler, slots: Vec::new(), order: Vec::new() }
    }

    fn slot(device: &wgpu::Device) -> OverlaySlot {
        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("overlay"),
            size: std::mem::size_of::<OverlayUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        OverlaySlot { uniform, current: None, vertices: 6, blur: false }
    }

    fn upload(
        ctx: &GpuContext,
        bgl: &wgpu::BindGroupLayout,
        sampler: &wgpu::Sampler,
        uniform: &wgpu::Buffer,
        img: &OverlayImage,
    ) -> (wgpu::Texture, wgpu::BindGroup) {
        let size = wgpu::Extent3d { width: img.width, height: img.height, depth_or_array_layers: 1 };
        let tex = ctx.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("overlay"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        write_overlay(&ctx.queue, &tex, img);
        let view = tex.create_view(&Default::default());
        let bind = ctx.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("overlay"),
            layout: bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: uniform.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&view) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(sampler) },
            ],
        });
        (tex, bind)
    }
}

/// An overlay image into its texture, which has the image's size.
fn write_overlay(queue: &wgpu::Queue, tex: &wgpu::Texture, img: &OverlayImage) {
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: tex,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        &img.rgba,
        wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(img.width * 4), rows_per_image: None },
        wgpu::Extent3d { width: img.width, height: img.height, depth_or_array_layers: 1 },
    );
}

fn anchored_model(anchor: Pos, pose: &WorldPose, s: [f32; 3]) -> Mat4 {
    let r = DMat3::from_quat(pose.rot.normalize());
    let t = offset_vec(pose.pos - anchor);
    let c =
        |v: DVec3, k: f32| Vec4::new((v.x * k as f64) as f32, (v.y * k as f64) as f32, (v.z * k as f64) as f32, 0.0);
    Mat4::from_cols(
        c(r.x_axis, s[0]),
        c(r.y_axis, s[1]),
        c(r.z_axis, s[2]),
        Vec4::new(t.x as f32, t.y as f32, t.z as f32, 1.0),
    )
}

/// A view's matrix from anchor space, and its eye in anchor space: the eye's rotation and its small offset from
/// the anchor, in f64, then f32.
fn anchored_view(anchor: Pos, cam: &Camera) -> (Mat4, Vec3) {
    let eye = offset_vec(cam.pose.pos - anchor);
    let inv: DQuat = cam.pose.rot.inverse();
    let r = DMat3::from_quat(inv);
    let t = -(inv * eye);
    let c = |v: DVec3| Vec4::new(v.x as f32, v.y as f32, v.z as f32, 0.0);
    (
        Mat4::from_cols(c(r.x_axis), c(r.y_axis), c(r.z_axis), Vec4::new(t.x as f32, t.y as f32, t.z as f32, 1.0)),
        eye.as_vec3(),
    )
}

/// An indexed mesh's triangles, each facing the way its corners do on average.
fn soup(Made { v, i, .. }: Made) -> Arc<[Triangle]> {
    let triangle = |i: &[u32; 3]| {
        let at = |k: usize| v[i[k] as usize];
        let normal = (0..3).map(|k| Vec3::from(at(k).normal)).sum::<Vec3>().normalize_or(Vec3::Y);
        Triangle { at: [0, 1, 2].map(|k| at(k).pos.into()), normal, look: [0.0; 8] }
    };
    i.as_chunks::<3>().0.iter().map(triangle).collect()
}

impl crate::instances::Models for Renderer {
    fn fit(&mut self, it: &DrawItem) -> Fitted {
        self.fitted(it)
    }

    fn triangles(&mut self, mesh: &MeshKey, off: f64) -> Option<Arc<[Triangle]>> {
        let made = |t: Made, mirrored| vec![(0.0, soup(t.wound(mirrored)))];
        let versions = match *mesh {
            // Its simpler versions come with it, from the simplifying thread.
            MeshKey::Blob(..) => self.models.get(mesh)?,
            MeshKey::Sphere(m) => self.models.entry(*mesh).or_insert_with(|| made(capsule_mesh(0.0, 8, 2), m)),
            MeshKey::Capsule(q, m) => {
                self.models.entry(*mesh).or_insert_with(|| made(capsule_mesh(q as f32 / 64.0, 8, 2), m))
            }
            MeshKey::Box(m) => self.models.entry(*mesh).or_insert_with(|| made(box_mesh(), m)),
            MeshKey::Bounds => self.models.entry(*mesh).or_insert_with(|| made(box_mesh(), false)),
            MeshKey::Square(m) => self.models.entry(*mesh).or_insert_with(|| made(square_mesh(), m)),
        };
        versions.iter().rev().find(|(o, _)| f64::from(*o) <= off).or(versions.first()).map(|(_, m)| m.clone())
    }

    fn average(&self, of: &Image) -> Option<[f32; 3]> {
        match of {
            Image::Face(f) => self.faces.source.as_ref()?.average(&f.face),
            Image::Map(file, read, by) => {
                let source = self.faces.source.as_ref()?;
                let hidden = by.as_ref().is_some_and(|by| source.hides(by));
                if hidden { Some([1.0; 3]) } else { source.average_of(file, *read) }
            }
        }
    }
}

pub(crate) fn vertex_layouts() -> [Option<wgpu::VertexBufferLayout<'static>>; 2] {
    const V: [wgpu::VertexAttribute; 2] = wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3];
    [
        Some(wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<Vertex>() as u64,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &V,
        }),
        Some(LIST_LAYOUT),
    ]
}

/// A mesh's vertices and indices for upload.
fn drawn_vertices(m: &crate::mesh::DrawnMesh, mirrored: bool) -> Made {
    let v: Vec<Vertex> = m.positions.iter().zip(&m.normals).map(|(p, n)| Vertex { pos: *p, normal: *n }).collect();
    let i = m.triangles.iter().flatten().copied().collect();
    let extra = |k: usize| Extra {
        uv: m.uv.get(k).copied().unwrap_or_default(),
        tangent: m.tangents.get(k).copied().unwrap_or_default(),
        colour: m.colours.get(k).copied().unwrap_or([255; 4]),
    };
    let some = !m.uv.is_empty() || !m.colours.is_empty();
    let extra = (0..v.len()).filter(|_| some).map(extra).collect();
    Made { v, extra, i }.wound(mirrored)
}

/// Linear to sRGB, as lit.wgsl's `encode`.
fn srgb_encode(c: f32) -> f32 {
    if c <= 0.003_130_8 { c * 12.92 } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 }
}

/// `has`: what its [`Extra`]s hold.
fn upload(device: &wgpu::Device, made: &Made, has: Has) -> Mesh {
    let at = |v: &Vertex| Vec3::from(v.pos);
    let (low, high) = made.v.iter().fold((Vec3::MAX, Vec3::MIN), |(a, b), v| (a.min(at(v)), b.max(at(v))));
    Mesh {
        extent: made.v.iter().fold(Vec3::ZERO, |a, v| a.max(at(v).abs())),
        reach: made.v.iter().fold(0f32, |a, v| a.max(at(v).length())),
        middle: if made.v.is_empty() { Vec3::ZERO } else { (low + high) / 2.0 },
        has,
        tint: if has.colours { average_colour(made) } else { [1.0; 3] },
        full: triangles(device, made),
        simpler: Vec::new(),
    }
}

/// The average of a mesh's own colours, by area.
fn average_colour(m: &Made) -> [f32; 3] {
    let (mut sum, mut areas) = (Vec3::ZERO, 0.0);
    for t in m.i.as_chunks::<3>().0 {
        let [a, b, c] = t.map(|k| Vec3::from(m.v[k as usize].pos));
        let area = (b - a).cross(c - a).length();
        let of = |k: &u32| Vec3::from_slice(&m.extra[*k as usize].colour.map(f32::from)) / (3.0 * 255.0);
        sum += t.iter().map(of).sum::<Vec3>() * area;
        areas += area;
    }
    if areas > 0.0 { (sum / areas).to_array() } else { [1.0; 3] }
}

fn triangles(device: &wgpu::Device, Made { v, extra, i }: &Made) -> Triangles {
    use crate::gpu::init_buffer;
    let vertices = |label, bytes| init_buffer(device, label, bytes, wgpu::BufferUsages::VERTEX);
    Triangles {
        vb: vertices("mesh vertices", bytemuck::cast_slice(v)),
        ib: init_buffer(device, "mesh indices", bytemuck::cast_slice(i), wgpu::BufferUsages::INDEX),
        n: i.len() as u32,
        vertices: v.len() as u32,
        extra: (!extra.is_empty()).then(|| vertices("mesh, for materials", bytemuck::cast_slice(extra))),
    }
}

/// What the built-in shapes have.
const SHAPE_HAS: Has = Has { uv: true, colours: false };

/// A built-in shape, uploaded.
fn built_in(device: &wgpu::Device, key: MeshKey) -> Mesh {
    match key {
        MeshKey::Sphere(mirrored) => round_mesh(device, 0.0, mirrored),
        MeshKey::Capsule(q, mirrored) => round_mesh(device, q as f32 / 64.0, mirrored),
        MeshKey::Box(mirrored) => upload(device, &box_mesh().wound(mirrored), SHAPE_HAS),
        MeshKey::Bounds => upload(device, &box_mesh(), SHAPE_HAS),
        MeshKey::Square(mirrored) => upload(device, &square_mesh().wound(mirrored), SHAPE_HAS),
        MeshKey::Blob(..) => unreachable!("a mesh file is loaded"),
    }
}

/// A ball or capsule ([`capsule_mesh`]), 32 sides round, and simpler ones of 16 and 8.
fn round_mesh(device: &wgpu::Device, h: f32, mirrored: bool) -> Mesh {
    let mut m = upload(device, &capsule_mesh(h, 32, 8).wound(mirrored), SHAPE_HAS);
    for sides in [16u32, 8] {
        // The middle of a side lies this far inside the round one.
        let off = 1.0 - (std::f32::consts::PI / sides as f32).cos();
        m.simpler.push((off / m.reach, triangles(device, &capsule_mesh(h, sides, sides / 4).wound(mirrored))));
    }
    m
}

/// A unit sphere, counter-clockwise outward.
#[cfg(test)]
fn sphere_mesh(seg: u32, rings: u32) -> Made {
    capsule_mesh(0.0, seg, rings / 2)
}

/// A unit-radius capsule along Y with half-height `h` (0 is a sphere): two hemispheres of `half_rings` rings each,
/// joined by a cylinder. A picture goes once round it and once along it, its middle toward +Z and its edges at the back.
/// `seg` is a multiple of 4.
fn capsule_mesh(h: f32, seg: u32, half_rings: u32) -> Made {
    let (mut v, mut extra, mut idx) = (Vec::new(), Vec::new(), Vec::new());
    let length = std::f32::consts::PI + 2.0 * h;
    let half_rings = half_rings.max(1);
    // Rings from the top pole down: the top hemisphere offset by +h, then the bottom by −h.
    let mut rows: Vec<(f32, f32)> = Vec::new(); // (polar angle, y offset)
    for r in 0..=half_rings {
        rows.push((std::f32::consts::FRAC_PI_2 * r as f32 / half_rings as f32, h));
    }
    for r in 0..=half_rings {
        rows.push((std::f32::consts::FRAC_PI_2 * (1.0 + r as f32 / half_rings as f32), -h));
    }
    for (r, (th, dy)) in rows.iter().enumerate() {
        let down = th + if r as u32 > half_rings { 2.0 * h } else { 0.0 };
        for s in 0..=seg {
            // From the back on, round by +X.
            let ph = std::f32::consts::TAU * ((s + 3 * seg / 4) % seg) as f32 / seg as f32;
            let n = [th.sin() * ph.cos(), th.cos(), th.sin() * ph.sin()];
            v.push(Vertex { pos: [n[0], n[1] + dy, n[2]], normal: n });
            extra.push(Extra {
                uv: [1.0 - s as f32 / seg as f32, down / length],
                tangent: [ph.sin(), 0.0, -ph.cos(), 1.0],
                ..Extra::NONE
            });
        }
    }
    for r in 0..rows.len() as u32 - 1 {
        for s in 0..seg {
            let a = r * (seg + 1) + s;
            let b = a + seg + 1;
            idx.extend_from_slice(&[a, a + 1, b, a + 1, b + 1, b]);
        }
    }
    Made { v, extra, i: idx }
}

/// A cube of half-extent 1, counter-clockwise outward. A picture is whole on each side: upright on the four round it, its
/// upper edge at -Z on the top and at +Z on the bottom.
fn box_mesh() -> Made {
    let (mut v, mut extra, mut idx) = (Vec::new(), Vec::new(), Vec::new());
    for n in [Vec3::X, Vec3::NEG_X, Vec3::Y, Vec3::NEG_Y, Vec3::Z, Vec3::NEG_Z] {
        let a = if n.x.abs() > 0.5 { Vec3::Y } else { Vec3::X };
        let b = n.cross(a);
        let a = b.cross(n);
        let base = v.len() as u32;
        for (sa, sb) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
            let p = n + a * sa + b * sb;
            v.push(Vertex { pos: p.into(), normal: n.into() });
            let up = if n.y.abs() > 0.5 { Vec3::NEG_Z * n.y } else { Vec3::Y };
            let right = up.cross(n);
            extra.push(Extra {
                uv: [0.5 + 0.5 * p.dot(right), 0.5 - 0.5 * p.dot(up)],
                tangent: right.extend(1.0).to_array(),
                ..Extra::NONE
            });
        }
        idx.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }
    Made { v, extra, i: idx }
}

/// The square from -0.5 to 0.5 in the XY plane, toward +Z: a face, at its size.
fn square_mesh() -> Made {
    let corner = |x, y| Vertex { pos: [x, y, 0.0], normal: [0.0, 0.0, 1.0] };
    let v = vec![corner(-0.5, -0.5), corner(0.5, -0.5), corner(0.5, 0.5), corner(-0.5, 0.5)];
    let at = |v: &Vertex| Extra { uv: [v.pos[0] + 0.5, 0.5 - v.pos[1]], tangent: [1.0, 0.0, 0.0, 1.0], ..Extra::NONE };
    Made { extra: v.iter().map(at).collect(), v, i: vec![0, 1, 2, 0, 2, 3] }
}

/// A picture's surface: matt paper, so no highlight hides it.
pub(crate) const FACE_ROUGHNESS: f32 = 0.9;

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::shaders::{Sources, Variant};

    fn winding_outward(Made { v, i: idx, .. }: Made) {
        let mut checked = 0;
        for t in idx.chunks(3) {
            let [a, b, c] = [t[0], t[1], t[2]].map(|i| Vec3::from(v[i as usize].pos));
            let n = (b - a).cross(c - a);
            if n.length() < 1e-6 {
                continue; // a pole's degenerate triangle
            }
            let centre = (a + b + c) / 3.0;
            let out = Vec3::from(v[t[0] as usize].normal) + Vec3::from(v[t[1] as usize].normal);
            assert!(n.dot(out) > 0.0, "inward triangle at {centre:?}: face {n:?}, vertex normals {out:?}");
            checked += 1;
        }
        assert!(checked > 10);
    }

    /// Each frame looks at 16 mesh files at most, however many there are. One nothing draws goes after a while, one the
    /// kept world draws never, and one drawn again starts anew.
    #[test]
    fn unused_mesh_files_are_forgotten_a_few_looked_at_in_a_frame() {
        let key = |n: u32| {
            let mut h = [0; 32];
            h[..4].copy_from_slice(&n.to_be_bytes());
            MeshKey::Blob(pe_seams::BlobRef(pe_seams::Hash(h)), false)
        };
        let mut used = MeshUse { at: (0..1_000).map(|n| (key(n), 0)).collect(), last: None };
        let mut gone = Vec::new();
        for now in 1..=2_000 {
            if now % 100 == 0 {
                used.at.insert(key(5), now);
            }
            let looked = std::cell::Cell::new(0);
            gone.extend(used.unused(now, |k| {
                looked.set(looked.get() + 1);
                *k < key(3)
            }));
            assert!(looked.get() <= MESHES_LOOKED_AT);
            assert!(now > MESH_KEEP_FRAMES || gone.is_empty(), "forgotten too soon");
        }
        gone.sort();
        assert_eq!(gone, (3..1_000).filter(|n| *n != 5).map(key).collect::<Vec<_>>());
        assert_eq!(used.at.into_keys().collect::<Vec<_>>(), [key(0), key(1), key(2), key(5)]);
    }

    /// Both shader variants parse, validate and compile to SPIR-V on every run, multiview included, though no
    /// software adapter here draws it (review L1, part 2b). The multiview variant really uses `view_index`: it fails
    /// validation without the capability.
    #[test]
    fn both_shader_variants_validate_and_compile_to_spirv() {
        use wgpu::naga;
        let compile = |src: &str, caps: naga::valid::Capabilities| -> Result<Vec<u32>, String> {
            let m = naga::front::wgsl::parse_str(src).map_err(|e| e.emit_to_string(src))?;
            let info = naga::valid::Validator::new(naga::valid::ValidationFlags::all(), caps)
                .validate(&m)
                .map_err(|e| format!("{e:?}"))?;
            naga::back::spv::write_vec(&m, &info, &naga::back::spv::Options::default(), None).map_err(|e| e.to_string())
        };
        let base = naga::valid::Capabilities::default();
        let mv = Sources::default().scene_source(Variant { multiview: true, fades: false });
        assert!(compile(&mv, base).is_err(), "the multiview variant does not use view_index");
        for v in Variant::ALL {
            let caps = if v.multiview { base | naga::valid::Capabilities::MULTIVIEW } else { base };
            for source in [Sources::default().scene_source(v), Sources::default().mapped_source(v)] {
                assert!(!compile(&source, caps).unwrap_or_else(|e| panic!("{v:?}: {e}")).is_empty());
                assert_eq!(source.contains("left_out(i.on"), v.fades, "only what fades has holes");
            }
        }
        assert!(!compile(&Sources::default().depth_copy, base).expect("depth resolve").is_empty());
    }

    thread_local! {
        /// Shaders made on this thread light the scene through lit.wgsl's `next_light` ([`WITH_ITERATOR`]).
        static BY_ITERATOR: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    /// `shade_at`'s own arithmetic, written as a shader with its own response would be.
    const WITH_ITERATOR: &str = "
fn shade_by_iterator(world: vec3<f32>, normal: vec3<f32>, eye: vec3<f32>, base: vec3<f32>, emissive: vec3<f32>,
                     roughness: f32, metal: f32) -> vec3<f32> {
    let n = normalize(normal);
    let v = normalize(eye - world);
    let rough = clamp(roughness, 0.04, 1.0);
    let key = key_sample(world, n);
    var c = g.ambient.rgb * base * (1.0 - 0.5 * metal);
    c += brdf(n, v, key.dir, base, rough, metal) * key.color * key.strength;
    var found = lights_at(world);
    for (var i = next_light(&found); i >= 0; i = next_light(&found)) {
        let s = light_sample(i, world);
        c += brdf(n, v, s.dir, base, rough, metal) * s.color * s.strength;
    }
    return c + emissive;
}
";

    /// The scene's source, its response swapped for [`WITH_ITERATOR`]'s when a test asks.
    pub(crate) fn with_test_response(source: String) -> String {
        if !BY_ITERATOR.get() {
            return source;
        }
        let call = "return shade_at(";
        assert_eq!(source.matches(call).count(), 1, "scene.wgsl shades in one place");
        source.replace(call, "return shade_by_iterator(") + WITH_ITERATOR
    }

    /// A floor with a dozen balls on it, under the first `n` of two hundred coloured lamps in rows above it, a third
    /// of them spots.
    fn lamp_field(n: usize) -> Scene {
        use pe_seams::{Light, LightKind, Offset};
        let at = |p: [f64; 3]| Pos::ORIGIN.checked_add(Offset(p)).unwrap();
        let item = |p: [f64; 3], shape, radius| DrawItem {
            id: ObjectId::NONE,
            pose: WorldPose { pos: at(p), rot: DQuat::IDENTITY },
            scale: [1.0; 3],
            shape,
            appearance: DEFAULT_APPEARANCE,
            material: None,
            radius,
            outline: None,
            ghost: None,
            shadows: true,
        };
        let mut s = Scene::default();
        s.items.push(item([0.0, -0.05, -8.0], Shape::Box { half_extents: [12.0, 0.05, 12.0] }, 17.0));
        for i in 0..12 {
            let a = i as f64;
            s.items.push(item([(a * 2.4).sin() * 5.0, 0.4, -3.0 - a], Shape::Sphere { radius: 0.4 }, 0.4));
        }
        for i in 0..n {
            let kind =
                if i % 3 == 0 { LightKind::Spot { inner_angle: 0.3, outer_angle: 0.7 } } else { LightKind::Point };
            let color = [(i % 3) as f32 * 0.5, (i % 5) as f32 * 0.25, (i % 7) as f32 / 6.0];
            let p = [(i % 20) as f64 - 9.5, 0.9, (i / 20) as f64 * -1.8];
            s.lights.push(LightItem {
                id: ObjectId::NONE,
                pose: WorldPose { pos: at(p), rot: DQuat::from_rotation_x(-1.3) },
                light: Light { kind, color, intensity: 2.0, range: 1.0 + (i % 4) as f32 },
            });
        }
        s
    }

    /// A camera `y` m over the lamp field's near edge, tilted by `tilt`.
    fn field_camera(y: f64, tilt: f64) -> Camera {
        use crate::camera::{DepthRange, Fov};
        let pos = Pos::ORIGIN.checked_add(pe_seams::Offset([0.3, y, 0.5])).unwrap();
        let pose = WorldPose { pos, rot: DQuat::from_rotation_x(tilt) };
        Camera::placed(pose, Fov::symmetric(1.2, 16.0 / 9.0), DepthRange::DESKTOP)
    }

    #[track_caller]
    fn software_renderer() -> Option<crate::testing::TestRenderer> {
        crate::testing::TestRenderer::new(crate::gpu::AdapterChoice::SoftwareOnly, RenderSettings::default())
    }

    fn drawn(r: &mut Renderer, s: &Scene, cam: Camera) -> Vec<u8> {
        let p = r.capture(s, cam, [320, 180]).expect("capture");
        p.wait(&r.context().device, std::time::Duration::from_secs(120)).expect("readback").rgba
    }

    fn differing(a: &[u8], b: &[u8]) -> usize {
        a.chunks(4).zip(b.chunks(4)).filter(|(a, b)| a != b).count()
    }

    /// Two hundred lamps drawn through the grid give, byte for byte, the image drawn with every light at every pixel:
    /// the grid leaves out only lights that add nothing. From low over the floor, where each column runs deepest, and
    /// from standing height among the lamps.
    #[test]
    fn the_grid_draws_what_every_light_everywhere_draws() {
        let Some(mut r) = software_renderer() else { return };
        let s = lamp_field(200);
        for (y, tilt) in [(0.5, -0.05), (1.6, -0.5)] {
            let cam = field_camera(y, tilt);
            let most = Limits { lights: MAX_LIGHTS, load: 16 };
            let v = FrameLights::new(&s.lights, cam.pose.pos).for_view(&[cam], most, None);
            assert!(v.grid.is_some(), "from {y} m the view has only {} lights: no grid", v.lights.len());
            r.every_light_everywhere = false;
            let grid = drawn(&mut r, &s, cam);
            r.every_light_everywhere = true;
            let all = drawn(&mut r, &s, cam);
            assert_eq!(differing(&grid, &all), 0, "pixels differ from {y} m");
        }
    }

    /// Lamps that lose their places and get them back do so by small steps on the screen, and end at the picture a
    /// capture on its own gives.
    #[test]
    fn lamps_past_the_limit_fade_out_and_in() {
        let Some(mut r) = software_renderer() else { return };
        // Forty alike without an end, in rows ahead: the far rows go first, and the floor under them darkens.
        let mut s = lamp_field(40);
        for (i, l) in s.lights.iter_mut().enumerate() {
            let p = [(i % 8) as f64 * 0.7 - 2.45, 0.9, -2.0 - (i / 8) as f64];
            l.pose.pos = Pos::ORIGIN.checked_add(pe_seams::Offset(p)).unwrap();
            l.light = pe_seams::Light { kind: pe_seams::LightKind::Point, color: [1.0; 3], intensity: 0.2, range: 0.0 };
        }
        let cam = field_camera(1.6, -0.5);
        let alone = |r: &mut Renderer, load| {
            r.settings.max_light_load = load;
            drawn(r, &s, cam)
        };
        // Lights already drawn may add up to one more than the limit, so a fade down to 24 ends on 25.
        let (many, few) = (alone(&mut r, 40), alone(&mut r, 25));
        let worst = |a: &[u8], b: &[u8]| a.iter().zip(b).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
        let whole = worst(&many, &few);
        assert!(whole > 30, "the test shows nothing: {whole} levels between 40 lamps and 25");
        r.capture_frame = Some(std::time::Duration::from_millis(20));
        r.settings.max_light_load = 40;
        let mut last = drawn(&mut r, &s, cam);
        assert_eq!(worst(&last, &many), 0, "a view's first frame");
        for (load, end) in [(24, &few), (40, &many)] {
            r.settings.max_light_load = load;
            for frame in 0..60 {
                let now = drawn(&mut r, &s, cam);
                let step = worst(&now, &last);
                assert!(step <= whole / 3, "to {load}, frame {frame}: {step} of {whole} levels at once");
                last = now;
            }
            assert!(worst(&last, end) <= 1, "to {load}: the end is {} levels off", worst(&last, end));
        }
    }

    /// A shader that lights a surface through `next_light` with `shade_at`'s own arithmetic draws `shade_at`'s image:
    /// it is given the same lights, with a grid, without one and with no light but the key. Within 1 of 255, since a
    /// compiler may group the same sums in its own way.
    #[test]
    fn a_shader_that_walks_the_lights_draws_what_shade_at_draws() {
        let cam = field_camera(1.6, -0.5);
        let images = |by_iterator: bool| -> Option<Vec<Vec<u8>>> {
            BY_ITERATOR.set(by_iterator);
            let r = software_renderer();
            let out = r.map(|mut r| [0, 12, 200].map(|n| drawn(&mut r, &lamp_field(n), cam)).to_vec());
            BY_ITERATOR.set(false);
            out
        };
        let (Some(built_in), Some(walked)) = (images(false), images(true)) else { return };
        for (k, (a, b)) in built_in.iter().zip(&walked).enumerate() {
            let worst = a.iter().zip(b).map(|(a, b)| a.abs_diff(*b)).max();
            assert!(worst <= Some(1), "image {k}: a pixel is {worst:?} levels off");
        }
        assert!(
            differing(&built_in[0], &built_in[1]) > 500 && differing(&built_in[1], &built_in[2]) > 500,
            "lamps light"
        );
    }

    #[test]
    fn meshes_wind_outward() {
        winding_outward(box_mesh());
        winding_outward(sphere_mesh(16, 8));
        winding_outward(capsule_mesh(1.5, 16, 4));
    }

    #[test]
    fn anchored_matrices_are_small_differences() {
        let far = Pos::ORIGIN.checked_add(pe_seams::Offset([1e15, 2e14, -5e14])).unwrap();
        let at = |b: Pos, d: [f64; 3]| b.checked_add(pe_seams::Offset(d)).unwrap();
        let pose = |b| WorldPose { pos: at(b, [0.5, 1.0, -3.0]), rot: DQuat::from_rotation_x(0.3) };
        assert_eq!(
            anchored_model(at(Pos::ORIGIN, [0.0, 1.6, 0.0]), &pose(Pos::ORIGIN), [1.0, 2.0, 3.0]).to_cols_array(),
            anchored_model(at(far, [0.0, 1.6, 0.0]), &pose(far), [1.0, 2.0, 3.0]).to_cols_array()
        );
    }
}
