// What an author's text can use: version 1. A shader in a world names the version it was written for, so this file never
// changes once a build has shipped with it; a new version is a new file.

// The point of the surface that is drawn.
struct Pixel {
    // From the object's middle, metres, along the world's axes.
    place: vec3<f32>,
    uv: vec2<f32>,
    // One long, toward the side that is seen; and where the picture's x and its upward y point on the surface.
    normal: vec3<f32>,
    right: vec3<f32>,
    up: vec3<f32>,
    // The mesh's own colour, white without one.
    color: vec4<f32>,
    // One long, toward the eye, and how far that is.
    toward_eye: vec3<f32>,
    eye_distance: f32,
    // The pixel's place in the picture.
    at: vec2<f32>,
    // Seconds; it goes back to 0 every hour.
    time: f32,
}

// What the surface is like there. Colours are linear.
struct Surface {
    color: vec3<f32>,
    alpha: f32,
    // Any length: the engine makes it one long.
    normal: vec3<f32>,
    roughness: f32,
    metalness: f32,
    // How much of the light from all around reaches it.
    occlusion: f32,
    glow: vec3<f32>,
}

// A corner of the mesh, before `moved`.
struct Vertex {
    place: vec3<f32>,
    uv: vec2<f32>,
    normal: vec3<f32>,
    color: vec4<f32>,
    time: f32,
}

// One light as it falls on the point.
struct Lamp {
    // One long, toward the light.
    toward: vec3<f32>,
    color: vec3<f32>,
}

var smooth_repeat: sampler;
var smooth_clamp: sampler;
var sharp_repeat: sampler;
var sharp_clamp: sampler;

// Plain, in the mesh's own colour.
fn surface_default(p: Pixel) -> Surface {
    return Surface(vec3<f32>(0.7) * p.color.rgb, p.color.a, p.normal, 0.6, 0.0, 1.0, vec3<f32>(0.0));
}

// The normal a normal map says: `t` as it is read from the image, green up. Its blue isn't used, so that a map may be
// kept with two numbers.
fn bent(p: Pixel, t: vec3<f32>) -> vec3<f32> {
    let d = (t.xy * 255.0 - 128.0) / 127.0;
    return p.right * d.x + p.up * d.y + p.normal * sqrt(max(1.0 - dot(d, d), 0.0));
}

// Where `uv` is in tile `k` of an image of equal tiles, counted in rows from the top left, and from the first again after
// the last: the pictures of a film, or many leaves in one file. It repeats within the tile; where it does, read the image
// with `textureSampleGrad` and the derivatives of `uv`.
fn in_tile(uv: vec2<f32>, across: u32, down: u32, k: u32) -> vec2<f32> {
    let n = max(vec2<u32>(across, down), vec2<u32>(1u));
    let at = vec2<u32>(k % n.x, k / n.x % n.y);
    return (vec2<f32>(at) + clamp(fract(uv), vec2<f32>(0.002), vec2<f32>(0.998))) / vec2<f32>(n);
}

// Where the direction `d` is in a panorama, an image twice as wide as high with -z in its middle: a sky, or what a surface
// mirrors. Its two ends meet, so read it with `textureSampleLevel`.
fn in_panorama(d: vec3<f32>) -> vec2<f32> {
    let n = normalize(d);
    return vec2<f32>(0.5 + atan2(n.x, -n.z) / 6.2831853, acos(clamp(n.y, -1.0, 1.0)) / 3.1415927);
}

// A number from 0 to 1 that looks like chance and is the same for the same place.
fn chance(at: vec3<f32>) -> f32 {
    var h = vec3<u32>(vec3<i32>(floor(at)));
    h = h * 1664525u + 1013904223u;
    h.x += h.y * h.z;
    h.y += h.z * h.x;
    h.z += h.x * h.y;
    h ^= h >> vec3<u32>(16u);
    h.x += h.y * h.z;
    return f32(h.x >> 8u) / 16777215.0;
}

// Smooth noise from 0 to 1, with a detail about 1 wide.
fn noise(at: vec3<f32>) -> f32 {
    let i = floor(at);
    let f = at - i;
    let u = f * f * (3.0 - 2.0 * f);
    let a = mix(chance(i), chance(i + vec3<f32>(1.0, 0.0, 0.0)), u.x);
    let b = mix(chance(i + vec3<f32>(0.0, 1.0, 0.0)), chance(i + vec3<f32>(1.0, 1.0, 0.0)), u.x);
    let c = mix(chance(i + vec3<f32>(0.0, 0.0, 1.0)), chance(i + vec3<f32>(1.0, 0.0, 1.0)), u.x);
    let d = mix(chance(i + vec3<f32>(0.0, 1.0, 1.0)), chance(i + vec3<f32>(1.0, 1.0, 1.0)), u.x);
    return mix(mix(a, b, u.y), mix(c, d, u.y), u.z);
}

// Four layers of it, each twice as fine and half as strong: clouds, stone, worn paint.
fn layered_noise(at: vec3<f32>) -> f32 {
    return (noise(at) * 8.0 + noise(at * 2.03) * 4.0 + noise(at * 4.01) * 2.0 + noise(at * 8.05)) / 15.0;
}

// The engine's side. What is left for this pixel, in the prices of budget.rs.
var<private> pe_left: u32;
