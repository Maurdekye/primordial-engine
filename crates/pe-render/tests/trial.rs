//! A player's shader tried before the game draws with it (trial.rs), on a software adapter, which takes far longer than a
//! card: the limits here are the test's own.

use pe_render::custom::CustomShader;
use pe_render::faces::Read;
use pe_render::gpu::{Card, GpuContext};
use pe_render::testing;
use pe_render::trial::{Limits, try_out};

const WIDE: Limits = Limits { step: 1e9 };

fn finished(text: &str) -> CustomShader {
    let f = pe_shader::finish(text).unwrap_or_else(|e| panic!("{e}"));
    let images = vec![Read::Colour; f.images as usize];
    CustomShader { text: f.text, words: f.words, images, light: f.light, moves: f.moves }
}

/// `text` tried on the software adapter, unless this machine has none that can time a picture.
#[track_caller]
fn tried(text: &str, words: &[u32], limits: Limits) -> Option<Result<[f32; 3], String>> {
    let _one = testing::one_device_at_a_time();
    Some(try_out(testing::timing_device()?, finished(text), words, limits))
}

/// One with everything a shader can have is drawn in all three ways, and its times are told.
#[test]
fn a_shader_is_drawn_in_every_way_a_material_can_be() {
    let text = "struct Inputs { color: vec3<f32> }
const DEFAULTS = Inputs(vec3<f32>(0.5));
var t: texture_2d<f32>;
fn surface(p: Pixel) -> Surface {
    var s = surface_default(p);
    s.color = inputs.color * textureSample(t, smooth_repeat, p.uv).rgb;
    return s;
}
fn light(p: Pixel, s: Surface, l: Lamp) -> vec3<f32> { return s.color * l.color; }
fn moved(v: Vertex) -> vec3<f32> { return v.place + vec3<f32>(0.0, 0.01, 0.0); }";
    let Some(took) = tried(text, &[0.5f32.to_bits(); 3], WIDE) else { return };
    let took = took.expect("nothing is wrong with it");
    assert!(took.iter().all(|ms| ms.is_finite() && *ms > 0.0), "{took:?}");
}

/// One that is slow passes with its times, however small the picture is that already holds up the card: only the larger ones
/// aren't drawn then. Red: with a limit on what a headset picture may take.
#[test]
fn a_slow_shader_passes() {
    let text = "fn surface(p: Pixel) -> Surface {
    var s = surface_default(p);
    var x = p.uv.x;
    loop { x = sin(x + 1.0); if x > 2.0 { break; } }
    s.color = vec3<f32>(x);
    return s;
}";
    let Some(took) = tried(text, &[], Limits { step: 1e-3 }) else { return };
    let took = took.expect("it is slow, and nothing else");
    assert!(took.iter().all(|ms| ms.is_finite() && *ms > 500.0), "nine million pixels of it: {took:?}");
}

/// What the renderer's compiler refuses comes back with its reason. (No text that `finish` writes should come to this.)
#[test]
fn a_text_that_doesn_t_compile_comes_back_with_the_reason() {
    let _one = testing::one_device_at_a_time();
    let Some(ctx) = testing::timing_device() else { return };
    let broken = CustomShader { text: "fn u_surface(".into(), words: 0, images: vec![], light: None, moves: false };
    let why = try_out(ctx, broken, &[], WIDE).expect_err("it isn't a text");
    assert!(!why.is_empty(), "{why}");
}

/// The card the game draws with is found again by its text.
#[test]
fn the_same_card_is_found_again() {
    let _one = testing::one_device_at_a_time();
    let Some(card) = testing::software_device().map(|ctx| Card::of(&ctx.adapter.get_info())) else { return };
    let again = GpuContext::on_card(card.to_string().parse().expect("its own text")).expect("the same card");
    assert_eq!(Card::of(&again.adapter.get_info()), card);
    assert!(GpuContext::on_card(Card { device: 0xffff_fff0, ..card }).is_err());
}
