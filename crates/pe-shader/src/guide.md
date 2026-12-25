A player's shader is WGSL with one function that has to be there: `fn surface(p: Pixel) -> Surface`, what the surface is like at a pixel. The engine adds lights, shadows, fog and both eyes.

```wgsl
//! Water that moves. A comment that starts like this is about the shader.
struct Inputs {
    /// [color] Of the deep parts.
    deep: vec3<f32>,
    /// [0, 5] Ripples a second.
    speed: f32,
    foam: bool,
}
const DEFAULTS = Inputs(vec3<f32>(0.0, 0.1, 0.2), 0.4, true);

/// [normal] The ripples.
var ripples: texture_2d<f32>;

fn surface(p: Pixel) -> Surface {
    var s = surface_default(p);
    let at = p.uv + vec2<f32>(p.time * inputs.speed, 0.0);
    s.color = inputs.deep;
    s.normal = bent(p, textureSample(ripples, smooth_repeat, at).xyz);
    if inputs.foam && noise(p.place * 8.0) > 0.7 {
        s.color = vec3<f32>(1.0);
    }
    return s;
}
```

- **Inputs:** each member of `Inputs` becomes a field of the shader's component, `Water.speed`, and each image one too. `DEFAULTS` gives their values where an object has none. f32, i32, u32, bool, their vectors and matrices, arrays of up to 64 numbers, and structs of those, whose members become `wave.height`.
- **Marks** in brackets at the start of an input's `///` comment: `[color]` for 3 or 4 linear f32, `[0, 5]` for a range that whoever edits it is shown, and for an image `[color]` (the default), `[normal]` or `[data]`.
- **Images** are `var name: texture_2d<f32>;`, up to 48, read with `smooth_repeat`, `smooth_clamp`, `sharp_repeat` or `sharp_clamp`. One that isn't set is white, as a normal map flat. Other kinds of texture are parts of a flat image: `in_tile` for a film or many pictures in one, `in_panorama` for what is all around. In a loop, `moved` or `light` use `textureSampleLevel` or `textureSampleGrad`.
- **`fn moved(v: Vertex) -> vec3<f32>`,** if you like: where a corner of the mesh is drawn, at most 10 cm from its place.
- **`fn light(p: Pixel, s: Surface, l: Lamp) -> vec3<f32>`,** if you like: the light of one lamp that comes back from the surface, instead of the engine's own answer. It is called for each lamp and added up.
- **How it is seen through:** by the `Material`'s `blend`, not by the shader. `s.alpha` counts where that is cut-out or blended.
- **A new version changes every object that uses the shader,** copies too. To change one alone, note its inputs' values, then in one change: commit the text as a new shader (`"id": "$mine"`, with a `name` not used yet), `remove` the old shader's component from the object if it has it, and set its `Material.shader` to `$mine`. In the next change `add` the new component with your values; what you leave out has its default. If its `Renderer.material` names another object, that `Material` is shared: first give this one a `Material` of its own, with the same `blend` and `both_sides`, and a copy of the `Standard` beside the shared one, and set `Renderer.material` to null.
- **Not there:** entry points, buffers, `@group`, `@binding`, `discard`, names that start with `pe_`.
- **Cost:** run through once, at most 20,000 (1 for adding, 300 for reading an image). All loops of a pixel together may spend 100,000, in what is seen through 10,000; then they end early.
- **Only drawing:** nothing a shader does changes the world. Each machine tries it first and may not draw it; the plain values of a `Standard` beside it show there. A `view_capture` draws it where the game does, but often not the first time, and on a machine without a window never. `shader_not_drawn` in a query says why it isn't drawn.

What a text can use besides WGSL itself:
