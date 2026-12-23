//! The blurred world behind the menu (render.md 8.2): the user, 2026-12-22, "blur behind the menu, to make it more
//! legible". An overlay with `blur` on shows the world behind it out of focus, fading in from its edges.
//!
//! A frame with such an overlay draws its scene pass in two halves (scene.rs, `scene_pass`). The first draws the world
//! and resolves it into a picture of this module's own. [`Backdrop::blur`] makes that an eighth of the size and blurs
//! it. The second half goes on over the first: the blurred patches, then every overlay, then the front items. So a
//! patch never blurs another part of the menu.
//!
//! - **A frame without one** is drawn as if this module weren't here, so a closed menu costs nothing.
//! - **Both eyes** are blurred, each from its own picture, in one pass for both or in one each.
//! - **Without MSAA** (the quality ladder's last steps) there is no blur: the scene pass then draws straight into the
//!   swapchain's image, which can't be read back. The menu's lettering carries its own outline.

use bytemuck::{Pod, Zeroable};

/// One pixel of the blurred picture covers this many of the world's along each side.
pub(crate) const SMALLER: u32 = 8;

/// The world's picture to a quarter, that to a half, then the blur across and down.
const STEPS: usize = 4;
const STEP_STRIDE: u64 = 256;

/// backdrop.wgsl's `Step`.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Step {
    texel: [f32; 2],
    ratio: f32,
    _pad: f32,
    along: [f32; 2],
    last: [f32; 2],
}

/// What every backdrop shares: made with the renderer.
pub(crate) struct BackdropGpu {
    steps: wgpu::BindGroupLayout,
    layout: wgpu::PipelineLayout,
    module: wgpu::ShaderModule,
    sampler: wgpu::Sampler,
    /// What the patches read: the blurred picture, a layer an eye.
    pub(crate) shown: wgpu::BindGroupLayout,
}

/// The blur's pipelines for one colour format.
pub(crate) struct BackdropPipelines {
    smaller: wgpu::RenderPipeline,
    blur: wgpu::RenderPipeline,
}

/// The pictures of one target, at its size: kept once made, since a menu that was open will be again.
pub(crate) struct Backdrop {
    size: [u32; 2],
    format: wgpu::TextureFormat,
    layers: u32,
    /// The world, full size: what the scene pass's first half resolves into.
    pub(crate) world: wgpu::TextureView,
    uniform: wgpu::Buffer,
    /// For each layer, each step's target and what it reads.
    steps: Vec<[(wgpu::TextureView, wgpu::BindGroup); STEPS]>,
    /// The blurred picture, for the patches ([`BackdropGpu::shown`]).
    pub(crate) shown: wgpu::BindGroup,
}

impl BackdropGpu {
    /// Called under the creation lock (gpu.rs), as the scene's own shaders are.
    pub(crate) fn new(device: &wgpu::Device) -> BackdropGpu {
        let picture = |binding, view_dimension| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension,
                multisampled: false,
            },
            count: None,
        };
        let smooth = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            count: None,
        };
        let steps = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("backdrop step"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: wgpu::BufferSize::new(std::mem::size_of::<Step>() as u64),
                    },
                    count: None,
                },
                picture(1, wgpu::TextureViewDimension::D2),
                smooth(2),
            ],
        });
        let shown = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("backdrop"),
            entries: &[picture(0, wgpu::TextureViewDimension::D2Array), smooth(1)],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("backdrop step"),
            bind_group_layouts: &[Some(&steps)],
            immediate_size: 0,
        });
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("pe-render backdrop"),
            source: wgpu::ShaderSource::Wgsl(include_str!("backdrop.wgsl").into()),
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("backdrop"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        BackdropGpu { steps, layout, module, sampler, shown }
    }

    /// Call under the creation lock: D3D12 compiles here.
    pub(crate) fn pipelines(&self, device: &wgpu::Device, format: wgpu::TextureFormat) -> BackdropPipelines {
        let make = |label, entry| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&self.layout),
                vertex: wgpu::VertexState {
                    module: &self.module,
                    entry_point: Some("vs_full"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &self.module,
                    entry_point: Some(entry),
                    compilation_options: Default::default(),
                    targets: &[Some(format.into())],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        BackdropPipelines { smaller: make("backdrop smaller", "fs_smaller"), blur: make("backdrop blur", "fs_blur") }
    }
}

impl Backdrop {
    pub(crate) fn fits(&self, size: [u32; 2], format: wgpu::TextureFormat, layers: u32) -> bool {
        self.size == size && self.format == format && self.layers == layers
    }

    pub(crate) fn new(
        device: &wgpu::Device,
        gpu: &BackdropGpu,
        size: [u32; 2],
        format: wgpu::TextureFormat,
        layers: u32,
    ) -> Backdrop {
        let texture = |label, by: u32| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d {
                    width: size[0].div_ceil(by),
                    height: size[1].div_ceil(by),
                    depth_or_array_layers: layers,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
        };
        let layer = crate::scene::layer_view;
        let world = texture("backdrop world", 1);
        let quarter = texture("backdrop quarter", SMALLER / 2);
        let [across, down] = [texture("backdrop across", SMALLER), texture("backdrop", SMALLER)];
        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("backdrop steps"),
            size: STEP_STRIDE * STEPS as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bind = |step: usize, source: &wgpu::TextureView| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("backdrop step"),
                layout: &gpu.steps,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                            buffer: &uniform,
                            offset: step as u64 * STEP_STRIDE,
                            size: wgpu::BufferSize::new(std::mem::size_of::<Step>() as u64),
                        }),
                    },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(source) },
                    wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&gpu.sampler) },
                ],
            })
        };
        // The world to `quarter`, that to `down`, across into `across`, and down back into `down`.
        let steps = (0..layers)
            .map(|l| {
                [(&world, &quarter), (&quarter, &down), (&down, &across), (&across, &down)]
                    .iter()
                    .enumerate()
                    .map(|(k, (from, to))| (layer(to, l), bind(k, &layer(from, l))))
                    .collect::<Vec<_>>()
                    .try_into()
                    .unwrap_or_else(|_| unreachable!("four steps"))
            })
            .collect();
        let shown = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("backdrop"),
            layout: &gpu.shown,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&crate::scene::array_view(&down)),
                },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&gpu.sampler) },
            ],
        });
        let world = if layers > 1 { crate::scene::array_view(&world) } else { layer(&world, 0) };
        Backdrop { size, format, layers, world, uniform, steps, shown }
    }

    /// Blur the world drawn into the first `extent` pixels of [`Backdrop::world`], every layer.
    pub(crate) fn blur(
        &self,
        queue: &wgpu::Queue,
        enc: &mut wgpu::CommandEncoder,
        pipelines: &BackdropPipelines,
        extent: [u32; 2],
    ) {
        let part = |by: u32| extent.map(|e| e.div_ceil(by));
        let whole = |by: u32| self.size.map(|s| s.div_ceil(by) as f32);
        // Each step's source and target, by how much smaller than the world they are, and its direction.
        let quarter = SMALLER / 2;
        let steps: [(u32, u32, [f32; 2]); STEPS] = [
            (1, quarter, [0.0; 2]),
            (quarter, SMALLER, [0.0; 2]),
            (SMALLER, SMALLER, [1.0, 0.0]),
            (SMALLER, SMALLER, [0.0, 1.0]),
        ];
        for (k, (from, to, along)) in steps.into_iter().enumerate() {
            let (size, drawn) = (whole(from), part(from));
            let texel = [1.0 / size[0], 1.0 / size[1]];
            let step = Step {
                texel,
                ratio: (to / from) as f32,
                _pad: 0.0,
                along: [along[0] * texel[0], along[1] * texel[1]],
                last: [(drawn[0] as f32 - 0.5) * texel[0], (drawn[1] as f32 - 0.5) * texel[1]],
            };
            queue.write_buffer(&self.uniform, k as u64 * STEP_STRIDE, bytemuck::bytes_of(&step));
        }
        for layer in &self.steps {
            for (k, ((_, to, along), (view, bind))) in steps.iter().zip(layer).enumerate() {
                let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("backdrop"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view,
                        depth_slice: None,
                        resolve_target: None,
                        // Cleared, not kept: nothing outside the drawn part is read.
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                let mut drawn = part(*to);
                if k == STEPS - 1 {
                    // One more each way: a patch reads smoothly between pixels, at the picture's edge past the last.
                    let whole = self.size.map(|s| s.div_ceil(*to));
                    drawn = [0, 1].map(|i| (drawn[i] + 1).min(whole[i]));
                }
                let [w, h] = drawn;
                rp.set_viewport(0.0, 0.0, w as f32, h as f32, 0.0, 1.0);
                rp.set_scissor_rect(0, 0, w, h);
                rp.set_pipeline(if *along == [0.0; 2] { &pipelines.smaller } else { &pipelines.blur });
                rp.set_bind_group(0, bind, &[]);
                rp.draw(0..3, 0..1);
            }
        }
    }
}
