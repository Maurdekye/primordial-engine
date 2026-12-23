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

use crate::backdrop::BackdropPipelines;
use crate::scene::{DEPTH_FORMAT, SHADOW_FORMAT};

/// The text of the shader files. The default is the text this build was compiled with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sources {
    /// The lighting core every lit pipeline starts with (lit.wgsl): the globals and shadow bindings, the BRDF, the tone
    /// map, the encode and the fog. A lit pipeline's source is this followed by its own, so lighting and fog match.
    pub lit: Cow<'static, str>,
    pub scene: Cow<'static, str>,
    pub skin: Cow<'static, str>,
    pub backdrop: Cow<'static, str>,
    pub depth_copy: Cow<'static, str>,
}

impl Default for Sources {
    fn default() -> Sources {
        Sources {
            lit: include_str!("lit.wgsl").into(),
            scene: include_str!("scene.wgsl").into(),
            skin: include_str!("skin.wgsl").into(),
            backdrop: include_str!("backdrop.wgsl").into(),
            depth_copy: include_str!("depth_copy.wgsl").into(),
        }
    }
}

impl Sources {
    /// The scene shader, single-view or multiview (scene.wgsl's header), after the lighting core.
    pub(crate) fn scene_source(&self, multiview: bool) -> String {
        let source = format!("{}\n{}", self.lit, self.scene);
        #[cfg(test)]
        let source = crate::scene::tests::with_test_response(source);
        for_views(&source, multiview)
    }

    /// The skinned pipelines' shader, single-view or multiview, after the lighting core.
    pub(crate) fn skin_source(&self, multiview: bool) -> String {
        for_views(&format!("{}\n{}", self.lit, self.skin), multiview)
    }

    #[cfg(any(test, feature = "shader-reload"))]
    fn same_scene(&self, other: &Sources) -> bool {
        self.lit == other.lit && self.scene == other.scene
    }

    #[cfg(any(test, feature = "shader-reload"))]
    fn same_skin(&self, other: &Sources) -> bool {
        self.lit == other.lit && self.skin == other.skin
    }
}

/// `source` for one view or for both eyes in one pass. No line moves, so an error's line is the file's.
fn for_views(source: &str, multiview: bool) -> String {
    let (param, index) = if multiview { (", @builtin(view_index) view: u32", "view") } else { ("", "0u") };
    source.replace("/*VIEW*/", param).replace("VIEW_INDEX", index)
}

/// What a set of scene pipelines draws into.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Target {
    pub format: wgpu::TextureFormat,
    pub samples: u32,
    pub multiview: bool,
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

/// The pipeline layouts, shared by every set of shaders.
#[derive(Clone)]
pub(crate) struct Layouts {
    pub scene: wgpu::PipelineLayout,
    pub shadow: wgpu::PipelineLayout,
    pub overlay: wgpu::PipelineLayout,
    pub face: wgpu::PipelineLayout,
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
        let scene_modules =
            Modules { one: module(device, "pe-render scene", source.scene_source(false)), multiview: None };
        let skin_modules =
            Modules { one: module(device, "pe-render skin", source.skin_source(false)), multiview: None };
        let shadow = shadow_pipeline(
            device,
            ("shadow", "vs_shadow"),
            &layouts.shadow,
            &scene_modules.one,
            &crate::scene::vertex_layouts(),
        );
        let skin_shadow = shadow_pipeline(
            device,
            ("skin shadow", "vs_skin_shadow"),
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
            skin: HashMap::new(),
            blur: HashMap::new(),
            depth: HashMap::new(),
        }
    }

    /// The pipelines for `t`, made on first use.
    pub fn ensure(&mut self, device: &wgpu::Device, layouts: &Layouts, t: Target) {
        if !self.scene.contains_key(&t) || !self.skin.contains_key(&t) {
            let _compiling = crate::gpu::creation_lock();
            self.make(device, layouts, t);
        }
    }

    /// The headset's depth resolve into `format`, made on first use.
    pub fn ensure_depth(&mut self, device: &wgpu::Device, layouts: &Layouts, how: (wgpu::TextureFormat, bool)) {
        if !self.depth.contains_key(&how) {
            let _compiling = crate::gpu::creation_lock();
            self.make_depth(device, layouts, how);
        }
    }

    /// What of `t`'s pipelines isn't there yet. Call under the creation lock.
    fn make(&mut self, device: &wgpu::Device, layouts: &Layouts, t: Target) {
        if !self.scene.contains_key(&t) {
            if t.multiview && self.scene_modules.multiview.is_none() {
                self.scene_modules.multiview =
                    Some(module(device, "pe-render scene, multiview", self.source.scene_source(true)));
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
#[cfg(any(test, feature = "shader-reload"))]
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
    (label, entry): (&str, &str),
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
        fragment: None,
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
        multisample: wgpu::MultisampleState { count: t.samples, ..Default::default() },
        fragment: Some(wgpu::FragmentState {
            module,
            entry_point: Some(look.fs),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format: t.format,
                blend: look.blend,
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        multiview_mask: t.multiview.then(|| std::num::NonZeroU32::new(0b11).expect("non-zero")),
        cache: None,
    })
}

fn scene_pipelines(device: &wgpu::Device, layouts: &Layouts, module: &wgpu::ShaderModule, t: Target) -> ScenePipelines {
    let buffers = crate::scene::vertex_layouts();
    let opaque = Look {
        label: "scene",
        layout: &layouts.scene,
        buffers: &buffers,
        vs: "vs_main",
        fs: "fs_main",
        cull: Some(wgpu::Face::Back),
        depth_write: true,
        // Reverse Z: nearer is greater.
        depth_compare: wgpu::CompareFunction::GreaterEqual,
        blend: None,
    };
    let blended = Look { depth_write: false, blend: Some(wgpu::BlendState::ALPHA_BLENDING), ..opaque };
    let far = Look { label: "stand-ins", buffers: &crate::far::LAYOUTS, vs: "vs_far", ..opaque };
    let ghost = Look { label: "ghost", fs: "fs_ghost", ..blended };
    let outline =
        Look { label: "outline", vs: "vs_outline", fs: "fs_outline", cull: Some(wgpu::Face::Front), ..blended };
    // No depth test and no depth write: a notice is never hidden, and the depth layer stays as the scene wrote it.
    let overlay = Look {
        label: "overlay",
        layout: &layouts.overlay,
        buffers: &[],
        vs: "vs_overlay",
        fs: "fs_overlay",
        cull: None,
        depth_compare: wgpu::CompareFunction::Always,
        ..blended
    };
    // Never culled: the shader knows a face's back by where the eye is.
    let face = Look { label: "face", layout: &layouts.face, vs: "vs_face", fs: "fs_face", cull: None, ..opaque };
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
    };
    target_pipeline(device, module, t, look)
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
