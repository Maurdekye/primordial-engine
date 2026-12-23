//! The skinned avatars' GPU side (render.md 8.5): the fox's mesh and palettes uploaded once, each frame's joint
//! matrices uploaded per avatar, and one instanced draw for all of them, in the scene pass and the shadow pass
//! (skin.wgsl, after the lighting core lit.wgsl, so light, shadow and fog match the scene's).
//!
//! Display only: nothing here changes what the simulation computes.

use std::collections::BTreeMap;

use bytemuck::{Pod, Zeroable};
use pe_anim::Transform;
use pe_anim::math::mat4_mul;
use pe_seams::Pos;

use crate::avatar::{AvatarAsset, SkinVertex};
use crate::fox::FoxPose;
use crate::pose::offset_vec;

/// One player's fox for this frame, as the scene draws it.
#[derive(Clone, Debug, PartialEq)]
pub struct AvatarItem {
    /// Where the pose's frame sits in the world: the pose is relative to it, along world axes. The renderer takes
    /// it minus the frame's anchor in f64 before casting (render.md 5).
    pub origin: Pos,
    /// The posed fox (fox.rs), relative to `origin`.
    pub pose: FoxPose,
    /// Which palette (the asset's order); an index past the last wraps.
    pub palette: u32,
    /// The player's own fox in a headset, whose head the camera is in: drawn with its own body ([`own_body`]). Its
    /// shadow is the whole fox's.
    pub own: bool,
}

/// Which of the frame's foxes to draw.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Foxes {
    All,
    Others,
    /// The player's own, as they see it in a headset: its hands are often in front of the menu.
    Own,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct AvatarSlot {
    first_joint: u32,
    first_color: u32,
    _pad: [u32; 2],
}

/// The skinned pipelines' shader source, single-view or multiview, after the lighting core.
fn source(multiview: bool) -> String {
    let (param, index) = if multiview { (", @builtin(view_index) view: u32", "view") } else { ("", "0u") };
    format!("{}\n{}", crate::scene::LIT_WGSL, include_str!("skin.wgsl"))
        .replace("/*VIEW*/", param)
        .replace("VIEW_INDEX", index)
}

fn vertex_layout() -> [Option<wgpu::VertexBufferLayout<'static>>; 1] {
    const A: [wgpu::VertexAttribute; 5] = wgpu::vertex_attr_array![
        0 => Float32x3, 1 => Float32x3, 2 => Uint8x4, 3 => Float32x4, 4 => Uint8x4
    ];
    [Some(wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<SkinVertex>() as u64,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: &A,
    })]
}

fn storage(device: &wgpu::Device, label: &str, size: u64) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

fn init_buffer(device: &wgpu::Device, label: &str, bytes: &[u8], usage: wgpu::BufferUsages) -> wgpu::Buffer {
    use wgpu::util::DeviceExt;
    device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some(label), contents: bytes, usage })
}

const MAT4: u64 = 64;

/// The fox's GPU resources and pipelines.
pub(crate) struct SkinGpu {
    joint_count: usize,
    inverse_bind: Vec<pe_anim::Mat4>,
    palettes: u32,
    slots: u32,
    vb: wgpu::Buffer,
    ib: wgpu::Buffer,
    n: u32,
    /// The own fox's body ([`own_body`]), in the scene pass only.
    own_vb: wgpu::Buffer,
    own_ib: wgpu::Buffer,
    own_n: u32,
    colors: wgpu::Buffer,
    joints: wgpu::Buffer,
    joint_cap: u64,
    avatars: wgpu::Buffer,
    avatar_cap: u64,
    bgl: wgpu::BindGroupLayout,
    bg: wgpu::BindGroup,
    module: wgpu::ShaderModule,
    module_mv: Option<wgpu::ShaderModule>,
    main_layout: wgpu::PipelineLayout,
    shadow_pipeline: wgpu::RenderPipeline,
    pipelines: BTreeMap<(u32, u32, bool), wgpu::RenderPipeline>,
    /// Avatars uploaded this frame: the instance count to draw.
    count: u32,
    /// How many of them, the first ones, aren't the own fox.
    others: u32,
    /// Scratch, kept between frames.
    matrices: Vec<pe_anim::Mat4>,
    slots_scratch: Vec<AvatarSlot>,
}

/// The own fox's collar, neck and shoulders are pressed down onto the body: what is higher than `OWN_NECK_FROM` in the
/// bind pose, metres, keeps `OWN_NECK_KEPT` of its height over it [I, tuning]. Lower, and the arms come out through the
/// cloak; higher, and the collar is in the view of a player who looks down.
const OWN_NECK_FROM: f32 = 1.36;
const OWN_NECK_KEPT: f32 = 0.15;
/// What is pressed down is under the whole fox's own surface, whose shadow is the one drawn, and would be dark in the
/// sun. So what is nearer to it than this, centimetres, throws no shadow on it: the old collar and neck, but not the head.
const OWN_NECK_SKIP: u8 = 18;

/// The own fox as the player sees it in a headset, the camera being in its head: without the head, and its collar and
/// neck pressed down out of the view. Nothing is cut open, so there is no looking into the body, as there was when the
/// parts near the eye weren't drawn (12-21 point 1c). What the head and the neck move of it, the upper chest moves
/// instead: the neck's stump stays on the shoulders while the player looks about.
fn own_body(asset: &AvatarAsset) -> (Vec<SkinVertex>, Vec<u16>) {
    let skel = &asset.skeleton;
    let (head, neck, chest) = (skel.find("head"), skel.find("neck"), skel.find("upperChest"));
    let of_head: Vec<bool> =
        (0..skel.len()).map(|j| std::iter::successors(Some(j), |&k| skel.parent(k)).any(|k| Some(k) == head)).collect();
    let by_head = |v: &SkinVertex| -> f32 {
        v.joints.iter().zip(&v.weights).filter(|(j, _)| of_head[**j as usize]).map(|(_, w)| w).sum()
    };
    // The head is a piece of its own, moved by nothing else; the head's share in the neck stays under two thirds.
    let indices = asset.indices.as_chunks::<3>().0.iter();
    let indices = indices.filter(|t| t.iter().any(|&i| by_head(&asset.vertices[i as usize]) < 0.99));
    let mut vertices = asset.vertices.clone();
    for v in &mut vertices {
        if v.pos[1] > OWN_NECK_FROM {
            v.pos[1] = OWN_NECK_FROM + (v.pos[1] - OWN_NECK_FROM) * OWN_NECK_KEPT;
            // The slot's second byte (skin.wgsl).
            v.slot[1] = OWN_NECK_SKIP;
        }
        for j in &mut v.joints {
            if let Some(chest) = chest
                && (of_head[*j as usize] || Some(*j as usize) == neck)
            {
                *j = chest as u8;
            }
        }
    }
    (vertices, indices.flatten().copied().collect())
}

impl SkinGpu {
    /// Called under the creation lock (gpu.rs), as the scene's own shaders are.
    pub(crate) fn new(
        device: &wgpu::Device,
        globals_bgl: &wgpu::BindGroupLayout,
        shadow_bgl: &wgpu::BindGroupLayout,
        asset: &AvatarAsset,
        shadow_format: wgpu::TextureFormat,
    ) -> SkinGpu {
        let entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::VERTEX,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Storage { read_only: true },
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };
        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("skin"),
            entries: &[entry(0), entry(1), entry(2)],
        });
        let main_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("skin"),
            bind_group_layouts: &[Some(globals_bgl), Some(shadow_bgl), Some(&bgl)],
            immediate_size: 0,
        });
        let shadow_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("skin shadow"),
            bind_group_layouts: &[Some(globals_bgl), None, Some(&bgl)],
            immediate_size: 0,
        });
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("pe-render skin"),
            source: wgpu::ShaderSource::Wgsl(source(false).into()),
        });
        let shadow_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("skin shadow"),
            layout: Some(&shadow_layout),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs_skin_shadow"),
                compilation_options: Default::default(),
                buffers: &vertex_layout(),
            },
            primitive: wgpu::PrimitiveState { cull_mode: None, ..Default::default() },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: shadow_format,
                depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::LessEqual),
                stencil: Default::default(),
                bias: wgpu::DepthBiasState { constant: 2, slope_scale: 2.0, clamp: 0.0 },
            }),
            multisample: Default::default(),
            fragment: None,
            multiview_mask: None,
            cache: None,
        });
        // Two vec4s per slot per palette: base RGB and metalness, then emissive RGB and roughness (skin.wgsl).
        let flat: Vec<[f32; 4]> = asset
            .palettes
            .iter()
            .flat_map(|(_, c)| c.iter())
            .flat_map(|m| {
                let ([r, g, b, _], [er, eg, eb]) = (m.base, m.emissive);
                [[r, g, b, m.metalness], [er, eg, eb, m.roughness]]
            })
            .collect();
        let colors = init_buffer(device, "skin colours", bytemuck::cast_slice(&flat), wgpu::BufferUsages::STORAGE);
        let mesh = |vertices: &[SkinVertex], indices: &[u16]| {
            let vb = init_buffer(device, "skin vertices", bytemuck::cast_slice(vertices), wgpu::BufferUsages::VERTEX);
            // u16 indices padded to a 4-byte multiple (a buffer's size must be).
            let mut idx = indices.to_vec();
            idx.resize(idx.len().next_multiple_of(2).max(2), 0);
            let ib = init_buffer(device, "skin indices", bytemuck::cast_slice(&idx), wgpu::BufferUsages::INDEX);
            (vb, ib, indices.len() as u32)
        };
        let (vb, ib, n) = mesh(&asset.vertices, &asset.indices);
        let (own_vertices, own_indices) = own_body(asset);
        let (own_vb, own_ib, own_n) = mesh(&own_vertices, &own_indices);
        let joint_count = asset.skeleton.len();
        let joint_cap = 4 * joint_count as u64;
        let avatar_cap = 4;
        let joints = storage(device, "skin joints", joint_cap * MAT4);
        let avatars = storage(device, "skin avatars", avatar_cap * 16);
        let bg = Self::bind_group(device, &bgl, &joints, &avatars, &colors);
        SkinGpu {
            joint_count,
            inverse_bind: asset.skeleton.inverse_bind().to_vec(),
            palettes: asset.palettes.len() as u32,
            slots: asset.slots.len() as u32,
            vb,
            ib,
            n,
            own_vb,
            own_ib,
            own_n,
            colors,
            joints,
            joint_cap,
            avatars,
            avatar_cap,
            bgl,
            bg,
            module,
            module_mv: None,
            main_layout,
            shadow_pipeline,
            pipelines: BTreeMap::new(),
            count: 0,
            others: 0,
            matrices: Vec::new(),
            slots_scratch: Vec::new(),
        }
    }

    fn bind_group(
        device: &wgpu::Device,
        bgl: &wgpu::BindGroupLayout,
        joints: &wgpu::Buffer,
        avatars: &wgpu::Buffer,
        colors: &wgpu::Buffer,
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("skin"),
            layout: bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: joints.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: avatars.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: colors.as_entire_binding() },
            ],
        })
    }

    /// Upload this frame's avatars, relative to `anchor`. An avatar whose pose doesn't match the skeleton (not posed
    /// yet) is skipped. The own fox comes last ([`Foxes`]). Returns how many are drawn.
    pub(crate) fn prepare(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        avatars: &[AvatarItem],
        anchor: Pos,
    ) -> u32 {
        self.matrices.clear();
        self.slots_scratch.clear();
        let palettes = self.palettes.max(1);
        let posed = |a: &&AvatarItem| a.pose.model.len() == self.joint_count;
        self.others = avatars.iter().filter(posed).filter(|a| !a.own).count() as u32;
        for a in avatars.iter().filter(|a| !a.own).chain(avatars.iter().filter(|a| a.own)).filter(posed) {
            // The origin minus the anchor in f64, then cast: no absolute coordinate reaches the GPU.
            let o = offset_vec(a.origin - anchor);
            let shift = Transform { t: [o.x as f32, o.y as f32, o.z as f32], ..Transform::IDENTITY };
            let root = shift.mul(&a.pose.root);
            self.slots_scratch.push(AvatarSlot {
                first_joint: self.matrices.len() as u32,
                first_color: (a.palette % palettes) * self.slots,
                _pad: [0; 2],
            });
            for (m, ib) in a.pose.model.iter().zip(&self.inverse_bind) {
                self.matrices.push(mat4_mul(&root.mul(m).to_mat4(), ib));
            }
        }
        self.count = self.slots_scratch.len() as u32;
        if self.count == 0 {
            return 0;
        }
        let (nj, na) = (self.matrices.len() as u64, self.count as u64);
        if nj > self.joint_cap || na > self.avatar_cap {
            self.joint_cap = self.joint_cap.max(nj.next_power_of_two());
            self.avatar_cap = self.avatar_cap.max(na.next_power_of_two());
            self.joints = storage(device, "skin joints", self.joint_cap * MAT4);
            self.avatars = storage(device, "skin avatars", self.avatar_cap * 16);
            self.bg = Self::bind_group(device, &self.bgl, &self.joints, &self.avatars, &self.colors);
        }
        queue.write_buffer(&self.joints, 0, bytemuck::cast_slice(&self.matrices));
        queue.write_buffer(&self.avatars, 0, bytemuck::cast_slice(&self.slots_scratch));
        self.count
    }

    /// The scene pipeline for a target, made on first use (call under the creation lock: D3D12 compiles here).
    pub(crate) fn ensure_pipeline(
        &mut self,
        device: &wgpu::Device,
        key: (u32, u32, bool),
        format: wgpu::TextureFormat,
        depth_format: wgpu::TextureFormat,
    ) {
        if self.pipelines.contains_key(&key) {
            return;
        }
        let (_, samples, multiview) = key;
        if multiview && self.module_mv.is_none() {
            self.module_mv = Some(device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("pe-render skin, multiview"),
                source: wgpu::ShaderSource::Wgsl(source(true).into()),
            }));
        }
        let module = if multiview { self.module_mv.as_ref().expect("made above") } else { &self.module };
        let p = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("skin"),
            layout: Some(&self.main_layout),
            vertex: wgpu::VertexState {
                module,
                entry_point: Some("vs_skin"),
                compilation_options: Default::default(),
                buffers: &vertex_layout(),
            },
            primitive: wgpu::PrimitiveState { cull_mode: Some(wgpu::Face::Back), ..Default::default() },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: depth_format,
                depth_write_enabled: Some(true),
                // Reverse Z, as the scene.
                depth_compare: Some(wgpu::CompareFunction::GreaterEqual),
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: wgpu::MultisampleState { count: samples, ..Default::default() },
            fragment: Some(wgpu::FragmentState {
                module,
                entry_point: Some("fs_skin"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState { format, blend: None, write_mask: wgpu::ColorWrites::ALL })],
            }),
            multiview_mask: multiview.then(|| std::num::NonZeroU32::new(0b11).expect("non-zero")),
            cache: None,
        });
        self.pipelines.insert(key, p);
    }

    /// Draw this frame's avatars, or some of them, in a scene pass whose groups 0 and 1 are bound. Returns the draw
    /// calls.
    pub(crate) fn draw(&self, rp: &mut wgpu::RenderPass<'_>, key: (u32, u32, bool), which: Foxes) -> u32 {
        let Some(p) = self.pipelines.get(&key) else { return 0 };
        let others = if matches!(which, Foxes::Own) { 0..0 } else { 0..self.others };
        let own = if matches!(which, Foxes::Others) { 0..0 } else { self.others..self.count };
        let mut draws = 0;
        for (which, mesh) in [(others, (&self.vb, &self.ib, self.n)), (own, (&self.own_vb, &self.own_ib, self.own_n))] {
            if !which.is_empty() {
                rp.set_pipeline(p);
                self.draw_with(rp, mesh, which);
                draws += 1;
            }
        }
        draws
    }

    /// Draw this frame's avatars into the shadow map, the own fox whole, in a pass whose group 0 is bound.
    pub(crate) fn draw_shadow(&self, rp: &mut wgpu::RenderPass<'_>) -> u32 {
        if self.count == 0 {
            return 0;
        }
        rp.set_pipeline(&self.shadow_pipeline);
        self.draw_with(rp, (&self.vb, &self.ib, self.n), 0..self.count);
        1
    }

    fn draw_with(
        &self,
        rp: &mut wgpu::RenderPass<'_>,
        (vb, ib, n): (&wgpu::Buffer, &wgpu::Buffer, u32),
        which: std::ops::Range<u32>,
    ) {
        rp.set_bind_group(2, &self.bg, &[]);
        rp.set_vertex_buffer(0, vb.slice(..));
        rp.set_index_buffer(ib.slice(..), wgpu::IndexFormat::Uint16);
        rp.draw_indexed(0..n, 0, which);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fox::{FoxDriver, FoxInput, FoxRig};
    use pe_anim::math::{Vec3, add, cross, dot, from_axis_angle, len, normalize_or, qmul, rotate, sub};

    /// Where the ray from `from` along `dir` meets the triangle, and whether from behind.
    fn hit(from: Vec3, dir: Vec3, [a, b, c]: [Vec3; 3]) -> Option<(f32, bool)> {
        let (e1, e2, s) = (sub(b, a), sub(c, a), sub(from, a));
        let p = cross(dir, e2);
        let det = dot(e1, p);
        if det.abs() < 1e-12 {
            return None;
        }
        let q = cross(s, e1);
        let (u, v, t) = (dot(s, p) / det, dot(dir, q) / det, dot(e2, q) / det);
        (u >= 0.0 && v >= 0.0 && u + v <= 1.0 && t > 1e-5).then_some((t, det < 0.0))
    }

    /// The own body as a player in a headset sees it looking down, standing, leaning, crouching and turned: nothing of
    /// it is near the eyes, there's a body to be seen, and nowhere does one look into it.
    #[test]
    fn looking_down_the_own_body_is_whole_and_out_of_the_eyes() {
        let fox = AvatarAsset::fox();
        let rig = FoxRig::of(fox).expect("the rig");
        let (vertices, indices) = own_body(fox);
        // Pitch, yaw, then how far the neck is ahead, down and to the side of where it is standing straight.
        for (pitch, yaw, [ahead, down, side]) in [
            (0.7, 0.0, [0.0; 3]),
            (1.2, 0.0, [0.0; 3]),
            (1.5, 0.0, [0.0; 3]),
            (1.2, 0.0, [0.25, 0.12, 0.0]),
            (1.2, 0.0, [0.0, 0.5, 0.0]),
            (1.1, 1.0, [0.0; 3]),
            (1.0, -0.6, [0.1, 0.05, 0.08]),
        ] {
            // A head turns about the neck: the eyes are 8 cm ahead of that and 7.5 cm above it.
            let turn = qmul(from_axis_angle([0.0, 1.0, 0.0], yaw), from_axis_angle([1.0, 0.0, 0.0], -pitch));
            let eye = add([side, 1.62 - down, 0.03 - ahead], rotate(turn, [0.0, 0.075, -0.08]));
            let input = FoxInput {
                time: 1.0,
                feet: [0.0; 3],
                moved: [0.0; 3],
                velocity: [0.0; 3],
                head: Some((eye, turn)),
                hands: [None, None],
                fingers: [None, None],
                palms: [None, None],
                eyes_shut: 0.0,
            };
            let mut pose = FoxPose::default();
            FoxDriver::default().pose(fox, &rig, &input, &mut pose);
            let mut skin = Vec::new();
            fox.skeleton.skin(&pose.model, &mut skin);
            let place = |v: &SkinVertex| -> Vec3 {
                pose.root.point(std::array::from_fn(|r| {
                    let by = |m: &pe_anim::Mat4| m[0][r] * v.pos[0] + m[1][r] * v.pos[1] + m[2][r] * v.pos[2] + m[3][r];
                    (0..4).map(|k| v.weights[k] * by(&skin[v.joints[k] as usize])).sum()
                }))
            };
            let at: Vec<Vec3> = vertices.iter().map(place).collect();
            let near = indices.iter().map(|&i| len(sub(at[i as usize], eye))).fold(f32::MAX, f32::min);
            let (mut hits, mut inside) = (0, 0);
            for k in 0..=255u8 {
                let across = |k: u8| f32::from(k) * 0.16 - 1.2;
                let dir = rotate(turn, normalize_or([across(k % 16), across(k / 16), -1.0], [0.0; 3]));
                let first = indices
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .filter_map(|t| hit(eye, dir, [0, 1, 2].map(|n| at[t[n] as usize])))
                    .min_by(|a, b| a.0.total_cmp(&b.0));
                hits += u32::from(first.is_some());
                inside += u32::from(first.is_some_and(|(_, behind)| behind));
            }
            let what = format!("pitch {pitch}, yaw {yaw}, moved {:?}", [ahead, down, side]);
            assert!(near > 0.1, "{what}: the body is {near} m from the eyes");
            assert!(hits > 5, "{what}: only {hits} of 256 rays meet the body");
            assert_eq!(inside, 0, "{what}: of {hits} rays that meet the body, so many look into it");
        }
    }

    #[test]
    fn the_own_body_has_no_head_and_is_the_foxs_own_below_the_shoulders() {
        let fox = AvatarAsset::fox();
        let (vertices, indices) = own_body(fox);
        let head = fox.skeleton.find("head").unwrap();
        let used = |i: &[u16]| i.iter().map(|&i| i as usize).collect::<std::collections::BTreeSet<_>>();
        let (own, whole) = (used(&indices), used(&fox.indices));
        for &i in &own {
            let (a, b) = (&vertices[i], &fox.vertices[i]);
            assert!(a.pos[1] < 1.4, "vertex {i} is at {:?}", a.pos);
            assert!(!a.joints.contains(&(head as u8)), "vertex {i} follows the head");
            if b.pos[1] <= OWN_NECK_FROM {
                assert_eq!(a.pos, b.pos, "vertex {i} moved");
            }
        }
        // What is left out is all of the head: the lowest of it is the chin.
        let lowest = whole.difference(&own).map(|&i| fox.vertices[i].pos[1]).fold(f32::MAX, f32::min);
        assert!(own.len() < whole.len() && lowest > 1.5, "{} of {} vertices, from {lowest} m", own.len(), whole.len());
    }
}
