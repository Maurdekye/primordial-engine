//! The skinned avatars' GPU side (render.md 8.5): the fox's mesh and palettes uploaded once, each frame's joint
//! matrices uploaded per avatar, and one instanced draw for all of them, in the scene pass and the shadow pass
//! (skin.wgsl, after the lighting core lit.wgsl, so light, shadow and fog match the scene's).
//!
//! Display only: nothing here changes what the simulation computes.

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
    /// Draw nothing of this fox nearer than this to the eye, metres (0: all of it). The own fox in a headset: the
    /// camera is in its head, and looking down puts the eye in its collar (12-21 point 1c). Shadows keep it all.
    pub near_clip: f32,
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
    /// The near clip, metres (skin.wgsl reads its bits).
    near_clip: f32,
    _pad: u32,
}

pub(crate) fn vertex_layout() -> [Option<wgpu::VertexBufferLayout<'static>>; 1] {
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
    colors: wgpu::Buffer,
    joints: wgpu::Buffer,
    joint_cap: u64,
    avatars: wgpu::Buffer,
    avatar_cap: u64,
    bgl: wgpu::BindGroupLayout,
    bg: wgpu::BindGroup,
    /// Its pipelines' layouts, in the scene pass and in the shadow pass (shaders.rs makes the pipelines).
    pub(crate) main_layout: wgpu::PipelineLayout,
    pub(crate) shadow_layout: wgpu::PipelineLayout,
    /// Avatars uploaded this frame: the instance count to draw.
    count: u32,
    /// How many of them, the first ones, aren't the own fox.
    others: u32,
    /// Scratch, kept between frames.
    matrices: Vec<pe_anim::Mat4>,
    slots_scratch: Vec<AvatarSlot>,
}

/// Per vertex: whether the forearms, hands and fingers move it more than the rest of the body does. The own fox's
/// near clip leaves these drawn, so a hand brought to the eyes doesn't dissolve.
fn forearm_or_hand(asset: &AvatarAsset) -> Vec<bool> {
    let skel = &asset.skeleton;
    let roots = ["leftLowerArm", "rightLowerArm"].map(|n| skel.find(n));
    let arm: Vec<bool> = (0..skel.len())
        .map(|j| std::iter::successors(Some(j), |&k| skel.parent(k)).any(|k| roots.contains(&Some(k))))
        .collect();
    let share = |v: &crate::avatar::SkinVertex| -> f32 {
        v.joints.iter().zip(&v.weights).filter(|(j, _)| arm[**j as usize]).map(|(_, w)| w).sum()
    };
    asset.vertices.iter().map(|v| share(v) > 0.5).collect()
}

impl SkinGpu {
    pub(crate) fn new(
        device: &wgpu::Device,
        globals_bgl: &wgpu::BindGroupLayout,
        shadow_bgl: &wgpu::BindGroupLayout,
        asset: &AvatarAsset,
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
        // The slot's second byte marks the vertices the near clip leaves alone (skin.wgsl).
        let mut vertices = asset.vertices.clone();
        for (v, keep) in vertices.iter_mut().zip(forearm_or_hand(asset)) {
            v.slot[1] = u8::from(keep);
        }
        let vb = init_buffer(device, "skin vertices", bytemuck::cast_slice(&vertices), wgpu::BufferUsages::VERTEX);
        // u16 indices padded to a 4-byte multiple (a buffer's size must be).
        let mut idx = asset.indices.clone();
        if idx.len() % 2 == 1 {
            idx.push(0);
        }
        let ib = init_buffer(device, "skin indices", bytemuck::cast_slice(&idx), wgpu::BufferUsages::INDEX);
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
            n: asset.indices.len() as u32,
            colors,
            joints,
            joint_cap,
            avatars,
            avatar_cap,
            bgl,
            bg,
            main_layout,
            shadow_layout,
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
    /// yet) is skipped. The own fox, which has a near clip, comes last ([`Foxes`]). Returns how many are drawn.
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
        let own = |a: &AvatarItem| a.near_clip > 0.0;
        let posed = |a: &&AvatarItem| a.pose.model.len() == self.joint_count;
        self.others = avatars.iter().filter(posed).filter(|a| !own(a)).count() as u32;
        for a in avatars.iter().filter(|a| !own(a)).chain(avatars.iter().filter(|a| own(a))).filter(posed) {
            // The origin minus the anchor in f64, then cast: no absolute coordinate reaches the GPU.
            let o = offset_vec(a.origin - anchor);
            let shift = Transform { t: [o.x as f32, o.y as f32, o.z as f32], ..Transform::IDENTITY };
            let root = shift.mul(&a.pose.root);
            self.slots_scratch.push(AvatarSlot {
                first_joint: self.matrices.len() as u32,
                first_color: (a.palette % palettes) * self.slots,
                near_clip: if a.near_clip.is_finite() { a.near_clip.max(0.0) } else { 0.0 },
                _pad: 0,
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

    /// Draw this frame's avatars, or some of them, with `pipeline`: in a scene pass whose groups 0 and 1 are bound, or in
    /// the shadow pass with group 0 bound. Returns the draw calls.
    pub(crate) fn draw(&self, rp: &mut wgpu::RenderPass<'_>, pipeline: &wgpu::RenderPipeline, which: Foxes) -> u32 {
        let which = match which {
            Foxes::All => 0..self.count,
            Foxes::Others => 0..self.others,
            Foxes::Own => self.others..self.count,
        };
        if which.is_empty() {
            return 0;
        }
        rp.set_pipeline(pipeline);
        rp.set_bind_group(2, &self.bg, &[]);
        rp.set_vertex_buffer(0, self.vb.slice(..));
        rp.set_index_buffer(self.ib.slice(..), wgpu::IndexFormat::Uint16);
        rp.draw_indexed(0..self.n, 0, which);
        1
    }
}
