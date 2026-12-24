//! render.md 14, tests 4 and 5, on a software adapter (WARP on Windows, lavapipe on Linux). They never draw on the
//! user's GPU: with no software adapter they report themselves skipped (stderr) and pass, which the gate's log
//! shows.

use std::time::Duration;

use glam::DQuat;
use pe_render::camera::{Camera, DepthRange, Fov};
use pe_render::capture::{CaptureError, Image, visible_list};
use pe_render::gpu::{AdapterChoice, ContextError, GpuContext};
use pe_render::labels::place_labels;
use pe_render::pose::WorldPose;
use pe_render::scene::{DEFAULT_APPEARANCE, DrawItem, HIGHLIGHT_COLOR, RenderSettings, Renderer, Scene};
use pe_render::testing::{Need, TestRenderer, skip};
use pe_seams::{Appearance, ObjectId, Offset, Pos, Shape};

/// One test's device at a time (pe_render::testing: WARP crashes with two at once).
#[track_caller]
fn renderer() -> Option<TestRenderer> {
    TestRenderer::new(AdapterChoice::SoftwareOnly, RenderSettings::default())
}

fn at(base: Pos, d: [f64; 3]) -> Pos {
    base.checked_add(Offset(d)).unwrap()
}

fn item(id: u128, pos: Pos, shape: Shape, color: [f32; 4]) -> DrawItem {
    let radius = match shape {
        Shape::Sphere { radius } => radius,
        Shape::Box { half_extents: h } => (h[0] * h[0] + h[1] * h[1] + h[2] * h[2]).sqrt(),
        _ => 1.0,
    };
    DrawItem {
        id: ObjectId::from_u128(id),
        pose: WorldPose { pos, rot: DQuat::from_rotation_y(0.5) },
        scale: [1.0; 3],
        shape,
        appearance: Appearance { base_color: color, ..DEFAULT_APPEARANCE },
        radius,
        material: None,
        outline: None,
        ghost: None,
        shadows: true,
    }
}

/// A small scene around `base`: a floor, two balls and a capsule, seen from 1.6 m up.
fn scene_at(base: Pos) -> (Scene, Camera) {
    let mut s = Scene::default();
    s.items.push(item(
        1,
        at(base, [0.0, -0.05, -3.0]),
        Shape::Box { half_extents: [3.0, 0.05, 3.0] },
        [0.5, 0.5, 0.55, 1.0],
    ));
    s.items.push(item(2, at(base, [-0.4, 0.3, -3.0]), Shape::Sphere { radius: 0.3 }, [0.8, 0.2, 0.15, 1.0]));
    s.items.push(item(3, at(base, [0.5, 0.2, -2.6]), Shape::Sphere { radius: 0.2 }, [0.2, 0.4, 0.85, 1.0]));
    s.items.push(item(
        4,
        at(base, [0.1, 0.25, -3.6]),
        Shape::Capsule { radius: 0.15, half_height: 0.25 },
        [0.3, 0.75, 0.3, 1.0],
    ));
    let cam = Camera::placed(
        WorldPose { pos: at(base, [0.0, 1.6, 0.0]), rot: DQuat::from_rotation_x(-0.45) },
        Fov::symmetric(1.0, 16.0 / 9.0),
        DepthRange::DESKTOP,
    );
    (s, cam)
}

fn capture(r: &mut Renderer, s: &Scene, cam: Camera, size: [u32; 2]) -> Image {
    let p = r.capture(s, cam, size).expect("capture");
    p.wait(&r.context().device, Duration::from_secs(60)).expect("readback")
}

/// A flat rectangle is seen from its front, half extents wide, and not from behind.
#[test]
fn a_flat_rectangle_faces_forward() {
    let Some(mut r) = renderer() else { return };
    let cam = Camera::placed(
        WorldPose { pos: Pos::ORIGIN, rot: DQuat::IDENTITY },
        Fov::symmetric(1.0, 16.0 / 9.0),
        DepthRange::DESKTOP,
    );
    let size = [160, 90];
    let mut covered = |turn: f64| {
        let mut s = Scene::default();
        let flat = Shape::Flat { half_extents: [0.4, 0.2] };
        let mut it = item(1, at(Pos::ORIGIN, [0.0, 0.0, -2.0]), flat, [0.9, 0.9, 0.9, 1.0]);
        it.pose.rot = DQuat::from_rotation_y(turn);
        let empty = capture(&mut r, &s, cam, size);
        s.items.push(it);
        let img = capture(&mut r, &s, cam, size);
        img.rgba.chunks(4).zip(empty.rgba.chunks(4)).filter(|(a, b)| a != b).count() as f64
    };
    // Its share of the picture: 0.4 of 2 m * tan(0.5) * 16/9 across, 0.2 of 2 m * tan(0.5) up.
    let t = 0.5f64.tan();
    let want = 160.0 * 90.0 * (0.4 / (2.0 * t * 16.0 / 9.0)) * (0.2 / (2.0 * t));
    let front = covered(0.0);
    assert!((front / want - 1.0).abs() < 0.25, "{front} pixels, not about {want}");
    assert_eq!(covered(std::f64::consts::PI), 0.0, "from behind");
}

/// An object that casts no shadow leaves the floor under it as bright as without it.
#[test]
fn an_object_may_cast_no_shadow() {
    let Some(mut r) = renderer() else { return };
    let (mut s, cam) = scene_at(Pos::ORIGIN);
    s.items.truncate(1);
    // A ball out of the picture, above it and toward the light.
    let up = -glam::DVec3::from(s.environment.key_dir.map(f64::from)).normalize() * 4.0;
    let bare = capture(&mut r, &s, cam, [160, 90]);
    let ball = Shape::Sphere { radius: 0.5 };
    s.items.push(item(2, at(Pos::ORIGIN, [up.x, up.y, up.z - 3.0]), ball, [0.8, 0.2, 0.15, 1.0]));
    let shaded = capture(&mut r, &s, cam, [160, 90]);
    assert!(shaded.rgba != bare.rgba, "its shadow falls on the floor");
    s.items[1].shadows = false;
    let without = capture(&mut r, &s, cam, [160, 90]);
    assert!(without.rgba == bare.rgba, "and is gone when it casts none");
}

/// Test 4: a scene placed 10^15 m from the origin draws the same pixels as at the origin, because only differences
/// reach the GPU.
#[test]
fn a_scene_far_from_the_origin_draws_the_same_image() {
    let Some(mut r) = renderer() else { return };
    let (s0, c0) = scene_at(Pos::ORIGIN);
    let far = at(Pos::ORIGIN, [1e15, -4e14, 7e14]);
    let (s1, c1) = scene_at(far);
    let a = capture(&mut r, &s0, c0, [256, 144]);
    let b = capture(&mut r, &s1, c1, [256, 144]);
    let differing = a.rgba.chunks(4).zip(b.rgba.chunks(4)).filter(|(x, y)| x != y).count();
    assert_eq!(differing, 0, "{differing} pixels differ at 10^15 m");
    // And the image is not empty: the balls are drawn.
    let bg = &a.rgba[0..4];
    assert!(a.rgba.chunks(4).filter(|p| *p != bg).count() > 2000);
}

/// Test 5: a known scene has the expected coverage and identical pixels twice; `visible_list` names the object.
#[test]
fn a_capture_has_the_expected_coverage_and_repeats_exactly() {
    let Some(mut r) = renderer() else { return };
    let mut s = Scene::default();
    let d = 5.0f64;
    let rad = 1.0f32;
    s.items.push(item(7, at(Pos::ORIGIN, [0.0, 0.0, -d]), Shape::Sphere { radius: rad }, [0.9, 0.9, 0.9, 1.0]));
    s.environment.ambient = [0.5; 3];
    let vfov = 1.0f32;
    let size = [256u32, 144];
    let cam = Camera::placed(
        WorldPose { pos: Pos::ORIGIN, rot: DQuat::IDENTITY },
        Fov::symmetric(vfov, size[0] as f32 / size[1] as f32),
        DepthRange::DESKTOP,
    );
    let a = capture(&mut r, &s, cam, size);
    let b = capture(&mut r, &s, cam, size);
    assert_eq!(a, b, "two captures differ");
    let bg = a.rgba[0..4].to_vec();
    let covered = a.rgba.chunks(4).filter(|p| p.iter().zip(&bg).any(|(x, y)| x.abs_diff(*y) > 8)).count() as f64;
    // The silhouette's angular radius is asin(r/d); its radius in pixels follows from the projection.
    let alpha = (rad as f64 / d).asin();
    let rpx = alpha.tan() / (vfov as f64 * 0.5).tan() * size[1] as f64 * 0.5;
    let expected = std::f64::consts::PI * rpx * rpx;
    assert!((covered / expected - 1.0).abs() < 0.06, "covered {covered} px, expected {expected:.0}");
    let v = visible_list(&s, &cam, size);
    assert_eq!(v.len(), 1);
    assert_eq!(v[0].id, ObjectId::from_u128(7));
    let [x0, y0, x1, y1] = v[0].rect;
    assert!(x0 < 128.0 && x1 > 128.0 && y0 < 72.0 && y1 > 72.0, "{:?}", v[0].rect);
    eprintln!("coverage {covered} px against {expected:.0} expected");
}

/// The cue's outline draws around the object, not over it.
#[test]
fn the_outline_draws_around_the_silhouette() {
    let Some(mut r) = renderer() else { return };
    let (mut s, cam) = scene_at(Pos::ORIGIN);
    let plain = capture(&mut r, &s, cam, [256, 144]);
    s.items[1].outline = Some([1.0, 1.0, 0.0, 1.0]);
    let lined = capture(&mut r, &s, cam, [256, 144]);
    let changed = plain.rgba.chunks(4).zip(lined.rgba.chunks(4)).filter(|(x, y)| x != y).count();
    assert!(changed > 40, "outline changed only {changed} pixels");
    // The ball's centre keeps its colour.
    let v = visible_list(&s, &cam, [256, 144]);
    let ball = v.iter().find(|v| v.id == ObjectId::from_u128(2)).unwrap();
    let (cx, cy) = (((ball.rect[0] + ball.rect[2]) / 2.0) as usize, ((ball.rect[1] + ball.rect[3]) / 2.0) as usize);
    let i = (cy * 256 + cx) * 4;
    assert_eq!(plain.rgba[i..i + 4], lined.rgba[i..i + 4]);
}

/// `view_capture` with `highlight` and `label: true`: the highlighted ball gets an amber outline, its name is drawn
/// beside it, light on dark, and nothing outside the outline and the label box changes. Drawn twice, identical.
#[test]
fn a_highlighted_object_is_outlined_and_named() {
    let Some(mut r) = renderer() else { return };
    let size = [768u32, 432];
    let (mut s, cam) = scene_at(Pos::ORIGIN);
    let plain = capture(&mut r, &s, cam, size);
    let ball = ObjectId::from_u128(2);
    s.highlight(&[ball, ObjectId::from_u128(99)]);
    assert_eq!(s.items.iter().filter(|i| i.outline == Some(HIGHLIGHT_COLOR)).count(), 1);
    let names = vec![(ball, "Red ball".to_string())];
    let draw = |r: &mut Renderer| {
        let mut img = capture(r, &s, cam, size);
        let places = place_labels(&s, &cam, size, &names);
        img.draw_labels(&places);
        (img, places)
    };
    let (img, places) = draw(&mut r);
    assert_eq!(draw(&mut r).0, img, "two labelled captures differ");
    assert_eq!(places.len(), 1);
    let lb = places[0].rect;
    let v = visible_list(&s, &cam, size);
    let br = v.iter().find(|v| v.id == ball).unwrap().rect;
    assert!(lb[0] >= br[2], "label {lb:?} is right of the ball {br:?}");
    let px = |im: &pe_render::capture::Image, x: u32, y: u32| {
        let i = ((y * size[0] + x) * 4) as usize;
        [im.rgba[i], im.rgba[i + 1], im.rgba[i + 2]]
    };
    let (mut amber, mut text, mut stray) = (0, 0, 0);
    for y in 0..size[1] {
        for x in 0..size[0] {
            let (a, b) = (px(&plain, x, y), px(&img, x, y));
            let (fx, fy) = (x as f32, y as f32);
            let in_label = fx >= lb[0] && fx < lb[2] && fy >= lb[1] && fy < lb[3];
            // The outline spreads a few pixels past the ball's box.
            let near_ball = fx >= br[0] - 8.0 && fx < br[2] + 8.0 && fy >= br[1] - 8.0 && fy < br[3] + 8.0;
            if in_label {
                text += (b.iter().all(|c| *c > 220)) as u32;
            } else if a != b {
                if near_ball {
                    // Amber: red well above blue.
                    amber += (b[0] as i32 - b[2] as i32 > 80) as u32;
                } else {
                    stray += 1;
                }
            }
        }
    }
    eprintln!("amber outline px {amber}, light text px {text}, stray {stray}");
    assert!(amber > 100, "outline: {amber} amber pixels");
    assert!(text > 30, "label text: {text} light pixels");
    assert_eq!(stray, 0, "pixels changed away from the ball and its label");
}

/// The group-tint debug view, drawn and read back in-process (no screen capture): the two balls, one group, come out
/// the same colour where they were red and blue; the capsule, asleep and alone, darker than when awake; the floor, a
/// static, dark; the sky untouched.
#[test]
fn the_group_tint_draws_one_colour_per_group_and_asleep_darker() {
    use pe_render::groups::group_color;
    use pe_seams::{Frame, PhysicsGroup, PhysicsGroups};
    let Some(mut r) = renderer() else { return };
    let size = [256u32, 144];
    let (plain_scene, cam) = scene_at(Pos::ORIGIN);
    let groups = |asleep: bool| PhysicsGroups {
        frame: Frame(1),
        groups: vec![
            PhysicsGroup { members: vec![ObjectId::from_u128(2), ObjectId::from_u128(3)], asleep: false },
            PhysicsGroup { members: vec![ObjectId::from_u128(4)], asleep },
        ],
        statics: vec![ObjectId::from_u128(1)],
    };
    let draw = |r: &mut Renderer, g: Option<&PhysicsGroups>| {
        let mut s = plain_scene.clone();
        if let Some(g) = g {
            s.tint_groups(g);
        }
        capture(r, &s, cam, size)
    };
    let plain = draw(&mut r, None);
    let awake = draw(&mut r, Some(&groups(false)));
    let asleep = draw(&mut r, Some(&groups(true)));
    let v = visible_list(&plain_scene, &cam, size);
    let centre = |im: &Image, id: u128| {
        let b = v.iter().find(|v| v.id == ObjectId::from_u128(id)).unwrap().rect;
        let (x, y) = (((b[0] + b[2]) / 2.0) as u32, ((b[1] + b[3]) / 2.0) as u32);
        let i = ((y * size[0] + x) * 4) as usize;
        [im.rgba[i] as f32, im.rgba[i + 1] as f32, im.rgba[i + 2] as f32]
    };
    let chroma = |c: [f32; 3]| {
        let sum = c[0] + c[1] + c[2] + 1e-3;
        [c[0] / sum, c[1] / sum, c[2] / sum]
    };
    let apart = |a: [f32; 3], b: [f32; 3]| (0..3).map(|i| (chroma(a)[i] - chroma(b)[i]).abs()).fold(0.0, f32::max);
    eprintln!(
        "balls plain {:?} {:?}, tinted {:?} {:?}",
        centre(&plain, 2),
        centre(&plain, 3),
        centre(&awake, 2),
        centre(&awake, 3)
    );
    assert!(apart(centre(&plain, 2), centre(&plain, 3)) > 0.15, "untinted, red and blue");
    assert!(apart(centre(&awake, 2), centre(&awake, 3)) < 0.06, "one group, one colour");
    let want = group_color(ObjectId::from_u128(2), false);
    let top = |c: [f32; 3]| (0..3).max_by(|&i, &j| c[i].total_cmp(&c[j])).unwrap();
    assert_eq!(top(centre(&awake, 2)), top(want), "the group's hue: {want:?}");
    let luma = |c: [f32; 3]| c[0] + c[1] + c[2];
    let (cap_awake, cap_asleep) = (centre(&awake, 4), centre(&asleep, 4));
    eprintln!("capsule awake {cap_awake:?}, asleep {cap_asleep:?}");
    assert!(luma(cap_asleep) < 0.6 * luma(cap_awake), "asleep is darker");
    assert!(apart(cap_asleep, cap_awake) < 0.08, "the same hue");
    // The floor's near edge, below the objects: a static, dark.
    let floor = |im: &Image| {
        let i = (((size[1] - 4) * size[0] + size[0] / 2) * 4) as usize;
        luma([im.rgba[i] as f32, im.rgba[i + 1] as f32, im.rgba[i + 2] as f32])
    };
    assert!(floor(&awake) < 0.5 * floor(&plain), "floor {} against {}", floor(&awake), floor(&plain));
    // The sky (the top row): nothing drawn there changes.
    let row = (size[0] * 4) as usize;
    assert_eq!(plain.rgba[..row], awake.rgba[..row], "the sky");
}

#[test]
fn no_adapter_is_capture_unavailable() {
    // An empty request can never find a backend: refused before wgpu's instance, as on a platform with none built.
    let none = pe_render::wgpu::Backends::empty();
    assert_eq!(GpuContext::headless_on(none, AdapterChoice::Any).err(), Some(ContextError::NoBackend(none)));
    assert_eq!(CaptureError::from(ContextError::NoAdapter), CaptureError::Unavailable);
    assert_eq!(CaptureError::from(ContextError::NoBackend(none)), CaptureError::Unavailable);
    let Some(mut r) = renderer() else { return };
    let (s, cam) = scene_at(Pos::ORIGIN);
    assert_eq!(r.capture(&s, cam, [4000, 10]).err(), Some(CaptureError::BadSize));
}

/// Render.md 10: the frame's GPU time comes back from timestamp queries within a few frames, without blocking, and
/// captures don't touch it.
#[test]
fn gpu_time_arrives_from_timestamps() {
    let Some(mut r) = renderer() else { return };
    if !r.context().device.features().contains(pe_render::wgpu::Features::TIMESTAMP_QUERY) {
        skip(Need::Timestamps, "the software adapter has no timestamp queries");
        return;
    }
    let (s, cam) = scene_at(Pos::ORIGIN);
    // A capture first: untimed, so the frames below report nothing until their own readings arrive.
    let _ = capture(&mut r, &s, cam, [64, 36]);
    let tex = r.context().device.create_texture(&pe_render::wgpu::TextureDescriptor {
        label: None,
        size: pe_render::wgpu::Extent3d { width: 256, height: 144, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: pe_render::wgpu::TextureDimension::D2,
        format: pe_render::wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: pe_render::wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let view = tex.create_view(&Default::default());
    let eye = || pe_render::scene::EyeView {
        camera: cam,
        color: &view,
        format: pe_render::wgpu::TextureFormat::Rgba8UnormSrgb,
        size: [256, 144],
    };
    let first = r.render_views(&s, &[eye()]);
    assert_eq!(first.gpu_ms, None, "a reading before any timed frame finished");
    // Bounded by time, not frames: on WARP with the machine loaded, 200 frames at 5 ms apart weren't always enough
    // (one failure in 160 runs with four copies of this binary at once, 2026-11-28).
    let mut got = None;
    let until = std::time::Instant::now() + Duration::from_secs(10);
    while got.is_none() && std::time::Instant::now() < until {
        got = r.render_views(&s, &[eye()]).gpu_ms;
        if got.is_none() {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    let ms = got.expect("no GPU time within 10 s of frames");
    assert!(ms > 0.0 && ms < 2000.0, "implausible GPU time {ms} ms");
    eprintln!("gpu time {ms:.3} ms");
}
