// pe-render's scene shader (render.md 6), compiled after lit.wgsl: forward-lit instanced shapes and meshes, a key
// light with a 3x3 PCF shadow, up to 256 point, spot and extra directional lights, a filmic tone map into an sRGB
// target, fog toward the sky, and the outline and ghost passes of the correction cue (D3, R6).
//
// Every position here is relative to the frame's anchor (the first view's camera), along world axes: the CPU took
// `object Pos - anchor Pos` in f64 before casting (render.md 5). No absolute coordinate reaches this shader.
//
// Two variants are compiled from this one source (shaders.rs, `Sources`): single-view, where `VIEW_INDEX` is 0
// and each view has its own uniform slot, and multiview, where `/*VIEW*/` becomes the `view_index` builtin and one
// slot holds both eyes. Each has another variant for what comes into view or leaves it with its place, in which the marks
// `/*FADE_..*/` become code: how much of a thing is there goes along, and the pixels that aren't are left out.

struct VIn {
    @location(0) pos: vec3<f32>,
    @location(1) normal: vec3<f32>,
    // Which of `instances`, and which of `regions` it is in.
    @location(2) drawn: vec2<u32>,
};

// instances.rs's `Instance`: the model matrix's columns, with its translation from the region's middle in their w.
struct Instance {
    m0: vec4<f32>,
    m1: vec4<f32>,
    m2: vec4<f32>,
    color: vec4<f32>,
    emissive_rough: vec4<f32>,
    params: vec4<f32>, // metalness, the material's row (mapped.wgsl), its fade (`share_of`), -
};

// Each region's middle, relative to the anchor. The first is the anchor itself, for what isn't kept.
@group(0) @binding(1) var<storage, read> regions: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read> instances: array<Instance>;

struct VOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) world: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) color: vec4<f32>,
    @location(3) emissive_rough: vec4<f32>,
    @location(4) metal: f32,
    @location(5) eye: vec3<f32>,
    /*FADE_IO*/
};

// How long a fade takes, and where its clock starts again, seconds: instances.rs's `FADE` and `CLOCK_ROUND`.
const FADE: f32 = 0.3;
const CLOCK_ROUND: f32 = 4096.0;

// How much of a thing is there: instances.rs's `Fade::mark` says when that began to change.
fn share_of(i: Instance) -> f32 {
    let mark = i.params.z;
    if mark == 0.0 {
        return 1.0;
    }
    let since = bitcast<f32>(g.counts.w) - (abs(mark) - 1.0);
    let gone = clamp((since - CLOCK_ROUND * round(since / CLOCK_ROUND)) / FADE, 0.0, 1.0);
    return select(1.0 - gone, gone, mark > 0.0);
}

// The place on the thing itself, metres: it turns and moves with it, so the grain does too.
fn on_thing(v: VIn, i: Instance) -> vec3<f32> {
    return v.pos * vec3<f32>(length(i.m0.xyz), length(i.m1.xyz), length(i.m2.xyz));
}

// Whether this pixel of a thing isn't there. `away`: from the anchor, metres, which both eyes share, so the same grains are
// gone for both. A grain is about two to three pixels of a headset wide, in steps of two, so it doesn't swim as one comes closer.
fn left_out(on: vec3<f32>, away: f32, share: f32) -> bool {
    let grain = exp2(floor(log2(max(away, 0.1) * 0.003)));
    // Not on a round number, or a flat side would lie between two grains.
    var k = bitcast<vec3<u32>>(vec3<i32>(floor(on / grain + vec3<f32>(0.37))));
    // pcg3d (Jarzynski and Olano 2020).
    k = k * 1664525u + 1013904223u;
    k.x += k.y * k.z;
    k.y += k.z * k.x;
    k.z += k.x * k.y;
    k ^= k >> vec3<u32>(16u);
    k.x += k.y * k.z;
    return f32(k.x >> 8u) / 16777216.0 >= share;
}

// Where a vertex is. The two translations are added first: near the eye they nearly cancel.
fn place_of(v: VIn, i: Instance) -> vec3<f32> {
    let t = vec3<f32>(i.m0.w, i.m1.w, i.m2.w) + regions[v.drawn.y].xyz;
    return t + mat3x3<f32>(i.m0.xyz, i.m1.xyz, i.m2.xyz) * v.pos;
}

// M = R S, so the normal transform R S^-1 is M S^-2.
fn normal_of(v: VIn, i: Instance) -> vec3<f32> {
    let s = vec3<f32>(length(i.m0.xyz), length(i.m1.xyz), length(i.m2.xyz));
    return normalize(mat3x3<f32>(i.m0.xyz, i.m1.xyz, i.m2.xyz) * (v.normal / (s * s)));
}

@vertex
fn vs_main(v: VIn/*VIEW*/) -> VOut {
    let vi = VIEW_INDEX;
    let i = instances[v.drawn.x];
    let w = place_of(v, i);
    var o: VOut;
    o.clip = g.view_proj[vi] * vec4<f32>(w, 1.0);
    o.eye = g.eye[vi].xyz;
    o.world = w;
    o.normal = normal_of(v, i);
    o.color = i.color;
    o.emissive_rough = i.emissive_rough;
    o.metal = i.params.x;
    /*FADE_SET*/
    return o;
}

// A corner of a far cell's stand-in (far.rs's `Corner`), and where the cell is.
struct FarIn {
    @location(0) at: vec4<i32>,         // in steps from the cell's middle; metalness of 127
    @location(1) normal: vec4<f32>,     // and roughness
    @location(2) color: vec4<f32>,      // the square roots
    @location(3) glow: vec4<f32>,       // against its largest part; that one's exponent
    @location(4) place: vec4<f32>,      // the cell's middle from the anchor, and the step
};

@vertex
fn vs_far(v: FarIn/*VIEW*/) -> VOut {
    let vi = VIEW_INDEX;
    let w = v.place.xyz + vec3<f32>(v.at.xyz) * v.place.w;
    var o: VOut;
    o.clip = g.view_proj[vi] * vec4<f32>(w, 1.0);
    o.eye = g.eye[vi].xyz;
    o.world = w;
    o.normal = v.normal.xyz;
    o.color = vec4<f32>(v.color.rgb * v.color.rgb, 1.0);
    o.emissive_rough = vec4<f32>(v.glow.rgb * exp2(v.glow.a * 16.0 - 8.0), v.normal.w);
    o.metal = f32(v.at.w) / 127.0;
    return o;
}

@vertex
fn vs_shadow(v: VIn) -> @builtin(position) vec4<f32> {
    return g.light_vp * vec4<f32>(place_of(v, instances[v.drawn.x]), 1.0);
}

struct SOut {
    @builtin(position) clip: vec4<f32>,
    /*FADE_IO*/
};

// The shadow thins out with its thing. A grain of it is about as wide as a pixel of the shadow map.
@vertex
fn vs_fading_shadow(v: VIn) -> SOut {
    let i = instances[v.drawn.x];
    var o: SOut;
    o.clip = g.light_vp * vec4<f32>(place_of(v, i), 1.0);
    /*FADE_SET*/
    return o;
}

@fragment
fn fs_fading_shadow(i: SOut) {
    /*FADE_SHADOW*/
}

// The outline: back faces of a shell pushed out along the normal, by a width that grows with distance so it stays
// about the same on screen.
@vertex
fn vs_outline(v: VIn/*VIEW*/) -> VOut {
    let vi = VIEW_INDEX;
    let i = instances[v.drawn.x];
    let w0 = place_of(v, i);
    let n = normal_of(v, i);
    let width = g.eye[vi].w * distance(w0, g.eye[vi].xyz);
    let w = w0 + n * width;
    var o: VOut;
    o.clip = g.view_proj[vi] * vec4<f32>(w, 1.0);
    o.eye = g.eye[vi].xyz;
    o.world = w;
    o.normal = n;
    o.color = i.color;
    o.emissive_rough = i.emissive_rough;
    o.metal = 0.0;
    return o;
}

fn shade(i: VOut) -> vec3<f32> {
    return shade_at(i.world, i.normal, i.eye, i.color.rgb, i.emissive_rough.rgb, i.emissive_rough.w, i.metal);
}

@fragment
fn fs_main(i: VOut) -> @location(0) vec4<f32> {
    /*FADE_HOLES*/
    return vec4<f32>(finish(shade(i), i.world, i.eye), 1.0);
}

// The ghost of the correction cue: the same shading, faint.
@fragment
fn fs_ghost(i: VOut) -> @location(0) vec4<f32> {
    return vec4<f32>(finish(shade(i), i.world, i.eye), i.color.a/*FADE_THIN*/);
}

@fragment
fn fs_outline(i: VOut) -> @location(0) vec4<f32> {
    // Not lit, but fogged like everything else, so a cue never shows through the fog.
    return vec4<f32>(encode(mix(i.color.rgb, g.fog.rgb, fog_amount(i.world, i.eye))), i.color.a);
}

// The overlay (render.md 8.1): a textured quad, the notices strip, drawn after the scene's items without the depth
// test. Flat overlays use a unit quad. Curved ones map horizontal UV to an angle about local Y.
struct OverlayU {
    model: mat4x4<f32>,
    arc: vec4<f32>,         // the total angle, the strips, width over height, how much the world behind is blurred
};

@group(2) @binding(0) var<uniform> ov: OverlayU;
@group(2) @binding(1) var ov_tex: texture_2d<f32>;
@group(2) @binding(2) var ov_smp: sampler;

struct OOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_overlay(@builtin(vertex_index) k: u32/*VIEW*/) -> OOut {
    let vi = VIEW_INDEX;
    var corners = array<vec2<f32>, 6>(
        vec2<f32>(-0.5, -0.5), vec2<f32>(0.5, -0.5), vec2<f32>(0.5, 0.5),
        vec2<f32>(-0.5, -0.5), vec2<f32>(0.5, 0.5), vec2<f32>(-0.5, 0.5),
    );
    let c = corners[k % 6u];
    let u = (f32(k / 6u) + (c.x + 0.5)) / ov.arc.y;
    var p = vec3<f32>(c, 0.0);
    if ov.arc.x > 0.0 {
        let angle = (u - 0.5) * ov.arc.x;
        p = vec3<f32>(sin(angle), c.y, 1.0 - cos(angle));
    }
    var o: OOut;
    o.clip = g.view_proj[vi] * (ov.model * vec4<f32>(p, 1.0));
    o.uv = vec2<f32>(u, 0.5 - c.y);
    return o;
}

// The texture is sRGB, so the sample is linear; straight alpha, blended over the scene.
@fragment
fn fs_overlay(i: OOut) -> @location(0) vec4<f32> {
    let t = textureSample(ov_tex, ov_smp, i.uv);
    return vec4<f32>(encode(t.rgb), t.a);
}

// A face (faces.rs): an image on an object's front, lit and fogged as the object is. Its instance's model carries its
// size; the square's X and Y are -0.5 to 0.5.
@group(2) @binding(0) var face_tex: texture_2d<f32>;
@group(2) @binding(1) var face_smp: sampler;

struct FOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) world: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) eye: vec3<f32>,
    @location(3) uv: vec2<f32>,
    @location(4) both: f32,
    @location(5) rough: f32,
    /*FADE_IO*/
};

@vertex
fn vs_face(v: VIn/*VIEW*/) -> FOut {
    let vi = VIEW_INDEX;
    let i = instances[v.drawn.x];
    let w = place_of(v, i);
    var o: FOut;
    o.clip = g.view_proj[vi] * vec4<f32>(w, 1.0);
    o.eye = g.eye[vi].xyz;
    o.world = w;
    o.normal = normal_of(v, i);
    o.uv = vec2<f32>(v.pos.x + 0.5, 0.5 - v.pos.y);
    o.both = i.params.x;
    o.rough = i.emissive_rough.w;
    /*FADE_SET*/
    return o;
}

// A see-through part of the image is cut out, not blended, so faces need no sorting and always write their depth.
@fragment
fn fs_face(i: FOut) -> @location(0) vec4<f32> {
    let t = textureSample(face_tex, face_smp, i.uv);
    let ahead = dot(i.normal, i.eye - i.world) > 0.0;
    if t.a < 0.5 || (!ahead && i.both < 0.5) {
        discard;
    }
    /*FADE_HOLES*/
    let n = select(-i.normal, i.normal, ahead);
    return vec4<f32>(finish(shade_at(i.world, n, i.eye, t.rgb, vec3<f32>(0.0), i.rough, 0.0), i.world, i.eye), 1.0);
}

// The blurred world behind an overlay (backdrop.rs), under all of them: as large as the overlay, with round corners,
// fading in from its edges over PATCH_FADE of its shorter side. The picture holds what the target does, encoded alike,
// so it goes back as it was read.
@group(3) @binding(0) var world_blurred: texture_2d_array<f32>;
@group(3) @binding(1) var world_smooth: sampler;

const PATCH_FADE: f32 = 0.08;
const BLURRED_SMALLER: f32 = 8.0;   // backdrop.rs, SMALLER

@fragment
fn fs_backdrop(i: OOut/*VIEW*/) -> @location(0) vec4<f32> {
    let half = 0.5 * vec2<f32>(max(ov.arc.z, 1.0), max(1.0 / ov.arc.z, 1.0));
    let inside = half - abs(2.0 * i.uv - 1.0) * half;       // from the nearest edges, the shorter side being 1
    let out = length(max(vec2<f32>(PATCH_FADE) - inside, vec2<f32>(0.0)));
    let shown = ov.arc.w * (1.0 - smoothstep(0.0, PATCH_FADE, out));
    let uv = i.clip.xy / (BLURRED_SMALLER * vec2<f32>(textureDimensions(world_blurred)));
    return vec4<f32>(textureSampleLevel(world_blurred, world_smooth, uv, VIEW_INDEX, 0.0).rgb, shown);
}
