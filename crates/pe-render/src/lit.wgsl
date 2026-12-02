// pe-render's lighting core (render.md 6), shared by every lit pipeline: the scene's shapes and meshes (scene.wgsl)
// and the skinned avatars. It holds the per-view globals (bind group 0), the key light's shadow map (group 1), the
// BRDF, the tone map, the sRGB encode and the fog. A pipeline's source is this file followed by its own.
//
// Every position here is relative to the frame's anchor (the first view's camera), along world axes (render.md 5).

struct GpuLight {
    pos_range: vec4<f32>,   // anchor-relative position, range (0: unbounded)
    color_kind: vec4<f32>,  // rgb x intensity, kind (0 point, 1 spot, 2 directional)
    dir_outer: vec4<f32>,   // the direction light travels, cos(outer angle)
    inner: vec4<f32>,       // cos(inner angle)
};

struct Globals {
    view_proj: array<mat4x4<f32>, 2>,   // per view (multiview: both eyes; single-view: [0])
    light_vp: mat4x4<f32>,
    eye: array<vec4<f32>, 2>,           // per view: eye position, outline width per metre of distance
    key_dir: vec4<f32>,     // the direction the key light travels, shadow on (1) or off (0)
    key_color: vec4<f32>,
    ambient: vec4<f32>,
    counts: vec4<u32>,      // number of lights, encode sRGB in the shader (1: the target is not an sRGB format)
    lights: array<GpuLight, 16>,
    fog: vec4<f32>,         // the sky (display colour, linear), fog density per metre
};

@group(0) @binding(0) var<uniform> g: Globals;
@group(1) @binding(0) var shadow_map: texture_depth_2d;
@group(1) @binding(1) var shadow_cmp: sampler_comparison;

const PI: f32 = 3.14159265;

fn shadow_at(world: vec3<f32>, n: vec3<f32>) -> f32 {
    if g.key_dir.w < 0.5 {
        return 1.0;
    }
    // A small normal offset against acne.
    let p = g.light_vp * vec4<f32>(world + n * 0.01, 1.0);
    let c = p.xyz / p.w;
    let uv = vec2<f32>(c.x * 0.5 + 0.5, 0.5 - c.y * 0.5);
    if uv.x < 0.0 || uv.x > 1.0 || uv.y < 0.0 || uv.y > 1.0 || c.z > 1.0 {
        return 1.0;
    }
    let texel = 1.0 / vec2<f32>(textureDimensions(shadow_map));
    var lit = 0.0;
    for (var y = -1; y <= 1; y++) {
        for (var x = -1; x <= 1; x++) {
            lit += textureSampleCompareLevel(shadow_map, shadow_cmp, uv + vec2<f32>(f32(x), f32(y)) * texel, c.z - 0.0015);
        }
    }
    return lit / 9.0;
}

// Lambert plus GGX specular, Schlick Fresnel, Smith-Schlick visibility.
fn brdf(n: vec3<f32>, v: vec3<f32>, l: vec3<f32>, base: vec3<f32>, rough: f32, metal: f32) -> vec3<f32> {
    let h = normalize(v + l);
    let nl = max(dot(n, l), 0.0);
    let nv = max(dot(n, v), 1e-4);
    let nh = max(dot(n, h), 0.0);
    let vh = max(dot(v, h), 0.0);
    let a = max(rough * rough, 0.002);
    let a2 = a * a;
    let dd = nh * nh * (a2 - 1.0) + 1.0;
    let d = a2 / (PI * dd * dd);
    let k = (rough + 1.0) * (rough + 1.0) / 8.0;
    let vis = 1.0 / ((nl * (1.0 - k) + k) * (nv * (1.0 - k) + k) * 4.0);
    let f0 = mix(vec3<f32>(0.04), base, metal);
    let f = f0 + (vec3<f32>(1.0) - f0) * pow(1.0 - vh, 5.0);
    let diffuse = (vec3<f32>(1.0) - f) * (1.0 - metal) * base / PI;
    return (diffuse + f * d * vis) * nl;
}

fn window(d: f32, range: f32) -> f32 {
    if range <= 0.0 {
        return 1.0;
    }
    let r = clamp(1.0 - pow(d / range, 4.0), 0.0, 1.0);
    return r * r;
}

// Narkowicz's ACES fit.
fn tone_map(x: vec3<f32>) -> vec3<f32> {
    return clamp((x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14), vec3<f32>(0.0), vec3<f32>(1.0));
}

// The lit colour, linear and before the tone map, of a surface at `world` (anchor-relative) seen from `eye`.
fn shade_at(world: vec3<f32>, normal: vec3<f32>, eye: vec3<f32>, base: vec3<f32>, emissive: vec3<f32>, roughness: f32,
            metal: f32) -> vec3<f32> {
    let n = normalize(normal);
    let v = normalize(eye - world);
    let rough = clamp(roughness, 0.04, 1.0);
    var c = g.ambient.rgb * base * (1.0 - 0.5 * metal);
    c += brdf(n, v, -normalize(g.key_dir.xyz), base, rough, metal) * g.key_color.rgb * shadow_at(world, n);
    for (var k = 0u; k < g.counts.x; k++) {
        let L = g.lights[k];
        var l: vec3<f32>;
        var att = 1.0;
        if L.color_kind.w > 1.5 {
            l = -normalize(L.dir_outer.xyz);
        } else {
            let d = L.pos_range.xyz - world;
            let dist = length(d);
            l = d / max(dist, 1e-4);
            att = window(dist, L.pos_range.w) / max(dist * dist, 1e-4);
            if L.color_kind.w > 0.5 {
                let cd = dot(-l, normalize(L.dir_outer.xyz));
                att *= smoothstep(L.dir_outer.w, L.inner.x, cd);
            }
        }
        c += brdf(n, v, l, base, rough, metal) * L.color_kind.rgb * att;
    }
    return c + emissive;
}

// Linear to sRGB, for a target whose format doesn't encode it (an sRGB format's hardware does).
fn encode(c: vec3<f32>) -> vec3<f32> {
    if g.counts.y == 0u {
        return c;
    }
    let lo = c * 12.92;
    let hi = 1.055 * pow(c, vec3<f32>(1.0 / 2.4)) - 0.055;
    return select(hi, lo, c <= vec3<f32>(0.0031308));
}


// The fog (render.md 6): exponential squared in the distance from the eye, toward the sky. `g.fog.rgb` is the sky as
// the pass clears to it (a display colour, linear: it skips the tone map), so a fully fogged surface and the sky are
// the same pixel; `g.fog.w` is the density per metre (0: no fog).
fn fog_amount(world: vec3<f32>, eye: vec3<f32>) -> f32 {
    let d = distance(world, eye) * g.fog.w;
    return 1.0 - exp(-d * d);
}

// A lit colour's final pixel: tone-mapped, fogged toward the sky by its distance from the eye, then encoded for the
// target. Every lit pipeline ends with this, so the fog matches across them.
fn finish(c: vec3<f32>, world: vec3<f32>, eye: vec3<f32>) -> vec3<f32> {
    return encode(mix(tone_map(c), g.fog.rgb, fog_amount(world, eye)));
}
