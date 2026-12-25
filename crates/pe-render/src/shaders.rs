//! Everything the renderer makes from its shader files: the modules and the pipelines, for the scene (scene.rs), the
//! avatars (skin.rs), the blur behind the menu (backdrop.rs) and the headset's depth resolve. They are kept apart from the
//! renderer's buffers and textures, so a development build can make them again from edited files and swap them in
//! ([`crate::reload`]).
//!
//! The bind group and pipeline layouts ([`Layouts`]) are Rust's side of what a shader reads. They are made once and
//! outlive any set of shaders.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::backdrop::BackdropPipelines;
use crate::custom::Part;
use crate::gpu::{creation_lock, others_first};
use crate::scene::{DEPTH_FORMAT, SHADOW_FORMAT};

/// The text of the shader files. The default is the text this build was compiled with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sources {
    /// The lighting core every lit pipeline starts with (lit.wgsl): the globals and shadow bindings, the BRDF, the tone
    /// map, the encode and the fog. A lit pipeline's source is this followed by its own, so lighting and fog match.
    pub lit: Cow<'static, str>,
    pub scene: Cow<'static, str>,
    /// Surfaces with a material beyond plain colours, after the scene's.
    pub mapped: Cow<'static, str>,
    /// Surfaces with a player's shader (custom.rs), after the scene's and before the shared part of `mapped`.
    pub custom: Cow<'static, str>,
    pub skin: Cow<'static, str>,
    pub backdrop: Cow<'static, str>,
    pub depth_copy: Cow<'static, str>,
}

impl Default for Sources {
    fn default() -> Sources {
        Sources {
            lit: include_str!("lit.wgsl").into(),
            scene: include_str!("scene.wgsl").into(),
            mapped: include_str!("mapped.wgsl").into(),
            custom: include_str!("custom.wgsl").into(),
            skin: include_str!("skin.wgsl").into(),
            backdrop: include_str!("backdrop.wgsl").into(),
            depth_copy: include_str!("depth_copy.wgsl").into(),
        }
    }
}

impl Sources {
    /// The scene shader in this variant (scene.wgsl's header), after the lighting core.
    pub(crate) fn scene_source(&self, v: Variant) -> String {
        let source = format!("{}\n{}", self.lit, self.scene);
        #[cfg(test)]
        let source = crate::scene::tests::with_test_response(source);
        v.of(&source)
    }

    /// The materials' shader: the scene's text goes before it.
    pub(crate) fn mapped_source(&self, v: Variant) -> String {
        v.of(&format!("{}\n{}\n{}", self.lit, self.scene, self.mapped))
    }

    /// The part of the materials' shader that goes after custom.wgsl too.
    pub(crate) fn shared(&self) -> &str {
        self.mapped.split_once("\n// SHARED\n").map_or("", |(_, shared)| shared)
    }

    /// The shader of a surface with a player's shader, whose text `own` is.
    pub(crate) fn custom_source(&self, own: &str, v: Variant) -> String {
        // The player's text holds none of the engine's marks: its names all start with `u_`.
        let engine = v.of(&format!("{}\n{}", self.custom, self.shared()));
        format!("{}\n{}\n{own}\n{engine}", self.lit, v.of(&self.scene))
    }

    /// The skinned pipelines' shader, single-view or multiview, after the lighting core.
    pub(crate) fn skin_source(&self, multiview: bool) -> String {
        Variant { multiview, fades: false }.of(&format!("{}\n{}", self.lit, self.skin))
    }

    #[cfg(any(test, feature = "shader-reload"))]
    fn same_scene(&self, other: &Sources) -> bool {
        self.lit == other.lit && self.scene == other.scene
    }

    #[cfg(any(test, feature = "shader-reload"))]
    fn same_mapped(&self, other: &Sources) -> bool {
        self.same_scene(other) && self.mapped == other.mapped
    }

    #[cfg(any(test, feature = "shader-reload"))]
    fn same_skin(&self, other: &Sources) -> bool {
        self.lit == other.lit && self.skin == other.skin
    }
}

/// What a shader's text is compiled for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Variant {
    /// Both eyes in one pass.
    pub multiview: bool,
    /// What comes into view or leaves it with its place (scene.wgsl's header).
    pub fades: bool,
}

impl Variant {
    #[cfg(any(test, feature = "shader-reload"))]
    pub const ALL: [Variant; 4] = [
        Variant { multiview: false, fades: false },
        Variant { multiview: true, fades: false },
        Variant { multiview: false, fades: true },
        Variant { multiview: true, fades: true },
    ];

    /// `source` in this variant. No line moves, so an error's line is the file's.
    fn of(self, source: &str) -> String {
        let (param, index) = if self.multiview { (", @builtin(view_index) view: u32", "view") } else { ("", "0u") };
        let source = source.replace("/*VIEW*/", param).replace("VIEW_INDEX", index);
        if !self.fades {
            return source;
        }
        let code = [
            ("IO", "@location(9) on: vec3<f32>, @location(10) @interpolate(flat) share: f32,"),
            ("SET", "o.on = on_thing(v, i); o.share = share_of(i);"),
            ("HOLES", "if left_out(i.on, length(i.world), i.share) { discard; }"),
            ("SHADOW", "if left_out(i.on, 8.0, i.share) { discard; }"),
            ("THIN", " * i.share"),
        ];
        code.iter().fold(source, |s, (mark, code)| s.replace(&format!("/*FADE_{mark}*/"), code))
    }
}

/// What a set of scene pipelines draws into.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Target {
    pub format: wgpu::TextureFormat,
    pub samples: u32,
    pub multiview: bool,
    /// Things that fade.
    pub fades: bool,
}

impl Target {
    pub fn variant(&self) -> Variant {
        Variant { multiview: self.multiview, fades: self.fades }
    }

    pub fn fading(self, fades: bool) -> Target {
        Target { fades, ..self }
    }
}

/// The scene's pipelines for one [`Target`].
#[derive(Clone)]
pub(crate) struct ScenePipelines {
    pub main: wgpu::RenderPipeline,
    /// The stand-ins of far cells (far.rs).
    pub far: wgpu::RenderPipeline,
    pub ghost: wgpu::RenderPipeline,
    pub outline: wgpu::RenderPipeline,
    pub face: wgpu::RenderPipeline,
    pub overlay: wgpu::RenderPipeline,
    /// The blurred world behind an overlay (backdrop.rs): none without MSAA.
    pub backdrop: Option<wgpu::RenderPipeline>,
}

/// What draws the surfaces with a material beyond plain colours into one [`Target`] (materials.rs).
#[derive(Clone)]
pub(crate) struct MappedPipelines {
    /// One-sided, then both-sided.
    pub solid: [wgpu::RenderPipeline; 2],
    pub cutout: [wgpu::RenderPipeline; 2],
    /// The front sides, then the back sides, which are drawn first where both are.
    pub blended: [wgpu::RenderPipeline; 2],
    /// The key light's shadow map: a cut-out surface with its holes.
    pub shadow: wgpu::RenderPipeline,
}

/// What draws the plain things that fade into one [`Target`].
#[derive(Clone)]
pub(crate) struct FadingPipelines {
    pub main: wgpu::RenderPipeline,
    pub ghost: wgpu::RenderPipeline,
    pub face: wgpu::RenderPipeline,
    pub shadow: wgpu::RenderPipeline,
    /// The players' foxes': in the scene pass theirs fade by the ordinary pipeline, which leaves out pixels anyway.
    pub skin_shadow: wgpu::RenderPipeline,
}

/// What a picture wants made beside the frames. What is for things that fade comes last, and its failure ends only it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Want {
    Mapped(Target),
    /// [`FadingPipelines`], for a target that fades.
    Fading(Target),
}

impl Want {
    fn fades(&self) -> bool {
        let (Want::Mapped(t) | Want::Fading(t)) = self;
        t.fades
    }
}

enum Made {
    Mapped(MappedPipelines),
    Fading(FadingPipelines),
}

/// The thread that makes pipelines, and what they were made from.
type Making = std::thread::JoinHandle<(Arc<Sources>, Target, Made)>;

/// Makes what is wanted on a thread of its own, so the first such surface to appear holds no frame up.
#[derive(Default)]
pub(crate) struct Mapping {
    /// With whether it is for what fades.
    making: Option<(bool, Making)>,
    /// It couldn't be done, for what stays and for what fades: never tried again.
    failed: [bool; 2],
}

impl Mapping {
    /// Between two frames: take what is done, and go on with the first of `wanted` that isn't there.
    pub fn step(&mut self, device: &wgpu::Device, layouts: &Layouts, shaders: &mut Shaders, wanted: &[Want]) {
        if let Some((fades, done)) = self.making.take_if(|m| m.1.is_finished()) {
            match done.join() {
                // Of text replaced since, it is made again.
                Ok((source, t, made)) if Arc::ptr_eq(&source, &shaders.source) => match made {
                    Made::Mapped(made) => drop(shaders.mapped.insert(t, made)),
                    Made::Fading(made) => drop(shaders.fading.insert(t, made)),
                },
                Ok(_) => {}
                Err(_) => self.failed[usize::from(fades)] = true,
            }
        }
        if self.making.is_some() {
            return;
        }
        let lacks = |w: &&Want| match w {
            Want::Mapped(t) => !shaders.mapped.contains_key(t),
            Want::Fading(t) => !shaders.fading.contains_key(t),
        };
        let may = |w: &&Want| !self.failed[usize::from(w.fades())];
        let Some(&want) = wanted.iter().filter(may).find(lacks) else { return };
        let (device, layouts, source) = (device.clone(), layouts.clone(), shaders.source.clone());
        let make = move || {
            let _compiling = creation_lock();
            let (t, made) = match want {
                Want::Mapped(t) => (t, Made::Mapped(mapped_pipelines(&device, &layouts, &source, t))),
                Want::Fading(t) => (t, Made::Fading(fading_pipelines(&device, &layouts, &source, t))),
            };
            (source, t, made)
        };
        match std::thread::Builder::new().name("pe-render materials".into()).spawn(make) {
            Ok(thread) => self.making = Some((want.fades(), thread)),
            Err(_) => self.failed[usize::from(want.fades())] = true,
        }
    }

    pub fn busy(&self) -> bool {
        self.making.is_some()
    }
}

impl Drop for Mapping {
    /// The thread holds the device, which must not outlive the renderer (in VR the device is the headset's).
    fn drop(&mut self) {
        if let Some((_, m)) = self.making.take() {
            let _ = m.join();
        }
    }
}

/// The pipeline layouts, shared by every set of shaders.
#[derive(Clone)]
pub(crate) struct Layouts {
    pub scene: wgpu::PipelineLayout,
    pub shadow: wgpu::PipelineLayout,
    pub overlay: wgpu::PipelineLayout,
    pub face: wgpu::PipelineLayout,
    /// The surfaces with a material, and their shadows.
    pub mapped: wgpu::PipelineLayout,
    pub mapped_shadow: wgpu::PipelineLayout,
    /// The blurred world behind an overlay, and the steps that blur it.
    pub backdrop: wgpu::PipelineLayout,
    pub blur: wgpu::PipelineLayout,
    pub skin: wgpu::PipelineLayout,
    pub skin_shadow: wgpu::PipelineLayout,
    /// The depth resolve's, from our single-sampled depth and from our multisampled depth ([`DepthLayout::for_depth`]).
    pub depth: [DepthLayout; 2],
}

/// The headset's depth resolve reads one texture: ours, at binding 0 if it is multisampled, else at binding 1
/// (depth_copy.wgsl).
#[derive(Clone)]
pub(crate) struct DepthLayout {
    pub bgl: wgpu::BindGroupLayout,
    pub layout: wgpu::PipelineLayout,
    pub binding: u32,
}

impl DepthLayout {
    /// Both, in [`Layouts::depth`]'s order.
    pub fn for_depth(device: &wgpu::Device) -> [DepthLayout; 2] {
        [false, true].map(|multisampled| {
            let binding = u32::from(!multisampled);
            let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("depth resolve"),
                entries: &[wgpu::BindGroupLayoutEntry {
                    binding,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Depth,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled,
                    },
                    count: None,
                }],
            });
            let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("depth resolve"),
                bind_group_layouts: &[Some(&bgl)],
                immediate_size: 0,
            });
            DepthLayout { bgl, layout, binding }
        })
    }
}

/// A lit shader's module, and its multiview variant, made when a stereo frame first needs it.
#[derive(Clone)]
struct Modules {
    one: wgpu::ShaderModule,
    multiview: Option<wgpu::ShaderModule>,
}

fn module(device: &wgpu::Device, label: &str, source: String) -> wgpu::ShaderModule {
    device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some(label),
        source: wgpu::ShaderSource::Wgsl(source.into()),
    })
}

/// The modules and pipelines made from one [`Sources`]. A clone shares them.
#[derive(Clone)]
pub(crate) struct Shaders {
    source: Arc<Sources>,
    scene_modules: Modules,
    skin_modules: Modules,
    blur_module: Option<wgpu::ShaderModule>,
    depth_module: Option<wgpu::ShaderModule>,
    /// The key light's shadow map: the scene's shapes and meshes, and the avatars.
    pub shadow: wgpu::RenderPipeline,
    pub skin_shadow: wgpu::RenderPipeline,
    /// Made when a frame first draws into such a target ([`Shaders::ensure`]).
    pub scene: HashMap<Target, ScenePipelines>,
    /// Made by [`Mapping`].
    pub mapped: HashMap<Target, MappedPipelines>,
    pub fading: HashMap<Target, FadingPipelines>,
    pub skin: HashMap<Target, wgpu::RenderPipeline>,
    /// What blurs the world behind the menu, for each colour format drawn with MSAA.
    pub blur: HashMap<wgpu::TextureFormat, BackdropPipelines>,
    /// The headset's depth resolve, by the headset's depth format and whether ours is multisampled.
    pub depth: HashMap<(wgpu::TextureFormat, bool), wgpu::RenderPipeline>,
}

impl Shaders {
    /// The shaders of `source`, with no target's pipelines yet. Call under the creation lock (gpu.rs): D3D12 compiles
    /// at pipeline creation.
    pub fn new(device: &wgpu::Device, layouts: &Layouts, source: Arc<Sources>) -> Shaders {
        let scene_modules = Modules {
            one: module(device, "pe-render scene", source.scene_source(Variant::default())),
            multiview: None,
        };
        let skin_modules =
            Modules { one: module(device, "pe-render skin", source.skin_source(false)), multiview: None };
        let shadow = shadow_pipeline(
            device,
            ("shadow", "vs_shadow", None),
            &layouts.shadow,
            &scene_modules.one,
            &crate::scene::vertex_layouts(),
        );
        let skin_shadow = shadow_pipeline(
            device,
            ("skin shadow", "vs_skin_shadow", None),
            &layouts.skin_shadow,
            &skin_modules.one,
            &crate::skin::vertex_layout(),
        );
        Shaders {
            source,
            scene_modules,
            skin_modules,
            blur_module: None,
            depth_module: None,
            shadow,
            skin_shadow,
            scene: HashMap::new(),
            mapped: HashMap::new(),
            fading: HashMap::new(),
            skin: HashMap::new(),
            blur: HashMap::new(),
            depth: HashMap::new(),
        }
    }

    /// The text they were made from.
    pub fn source(&self) -> &Arc<Sources> {
        &self.source
    }

    /// The pipelines for `t`, made on first use.
    pub fn ensure(&mut self, device: &wgpu::Device, layouts: &Layouts, t: Target) {
        if !self.scene.contains_key(&t) || !self.skin.contains_key(&t) {
            let _compiling = creation_lock();
            self.make(device, layouts, t);
        }
    }

    /// The headset's depth resolve into `format`, made on first use.
    pub fn ensure_depth(&mut self, device: &wgpu::Device, layouts: &Layouts, how: (wgpu::TextureFormat, bool)) {
        if !self.depth.contains_key(&how) {
            let _compiling = creation_lock();
            self.make_depth(device, layouts, how);
        }
    }

    /// What of `t`'s pipelines isn't there yet. Call under the creation lock.
    fn make(&mut self, device: &wgpu::Device, layouts: &Layouts, t: Target) {
        if !self.scene.contains_key(&t) {
            if t.multiview && self.scene_modules.multiview.is_none() {
                self.scene_modules.multiview =
                    Some(module(device, "pe-render scene, multiview", self.source.scene_source(t.variant())));
            }
            let p = scene_pipelines(device, layouts, self.scene_modules.of(t), t);
            self.scene.insert(t, p);
        }
        if !self.skin.contains_key(&t) {
            if t.multiview && self.skin_modules.multiview.is_none() {
                self.skin_modules.multiview =
                    Some(module(device, "pe-render skin, multiview", self.source.skin_source(true)));
            }
            let p = skin_pipeline(device, layouts, self.skin_modules.of(t), t);
            self.skin.insert(t, p);
        }
        // Made with the others, though a menu may never open: a pipeline made as one opens would drop frames.
        if t.samples > 1 && !self.blur.contains_key(&t.format) {
            self.make_blur(device, layouts, t.format);
        }
    }

    /// Call under the creation lock.
    fn make_blur(&mut self, device: &wgpu::Device, layouts: &Layouts, format: wgpu::TextureFormat) {
        let source = &self.source.backdrop;
        let m =
            self.blur_module.get_or_insert_with(|| module(device, "pe-render backdrop", source.clone().into_owned()));
        self.blur.insert(format, crate::backdrop::pipelines(device, &layouts.blur, m, format));
    }

    /// Call under the creation lock.
    fn make_depth(&mut self, device: &wgpu::Device, layouts: &Layouts, how: (wgpu::TextureFormat, bool)) {
        let source = &self.source.depth_copy;
        let m = self
            .depth_module
            .get_or_insert_with(|| module(device, "pe-render depth resolve", source.clone().into_owned()));
        let p = depth_pipeline(device, layouts, m, how);
        self.depth.insert(how, p);
    }

    /// The same pipelines from `source`: those whose files didn't change are kept, the others are made again. Call
    /// under the creation lock. A mistake wgpu finds goes to the device's error scope ([`caught`]).
    #[cfg(any(test, feature = "shader-reload"))]
    pub fn rebuilt(&self, device: &wgpu::Device, layouts: &Layouts, source: Arc<Sources>) -> Shaders {
        let (same_scene, same_skin) = (source.same_scene(&self.source), source.same_skin(&self.source));
        let same_mapped = source.same_mapped(&self.source);
        let same_blur = source.backdrop == self.source.backdrop;
        let same_depth = source.depth_copy == self.source.depth_copy;
        let mut new = if same_scene && same_skin {
            Shaders { source, ..self.clone() }
        } else {
            let mut new = Shaders::new(device, layouts, source);
            if same_scene {
                (new.scene_modules, new.shadow) = (self.scene_modules.clone(), self.shadow.clone());
                new.scene.clone_from(&self.scene);
            }
            if same_skin {
                (new.skin_modules, new.skin_shadow) = (self.skin_modules.clone(), self.skin_shadow.clone());
                new.skin.clone_from(&self.skin);
            }
            new
        };
        (new.blur_module, new.blur) =
            if same_blur { (self.blur_module.clone(), self.blur.clone()) } else { (None, HashMap::new()) };
        for t in self.scene.keys() {
            new.make(device, layouts, *t);
        }
        new.mapped = if same_mapped {
            self.mapped.clone()
        } else {
            self.mapped.keys().map(|t| (*t, mapped_pipelines(device, layouts, &new.source, *t))).collect()
        };
        new.fading = if same_scene && same_skin {
            self.fading.clone()
        } else {
            self.fading.keys().map(|t| (*t, fading_pipelines(device, layouts, &new.source, *t))).collect()
        };
        if same_depth {
            (new.depth_module, new.depth) = (self.depth_module.clone(), self.depth.clone());
        } else {
            (new.depth_module, new.depth) = (None, HashMap::new());
            for how in self.depth.keys() {
                new.make_depth(device, layouts, *how);
            }
        }
        new
    }
}

impl Modules {
    /// The variant `t` draws with, already made.
    fn of(&self, t: Target) -> &wgpu::ShaderModule {
        if t.multiview { self.multiview.as_ref().expect("made before its first pipeline") } else { &self.one }
    }
}

/// Run `f`, which makes things on `device`, and return what it made, or the first error wgpu or the driver's compiler
/// gave meanwhile instead of wgpu's panic. For shaders this build wasn't compiled with. The errors of other threads
/// aren't caught.
pub(crate) fn caught<T>(device: &wgpu::Device, f: impl FnOnce() -> T) -> Result<T, String> {
    use wgpu::ErrorFilter::{Internal, OutOfMemory, Validation};
    let [a, b, c] = [OutOfMemory, Internal, Validation].map(|filter| device.push_error_scope(filter));
    let made = f();
    // The innermost scope is popped first.
    let errors = [c, b, a].map(|scope| pollster::block_on(scope.pop()));
    match errors.into_iter().flatten().next() {
        None => Ok(made),
        Some(e) => Err(e.to_string()),
    }
}

fn shadow_pipeline(
    device: &wgpu::Device,
    (label, entry, fragment): (&str, &str, Option<&str>),
    layout: &wgpu::PipelineLayout,
    module: &wgpu::ShaderModule,
    buffers: &[Option<wgpu::VertexBufferLayout<'_>>],
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(label),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module,
            entry_point: Some(entry),
            compilation_options: Default::default(),
            buffers,
        },
        primitive: wgpu::PrimitiveState { cull_mode: None, ..Default::default() },
        depth_stencil: Some(wgpu::DepthStencilState {
            format: SHADOW_FORMAT,
            depth_write_enabled: Some(true),
            depth_compare: Some(wgpu::CompareFunction::LessEqual),
            stencil: Default::default(),
            bias: wgpu::DepthBiasState { constant: 2, slope_scale: 2.0, clamp: 0.0 },
        }),
        multisample: Default::default(),
        fragment: fragment.map(|entry| wgpu::FragmentState {
            module,
            entry_point: Some(entry),
            compilation_options: Default::default(),
            targets: &[],
        }),
        multiview_mask: None,
        cache: None,
    })
}

/// How a pipeline that draws into the scene's targets differs from the others.
#[derive(Clone, Copy)]
struct Look<'a> {
    label: &'a str,
    layout: &'a wgpu::PipelineLayout,
    buffers: &'a [Option<wgpu::VertexBufferLayout<'a>>],
    vs: &'a str,
    fs: &'a str,
    cull: Option<wgpu::Face>,
    depth_write: bool,
    depth_compare: wgpu::CompareFunction,
    blend: Option<wgpu::BlendState>,
    /// The alpha drawn is how many of a pixel's samples are, and isn't written.
    alpha_covers: bool,
    /// Only the depth is written.
    depth_alone: bool,
}

fn target_pipeline(
    device: &wgpu::Device,
    module: &wgpu::ShaderModule,
    t: Target,
    look: Look<'_>,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(look.label),
        layout: Some(look.layout),
        vertex: wgpu::VertexState {
            module,
            entry_point: Some(look.vs),
            compilation_options: Default::default(),
            buffers: look.buffers,
        },
        primitive: wgpu::PrimitiveState { cull_mode: look.cull, ..Default::default() },
        depth_stencil: Some(wgpu::DepthStencilState {
            format: DEPTH_FORMAT,
            depth_write_enabled: Some(look.depth_write),
            depth_compare: Some(look.depth_compare),
            stencil: Default::default(),
            bias: Default::default(),
        }),
        multisample: wgpu::MultisampleState {
            count: t.samples,
            alpha_to_coverage_enabled: look.alpha_covers,
            ..Default::default()
        },
        fragment: Some(wgpu::FragmentState {
            module,
            entry_point: Some(look.fs),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format: t.format,
                blend: look.blend,
                write_mask: match look {
                    Look { depth_alone: true, .. } => wgpu::ColorWrites::empty(),
                    Look { alpha_covers: true, .. } => wgpu::ColorWrites::COLOR,
                    _ => wgpu::ColorWrites::ALL,
                },
            })],
        }),
        multiview_mask: t.multiview.then(|| std::num::NonZeroU32::new(0b11).expect("non-zero")),
        cache: None,
    })
}

/// How a plain thing is drawn.
fn plain_look<'a>(layouts: &'a Layouts, buffers: &'a [Option<wgpu::VertexBufferLayout<'a>>]) -> Look<'a> {
    Look {
        label: "scene",
        layout: &layouts.scene,
        buffers,
        vs: "vs_main",
        fs: "fs_main",
        cull: Some(wgpu::Face::Back),
        depth_write: true,
        // Reverse Z: nearer is greater.
        depth_compare: wgpu::CompareFunction::GreaterEqual,
        blend: None,
        alpha_covers: false,
        depth_alone: false,
    }
}

/// Without a depth of their own: a correction's ghost, or a see-through thing drawn plain.
fn ghost_look(opaque: Look<'_>) -> Look<'_> {
    let blend = Some(wgpu::BlendState::ALPHA_BLENDING);
    Look { label: "ghost", fs: "fs_ghost", depth_write: false, blend, ..opaque }
}

/// Never culled: the shader knows a face's back by where the eye is.
fn face_look<'a>(layouts: &'a Layouts, opaque: Look<'a>) -> Look<'a> {
    Look { label: "face", layout: &layouts.face, vs: "vs_face", fs: "fs_face", cull: None, ..opaque }
}

/// Call under the creation lock.
fn fading_pipelines(device: &wgpu::Device, layouts: &Layouts, source: &Sources, t: Target) -> FadingPipelines {
    let scene = module(device, "pe-render scene, fading", source.scene_source(t.variant()));
    let buffers = crate::scene::vertex_layouts();
    let opaque = plain_look(layouts, &buffers);
    let make = |look| target_pipeline(device, &scene, t, look);
    FadingPipelines {
        main: make(opaque),
        ghost: make(ghost_look(opaque)),
        face: make(face_look(layouts, opaque)),
        shadow: shadow_pipeline(
            device,
            ("fading shadow", "vs_fading_shadow", Some("fs_fading_shadow")),
            &layouts.shadow,
            &scene,
            &buffers,
        ),
        skin_shadow: shadow_pipeline(
            device,
            ("fading skin shadow", "vs_skin_fading_shadow", Some("fs_skin_fading_shadow")),
            &layouts.skin_shadow,
            &module(device, "pe-render skin, fading", source.skin_source(false)),
            &crate::skin::vertex_layout(),
        ),
    }
}

fn scene_pipelines(device: &wgpu::Device, layouts: &Layouts, module: &wgpu::ShaderModule, t: Target) -> ScenePipelines {
    let buffers = crate::scene::vertex_layouts();
    let opaque = plain_look(layouts, &buffers);
    let ghost = ghost_look(opaque);
    let far = Look { label: "stand-ins", buffers: &crate::far::LAYOUTS, vs: "vs_far", ..opaque };
    let outline = Look { label: "outline", vs: "vs_outline", fs: "fs_outline", cull: Some(wgpu::Face::Front), ..ghost };
    // No depth test and no depth write: a notice is never hidden, and the depth layer stays as the scene wrote it.
    let overlay = Look {
        label: "overlay",
        layout: &layouts.overlay,
        buffers: &[],
        vs: "vs_overlay",
        fs: "fs_overlay",
        cull: None,
        depth_compare: wgpu::CompareFunction::Always,
        ..ghost
    };
    let face = face_look(layouts, opaque);
    let make = |look| target_pipeline(device, module, t, look);
    let backdrop = Look { label: "backdrop patch", layout: &layouts.backdrop, fs: "fs_backdrop", ..overlay };
    let backdrop = (t.samples > 1).then(|| make(backdrop));
    let [main, far, ghost, outline, face, overlay] = [opaque, far, ghost, outline, face, overlay].map(make);
    ScenePipelines { main, far, ghost, outline, face, overlay, backdrop }
}

fn skin_pipeline(
    device: &wgpu::Device,
    layouts: &Layouts,
    module: &wgpu::ShaderModule,
    t: Target,
) -> wgpu::RenderPipeline {
    let look = Look {
        label: "skin",
        layout: &layouts.skin,
        buffers: &crate::skin::vertex_layout(),
        vs: "vs_skin",
        fs: "fs_skin",
        cull: Some(wgpu::Face::Back),
        depth_write: true,
        // Reverse Z, as the scene.
        depth_compare: wgpu::CompareFunction::GreaterEqual,
        blend: None,
        alpha_covers: false,
        depth_alone: false,
    };
    target_pipeline(device, module, t, look)
}

/// Call under the creation lock.
/// How a solid, a cut-out and a see-through surface with a material is drawn into `t`, one-sided each.
fn material_looks<'a>(
    layout: &'a wgpu::PipelineLayout,
    buffers: &'a [Option<wgpu::VertexBufferLayout<'a>>],
    t: Target,
) -> [Look<'a>; 3] {
    let one = Look {
        label: "material",
        layout,
        buffers,
        vs: "vs_mapped",
        fs: "fs_mapped",
        cull: Some(wgpu::Face::Back),
        depth_write: true,
        // Reverse Z, as the scene.
        depth_compare: wgpu::CompareFunction::GreaterEqual,
        blend: None,
        alpha_covers: false,
        depth_alone: false,
    };
    let covers = t.samples > 1;
    let fs = if covers { "fs_cutout" } else { "fs_cutout_one" };
    let cut = Look { label: "cut-out material", fs, alpha_covers: covers, ..one };
    let glass = Look {
        label: "see-through material",
        fs: "fs_blended",
        depth_write: false,
        blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
        ..one
    };
    [one, cut, glass]
}

/// The vertex buffers of a surface with a material.
fn material_buffers() -> [Option<wgpu::VertexBufferLayout<'static>>; 3] {
    let [vertices, list] = crate::scene::vertex_layouts();
    [vertices, list, Some(crate::scene::EXTRA_LAYOUT)]
}

/// These of the pipelines of a player's shader. `layouts`: the scene's, and the shadow map's.
pub(crate) fn custom_pipelines(
    device: &wgpu::Device,
    layouts: &[wgpu::PipelineLayout; 2],
    source: &Sources,
    shader: &crate::custom::CustomShader,
    keys: &[(Option<Target>, Part)],
    stop: &AtomicBool,
) -> Vec<((Option<Target>, Part), wgpu::RenderPipeline)> {
    let buffers = material_buffers();
    let mut modules: Vec<(Variant, wgpu::ShaderModule)> = Vec::new();
    let make = |&(target, part): &(Option<Target>, Part)| {
        let v = match (target, part) {
            (Some(t), _) => t.variant(),
            (None, Part::Shadow { fades, .. }) => Variant { multiview: false, fades },
            (None, _) => Variant::default(),
        };
        let at = modules.iter().position(|m| m.0 == v).unwrap_or_else(|| {
            let source = crate::custom::source(source, shader, v);
            modules.push((v, module(device, "pe-render player's shader", source)));
            modules.len() - 1
        });
        let module = &modules[at].1;
        let Some(t) = target else {
            let fragment = match part {
                Part::Shadow { holes: true, .. } => Some("fs_cutout_shadow"),
                Part::Shadow { fades: true, .. } => Some("fs_fading_solid_shadow"),
                _ => None,
            };
            let how = ("player's shader, shadow", "vs_cutout_shadow", fragment);
            return ((target, part), shadow_pipeline(device, how, &layouts[1], module, &buffers));
        };
        let [solid, cut, glass] = material_looks(&layouts[0], &buffers, t);
        let sides = |both: bool, look: Look<'_>| if both { None } else { look.cull };
        let look = match part {
            Part::Depth { both_sides } => {
                Look { cull: sides(both_sides, solid), fs: "fs_depth", depth_alone: true, ..solid }
            }
            Part::Solid { both_sides } => Look { cull: sides(both_sides, solid), ..solid },
            Part::Cutout { both_sides } => Look { cull: sides(both_sides, cut), ..cut },
            Part::Back => Look { cull: Some(wgpu::Face::Front), ..glass },
            Part::Front | Part::Shadow { .. } => glass,
        };
        ((target, part), target_pipeline(device, module, t, Look { label: "player's shader", ..look }))
    };
    one_by_one(keys, stop, make)
}

/// Makes something of each of `keys` until `stop`, each under a [`creation_lock`] of its own: a driver may take seconds over
/// one, and whatever else is made then, such as the headset's renderer, waits for that one and not for all of them.
fn one_by_one<K, T>(keys: &[K], stop: &AtomicBool, mut make: impl FnMut(&K) -> T) -> Vec<T> {
    let mut made = Vec::with_capacity(keys.len());
    for key in keys {
        others_first();
        let _compiling = creation_lock();
        if stop.load(Ordering::Relaxed) {
            break;
        }
        made.push(make(key));
    }
    made
}

fn mapped_pipelines(device: &wgpu::Device, layouts: &Layouts, source: &Sources, t: Target) -> MappedPipelines {
    let module = module(device, "pe-render materials", source.mapped_source(t.variant()));
    let buffers = material_buffers();
    let [one, cut, glass] = material_looks(&layouts.mapped, &buffers, t);
    let make = |look| target_pipeline(device, &module, t, look);
    let sides = |look| [make(look), make(Look { cull: None, ..look })];
    MappedPipelines {
        solid: sides(one),
        cutout: sides(cut),
        blended: [make(glass), make(Look { cull: Some(wgpu::Face::Front), ..glass })],
        shadow: shadow_pipeline(
            device,
            ("cut-out shadow", "vs_cutout_shadow", Some("fs_cutout_shadow")),
            &layouts.mapped_shadow,
            &module,
            &buffers,
        ),
    }
}

fn depth_pipeline(
    device: &wgpu::Device,
    layouts: &Layouts,
    module: &wgpu::ShaderModule,
    (format, multisampled): (wgpu::TextureFormat, bool),
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("depth resolve"),
        layout: Some(&layouts.depth[usize::from(multisampled)].layout),
        vertex: wgpu::VertexState {
            module,
            entry_point: Some("vs_full"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        primitive: Default::default(),
        depth_stencil: Some(wgpu::DepthStencilState {
            format,
            depth_write_enabled: Some(true),
            depth_compare: Some(wgpu::CompareFunction::Always),
            stencil: Default::default(),
            bias: Default::default(),
        }),
        multisample: Default::default(),
        fragment: Some(wgpu::FragmentState {
            module,
            entry_point: Some(if multisampled { "fs_copy_ms" } else { "fs_copy_1" }),
            compilation_options: Default::default(),
            targets: &[],
        }),
        multiview_mask: None,
        cache: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    /// Whoever else makes something gets the lock after one of them. Red: with one lock for all of them; without
    /// `others_first`.
    #[test]
    fn who_waits_for_the_lock_waits_for_one_pipeline() {
        let (tell, told) = mpsc::channel();
        let mut waiter = None;
        let had = one_by_one(&[0, 1, 2, 3], &AtomicBool::new(false), |k| {
            if *k == 0 {
                // Begun while the lock is held here, so it has to wait.
                let tell = tell.clone();
                waiter = Some(std::thread::spawn(move || {
                    drop(creation_lock());
                    let _ = tell.send(());
                }));
            }
            // As long as a slow driver takes: the other one is there by then.
            std::thread::sleep(Duration::from_millis(300));
            told.try_recv().is_ok()
        });
        assert_eq!(had, [false, true, false, false], "it got the lock right after the first");
        waiter.expect("it began").join().expect("it ended");
    }

    /// Once nobody wants the rest, the one that is being made is the last.
    #[test]
    fn it_ends_after_the_one_it_is_making() {
        let stop = AtomicBool::new(false);
        let made = one_by_one(&[1, 2, 3, 4], &stop, |k| {
            stop.store(*k == 2, Ordering::Relaxed);
            *k
        });
        assert_eq!(made, [1, 2]);
    }
}
