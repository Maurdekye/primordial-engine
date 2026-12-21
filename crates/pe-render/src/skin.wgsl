// pe-render's skinned avatars (render.md 8.5), compiled after lit.wgsl: the fox, one instance per player, skinned on
// the GPU by up to four joints per vertex, its material per slot from its palette, lit, shadowed and fogged as the
// scene is.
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
    // Base RGB and metalness, then emissive RGB and roughness: the slot's material (skin_colors).
    @location(2) base: vec4<f32>,
    @location(3) eye: vec3<f32>,
    @location(4) emit: vec4<f32>,
    // Nothing nearer than this to the eye is drawn (the own fox's near clip; 0 draws all, as on a forearm or hand).
    @location(5) @interpolate(flat) near_clip: f32,
};

// Each joint's skinning matrix (anchor-relative model x inverse bind), avatar after avatar.
@group(2) @binding(0) var<storage, read> skin_joints: array<mat4x4<f32>>;
// Per avatar: its first joint in `skin_joints`, its palette's first slot in `skin_colors`, and its near clip (an f32's
// bits): nothing of it nearer than that to the eye is drawn, but its forearms and hands.
@group(2) @binding(1) var<storage, read> skin_avatars: array<vec4<u32>>;
// Each palette's material per slot, palette after palette, two vec4s per slot: base RGB (linear) and metalness, then
// emissive RGB (linear) and roughness.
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
    // Right for a uniform scale. A hidden head's triangles collapse anyway; the arms' stretch along the bone
    // (fox::ARM_LENGTH) tilts their slanted normals by a few degrees, which is left as it is.
    o.normal = (m * vec4<f32>(v.normal, 0.0)).xyz;
    let at = 2u * (skin_avatars[inst].y + v.slot.x);
    o.base = skin_colors[at];
    o.emit = skin_colors[at + 1u];
    // The forearms and hands (skin.rs marks their vertices) are drawn however near the eye they come.
    o.near_clip = select(bitcast<f32>(skin_avatars[inst].z), 0.0, v.slot.y != 0u);
    return o;
}

@vertex
fn vs_skin_shadow(v: SkinIn, @builtin(instance_index) inst: u32) -> @builtin(position) vec4<f32> {
    return g.light_vp * (skin_of(v, inst) * vec4<f32>(v.pos, 1.0));
}

@fragment
fn fs_skin(i: SkinOut) -> @location(0) vec4<f32> {
    if (distance(i.world, i.eye) < i.near_clip) {
        discard;
    }
    let c = shade_at(i.world, i.normal, i.eye, i.base.rgb, i.emit.rgb, i.emit.a, i.base.a);
    return vec4<f32>(finish(c, i.world, i.eye), 1.0);
}
