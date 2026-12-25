//! render.md 5 and xr.md 4.2: `render_stereo` into a headset's two-layer swapchain images, on a software adapter
//! (WARP on Windows, lavapipe on Linux). Never on the user's GPU: with no software adapter the tests report
//! themselves skipped (stderr) and pass. WARP under FXC has no multiview, so there the two-pass path is tested and
//! the multiview comparison skips; lavapipe runs it.
//!
//! `PE_RENDER_TEST_HARDWARE=1` runs them on the best hardware adapter instead, which is how multiview is checked on
//! a real GPU. Set it only for a run the coordinator has approved.

use std::f32::consts::FRAC_PI_4;
use std::time::{Duration, Instant};

use glam::{DQuat, DVec3};
use pe_render::DisplayHand;
use pe_render::camera::{Camera, DepthRange, Fov};
use pe_render::gpu::AdapterChoice;
use pe_render::hands::markers;
use pe_render::kept::{KeptObject, Passing};
use pe_render::pose::WorldPose;
use pe_render::scene::{DEFAULT_APPEARANCE, DrawItem, LightItem, RenderSettings, Renderer, Scene, StereoTarget};
use pe_render::testing::{Need, TestRenderer, skip};
use pe_render::wgpu;
use pe_seams::{Appearance, Light, LightKind, ObjectId, Offset, Pos, RigPose, RigTransform, Shape};

const SIZE: [u32; 2] = [192, 160];

#[track_caller]
fn renderer(settings: RenderSettings) -> Option<TestRenderer> {
    let choice = if std::env::var("PE_RENDER_TEST_HARDWARE").as_deref() == Ok("1") {
        AdapterChoice::Any
    } else {
        AdapterChoice::SoftwareOnly
    };
    // One test's device at a time (pe_render::testing: WARP crashes with two at once).
    TestRenderer::new(choice, settings)
}

fn at(d: [f64; 3]) -> Pos {
    Pos::ORIGIN.checked_add(Offset(d)).unwrap()
}

fn ball(id: u128, pos: Pos, radius: f32, color: [f32; 4]) -> DrawItem {
    DrawItem {
        id: ObjectId::from_u128(id),
        pose: WorldPose { pos, rot: DQuat::IDENTITY },
        scale: [1.0; 3],
        shape: Shape::Sphere { radius },
        appearance: Appearance { base_color: color, ..DEFAULT_APPEARANCE },
        radius,
        material: None,
        outline: None,
        ghost: None,
        shadows: true,
    }
}

/// Two balls ahead of a head at 1.6 m; the eyes 64 mm apart, looking along −Z, with VR's finite depth range.
fn scene() -> (Scene, [Camera; 2]) {
    let mut s = Scene::default();
    s.items.push(ball(1, at([0.0, 1.6, -2.0]), 0.5, [0.8, 0.2, 0.15, 1.0]));
    s.items.push(ball(2, at([0.6, 1.2, -3.0]), 0.3, [0.2, 0.4, 0.85, 1.0]));
    let fov = Fov { left: -0.8, right: 0.7, up: 0.75, down: -0.8 };
    let eye = |x: f64| Camera::placed(WorldPose { pos: at([x, 1.6, 0.0]), rot: DQuat::IDENTITY }, fov, DepthRange::VR);
    (s, [eye(-0.032), eye(0.032)])
}

/// [`scene`] with forty lamps round the balls, more than a view takes without its light grid, and the eyes canted
/// outward by 5 degrees as some headsets' are.
fn lamplit() -> (Scene, [Camera; 2]) {
    let (mut s, mut eyes) = scene();
    for i in 0..40 {
        let a = i as f64;
        let p = [(a * 1.7).sin() * 1.6, 1.4 + (a * 0.9).cos() * 0.8, -1.2 - a * 0.06];
        let color = [(i % 3) as f32 * 0.5, (i % 4) as f32 / 3.0, (i % 5) as f32 * 0.25];
        s.lights.push(LightItem {
            id: ObjectId::NONE,
            pose: WorldPose { pos: at(p), rot: DQuat::IDENTITY },
            light: Light { kind: LightKind::Point, color, intensity: 0.4, range: 0.9 },
        });
    }
    for (e, cant) in eyes.iter_mut().zip([0.09, -0.09]) {
        e.pose.rot = DQuat::from_rotation_y(cant);
    }
    (s, eyes)
}

fn texture(r: &Renderer, format: wgpu::TextureFormat, layers: u32) -> wgpu::Texture {
    r.context().device.create_texture(&wgpu::TextureDescriptor {
        label: Some("test swapchain image"),
        size: wgpu::Extent3d { width: SIZE[0], height: SIZE[1], depth_or_array_layers: layers },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    })
}

/// One layer's texels, 4 bytes each, rows packed.
fn read_layer(r: &Renderer, t: &wgpu::Texture, layer: u32, aspect: wgpu::TextureAspect) -> Vec<u8> {
    let ctx = r.context();
    let row = (SIZE[0] * 4).div_ceil(256) * 256;
    let buf = ctx.device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: row as u64 * SIZE[1] as u64,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let mut enc = ctx.device.create_command_encoder(&Default::default());
    enc.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture: t,
            mip_level: 0,
            origin: wgpu::Origin3d { x: 0, y: 0, z: layer },
            aspect,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &buf,
            layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(SIZE[1]) },
        },
        wgpu::Extent3d { width: SIZE[0], height: SIZE[1], depth_or_array_layers: 1 },
    );
    ctx.queue.submit([enc.finish()]);
    buf.slice(..).map_async(wgpu::MapMode::Read, |_| {});
    ctx.device
        .poll(wgpu::PollType::Wait { submission_index: None, timeout: Some(Duration::from_secs(60)) })
        .expect("poll");
    let data = buf.slice(..).get_mapped_range().expect("mapped");
    let mut out = Vec::with_capacity((SIZE[0] * SIZE[1] * 4) as usize);
    for y in 0..SIZE[1] as usize {
        out.extend_from_slice(&data[y * row as usize..y * row as usize + SIZE[0] as usize * 4]);
    }
    out
}

fn depth_at(d: &[u8], x: u32, y: u32) -> f32 {
    let i = ((y * SIZE[0] + x) * 4) as usize;
    f32::from_le_bytes(d[i..i + 4].try_into().unwrap())
}

/// The pixel a world point projects to through `cam`, and its reverse-Z depth.
fn project(cam: &Camera, p: DVec3) -> (u32, u32, f32) {
    let local = cam.relative(at([p.x, p.y, p.z]));
    let c = cam.projection() * glam::Vec4::new(local.x as f32, local.y as f32, local.z as f32, 1.0);
    let ndc = c / c.w;
    let x = ((ndc.x * 0.5 + 0.5) * SIZE[0] as f32) as u32;
    let y = ((0.5 - ndc.y * 0.5) * SIZE[1] as f32) as u32;
    (x, y, ndc.z)
}

/// Each eye's layer equals a single-view capture from that eye, pixel for pixel: the stereo path draws what the
/// desktop path draws, into the right layer.
#[test]
fn each_layer_matches_a_single_view_of_its_eye() {
    let Some(mut r) = renderer(RenderSettings { multiview: false, ..Default::default() }) else { return };
    let (s, eyes) = scene();
    let color = texture(&r, wgpu::TextureFormat::Rgba8UnormSrgb, 2);
    r.render_stereo(&s, eyes, &StereoTarget { color: &color, depth: None, extent: SIZE });
    let layers = [0, 1].map(|l| read_layer(&r, &color, l, wgpu::TextureAspect::All));
    assert_ne!(layers[0], layers[1], "the eyes are 64 mm apart: their images differ");
    for (l, eye) in eyes.into_iter().enumerate() {
        let single = r.capture(&s, eye, SIZE).expect("capture");
        let img = single.wait(&r.context().device, Duration::from_secs(60)).expect("readback");
        let differing = img.rgba.chunks(4).zip(layers[l].chunks(4)).filter(|(a, b)| a != b).count();
        assert_eq!(differing, 0, "layer {l}: {differing} pixels differ from the single view");
    }
}

/// With more lights than a view takes without its grid, each eye still matches a single view of its own: the grid the
/// two share leaves out no light either one needs. Within 2 of 255, since a single view has its own anchor and adds its
/// lights in its own order.
#[test]
fn each_eye_of_a_lamplit_scene_matches_a_single_view() {
    let Some(mut r) = renderer(RenderSettings { multiview: false, ..Default::default() }) else { return };
    let (s, eyes) = lamplit();
    let color = texture(&r, wgpu::TextureFormat::Rgba8UnormSrgb, 2);
    let stats = r.render_stereo(&s, eyes, &StereoTarget { color: &color, depth: None, extent: SIZE });
    assert_eq!((stats.lights, stats.lights_left_out), (41, 0), "every lamp is drawn, through the grid");
    for (l, eye) in eyes.into_iter().enumerate() {
        let layer = read_layer(&r, &color, l as u32, wgpu::TextureAspect::All);
        let single = r.capture(&s, eye, SIZE).expect("capture");
        let img = single.wait(&r.context().device, Duration::from_secs(60)).expect("readback");
        let worst = img.rgba.iter().zip(&layer).map(|(a, b)| a.abs_diff(*b)).max();
        assert!(worst <= Some(2), "layer {l}: a pixel is {worst:?} levels off the single view");
    }
}

/// The headset's depth layer (review L2): reverse-Z depth stored in both layers, matching the projection that
/// `xr_depth_info` describes, through the MSAA resolve and through the direct single-sample path alike.
#[test]
fn the_headset_depth_layer_holds_the_projected_depth() {
    for msaa in [4, 1] {
        let Some(mut r) = renderer(RenderSettings { msaa, multiview: false, ..Default::default() }) else { return };
        let (s, eyes) = scene();
        let color = texture(&r, wgpu::TextureFormat::Rgba8UnormSrgb, 2);
        let depth = texture(&r, wgpu::TextureFormat::Depth32Float, 2);
        r.render_stereo(&s, eyes, &StereoTarget { color: &color, depth: Some(&depth), extent: SIZE });
        for (l, eye) in eyes.iter().enumerate() {
            let d = read_layer(&r, &depth, l as u32, wgpu::TextureAspect::DepthOnly);
            // The near ball's front point, straight ahead of its centre from this eye.
            let front = DVec3::new(0.0, 1.6, -1.5);
            let (x, y, expect) = project(eye, front);
            let got = depth_at(&d, x, y);
            assert!(got > 0.0, "msaa {msaa}, layer {l}: no depth at the ball ({x}, {y})");
            // A sphere's depth near its front point varies slowly; within a pixel or two of it, 1 %.
            assert!((got - expect).abs() / expect < 0.01, "msaa {msaa}, layer {l}: depth {got}, projected {expect}");
            // Nothing is behind the top-left corner: the cleared far value, 0.
            assert_eq!(depth_at(&d, 1, 1), 0.0, "msaa {msaa}, layer {l}: the empty corner has depth");
            // And the layer's numbers describe that projection.
            let info = DepthRange::VR.xr_depth_info();
            assert!(info.near_z > info.far_z, "reverse Z: near_z is the far plane");
        }
    }
}

/// Render scale: only `extent` is drawn; outside it the image is the clear colour (the compositor reads only the
/// `imageRect`).
#[test]
fn only_the_extent_is_drawn() {
    let Some(mut r) = renderer(RenderSettings { multiview: false, ..Default::default() }) else { return };
    let (s, eyes) = scene();
    let color = texture(&r, wgpu::TextureFormat::Rgba8UnormSrgb, 2);
    let half = [SIZE[0] / 2, SIZE[1] / 2];
    r.render_stereo(&s, eyes, &StereoTarget { color: &color, depth: None, extent: half });
    let img = read_layer(&r, &color, 0, wgpu::TextureAspect::All);
    let px = |x: u32, y: u32| img[((y * SIZE[0] + x) * 4) as usize..][..4].to_vec();
    let clear = px(SIZE[0] - 1, SIZE[1] - 1);
    let outside = (0..SIZE[1])
        .flat_map(|y| (0..SIZE[0]).map(move |x| (x, y)))
        .filter(|&(x, y)| x >= half[0] || y >= half[1])
        .filter(|&(x, y)| px(x, y) != clear)
        .count();
    assert_eq!(outside, 0, "{outside} pixels drawn outside the extent");
    let inside = (0..half[1]).flat_map(|y| (0..half[0]).map(move |x| (x, y))).filter(|&(x, y)| px(x, y) != clear);
    assert!(inside.count() > 200, "the scene is drawn inside the extent");
}

/// Where the device has multiview, one multiview pass draws the same images as two passes (pixels equal, on one
/// adapter), of kept objects in several regions too. WARP under FXC has none, so it skips there.
#[test]
fn multiview_draws_what_two_passes_draw() {
    let (mut s, eyes) = lamplit();
    for i in 0..12_u32 {
        let f = f64::from(i);
        let place = at([f * 0.7 - 3.8, 1.0 + f * 0.1, -3.0 - f]);
        let mut item = ball(100 + u128::from(i), place, 0.25, [0.2, 0.7, 0.3, 1.0]);
        // Some mirrored, which are drawn from triangles of their own.
        if i % 3 == 0 {
            (item.shape, item.scale) = (Shape::Box { half_extents: [0.2, 0.1, 0.1] }, [-1.0, 1.0, 1.0]);
        }
        let item = Some(item);
        s.kept.insert(ObjectId::from_u128(100 + u128::from(i)), KeptObject { item, ..Default::default() }.into());
    }
    // One renderer after the other: a test holds one headless device at a time (pe_render::testing).
    let multiview = {
        let Some(mut one) = renderer(RenderSettings::default()) else { return };
        if !one.multiview_available(one.settings().msaa) {
            skip(Need::Multiview, "the software adapter has no multiview (with MSAA)");
            return;
        }
        let a = texture(&one, wgpu::TextureFormat::Rgba8UnormSrgb, 2);
        let st = one.render_stereo(&s, eyes, &StereoTarget { color: &a, depth: None, extent: SIZE });
        assert!(st.kept > 6 && st.regions > 1, "{st:?}");
        [0, 1].map(|l| read_layer(&one, &a, l, wgpu::TextureAspect::All))
    };
    let Some(mut two) = renderer(RenderSettings { multiview: false, ..Default::default() }) else { return };
    let b = texture(&two, wgpu::TextureFormat::Rgba8UnormSrgb, 2);
    two.render_stereo(&s, eyes, &StereoTarget { color: &b, depth: None, extent: SIZE });
    for (l, layer) in multiview.iter().enumerate() {
        assert_eq!(layer, &read_layer(&two, &b, l as u32, wgpu::TextureAspect::All), "layer {l} differs");
    }
}

/// The same of a far heap drawn as one model (render.md 6, "Far things"). Two passes draw it wherever there is an adapter.
#[test]
fn multiview_draws_a_far_heap_as_two_passes_do() {
    let (mut s, eyes) = scene();
    // Nothing before it: it is to be seen.
    s.items.clear();
    for i in 0..300_u32 {
        let f = f64::from(i);
        let place = at([(f * 1.7).sin() * 10.0, 4.5 + (f * 0.9).cos() * 4.0, -27.0 + (f * 2.3).sin() * 4.0]);
        let color = [0.2 + (i % 4) as f32 * 0.2, 0.7, 0.3, 1.0];
        let item = Some(ball(100 + u128::from(i), place, 0.4, color));
        s.kept.insert(ObjectId::from_u128(100 + u128::from(i)), KeptObject { item, ..Default::default() }.into());
    }
    let draw = |r: &mut Renderer| {
        let t = texture(r, wgpu::TextureFormat::Rgba8UnormSrgb, 2);
        let until = Instant::now() + Duration::from_secs(60);
        let mut last = false;
        let stats = loop {
            let stats = r.render_stereo(&s, eyes, &StereoTarget { color: &t, depth: None, extent: SIZE });
            // Or hundreds of pictures wait for a slow adapter.
            r.context().device.poll(wgpu::PollType::wait_indefinitely()).expect("poll");
            // One more after the last model came.
            if last {
                break stats;
            }
            last = r.at_rest();
            assert!(Instant::now() < until, "the far models are never made");
            std::thread::sleep(Duration::from_millis(5));
        };
        assert!(stats.stand_ins > 0 && stats.kept == 0, "{stats:?}");
        let with = [0, 1].map(|l| read_layer(r, &t, l, wgpu::TextureAspect::All));
        r.render_stereo(&Scene::default(), eyes, &StereoTarget { color: &t, depth: None, extent: SIZE });
        for (l, with) in with.iter().enumerate() {
            let without = read_layer(r, &t, l as u32, wgpu::TextureAspect::All);
            let seen = with.chunks(4).zip(without.chunks(4)).filter(|(a, b)| a != b).count();
            eprintln!("layer {l}: the heap covers {seen} pixels");
            assert!(seen > 500, "layer {l}: the heap covers {seen} pixels");
        }
        with
    };
    let two_passes = {
        let Some(mut two) = renderer(RenderSettings { multiview: false, ..Default::default() }) else { return };
        draw(&mut two)
    };
    let Some(mut one) = renderer(RenderSettings::default()) else { return };
    if !one.multiview_available(one.settings().msaa) {
        skip(Need::Multiview, "the software adapter has no multiview (with MSAA)");
        return;
    }
    let multiview = draw(&mut one);
    for l in [0, 1] {
        assert_eq!(multiview[l], two_passes[l], "layer {l} differs");
    }
}

/// The own-hand markers (pe_render::hands; the smoke run's hands, coordinator), seen by a standing head
/// in a STAGE-like rig: eyes 1.6 m up looking along −Z with a headset's asymmetric FOV. The right hand, 40 cm ahead,
/// 20 cm right and 20 cm below the eyes, shows in both eyes, right of centre; an untracked left hand shows nowhere.
#[test]
fn own_hand_markers_show_in_both_eyes_where_the_hand_is() {
    let Some(mut r) = renderer(RenderSettings { multiview: false, ..Default::default() }) else { return };
    let rig = RigTransform { pos: Pos::ORIGIN, rotation: [0.0, 0.0, 0.0, 1.0], scale: 1.0 };
    let hand = RigPose { position: [0.2, 1.4, -0.4], orientation: [0.0, 0.0, 0.0, 1.0] };
    let s = Scene {
        items: markers(&[None, Some(DisplayHand { pose: hand, joints: None, grip: None })], &rig),
        ..Scene::default()
    };
    assert_eq!(s.items.len(), 2);
    let fov = Fov { left: -0.8, right: 0.7, up: 0.75, down: -0.8 };
    let eye = |x: f64| Camera::placed(WorldPose { pos: at([x, 1.6, 0.0]), rot: DQuat::IDENTITY }, fov, DepthRange::VR);
    let eyes = [eye(-0.032), eye(0.032)];
    let color = texture(&r, wgpu::TextureFormat::Rgba8UnormSrgb, 2);
    r.render_stereo(&s, eyes, &StereoTarget { color: &color, depth: None, extent: SIZE });
    for (l, cam) in eyes.iter().enumerate() {
        let px = read_layer(&r, &color, l as u32, wgpu::TextureAspect::All);
        let clear = px[0..4].to_vec();
        let drawn: Vec<(u32, u32)> = px
            .chunks(4)
            .enumerate()
            .filter(|(_, p)| p.iter().zip(&clear).any(|(a, b)| a.abs_diff(*b) > 2))
            .map(|(i, _)| (i as u32 % SIZE[0], i as u32 / SIZE[0]))
            .collect();
        let n = drawn.len() as u32;
        assert!(n > 40, "eye {l}: the hand's markers cover {n} pixels");
        let cx = drawn.iter().map(|p| p.0).sum::<u32>() / n;
        let cy = drawn.iter().map(|p| p.1).sum::<u32>() / n;
        // Where the hand's centre projects in this eye; the markers' centroid lies near it (the pointer pulls it a
        // little toward the image centre).
        let (hx, hy, _) = project(cam, DVec3::new(0.2, 1.4, -0.4));
        eprintln!("eye {l}: {n} px, centroid ({cx}, {cy}), hand projects to ({hx}, {hy})");
        assert!(cx > SIZE[0] / 2 && cy > SIZE[1] / 2, "eye {l}: the right hand, below the eyes, lies right and down");
        assert!(cx.abs_diff(hx) < 20 && cy.abs_diff(hy) < 20, "eye {l}: the markers are where the hand is");
    }
}

/// What fades (render.md 6) has its holes in the same places for both eyes, or it would flicker between them: a wall
/// straight ahead is in the right eye's picture as in the left's, only moved. In one pass and in two.
#[test]
fn both_eyes_see_the_same_holes_in_what_fades() {
    // The picture is 2 m wide at 1 m, so 96 pixels go to each metre there, and 24 at 4 m.
    let fov = Fov { left: -FRAC_PI_4, right: FRAC_PI_4, up: 0.6, down: -0.6 };
    let (away, moved) = (4.0, 3);
    let apart = moved as f64 / (f64::from(SIZE[0]) / 2.0 / away);
    let eyes = [0.0, apart]
        .map(|x| Camera::placed(WorldPose { pos: at([x, 1.6, 0.0]), rot: DQuat::IDENTITY }, fov, DepthRange::VR));
    let of = |passing: Passing| {
        let mut wall = ball(1, at([0.0, 1.6, -away]), 9.0, [0.8, 0.2, 0.1, 1.0]);
        wall.shape = Shape::Flat { half_extents: [3.0, 3.0] };
        wall.appearance.emissive = [0.5, 0.0, 0.0];
        let mut s = Scene::default();
        s.kept.insert(wall.id, KeptObject { passing, item: Some(wall), ..Default::default() }.into());
        s
    };
    for multiview in [false, true] {
        let settings = RenderSettings { multiview, simplify: false, fades: true, shadow_size: 0, ..Default::default() };
        let Some(mut r) = renderer(settings) else { return };
        if multiview && !r.multiview_available(r.settings().msaa) {
            skip(Need::Multiview, "the software adapter has no multiview (with MSAA)");
            return;
        }
        let t = texture(&r, wgpu::TextureFormat::Rgba8UnormSrgb, 2);
        let mut draw = |s: &Scene, clock: f64| {
            r.set_clock(Some(Duration::from_secs_f64(clock)));
            r.render_stereo(s, eyes, &StereoTarget { color: &t, depth: None, extent: SIZE });
            let start = Instant::now();
            while !r.at_rest() && start.elapsed() < Duration::from_secs(60) {
                std::thread::sleep(Duration::from_millis(20));
                r.render_stereo(s, eyes, &StereoTarget { color: &t, depth: None, extent: SIZE });
            }
            [0, 1].map(|l| read_layer(&r, &t, l, wgpu::TextureAspect::All))
        };
        draw(&of(Passing::Stays), 10.0);
        // From here on it leaves.
        draw(&of(Passing::Leaves), 20.0);
        let [left, right] = draw(&of(Passing::Leaves), 20.15);
        let red = |img: &[u8], x: u32, y: u32| {
            let p = &img[((y * SIZE[0] + x) * 4) as usize..][..3];
            p[0] > 2 * p[2].max(1)
        };
        let (mut n, mut there, mut other) = (0, 0, 0);
        for y in 20..SIZE[1] - 20 {
            for x in 20..SIZE[0] - 20 {
                n += 1;
                there += u32::from(red(&left, x, y));
                other += u32::from(red(&left, x, y) != red(&right, x - moved, y));
            }
        }
        assert!((n / 3..n * 2 / 3).contains(&there), "multiview {multiview}: {there} of {n} pixels are there");
        assert!(other * 50 < n, "multiview {multiview}: {other} of {n} pixels differ between the eyes");
    }
}
