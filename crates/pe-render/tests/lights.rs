//! render.md 6's lights on a software adapter (WARP on Windows, lavapipe on Linux): which ones a view is lit by. With
//! no software adapter these report themselves skipped (stderr) and pass, as gpu.rs's do.

use std::time::Duration;

use glam::DQuat;
use pe_render::camera::{Camera, DepthRange, Fov};
use pe_render::capture::Image;
use pe_render::gpu::AdapterChoice;
use pe_render::pose::WorldPose;
use pe_render::scene::{DEFAULT_APPEARANCE, DrawItem, LightItem, RenderSettings, Renderer, Scene};
use pe_render::testing::TestRenderer;
use pe_seams::{Light, LightKind, ObjectId, Offset, Pos, Shape};

const SIZE: [u32; 2] = [256, 144];

fn pose(p: [f64; 3], rot: DQuat) -> WorldPose {
    WorldPose { pos: Pos::ORIGIN.checked_add(Offset(p)).unwrap(), rot }
}

fn lamp(p: [f64; 3], intensity: f32, range: f32) -> LightItem {
    let light = Light { kind: LightKind::Point, color: [1.0, 0.9, 0.8], intensity, range };
    LightItem { id: ObjectId::NONE, pose: pose(p, DQuat::IDENTITY), light }
}

/// A floor, unlit but for the lamps the test adds, seen from 1.6 m up and looking down at it.
fn dark_floor() -> (Scene, Camera) {
    let mut s = Scene::default();
    s.environment.ambient = [0.0; 3];
    s.environment.key_color = [0.0; 3];
    s.items.push(DrawItem {
        id: ObjectId::from_u128(1),
        pose: pose([0.0, -0.05, -4.0], DQuat::IDENTITY),
        scale: [1.0; 3],
        shape: Shape::Box { half_extents: [8.0, 0.05, 8.0] },
        appearance: DEFAULT_APPEARANCE,
        material: None,
        radius: 11.4,
        outline: None,
        ghost: None,
        shadows: true,
    });
    let cam = Camera::placed(
        pose([0.0, 1.6, 0.0], DQuat::from_rotation_x(-0.45)),
        Fov::symmetric(1.0, 16.0 / 9.0),
        DepthRange::DESKTOP,
    );
    (s, cam)
}

fn capture(r: &mut Renderer, s: &Scene, cam: Camera) -> Image {
    let p = r.capture(s, cam, SIZE).expect("capture");
    p.wait(&r.context().device, Duration::from_secs(60)).expect("readback")
}

/// Bright lamps behind the camera, too far to light anything in view, never put out a dim one before it: the image
/// is, byte for byte, the one the dim lamp gives alone.
#[test]
fn lamps_behind_the_camera_do_not_put_out_one_in_front() {
    let Some(mut r) = TestRenderer::new(AdapterChoice::SoftwareOnly, RenderSettings::default()) else { return };
    let (mut s, cam) = dark_floor();
    let dark = capture(&mut r, &s, cam);
    s.lights.push(lamp([0.0, 0.8, -3.0], 2.0, 2.5));
    let alone = capture(&mut r, &s, cam);
    let lit = alone.rgba.chunks(4).zip(dark.rgba.chunks(4)).filter(|(a, b)| a[0] > b[0].saturating_add(16)).count();
    assert!(lit > 500, "the lamp lights {lit} pixels");
    for i in 0..24 {
        s.lights.push(lamp([i as f64 * 0.5 - 6.0, 1.0, 8.0], 200.0, 3.0));
    }
    let crowded = capture(&mut r, &s, cam);
    let differing = alone.rgba.chunks(4).zip(crowded.rgba.chunks(4)).filter(|(a, b)| a != b).count();
    assert_eq!(differing, 0, "{differing} pixels changed when lamps out of reach were added");
}

/// Sixty-four small lamps over a floor all light it, each its own pool. The renderer once stopped at sixteen.
#[test]
fn sixty_four_lamps_all_light_the_floor() {
    let Some(mut r) = TestRenderer::new(AdapterChoice::SoftwareOnly, RenderSettings::default()) else { return };
    let (mut s, _) = dark_floor();
    // Straight down from 14 m over the floor's middle: the top of the image is toward -Z.
    let half = 0.5f64;
    let cam = Camera::placed(
        pose([0.0, 14.0, -4.0], DQuat::from_rotation_x(-std::f64::consts::FRAC_PI_2)),
        Fov::symmetric(2.0 * half as f32, SIZE[0] as f32 / SIZE[1] as f32),
        DepthRange::DESKTOP,
    );
    let dark = capture(&mut r, &s, cam);
    let spots: Vec<[f64; 2]> = (0..64).map(|i| [(i % 8) as f64 * 1.6 - 5.6, (i / 8) as f64 * 1.6 - 9.6]).collect();
    s.lights = spots.iter().map(|p| lamp([p[0], 0.4, p[1]], 2.0, 0.75)).collect();
    let lit = capture(&mut r, &s, cam);
    let pixel = |img: &Image, x: f64, z: f64| {
        let per_metre = SIZE[1] as f64 * 0.5 / (14.0 * half.tan());
        let px = (SIZE[0] as f64 * 0.5 + x * per_metre) as usize;
        let py = (SIZE[1] as f64 * 0.5 + (z + 4.0) * per_metre) as usize;
        img.rgba[(py * SIZE[0] as usize + px) * 4] as i32
    };
    let unlit = spots.iter().filter(|p| pixel(&lit, p[0], p[1]) < pixel(&dark, p[0], p[1]) + 40).count();
    assert_eq!(unlit, 0, "{unlit} of 64 lamps light nothing");
    // Midway between four lamps, past every range, it stays dark: pools, not a wash.
    assert!(pixel(&lit, 0.0, -4.0) <= pixel(&dark, 0.0, -4.0) + 2, "the gap between lamps is lit");
}

/// The step from sixteen lights to seventeen, where the renderer goes over to its light grid, shows nowhere: with a
/// seventeenth lamp that gives no light, the image is byte for byte the same.
#[test]
fn a_seventeenth_lamp_changes_only_what_it_lights() {
    let Some(mut r) = TestRenderer::new(AdapterChoice::SoftwareOnly, RenderSettings::default()) else { return };
    let (mut s, cam) = dark_floor();
    for i in 0..16 {
        let mut l = lamp([(i % 4) as f64 - 1.5, 0.7, -2.5 - (i / 4) as f64], 0.5 + i as f32 * 0.1, 3.0);
        l.light.color = [1.0, 0.2 + (i % 5) as f32 * 0.2, (i % 3) as f32 * 0.5];
        s.lights.push(l);
    }
    let sixteen = capture(&mut r, &s, cam);
    s.lights.push(lamp([0.0, 0.7, -3.0], 0.0, 3.0));
    let seventeen = capture(&mut r, &s, cam);
    let differing = sixteen.rgba.chunks(4).zip(seventeen.rgba.chunks(4)).filter(|(a, b)| a != b).count();
    assert_eq!(differing, 0, "{differing} pixels changed with the grid");
}
