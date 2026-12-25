// Surfaces with a material beyond plain colours (materials.rs): maps, cut-out and see-through parts, both sides, no
// light. Compiled after lit.wgsl and scene.wgsl. A plain surface never comes here.
//
// What follows the line "SHARED" goes after custom.wgsl too: it needs only what both define before it, which is `MOut`,
// `surfaces`, `point_of`, `detail_of`, `lit_of` and `answer_of`.

// materials.rs's `Surface`: what a material's drawing reads besides the values each instance has.
struct Surface {
    tile: vec2<f32>,
    offset: vec2<f32>,
    normal_strength: f32,
    occlusion_strength: f32,
    cutoff: f32,
    flags: u32,
};

const GREEN_DOWN: u32 = 1u;
const UNLIT: u32 = 2u;

@group(2) @binding(0) var<storage, read> surfaces: array<Surface>;
// Where a material has no map, one white pixel, or for the normals a flat one.
@group(2) @binding(1) var color_map: texture_2d<f32>;
@group(2) @binding(2) var normal_map: texture_2d<f32>;
@group(2) @binding(3) var roughness_map: texture_2d<f32>;
@group(2) @binding(4) var metalness_map: texture_2d<f32>;
@group(2) @binding(5) var occlusion_map: texture_2d<f32>;
@group(2) @binding(6) var emissive_map: texture_2d<f32>;
@group(2) @binding(7) var map_smp: sampler;

// scene.rs's `Extra`.
struct MIn {
    @location(3) uv: vec2<f32>,
    @location(4) tangent: vec4<f32>,    // where u grows, and the third axis's sign; zeros without one
    @location(5) color: vec4<f32>,
};

struct MOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) world: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) eye: vec3<f32>,
    @location(3) uv: vec2<f32>,
    @location(4) tangent: vec4<f32>,
    @location(5) color: vec4<f32>,
    @location(6) emissive_rough: vec4<f32>,
    @location(7) metal: f32,
    @location(8) @interpolate(flat) row: u32,
    /*FADE_IO*/
};

@vertex
fn vs_mapped(v: VIn, m: MIn/*VIEW*/) -> MOut {
    let vi = VIEW_INDEX;
    let i = instances[v.drawn.x];
    let w = place_of(v, i);
    let model = mat3x3<f32>(i.m0.xyz, i.m1.xyz, i.m2.xyz);
    let row = u32(i.params.y);
    let s = surfaces[row];
    var o: MOut;
    o.clip = g.view_proj[vi] * vec4<f32>(w, 1.0);
    o.eye = g.eye[vi].xyz;
    o.world = w;
    o.normal = normal_of(v, i);
    o.uv = m.uv * s.tile + s.offset;
    // A mirrored object's third axis points the other way.
    o.tangent = vec4<f32>(model * m.tangent.xyz, m.tangent.w * sign(determinant(model)));
    o.color = i.color * m.color;
    o.emissive_rough = i.emissive_rough;
    o.metal = i.params.x;
    o.row = row;
    /*FADE_SET*/
    return o;
}

// The normal map's direction in the world. Its axes are the mesh's tangents, or without them those the picture has on
// the surface at this pixel.
fn mapped_normal(i: MOut, s: Surface, t: vec3<f32>) -> vec3<f32> {
    let n = normalize(i.normal);
    let green = select(1.0, -1.0, (s.flags & GREEN_DOWN) != 0u);
    let d = vec3<f32>(t.xy * s.normal_strength * vec2<f32>(1.0, green), t.z);
    let axes = axes_of(i.world, n, i.uv, i.tangent, s.tile);
    return normalize(axes.right * d.x + axes.up * d.y + n * d.z);
}

fn point_of(i: MOut, front: bool) -> Point {
    let s = surfaces[i.row];
    let c = textureSample(color_map, map_smp, i.uv);
    let m = textureSample(normal_map, map_smp, i.uv);
    let r = textureSample(roughness_map, map_smp, i.uv).g;
    let e = textureSample(metalness_map, map_smp, i.uv).b;
    let o = textureSample(occlusion_map, map_smp, i.uv).r;
    let l = textureSample(emissive_map, map_smp, i.uv).rgb;
    var p: Point;
    p.base = i.color * c;
    p.glow = i.emissive_rough.rgb * l;
    // 128 is 0 (faces.rs, `Read::Normal`).
    let n = mapped_normal(i, s, (m.xyz * 255.0 - 128.0) / 127.0);
    p.normal = select(-n, n, front);
    // Where the map's directions differ within a pixel, the surface is rougher (Toksvig; the spread of a
    // von Mises-Fisher lobe with this mean length).
    let short = (1.0 - m.a) * (1.0 - m.a);
    let mean = 1.0 - short;
    let spread = short * (1.0 + mean) / max(mean * (3.0 - mean * mean), 1e-3) * s.normal_strength * s.normal_strength;
    let rough = clamp(i.emissive_rough.w * r, 0.04, 1.0);
    p.rough = min(sqrt(sqrt(rough * rough * rough * rough + spread)), 1.0);
    p.metal = clamp(i.metal * e, 0.0, 1.0);
    p.open = mix(1.0, o, s.occlusion_strength);
    return p;
}

// How many levels smaller the colour map is drawn.
fn detail_of(i: MOut) -> f32 {
    let size = vec2<f32>(textureDimensions(color_map));
    let a = dpdx(i.uv) * size;
    let b = dpdy(i.uv) * size;
    return max(0.5 * log2(max(max(dot(a, a), dot(b, b)), 1e-12)), 0.0);
}

fn lit_of(i: MOut, p: Point) -> vec3<f32> {
    return shade_with(i.world, p.normal, i.eye, p.base.rgb, p.glow, p.rough, p.metal, p.open);
}

fn answer_of(i: MOut, p: Point, v: vec3<f32>, l: LightSample) -> Answer {
    return usual_answer(p, v, l);
}

struct COut {
    @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) alpha: f32,
    @location(2) @interpolate(flat) row: u32,
    /*FADE_IO*/
};

// A cut-out surface's shadow has its holes.
@vertex
fn vs_cutout_shadow(v: VIn, m: MIn) -> COut {
    let i = instances[v.drawn.x];
    let row = u32(i.params.y);
    let s = surfaces[row];
    var o: COut;
    o.clip = g.light_vp * vec4<f32>(place_of(v, i), 1.0);
    o.uv = m.uv * s.tile + s.offset;
    o.alpha = i.color.a * m.color.a;
    o.row = row;
    /*FADE_SET*/
    return o;
}

@fragment
fn fs_cutout_shadow(i: COut) {
    if i.alpha * textureSample(color_map, map_smp, i.uv).a < surfaces[i.row].cutoff {
        discard;
    }
    /*FADE_SHADOW*/
}

// SHARED

// What the light falls on at a pixel.
struct Point {
    base: vec4<f32>,
    glow: vec3<f32>,
    normal: vec3<f32>,
    rough: f32,
    metal: f32,
    open: f32,      // how much of the ambient light reaches it
};

// What a surface gives back of one light: from within, and as a mirror does.
struct Answer {
    matt: vec3<f32>,
    shine: vec3<f32>,
};

fn usual_answer(p: Point, v: vec3<f32>, l: LightSample) -> Answer {
    let r = response(p.normal, v, l.dir, p.base.rgb, p.rough, p.metal);
    let light = r.facing * l.color * l.strength;
    return Answer(r.matt * light, r.shine * light);
}

// Where a picture's x and its upward y point on the surface.
struct Axes {
    right: vec3<f32>,
    up: vec3<f32>,
};

// `n`: the surface's unit normal. `tangent`: the mesh's, zeros without one: then they are worked out from how the
// picture lies at this pixel.
fn axes_of(world: vec3<f32>, n: vec3<f32>, uv: vec2<f32>, tangent: vec4<f32>, tile: vec2<f32>) -> Axes {
    // The directions in which the picture's x grows and its y falls, times how fast.
    let p1 = dpdx(world);
    let p2 = dpdy(world);
    let u1 = dpdx(uv);
    let u2 = dpdy(uv);
    let q1 = cross(p2, n);
    let q2 = cross(n, p1);
    let turn = sign(dot(p1, q1));
    let across = (q1 * u1.x + q2 * u2.x) * turn;
    let down = (q1 * u1.y + q2 * u2.y) * turn;
    let k = inverseSqrt(max(max(dot(across, across), dot(down, down)), 1e-30));
    // As the mesh has them, and turned with a picture that is tiled backwards.
    let given = tangent.xyz * inverseSqrt(max(dot(tangent.xyz, tangent.xyz), 1e-30));
    let up = cross(n, given) * sign(tangent.w);
    let has = abs(tangent.w) > 0.5;
    return Axes(select(across * k, given * sign(tile.x), has), select(-down * k, up * sign(tile.y), has));
}

// The pixel of a surface that hides what is behind it.
fn covered(i: MOut, p: Point) -> vec4<f32> {
    if (surfaces[i.row].flags & UNLIT) != 0u {
        return vec4<f32>(encode(mix(p.base.rgb, g.fog.rgb, fog_amount(i.world, i.eye))), 1.0);
    }
    return vec4<f32>(finish(lit_of(i, p), i.world, i.eye), 1.0);
}

@fragment
fn fs_mapped(i: MOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    let p = point_of(i, front);
    // Only now: once a pixel is left out, what its neighbours read by the difference to it isn't defined.
    /*FADE_HOLES*/
    return covered(i, p);
}

// How much of the pixel is on the kept side of the edge. A smaller level's alpha is an average, so leaves would thin
// out far away: there it counts for more.
fn kept_part(alpha: f32, i: MOut) -> f32 {
    let more = alpha * (1.0 + 0.25 * detail_of(i));
    return clamp((more - surfaces[i.row].cutoff) / max(fwidth(more), 1e-4) + 0.5, 0.0, 1.0);
}

// Its alpha becomes the samples it covers; the target's own alpha isn't written.
@fragment
fn fs_cutout(i: MOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    let p = point_of(i, front);
    let part = kept_part(p.base.a, i);
    /*FADE_HOLES*/
    if part <= 0.0 {
        discard;
    }
    return vec4<f32>(covered(i, p).rgb, part);
}

// With one sample a pixel there is no part of one.
@fragment
fn fs_cutout_one(i: MOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    let p = point_of(i, front);
    if kept_part(p.base.a, i) < 0.5 {
        discard;
    }
    /*FADE_HOLES*/
    return covered(i, p);
}

// What is behind it shows through, less by its alpha, and its shine is that of a surface without holes: clear glass
// shines. Multiplied by its alpha already.
@fragment
fn fs_blended(i: MOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    return see_through(i, point_of(i, front))/*FADE_THIN*/;
}

fn see_through(i: MOut, p: Point) -> vec4<f32> {
    let alpha = clamp(p.base.a, 0.0, 1.0);
    var c = p.base.rgb * alpha;
    if (surfaces[i.row].flags & UNLIT) == 0u {
        // As `shade_with`, the shine apart.
        let v = normalize(i.eye - i.world);
        let key = answer_of(i, p, v, key_sample(i.world, p.normal));
        var matt = g.ambient.rgb * p.base.rgb * (1.0 - 0.5 * p.metal) * p.open + p.glow;
        matt += key.matt;
        var shine = key.shine;
        var found = lights_at(i.world);
        for (var n = next_light(&found); n >= 0; n = next_light(&found)) {
            let l = light_sample(n, i.world);
            if l.strength > 0.0 {
                let lamp = answer_of(i, p, v, l);
                matt += lamp.matt;
                shine += lamp.shine;
            }
        }
        let body = tone_map(matt);
        let there = tone_map(matt * alpha);
        c = body * alpha + (tone_map(matt * alpha + shine) - there) * mix(1.0, alpha, p.metal);
    }
    c = mix(c, g.fog.rgb * alpha, fog_amount(i.world, i.eye));
    if g.counts.y == 0u || alpha <= 0.0 {
        return vec4<f32>(encode(c), alpha);
    }
    // The target blends encoded colours: the part under the alpha is encoded as it would be alone.
    let body = min(c, vec3<f32>(alpha));
    return vec4<f32>(encode(body / alpha) * alpha + (c - body), alpha);
}
