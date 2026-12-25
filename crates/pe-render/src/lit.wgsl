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
    counts: vec4<u32>,      // number of lights besides the key, encode sRGB in the shader (1: the target is not an sRGB format), the world's time and the fades' clock (f32)
    lights: array<GpuLight, 16>,        // the view's lights, when it has no grid
    // The light grid (light_grid.rs), for a view shaded through one.
    grid: array<vec4<f32>, 3>,          // rows over (position, 1): column x depth, row x depth, depth
    grid_slices: vec4<f32>,             // slice = log2(depth) x (x) + (y)
    grid_at: vec4<u32>,                 // first in many_lights, first word in light_masks, words per mask (0: no grid)
    fog: vec4<f32>,         // the sky (display colour, linear), fog density per metre
};

@group(0) @binding(0) var<uniform> g: Globals;
@group(1) @binding(0) var shadow_map: texture_depth_2d;
@group(1) @binding(1) var shadow_cmp: sampler_comparison;
// The lights of each view with a grid, view after view, best first.
@group(1) @binding(2) var<storage, read> many_lights: array<GpuLight>;
// Per view: a mask of MASK_WORDS words for each grid column, row after row, then one for each depth slice.
@group(1) @binding(3) var<storage, read> light_masks: array<u32>;

const PI: f32 = 3.14159265;
// As in lights.rs and light_grid.rs.
const GRID_COLUMNS: u32 = 16u;
const GRID_SLICES: u32 = 32u;
const MASK_WORDS: u32 = 8u;

// What is nearer than this to a surface, metres toward the key light, throws no shadow on it. 0 for all but the own
// fox's pressed-down part (skin.wgsl).
var<private> shadow_skip: f32 = 0.0;

fn shadow_at(world: vec3<f32>, n: vec3<f32>) -> f32 {
    if g.key_dir.w < 0.5 {
        return 1.0;
    }
    // A small normal offset against acne.
    let p = g.light_vp * vec4<f32>(world + n * 0.01 - g.key_dir.xyz * shadow_skip, 1.0);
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

// What a surface sends to the eye of the light from one direction: of its own colour, and mirrored; each to be
// multiplied by how much it faces the light.
struct Response {
    matt: vec3<f32>,
    shine: vec3<f32>,
    facing: f32,
};

// Lambert plus GGX specular, Schlick Fresnel, Smith-Schlick visibility.
fn response(n: vec3<f32>, v: vec3<f32>, l: vec3<f32>, base: vec3<f32>, rough: f32, metal: f32) -> Response {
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
    return Response(diffuse, f * d * vis, nl);
}

fn brdf(n: vec3<f32>, v: vec3<f32>, l: vec3<f32>, base: vec3<f32>, rough: f32, metal: f32) -> vec3<f32> {
    let r = response(n, v, l, base, rough, metal);
    return (r.matt + r.shine) * r.facing;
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

// A light as it falls on a point.
struct LightSample {
    dir: vec3<f32>,         // unit, from the point toward the light
    color: vec3<f32>,       // rgb x intensity
    strength: f32,          // its falloff there: 0 past its range or outside its cone
};

fn sample_of(L: GpuLight, world: vec3<f32>) -> LightSample {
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
    return LightSample(l, L.color_kind.rgb, att);
}

// What one light adds at `world`: its strength there times the surface's response.
fn light_at(L: GpuLight, world: vec3<f32>, n: vec3<f32>, v: vec3<f32>, base: vec3<f32>, rough: f32,
            metal: f32) -> vec3<f32> {
    let s = sample_of(L, world);
    return brdf(n, v, s.dir, base, rough, metal) * s.color * s.strength;
}

// The first words of the masks of `world`'s grid column (x) and depth slice (y): the lights that may reach it are the
// bits set in both. A position outside the grid takes the nearest part of it, as the lights' bits do.
fn masks_at(world: vec3<f32>) -> vec2<u32> {
    let p = vec4<f32>(world, 1.0);
    let depth = max(dot(g.grid[2], p), 1e-30);
    let across = vec2<f32>(dot(g.grid[0], p), dot(g.grid[1], p)) / depth;
    let c = vec2<u32>(clamp(across, vec2<f32>(0.0), vec2<f32>(f32(GRID_COLUMNS) - 0.5)));
    let s = u32(clamp(log2(depth) * g.grid_slices.x + g.grid_slices.y, 0.0, f32(GRID_SLICES) - 0.5));
    return g.grid_at.y + MASK_WORDS * vec2<u32>(c.y * GRID_COLUMNS + c.x, GRID_COLUMNS * GRID_COLUMNS + s);
}

// The lights that may reach a point, for a shader with its own response to light (a toon ramp, a leaf). `shade_at` is
// for one without. Best light first; the key light isn't among them (`key_sample`):
//
//     var found = lights_at(world);
//     for (var i = next_light(&found); i >= 0; i = next_light(&found)) {
//         let s = light_sample(i, world);     // s.dir, s.color * s.strength
//     }
//
// Shaders read lights only through these and `shade_at`, never `g.lights`, `many_lights` or `light_masks`, whose layout
// may change.
struct LightSet {
    masks: vec2<u32>,
    word: u32,
    bits: u32,
};

fn lights_at(world: vec3<f32>) -> LightSet {
    if g.grid_at.z == 0u {
        return LightSet(vec2<u32>(0u), 0u, (1u << g.counts.x) - 1u);
    }
    let masks = masks_at(world);
    return LightSet(masks, 0u, light_masks[masks.x] & light_masks[masks.y]);
}

// The set's next light, or -1 when there are no more.
fn next_light(found: ptr<function, LightSet>) -> i32 {
    while (*found).bits == 0u {
        (*found).word += 1u;
        // Without a grid no word is in use, so a view with few lights ends here too.
        if (*found).word >= g.grid_at.z {
            return -1;
        }
        (*found).bits = light_masks[(*found).masks.x + (*found).word] & light_masks[(*found).masks.y + (*found).word];
    }
    let bit = firstTrailingBit((*found).bits);
    (*found).bits &= (*found).bits - 1u;
    return i32(32u * (*found).word + bit);
}

// Light `i` of `next_light` as it falls on `world`.
fn light_sample(i: i32, world: vec3<f32>) -> LightSample {
    if g.grid_at.z == 0u {
        return sample_of(g.lights[i], world);
    }
    return sample_of(many_lights[g.grid_at.x + u32(i)], world);
}

// The key light as it falls on `world`, its strength the share the shadow map leaves. `n`: the surface's unit normal.
fn key_sample(world: vec3<f32>, n: vec3<f32>) -> LightSample {
    return LightSample(-normalize(g.key_dir.xyz), g.key_color.rgb, shadow_at(world, n));
}

// The lit colour, linear and before the tone map, of a surface at `world` (anchor-relative) seen from `eye`.
fn shade_at(world: vec3<f32>, normal: vec3<f32>, eye: vec3<f32>, base: vec3<f32>, emissive: vec3<f32>, roughness: f32,
            metal: f32) -> vec3<f32> {
    return shade_with(world, normal, eye, base, emissive, roughness, metal, 1.0);
}

// `shade_at`, `open` of the ambient light reaching the surface: an occlusion map's.
fn shade_with(world: vec3<f32>, normal: vec3<f32>, eye: vec3<f32>, base: vec3<f32>, emissive: vec3<f32>,
              roughness: f32, metal: f32, open: f32) -> vec3<f32> {
    let n = normalize(normal);
    let v = normalize(eye - world);
    let rough = clamp(roughness, 0.04, 1.0);
    var c = g.ambient.rgb * base * (1.0 - 0.5 * metal) * open;
    c += brdf(n, v, -normalize(g.key_dir.xyz), base, rough, metal) * g.key_color.rgb * shadow_at(world, n);
    if g.grid_at.z == 0u {
        for (var k = 0u; k < g.counts.x; k++) {
            c += light_at(g.lights[k], world, n, v, base, rough, metal);
        }
    } else {
        // Lowest bit first, so the lights add up in the same order as above.
        let masks = masks_at(world);
        for (var w = 0u; w < g.grid_at.z; w++) {
            var bits = light_masks[masks.x + w] & light_masks[masks.y + w];
            while bits != 0u {
                let k = g.grid_at.x + 32u * w + firstTrailingBit(bits);
                bits &= bits - 1u;
                let s = sample_of(many_lights[k], world);
                // Most lights that may reach a pixel's cell don't reach the pixel.
                if s.strength > 0.0 {
                    c += brdf(n, v, s.dir, base, rough, metal) * s.color * s.strength;
                }
            }
        }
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
