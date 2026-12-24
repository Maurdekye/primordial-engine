//! A player's shader tried before the game draws with it (trial.rs), on a software adapter, which takes far longer than a
//! card: the limits here are the test's own.

use pe_render::custom::CustomShader;
use pe_render::faces::Read;
use pe_render::gpu::{AdapterChoice, Card, GpuContext};
use pe_render::testing::{self, Need};
use pe_render::trial::{Limits, try_out};
use pe_render::wgpu;

const WIDE: Limits = Limits { picture: 1e9, step: 1e9, wait: 1e9 };

fn finished(text: &str) -> CustomShader {
    let f = pe_shader::finish(text).unwrap_or_else(|e| panic!("{e}"));
    let images = vec![Read::Colour; f.images as usize];
    CustomShader { text: f.text, words: f.words, images, light: f.light, moves: f.moves }
}

/// `text` tried on the software adapter, unless this machine has none that can time a picture.
#[track_caller]
fn tried(text: &str, words: &[u32], limits: Limits) -> Option<Result<[f32; 3], String>> {
    let _one = testing::one_device_at_a_time();
    if !testing::has_software_adapter() {
        return None;
    }
    let ctx = GpuContext::headless(AdapterChoice::SoftwareOnly).expect("it was there");
    if !ctx.device.features().contains(wgpu::Features::TIMESTAMP_QUERY) {
        testing::skip(Need::Timestamps, "the software adapter has no timestamps");
        return None;
    }
    Some(try_out(ctx, finished(text), words, limits))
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

/// One that takes too long is told how long. When the small pictures say that a large one would hold up the card, the
/// large one isn't drawn at all.
#[test]
fn a_slow_shader_is_turned_down_before_it_holds_up_the_card() {
    let text = "fn surface(p: Pixel) -> Surface {
    var s = surface_default(p);
    var x = p.uv.x;
    loop { x = sin(x + 1.0); if x > 2.0 { break; } }
    s.color = vec3<f32>(x);
    return s;
}";
    let Some(all) = tried(text, &[], Limits { picture: 1.0, ..WIDE }) else { return };
    let why = all.expect_err("a millisecond for nine million pixels");
    assert!(why.contains("headset picture"), "{why}");
    let why = tried(text, &[], Limits { step: 1e-3, ..WIDE }).expect("the adapter is there").unwrap_err();
    assert!(why.contains("for 16 x 16 pixels, so 64 x 64 weren't tried"), "{why}");
    // One that keeps the card busy already at the smallest size isn't drawn over and over.
    let why = tried(text, &[], Limits { wait: 0.0, ..WIDE }).expect("the adapter is there").unwrap_err();
    assert!(why.contains("keeps the graphics card busy"), "{why}");
}

/// What the renderer's compiler refuses comes back with its reason. (No text that `finish` writes should come to this.)
#[test]
fn a_text_that_doesn_t_compile_comes_back_with_the_reason() {
    let _one = testing::one_device_at_a_time();
    if !testing::has_software_adapter() {
        return;
    }
    let ctx = GpuContext::headless(AdapterChoice::SoftwareOnly).expect("it was there");
    if !ctx.device.features().contains(wgpu::Features::TIMESTAMP_QUERY) {
        return testing::skip(Need::Timestamps, "the software adapter has no timestamps");
    }
    let broken = CustomShader { text: "fn u_surface(".into(), words: 0, images: vec![], light: None, moves: false };
    let why = try_out(ctx, broken, &[], WIDE).expect_err("it isn't a text");
    assert!(!why.is_empty() && !why.contains("too slow"), "{why}");
}

/// The card the game draws with is found again by its text.
#[test]
fn the_same_card_is_found_again() {
    let _one = testing::one_device_at_a_time();
    if !testing::has_software_adapter() {
        return;
    }
    let card = Card::of(&GpuContext::headless(AdapterChoice::SoftwareOnly).expect("it was there").adapter.get_info());
    let again = GpuContext::on_card(card.to_string().parse().expect("its own text")).expect("the same card");
    assert_eq!(Card::of(&again.adapter.get_info()), card);
    assert!(GpuContext::on_card(Card { device: 0xffff_fff0, ..card }).is_err());
}
