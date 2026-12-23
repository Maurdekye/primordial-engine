// The blurred world behind the menu (backdrop.rs): the world's picture made smaller twice, then blurred across and
// down. Each pass draws one triangle over the drawn part of its target and reads one layer of its source.

struct Step {
    texel: vec2<f32>,       // one texel of the source, in texture coordinates
    ratio: f32,             // how many texels of the source one pixel of the target covers, along each side
    _pad: f32,
    along: vec2<f32>,       // the blur's direction, one texel of the source
    last: vec2<f32>,        // the centre of the last drawn texel: past it, the source holds what isn't in the picture
};

@group(0) @binding(0) var<uniform> s: Step;
@group(0) @binding(1) var source: texture_2d<f32>;
@group(0) @binding(2) var smooth_: sampler;

@vertex
fn vs_full(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let uv = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4<f32>(uv * 2.0 - 1.0, 0.0, 1.0);
}

fn read(uv: vec2<f32>) -> vec3<f32> {
    return textureSampleLevel(source, smooth_, clamp(uv, 0.5 * s.texel, s.last), 0.0).rgb;
}

// Four smooth reads, each the mean of four texels: a quarter of the size reads every texel once, a half twice over.
@fragment
fn fs_smaller(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    let at = p.xy * s.ratio * s.texel;
    let d = s.texel;
    let c = read(at - d) + read(at + d) + read(at + vec2<f32>(d.x, -d.y)) + read(at + vec2<f32>(-d.x, d.y));
    return vec4<f32>(0.25 * c, 1.0);
}

// A Gaussian of two texels, cut at six: each read between two texels takes both by their weights.
@fragment
fn fs_blur(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    let at = p.xy * s.texel;
    var c = 0.19968 * read(at);
    c += 0.29733 * (read(at - 1.40733 * s.along) + read(at + 1.40733 * s.along));
    c += 0.09185 * (read(at - 3.29422 * s.along) + read(at + 3.29422 * s.along));
    c += 0.01098 * (read(at - 5.20187 * s.along) + read(at + 5.20187 * s.along));
    return vec4<f32>(c, 1.0);
}
