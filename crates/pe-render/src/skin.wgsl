// pe-render's skinned avatars (render.md 8.5), compiled after lit.wgsl: the fox, one instance per player, skinned on
// the GPU by up to four joints per vertex, flat-coloured by its palette, lit, shadowed and fogged as the scene is.
//
// Every position here is relative to the frame's anchor, along world axes: the CPU took each avatar's origin minus
// the anchor in f64 before casting, and folded it into the joint matrices (skin.rs). No absolute coordinate reaches
// this shader. Single-view and multiview variants come from this one source, as scene.wgsl's do.

struct SkinIn {
    @location(0) pos: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) joints: vec4<u32>,
    @location(3) weights: vec4<f32>,
    @location(4) slot: vec4<u32>,
};

struct SkinOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) world: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) color: vec4<f32>,
    @location(3) eye: vec3<f32>,
};

// Each joint's skinning matrix (anchor-relative model x inverse bind), avatar after avatar.
@group(2) @binding(0) var<storage, read> skin_joints: array<mat4x4<f32>>;
// Per avatar: its first joint in `skin_joints`, its first colour in `skin_colors`.
@group(2) @binding(1) var<storage, read> skin_avatars: array<vec4<u32>>;
// Each palette's colour per slot, linear RGBA, palette after palette.
@group(2) @binding(2) var<storage, read> skin_colors: array<vec4<f32>>;

fn skin_of(v: SkinIn, inst: u32) -> mat4x4<f32> {
    let b = skin_avatars[inst].x;
    return skin_joints[b + v.joints.x] * v.weights.x + skin_joints[b + v.joints.y] * v.weights.y
        + skin_joints[b + v.joints.z] * v.weights.z + skin_joints[b + v.joints.w] * v.weights.w;
}

@vertex
fn vs_skin(v: SkinIn, @builtin(instance_index) inst: u32/*VIEW*/) -> SkinOut {
    let vi = VIEW_INDEX;
    let m = skin_of(v, inst);
    let w = m * vec4<f32>(v.pos, 1.0);
    var o: SkinOut;
    o.clip = g.view_proj[vi] * w;
    o.eye = g.eye[vi].xyz;
    o.world = w.xyz;
    // The joints' scale is uniform but for a hidden head, whose triangles collapse anyway.
    o.normal = (m * vec4<f32>(v.normal, 0.0)).xyz;
    o.color = skin_colors[skin_avatars[inst].y + v.slot.x];
    return o;
}

@vertex
fn vs_skin_shadow(v: SkinIn, @builtin(instance_index) inst: u32) -> @builtin(position) vec4<f32> {
    return g.light_vp * (skin_of(v, inst) * vec4<f32>(v.pos, 1.0));
}

// The fox's materials are flat colours: rough, not metal (assets/default-avatar/notes.md).
const SKIN_ROUGHNESS: f32 = 0.8;

@fragment
fn fs_skin(i: SkinOut) -> @location(0) vec4<f32> {
    let c = shade_at(i.world, i.normal, i.eye, i.color.rgb, vec3<f32>(0.0), SKIN_ROUGHNESS, 0.0);
    return vec4<f32>(finish(c, i.world, i.eye), 1.0);
}
