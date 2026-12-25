// Surfaces with a shader a player wrote (custom.rs). Compiled after lit.wgsl, scene.wgsl and the player's text, whose
// names all start with `u_` (pe-shader), and before the shared part of mapped.wgsl. custom.rs adds the constants BUDGET,
// LAYER_BUDGET, CORNER_BUDGET, OWN_LIGHT, LIGHT_PRICE and MOVES_MOST, and an empty `u_moved` or `u_light` where the player has
// none.

// materials.rs's `Surface`, as a player's shader has it: its inputs start at the word `first`.
struct Surface {
    first: u32,
    spare: array<u32, 5>,
    cutoff: f32,
    flags: u32,
};

const UNLIT: u32 = 2u;
// Something shows behind it.
const LAYERED: u32 = 4u;

@group(2) @binding(0) var<storage, read> surfaces: array<Surface>;

// scene.rs's `Extra`.
struct MIn {
    @location(3) uv: vec2<f32>,
    @location(4) tangent: vec4<f32>,
    @location(5) color: vec4<f32>,
};

struct MOut {
    // The same to the last bit for `fs_depth` and `fs_mapped`.
    @builtin(position) @invariant clip: vec4<f32>,
    @location(0) world: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) eye: vec3<f32>,
    @location(3) uv: vec2<f32>,
    @location(4) tangent: vec4<f32>,
    @location(5) color: vec4<f32>,
    @location(6) place: vec3<f32>,      // from the object's middle
    @location(7) @interpolate(flat) row: u32,
    /*FADE_IO*/
};

fn picture_time() -> f32 {
    return bitcast<f32>(g.counts.z);
}

// Whatever a player's text returns: a number whose bits say that it isn't finite is 0.
fn clean(v: vec3<f32>, least: f32, most: f32) -> vec3<f32> {
    let bits = bitcast<vec3<u32>>(v) & vec3<u32>(0x7f800000u);
    return select(clamp(v, vec3<f32>(least), vec3<f32>(most)), vec3<f32>(0.0), bits == vec3<u32>(0x7f800000u));
}

fn corner_of(v: VIn, m: MIn, eye: vec3<f32>) -> MOut {
    let i = instances[v.drawn.x];
    let model = mat3x3<f32>(i.m0.xyz, i.m1.xyz, i.m2.xyz);
    let still = place_of(v, i);
    var o: MOut;
    o.row = u32(i.params.y);
    o.eye = eye;
    o.normal = normal_of(v, i);
    o.uv = m.uv;
    o.tangent = vec4<f32>(model * m.tangent.xyz, m.tangent.w * sign(determinant(model)));
    o.color = m.color;
    o.place = model * v.pos;
    o.world = still;
    if MOVES_MOST > 0.0 {
        u_pe_left = CORNER_BUDGET;
        u_pe_load(surfaces[o.row].first);
        let way = clean(u_moved(u_Vertex(o.place, o.uv, o.normal, o.color, picture_time())) - o.place, -1e3, 1e3);
        let off = way * min(1.0, MOVES_MOST / max(length(way), 1e-6));
        o.place += off;
        o.world += off;
    }
    /*FADE_SET*/
    return o;
}

@vertex
fn vs_mapped(v: VIn, m: MIn/*VIEW*/) -> MOut {
    let vi = VIEW_INDEX;
    var o = corner_of(v, m, g.eye[vi].xyz);
    o.clip = g.view_proj[vi] * vec4<f32>(o.world, 1.0);
    return o;
}

// The pixel as the player's functions see it: `u_light` as `u_surface` did.
var<private> seen: u_Pixel;

fn point_of(i: MOut, front: bool) -> Point {
    u_pe_left = select(BUDGET, LAYER_BUDGET, (surfaces[i.row].flags & LAYERED) != 0u);
    u_pe_load(surfaces[i.row].first);
    let n0 = normalize(i.normal);
    let n = select(-n0, n0, front);
    let axes = axes_of(i.world, n0, i.uv, i.tangent, vec2<f32>(1.0));
    let way = i.eye - i.world;
    let far = length(way);
    seen = u_Pixel(i.place, i.uv, n, axes.right, axes.up, i.color, way / max(far, 1e-6), far, i.clip.xy,
        picture_time());
    let s = u_surface(seen);
    var p: Point;
    let numbers = clean(vec3<f32>(s.alpha, s.roughness, s.metalness), 0.0, 1.0);
    p.base = vec4<f32>(clean(s.color, 0.0, 100.0), numbers.x);
    p.glow = clean(s.glow, 0.0, 100.0);
    let bent = clean(s.normal, -1e3, 1e3);
    p.normal = select(n, bent * inverseSqrt(max(dot(bent, bent), 1e-12)), dot(bent, bent) > 1e-6);
    p.rough = max(numbers.y, 0.04);
    p.metal = numbers.z;
    p.open = clean(vec3<f32>(s.occlusion), 0.0, 1.0).x;
    return p;
}

// Its alpha isn't an image's, so far away it is no average.
fn detail_of(i: MOut) -> f32 {
    return 0.0;
}

// The player's own answer to a light while there is something left to work it out with, the usual one after that.
fn answer_of(i: MOut, p: Point, v: vec3<f32>, l: LightSample) -> Answer {
    if !OWN_LIGHT || u_pe_left < LIGHT_PRICE {
        return usual_answer(p, v, l);
    }
    u_pe_left -= LIGHT_PRICE;
    let s = u_Surface(p.base.rgb, p.base.a, p.normal, p.rough, p.metal, p.open, p.glow);
    return Answer(clean(u_light(seen, s, u_Lamp(l.dir, l.color * l.strength)), 0.0, 100.0), vec3<f32>(0.0));
}

fn lit_of(i: MOut, p: Point) -> vec3<f32> {
    if !OWN_LIGHT {
        return shade_with(i.world, p.normal, i.eye, p.base.rgb, p.glow, p.rough, p.metal, p.open);
    }
    let v = normalize(i.eye - i.world);
    let key = answer_of(i, p, v, key_sample(i.world, p.normal));
    var c = g.ambient.rgb * p.base.rgb * (1.0 - 0.5 * p.metal) * p.open + p.glow + key.matt + key.shine;
    var found = lights_at(i.world);
    for (var n = next_light(&found); n >= 0; n = next_light(&found)) {
        // Most that may reach the pixel's cell don't reach the pixel: no answer to those, or the cells would show.
        let l = light_sample(n, i.world);
        if l.strength > 0.0 {
            let lamp = answer_of(i, p, v, l);
            c += lamp.matt + lamp.shine;
        }
    }
    return c;
}

// Only the depth of a solid surface is written, before any is worked out.
@fragment
fn fs_depth(i: MOut) -> @location(0) vec4<f32> {
    /*FADE_HOLES*/
    return vec4<f32>(0.0);
}

// The shadow of a surface that moves or has holes.
@vertex
fn vs_cutout_shadow(v: VIn, m: MIn) -> MOut {
    var o = corner_of(v, m, g.eye[0].xyz);
    o.clip = g.light_vp * vec4<f32>(o.world, 1.0);
    return o;
}

@fragment
fn fs_cutout_shadow(i: MOut) {
    if point_of(i, true).base.a < surfaces[i.row].cutoff {
        discard;
    }
    /*FADE_SHADOW*/
}

// That of one that moves, without holes, while it fades.
@fragment
fn fs_fading_solid_shadow(i: MOut) {
    /*FADE_SHADOW*/
}
