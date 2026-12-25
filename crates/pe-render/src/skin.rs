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
use crate::gpu::init_buffer;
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
    /// How much of it is there while it fades, 0 to 1 (1: all). Never of the own fox.
    pub share: f32,
    /// Its player is gone with their place, and this is what they last looked like. Only drawn where
    /// [`crate::scene::RenderSettings::fades`] is on.
    pub leaves: bool,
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
    /// How much of it is there (skin.wgsl reads its bits).
    share: f32,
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

const MAT4: u64 = 64;

/// The foxes that are drawn, in the order of their slots, each with how much of it is there: those that fade, the other whole
/// ones, the own one. And how many the first are, and the first two together.
fn in_order(avatars: &[AvatarItem], joints: usize, fades: bool) -> (Vec<(&AvatarItem, f32)>, u32, u32) {
    let posed = avatars.iter().filter(|a| a.pose.model.len() == joints && (fades || !a.leaves));
    let own = |a: &AvatarItem| a.own;
    let mut order: Vec<_> = posed.map(|a| (a, if fades && !own(a) { a.share.clamp(0.0, 1.0) } else { 1.0 })).collect();
    order.sort_by_key(|&(a, share)| (own(a), share >= 1.0));
    let fading = order.iter().filter(|(_, share)| *share < 1.0).count() as u32;
    let others = order.iter().filter(|(a, _)| !own(a)).count() as u32;
    (order, fading, others)
}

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
    /// Its pipelines' layouts, in the scene pass and in the shadow pass (shaders.rs makes the pipelines).
    pub(crate) main_layout: wgpu::PipelineLayout,
    pub(crate) shadow_layout: wgpu::PipelineLayout,
    /// Avatars uploaded this frame: the instance count to draw.
    count: u32,
    /// How many of them, the first ones, aren't the own fox.
    others: u32,
    /// How many of those, the first ones, fade.
    fading: u32,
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
            main_layout,
            shadow_layout,
            count: 0,
            others: 0,
            fading: 0,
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
    /// yet) is skipped, and without `fades` one whose player is gone. Those that fade come first and the own fox last
    /// ([`Foxes`]). Returns how many are drawn.
    pub(crate) fn prepare(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        avatars: &[AvatarItem],
        anchor: Pos,
        fades: bool,
    ) -> u32 {
        self.matrices.clear();
        self.slots_scratch.clear();
        let palettes = self.palettes.max(1);
        let (order, fading, others) = in_order(avatars, self.joint_count, fades);
        (self.fading, self.others) = (fading, others);
        for (a, share) in order {
            // The origin minus the anchor in f64, then cast: no absolute coordinate reaches the GPU.
            let o = offset_vec(a.origin - anchor);
            let shift = Transform { t: [o.x as f32, o.y as f32, o.z as f32], ..Transform::IDENTITY };
            let root = shift.mul(&a.pose.root);
            self.slots_scratch.push(AvatarSlot {
                first_joint: self.matrices.len() as u32,
                first_color: (a.palette % palettes) * self.slots,
                share,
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

    /// Draw this frame's avatars, or some of them, with `pipeline`, in a scene pass whose groups 0 and 1 are bound. Returns
    /// the draw calls.
    pub(crate) fn draw(&self, rp: &mut wgpu::RenderPass<'_>, pipeline: &wgpu::RenderPipeline, which: Foxes) -> u32 {
        let others = if matches!(which, Foxes::Own) { 0..0 } else { 0..self.others };
        let own = if matches!(which, Foxes::Others) { 0..0 } else { self.others..self.count };
        let mut draws = 0;
        for (which, mesh) in [(others, (&self.vb, &self.ib, self.n)), (own, (&self.own_vb, &self.own_ib, self.own_n))] {
            if !which.is_empty() {
                rp.set_pipeline(pipeline);
                self.draw_with(rp, mesh, which);
                draws += 1;
            }
        }
        draws
    }

    /// Draw this frame's avatars into the shadow map, the own fox whole, in a pass whose group 0 is bound: those that
    /// fade with `thin`, the others with `whole`.
    pub(crate) fn draw_shadow(
        &self,
        rp: &mut wgpu::RenderPass<'_>,
        thin: &wgpu::RenderPipeline,
        whole: &wgpu::RenderPipeline,
    ) -> u32 {
        let mut draws = 0;
        for (pipeline, which) in [(thin, 0..self.fading), (whole, self.fading..self.count)] {
            if !which.is_empty() {
                rp.set_pipeline(pipeline);
                self.draw_with(rp, (&self.vb, &self.ib, self.n), which);
                draws += 1;
            }
        }
        draws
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

    /// Whatever order they come in: those that fade first, the own one last, and what the passes draw follows from that.
    #[test]
    fn foxes_that_fade_come_first_and_the_own_one_last() {
        let fox = |n: u32, own: bool, share: f32, leaves: bool| AvatarItem {
            origin: Pos::ORIGIN,
            pose: FoxPose::default(),
            palette: n,
            own,
            share,
            leaves,
        };
        let all =
            [fox(0, true, 0.5, false), fox(1, false, 1.0, false), fox(2, false, 0.5, false), fox(3, false, 0.2, true)];
        let order = |fades: bool| {
            let (order, fading, others) = in_order(&all, 0, fades);
            (order.iter().map(|(a, share)| (a.palette, *share)).collect::<Vec<_>>(), fading, others)
        };
        assert_eq!(order(true), (vec![(2, 0.5), (3, 0.2), (1, 1.0), (0, 1.0)], 2, 3));
        assert_eq!(order(false), (vec![(1, 1.0), (2, 1.0), (0, 1.0)], 0, 2));
        assert!(in_order(&all, 5, true).0.is_empty(), "not posed yet");
    }
}
