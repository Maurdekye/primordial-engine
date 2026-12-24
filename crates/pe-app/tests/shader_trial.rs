//! The trial of a player's shader in a process of its own (pe_app::shader_trial): the game itself, started again with its
//! flag, on this machine's software adapter.

use std::path::Path;
use std::time::Duration;

use pe_app::shader_trial::{Tried, try_apart, try_within};
use pe_render::custom::CustomShader;
use pe_render::gpu::{AdapterChoice, Card, GpuContext};
use pe_render::testing::{self, Need};
use pe_render::wgpu;

const GAME: &str = env!("CARGO_BIN_EXE_pe-app");
/// The trial is wanted to its end.
const ON: fn() -> bool = || false;

/// The software adapter, unless this machine has none that can time a picture. It is let go before a trial has it.
#[track_caller]
fn card() -> Option<Card> {
    if !testing::has_software_adapter() {
        return None;
    }
    let ctx = GpuContext::headless(AdapterChoice::SoftwareOnly).expect("it was there");
    if !ctx.device.features().contains(wgpu::Features::TIMESTAMP_QUERY) {
        testing::skip(Need::Timestamps, "the software adapter has no timestamps");
        return None;
    }
    Some(Card::of(&ctx.adapter.get_info()))
}

fn shader(text: String) -> CustomShader {
    CustomShader { text, words: 0, images: vec![], light: None, moves: false }
}

fn right() -> CustomShader {
    let text =
        "fn surface(p: Pixel) -> Surface { var s = surface_default(p); s.color = vec3<f32>(p.uv, 0.0); return s; }";
    shader(pe_shader::finish(text).unwrap_or_else(|e| panic!("{e}")).text)
}

/// One that is right is drawn, and its times come back. By a graphics card's limits a software adapter may be too slow for
/// any, and then that is what comes back.
#[test]
fn a_shader_is_tried_in_a_process_of_its_own() {
    let _one = testing::one_device_at_a_time();
    let Some(card) = card() else { return };
    match try_apart(Path::new(GAME), card, &right(), &[], &ON) {
        Tried::Fine(took) => assert!(took.iter().all(|ms| *ms > 0.0), "{took:?}"),
        Tried::Not(why) => assert!(why.contains("too slow"), "{why}"),
        Tried::Broke(why) | Tried::Late(why) | Tried::NotHere(why) => panic!("{why}"),
        Tried::Stopped => panic!("nobody stopped it"),
    }
}

/// What goes wrong there is told from what goes wrong with the trial itself.
#[test]
fn what_goes_wrong_in_it_comes_back_in_words() {
    let _one = testing::one_device_at_a_time();
    let Some(card) = card() else { return };
    let tried = try_apart(Path::new(GAME), card, &shader("fn u_surface(".into()), &[], &ON);
    assert!(matches!(&tried, Tried::Not(why) if !why.contains("too slow")), "{tried:?}");
    let tried = try_within(Path::new(GAME), card, &right(), &[], Duration::from_millis(1), &ON);
    assert!(matches!(&tried, Tried::Late(why) if why.contains("takes longer")), "{tried:?}");
    let tried = try_apart(Path::new(GAME), Card { device: 0xffff_fff0, ..card }, &right(), &[], &ON);
    assert!(matches!(tried, Tried::NotHere(_)), "no such card: {tried:?}");
    let tried = try_apart(Path::new("no-such-game"), card, &right(), &[], &ON);
    assert!(matches!(tried, Tried::NotHere(_)), "no such program: {tried:?}");
    assert_eq!(try_apart(Path::new(GAME), card, &right(), &[], &|| true), Tried::Stopped, "nobody wants to know");
}
