//! render.md 8.1: the notices strip as `Scene::overlay`, on a software adapter (WARP on Windows, lavapipe on Linux).
//! Never on the user's GPU: with no software adapter the tests report themselves skipped (stderr) and pass.
//!
//! - In the window, the strip sits at the bottom over the scene, and an item in `Scene::front` (the own hands and
//!   what they hold) is drawn over the strip, never under it.
//! - In the headset, the head-locked strip shows in both eyes, below the centre.

use std::sync::Arc;
use std::time::Duration;

use glam::DQuat;
use pe_render::avatar::AvatarAsset;
use pe_render::avatars::OWN_NEAR_CLIP;
use pe_render::camera::{Camera, DepthRange, Fov};
use pe_render::capture::Image;
use pe_render::faces::{FaceImage, FaceItem, FaceSource};
use pe_render::fox::{FoxDriver, FoxInput, FoxPose, FoxRig, fingers_from_grip};
use pe_render::gpu::AdapterChoice;
use pe_render::kept::{Kept, KeptObject};
use pe_render::notices::{Line, Panel, PanelSettings, head_of, strip, window_overlay, window_text_px};
use pe_render::pose::WorldPose;
use pe_render::scene::{DEFAULT_APPEARANCE, DrawItem, RenderSettings, Renderer, Scene, StereoTarget};
use pe_render::skin::AvatarItem;
use pe_render::testing::TestRenderer;
use pe_render::wgpu;
use pe_seams::{Appearance, BlobRef, Face, Hash, HostTime, MemberKey, ObjectId, Offset, Pos, Shape, Shows};

const SIZE: [u32; 2] = [320, 180];

/// One test's device at a time (pe_render::testing: WARP crashes with two at once).
#[track_caller]
fn renderer(settings: RenderSettings) -> Option<TestRenderer> {
    TestRenderer::new(AdapterChoice::SoftwareOnly, settings)
}

fn at(d: [f64; 3]) -> Pos {
    Pos::ORIGIN.checked_add(Offset(d)).unwrap()
}

fn item(id: u128, pos: Pos, shape: Shape, color: [f32; 3]) -> DrawItem {
    let radius = match shape {
        Shape::Sphere { radius } => radius,
        Shape::Box { half_extents: h } => (h[0] * h[0] + h[1] * h[1] + h[2] * h[2]).sqrt(),
        _ => 1.0,
    };
    DrawItem {
        id: ObjectId::from_u128(id),
        pose: WorldPose { pos, rot: DQuat::IDENTITY },
        scale: [1.0; 3],
        shape,
        appearance: Appearance {
            base_color: [color[0], color[1], color[2], 1.0],
            emissive: color,
            ..DEFAULT_APPEARANCE
        },
        radius,
        outline: None,
        ghost: None,
    }
}

/// A red wall filling the view, 5 m ahead.
fn wall() -> DrawItem {
    item(1, at([0.0, 0.0, -5.0]), Shape::Box { half_extents: [20.0, 20.0, 0.1] }, [0.8, 0.05, 0.05])
}

fn px(img: &Image, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * img.width + x) * 4) as usize;
    img.rgba[i..i + 4].try_into().unwrap()
}

fn one_line(text: &str, px_h: f32) -> Arc<pe_render::scene::OverlayImage> {
    Arc::new(strip(&[Line { text: text.into(), alpha: 1.0 }], px_h).expect("a line"))
}

/// The window: the strip darkens the wall at the bottom centre and leaves the rest. A green ball in `front` at the
/// strip's centre stays green; the same ball in `items` is covered by the strip.
#[test]
fn the_window_strip_covers_the_scene_but_never_the_front_items() {
    let Some(mut r) = renderer(RenderSettings::default()) else { return };
    let cam = Camera::placed(
        WorldPose { pos: Pos::ORIGIN, rot: DQuat::IDENTITY },
        Fov::symmetric(1.0, 16.0 / 9.0),
        DepthRange::DESKTOP,
    );
    let image = one_line("Out of reach. Out of reach. Out of reach.", window_text_px(SIZE[1]));
    let overlay = window_overlay(&cam, SIZE, image.clone());
    // The strip's rectangle in pixels: centred, at the bottom, at its own size.
    let (w, h) = (image.width, image.height);
    let x0 = (SIZE[0] - w) / 2;
    let y1 = SIZE[1] - (0.03 * SIZE[1] as f64).round() as u32;
    let y0 = y1 - h;
    eprintln!("strip {w} x {h} px at x {x0}.., y {y0}..{y1}");
    // A green ball 0.5 m ahead whose centre projects into the strip's middle.
    let tan_half = (0.5f64).tan();
    let ndc_y = 1.0 - 2.0 * ((y0 + y1) as f64 / 2.0) / SIZE[1] as f64;
    let ball_at = at([0.0, ndc_y * tan_half * 0.5, -0.5]);
    let ball = item(2, ball_at, Shape::Sphere { radius: 0.02 }, [0.05, 0.8, 0.05]);

    let mut s = Scene { items: vec![wall()], overlays: vec![overlay.clone()], ..Scene::default() };
    s.front.push(ball.clone());
    let img = r.capture(&s, cam, SIZE).expect("capture").wait(&r.context().device, Duration::from_secs(60)).unwrap();
    let mid = ((y0 + y1) / 2).min(SIZE[1] - 1);
    let above = px(&img, SIZE[0] / 2, 10);
    let pad = px(&img, x0 + 2, mid);
    let centre = px(&img, SIZE[0] / 2, mid);
    eprintln!("wall above {above:?}, strip's pad {pad:?}, front ball at the centre {centre:?}");
    assert!(above[0] > 150 && above[0] > above[1] + 100, "the wall, untouched above the strip: {above:?}");
    assert!(pad[0] < above[0] - 40 && pad[0] > 20, "the strip's box darkens the wall (60 % black): {pad:?}");
    assert!(centre[1] > 150 && centre[1] > centre[0] + 100, "the front ball is drawn over the strip: {centre:?}");

    // Control: the same ball as an ordinary item is under the strip.
    let mut s2 = Scene { items: vec![wall(), ball], overlays: vec![overlay], ..Scene::default() };
    s2.front.clear();
    let img2 = r.capture(&s2, cam, SIZE).expect("capture").wait(&r.context().device, Duration::from_secs(60)).unwrap();
    let covered = px(&img2, SIZE[0] / 2, mid);
    eprintln!("the ball as an item, under the strip: {covered:?}");
    assert!(covered[1] < centre[1] - 40, "an ordinary item is covered by the strip: {covered:?}");
}

/// The headset: the head-locked strip (1 m ahead, 20° down) shows in both eyes, below the centre and nowhere in the
/// top half.
#[test]
fn the_head_locked_strip_shows_in_both_eyes_below_the_centre() {
    let Some(mut r) = renderer(RenderSettings { multiview: false, ..Default::default() }) else { return };
    let fov = Fov { left: -0.8, right: 0.7, up: 0.75, down: -0.8 };
    let eye = |x: f64| Camera::placed(WorldPose { pos: at([x, 1.6, 0.0]), rot: DQuat::IDENTITY }, fov, DepthRange::VR);
    let eyes = [eye(-0.032), eye(0.032)];
    let mut panel = Panel::new(PanelSettings::default());
    let image = one_line("An action of yours arrived too late and was undone.", PanelSettings::default().px);
    let overlay = panel.place(&head_of(&eyes), 1.0, image, HostTime::from_millis(0));
    let mut s = Scene { items: vec![wall()], ..Scene::default() };
    let size = [192u32, 160];
    let color_of = |r: &mut Renderer, s: &Scene| {
        let color = r.context().device.create_texture(&wgpu::TextureDescriptor {
            label: Some("eyes"),
            size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 2 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        r.render_stereo(s, eyes, &StereoTarget { color: &color, depth: None, extent: size });
        (0..2).map(|l| read_layer(r, &color, l, size)).collect::<Vec<_>>()
    };
    let bare = color_of(&mut r, &s);
    s.overlays = vec![overlay];
    let with = color_of(&mut r, &s);
    for l in 0..2 {
        let changed: Vec<u32> = (0..size[0] * size[1])
            .filter(|i| {
                let k = *i as usize * 4;
                (0..3).any(|c| bare[l][k + c].abs_diff(with[l][k + c]) > 8)
            })
            .map(|i| i / size[0])
            .collect();
        let n = changed.len();
        let top = changed.iter().filter(|y| **y < size[1] / 2).count();
        eprintln!("eye {l}: the strip changed {n} px, {top} in the top half");
        assert!(n > 300, "eye {l}: the strip shows ({n} px)");
        assert_eq!(top, 0, "eye {l}: nothing in the top half");
    }
}

fn read_layer(r: &Renderer, t: &wgpu::Texture, layer: u32, size: [u32; 2]) -> Vec<u8> {
    let device = &r.context().device;
    let bpr = (size[0] * 4).div_ceil(256) * 256;
    let buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("readback"),
        size: (bpr * size[1]) as u64,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut enc = device.create_command_encoder(&Default::default());
    enc.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture: t,
            mip_level: 0,
            origin: wgpu::Origin3d { x: 0, y: 0, z: layer },
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &buf,
            layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(bpr), rows_per_image: Some(size[1]) },
        },
        wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
    );
    r.context().queue.submit([enc.finish()]);
    buf.slice(..).map_async(wgpu::MapMode::Read, |_| {});
    device.poll(wgpu::PollType::Wait { submission_index: None, timeout: Some(Duration::from_secs(60)) }).expect("poll");
    let data = buf.slice(..).get_mapped_range().expect("mapped");
    let mut out = Vec::with_capacity((size[0] * size[1] * 4) as usize);
    for row in 0..size[1] {
        let s = (row * bpr) as usize;
        out.extend_from_slice(&data[s..s + (size[0] * 4) as usize]);
    }
    out
}

/// Several overlays (render.md 8.2, the menus): each is drawn, in order, so where two overlap the later one shows.
#[test]
fn several_overlays_draw_in_order() {
    use pe_render::scene::{Overlay, OverlayImage};
    let Some(mut r) = renderer(RenderSettings::default()) else { return };
    let cam = Camera::placed(
        WorldPose { pos: Pos::ORIGIN, rot: DQuat::IDENTITY },
        Fov::symmetric(1.0, 16.0 / 9.0),
        DepthRange::DESKTOP,
    );
    let solid = |c: [u8; 3]| Arc::new(OverlayImage { width: 4, height: 4, rgba: [c[0], c[1], c[2], 255].repeat(16) });
    // 1 m ahead: blue on the left half and the middle, green on the middle and the right half.
    let quad = |x: f64, c: [u8; 3]| Overlay {
        radius: None,
        blur: 0.0,
        image: solid(c),
        pose: WorldPose { pos: at([x, 0.0, -1.0]), rot: DQuat::IDENTITY },
        size: [0.4, 0.3],
    };
    let shot = |r: &mut Renderer, overlays: Vec<Overlay>| {
        let s = Scene { items: vec![wall()], overlays, ..Scene::default() };
        r.capture(&s, cam, SIZE).expect("capture").wait(&r.context().device, Duration::from_secs(60)).unwrap()
    };
    let img = shot(&mut r, vec![quad(-0.15, [0, 0, 255]), quad(0.15, [0, 255, 0])]);
    let (left, mid, right) = (px(&img, 110, 90), px(&img, 160, 90), px(&img, 210, 90));
    eprintln!("left {left:?}, middle {mid:?}, right {right:?}");
    assert!(left[2] > 200 && left[1] < 60, "the first overlay, alone on the left: {left:?}");
    assert!(right[1] > 200 && right[2] < 60, "the second overlay, alone on the right: {right:?}");
    assert!(mid[1] > 200 && mid[2] < 60, "the second covers the first where they overlap: {mid:?}");
    // The other order: the first (now green) is under the second (blue).
    let img = shot(&mut r, vec![quad(0.15, [0, 255, 0]), quad(-0.15, [0, 0, 255])]);
    let mid = px(&img, 160, 90);
    assert!(mid[2] > 200 && mid[1] < 60, "order decides: {mid:?}");
}

/// At one metre a 1.4 m strip subtends 70 degrees flat, 80 degrees on a 1 m cylinder.
/// The outside samples distinguish the two. The colour break also checks that texture
/// coordinates run across the whole arc instead of repeating for each strip.
#[test]
fn one_image_follows_the_arc_and_returns_to_flat_in_the_same_slot() {
    use pe_render::scene::{Overlay, OverlayImage};
    let Some(mut r) = renderer(RenderSettings::default()) else { return };
    let cam = Camera::placed(
        WorldPose { pos: Pos::ORIGIN, rot: DQuat::IDENTITY },
        Fov::symmetric(1.0, 16.0 / 9.0),
        DepthRange::DESKTOP,
    );
    let image = Arc::new(OverlayImage {
        width: 64,
        height: 1,
        rgba: [[0, 0, 255, 255].repeat(32), [0, 255, 0, 255].repeat(32)].concat(),
    });
    for radius in [None, Some(1.), None] {
        let panel = Overlay {
            image: image.clone(),
            pose: WorldPose { pos: at([0., 0., -1.]), rot: DQuat::IDENTITY },
            size: [1.4, 0.3],
            radius,
            blur: 0.0,
        };
        let scene = Scene { items: vec![wall()], overlays: vec![panel], ..Scene::default() };
        let img =
            r.capture(&scene, cam, SIZE).expect("capture").wait(&r.context().device, Duration::from_secs(60)).unwrap();
        for (x, channel) in [(30, 2), (290, 1)] {
            let sample = px(&img, x, 90);
            assert_eq!(sample[channel] > 200, radius.is_some(), "{radius:?}, {x}: {sample:?}");
        }
        for x in 60..260 {
            if !(150..170).contains(&x) {
                let channel = if x < 160 { 2 } else { 1 };
                assert!(px(&img, x, 90)[channel] > 200, "{radius:?}, {x}");
            }
        }
    }
}

fn overlay_counts(
    r: &Renderer,
    cam: Camera,
) -> impl Fn(&mut Renderer, Vec<pe_render::scene::Overlay>) -> (u32, u32) + use<> {
    use pe_render::scene::{EyeView, Overlay};
    let tex = r.context().device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: wgpu::Extent3d { width: SIZE[0], height: SIZE[1], depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let view = tex.create_view(&Default::default());
    move |r: &mut Renderer, overlays: Vec<Overlay>| {
        let s = Scene { items: vec![wall()], overlays, ..Scene::default() };
        let eye = EyeView { camera: cam, color: &view, format: wgpu::TextureFormat::Rgba8UnormSrgb, size: SIZE };
        let st = r.render_views(&s, &[eye]);
        (st.overlay_uploads, st.overlay_writes)
    }
}

#[test]
fn the_armillary_coasts_without_uploading_or_rewriting_textures() {
    use pe_render::gnomon::{Arrangement, DialSpec, Glyph, Gnomon, Grip, Node, Place};
    use pe_render::menu::PanelSpec;
    let Some(mut r) = renderer(RenderSettings::default()) else { return };
    let head = WorldPose { pos: Pos::ORIGIN, rot: DQuat::IDENTITY };
    let frame = overlay_counts(&r, Camera::placed(head, Fov::symmetric(1.0, 16. / 9.), DepthRange::DESKTOP));
    let a = Arrangement::WINDOW;
    let anchor = Gnomon::anchor_at(&head, Gnomon::default_rel(&a), 1.);
    let nodes = [
        ("Domains", Glyph::Sessions, Place::Orbit),
        ("Kin", Glyph::People, Place::Orbit),
        ("Configuration", Glyph::Settings, Place::Orbit),
        ("Catch up", Glyph::CatchUp, Place::Aux),
        ("Mic off", Glyph::MicOff, Place::Left),
        ("Close", Glyph::Close, Place::Right),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, (label, glyph, place))| Node { id: i as u32, label: label.into(), glyph, place })
    .collect();
    let dial = DialSpec { nodes, selected: Some(0), alert: None };
    let page = PanelSpec { left: false, title: Some("Domains".into()), buttons: vec![], lines: vec![] };
    let mut dash = Gnomon::new(dial, page, anchor, 1., a);
    for ms in [0, 250, 640, 1300, 2000, 3456, 5020, 9000] {
        dash.advance(HostTime::from_millis(ms), false);
        let plates = dash.overlays((None, None), (None, false), Grip::Plain);
        assert!(plates.len() <= 28);
        let counts = frame(&mut r, plates);
        if ms == 0 {
            assert!(counts.0 > 0);
        } else {
            assert_eq!(counts, (0, 0), "at {ms} ms");
        }
    }
}

/// Overlay textures are reused (the friend test's hover stall, 2026-11-26): an image already shown keeps its texture
/// wherever it moves in the list, a new image of a free slot's size is written into that slot's texture, and only
/// otherwise is a texture made. The written image is the one drawn.
#[test]
fn overlays_keep_their_textures_by_image_then_by_size() {
    use pe_render::scene::{Overlay, OverlayImage};
    let Some(mut r) = renderer(RenderSettings::default()) else { return };
    let cam = Camera::placed(
        WorldPose { pos: Pos::ORIGIN, rot: DQuat::IDENTITY },
        Fov::symmetric(1.0, 16.0 / 9.0),
        DepthRange::DESKTOP,
    );
    let solid = |n: u32, c: [u8; 3]| {
        Arc::new(OverlayImage { width: n, height: n, rgba: [c[0], c[1], c[2], 255].repeat((n * n) as usize) })
    };
    let quad = |image: &Arc<OverlayImage>, x: f64| Overlay {
        radius: None,
        blur: 0.0,
        image: image.clone(),
        pose: WorldPose { pos: at([x, 0.0, -1.0]), rot: DQuat::IDENTITY },
        size: [0.2, 0.2],
    };
    let frame = overlay_counts(&r, cam);
    let (blue, green, cursor, red) =
        (solid(4, [0, 0, 255]), solid(4, [0, 255, 0]), solid(8, [255, 255, 255]), solid(4, [255, 0, 0]));
    assert_eq!(frame(&mut r, vec![quad(&blue, -0.25), quad(&green, 0.25)]), (2, 0), "two new textures");
    assert_eq!(frame(&mut r, vec![quad(&blue, -0.25), quad(&green, 0.25)]), (0, 0), "the same images: nothing");
    // A cursor comes in first: the two keep their textures, though their places in the list moved.
    let three = vec![quad(&cursor, 0.0), quad(&blue, -0.25), quad(&green, 0.25)];
    assert_eq!(frame(&mut r, three), (1, 0), "only the cursor is new");
    // The cursor goes and the green panel changes (a hover): written into the free 4x4 texture, the green one's.
    assert_eq!(frame(&mut r, vec![quad(&blue, -0.25), quad(&red, 0.25)]), (0, 1), "written in place");
    let s = Scene { items: vec![wall()], overlays: vec![quad(&blue, -0.25), quad(&red, 0.25)], ..Scene::default() };
    let img = r.capture(&s, cam, SIZE).expect("capture").wait(&r.context().device, Duration::from_secs(60)).unwrap();
    let (left, right) = (px(&img, 160 - 41, 90), px(&img, 160 + 41, 90));
    eprintln!("left {left:?}, right {right:?}");
    assert!(left[2] > 200 && left[0] < 60, "blue stays on the left: {left:?}");
    assert!(right[0] > 200 && right[1] < 60, "the written texture shows red, not the old green: {right:?}");
}

/// A page of the menu with nothing on it: only what it does to the world behind it shows.
fn clear_page(size: [f32; 2], blur: f32) -> pe_render::scene::Overlay {
    pe_render::scene::Overlay {
        radius: None,
        blur,
        image: Arc::new(pe_render::scene::OverlayImage { width: 4, height: 4, rgba: vec![0; 64] }),
        pose: WorldPose { pos: at([0.0, 0.0, -1.0]), rot: DQuat::IDENTITY },
        size,
    }
}

/// The red wall, its right half covered by a green one: a sharp upright edge at x = 0.
fn two_walls() -> Vec<DrawItem> {
    let half = Shape::Box { half_extents: [10.0, 20.0, 0.1] };
    vec![wall(), item(2, at([10.0, 0.0, -4.9]), half, [0.05, 0.8, 0.05])]
}

fn desktop_camera() -> Camera {
    Camera::placed(
        WorldPose { pos: Pos::ORIGIN, rot: DQuat::IDENTITY },
        Fov::symmetric(1.0, 16.0 / 9.0),
        DepthRange::DESKTOP,
    )
}

fn shot(r: &mut TestRenderer, s: &Scene) -> Image {
    r.capture(s, desktop_camera(), SIZE).expect("capture").wait(&r.context().device, Duration::from_secs(60)).unwrap()
}

/// How many pixels of `row`, pixels from left to right, lie between red and green (the front wall's shadow on the other is
/// fainter than what counts).
fn between(row: &[[u8; 4]]) -> usize {
    let (first, last) = (row[0][1] as i32, row[row.len() - 1][1] as i32);
    let mixed = |p: &&[u8; 4]| (p[1] as i32 - first).abs() > 20 && (p[1] as i32 - last).abs() > 20;
    row.iter().filter(mixed).count()
}

/// The user, 2026-12-22: a blur behind the menu. The world's sharp edge is soft behind the page and stays where it was,
/// nothing outside the page changes, and the patch has no edge of its own.
#[test]
fn a_page_blurs_the_world_behind_it_and_nothing_else() {
    let Some(mut r) = renderer(RenderSettings::default()) else { return };
    let scene = |blur| Scene { items: two_walls(), overlays: vec![clear_page([0.9, 0.5], blur)], ..Scene::default() };
    let (sharp, soft) = (shot(&mut r, &scene(0.0)), shot(&mut r, &scene(1.0)));
    let row = |img: &Image, y| -> Vec<[u8; 4]> { (110..210).map(|x| px(img, x, y)).collect() };
    let (a, b) = (row(&sharp, 90), row(&soft, 90));
    eprintln!("mixed pixels across the edge: {} sharp, {} blurred", between(&a), between(&b));
    assert!(between(&a) <= 2, "{a:?}");
    assert!(between(&b) >= 20, "{b:?}");
    // The edge doesn't move: as far to its left as to its right, half of the way.
    let green = |x: u32| px(&soft, x, 90)[1] as f32;
    let linear = |v: f32| (v / 255.0).powf(2.2);
    let half = (linear(green(115)) + linear(green(205))) / 2.0;
    let crossing = (115..205).find(|&x| linear(green(x)) >= half).unwrap();
    assert!((158..=162).contains(&crossing), "the blurred edge is at {crossing}, not 160");
    // The page is 0.9 m by 0.5 m at 1 m: 148 pixels wide and 82 high, so x 86 to 234 and y 49 to 131.
    let mut changed = 0;
    for y in 0..SIZE[1] {
        for x in 0..SIZE[0] {
            let (p, q) = (px(&sharp, x, y), px(&soft, x, y));
            let most = (0..3).map(|k| p[k].abs_diff(q[k])).max().unwrap();
            if !(85..236).contains(&x) || !(48..133).contains(&y) {
                assert_eq!(p, q, "outside the page at {x}, {y}");
            }
            // The walls are plain but for the light on them, so where the blur can't reach their edge (it reads 56 pixels
            // far) a patch shows only if it is wrong.
            if !(100..220).contains(&x) {
                assert!(most <= 3, "the patch shows at {x}, {y}: {p:?} to {q:?}");
            }
            changed += (most > 8) as u32;
        }
    }
    assert!(changed > 1000, "{changed}");
    // Along the world's edge the blur comes in softly at the page's top: no row jumps from sharp to blurred.
    let depth = |y| px(&soft, 156, y)[1] as i32 - px(&sharp, 156, y)[1] as i32;
    let steps: Vec<i32> = (44..90).map(depth).collect();
    let jump = steps.windows(2).map(|w| (w[1] - w[0]).abs()).max().unwrap();
    assert!(steps[45] > 40 && jump < steps[45] / 3, "{steps:?}");
}

/// What the graphics card keeps is behind the page too: blurred, it looks as the same things drawn anew.
#[test]
fn what_is_kept_is_blurred_as_well() {
    let Some(mut r) = renderer(RenderSettings::default()) else { return };
    let page = || vec![clear_page([0.9, 0.5], 1.0)];
    let listed = shot(&mut r, &Scene { items: two_walls(), overlays: page(), ..Scene::default() });
    let kept = two_walls()
        .into_iter()
        .map(|it| (it.id, Kept::from(KeptObject { item: Some(it), ..Default::default() })))
        .collect();
    let kept = shot(&mut r, &Scene { kept, overlays: page(), ..Scene::default() });
    let row: Vec<[u8; 4]> = (110..210).map(|x| px(&kept, x, 90)).collect();
    assert!(between(&row) >= 20, "{row:?}");
    let most = listed.rgba.iter().zip(&kept.rgba).map(|(a, b)| a.abs_diff(*b)).max();
    assert!(most <= Some(3), "a pixel is {most:?} levels off");
}

/// A fox with its feet at `feet`, its hands at these places from there.
fn fox(feet: [f64; 3], hands: [[f32; 3]; 2], near_clip: f32) -> AvatarItem {
    const ID: [f32; 4] = [0.0, 0.0, 0.0, 1.0];
    let asset = AvatarAsset::fox();
    let open = Some(fingers_from_grip(0.0));
    let input = FoxInput {
        time: 1.0,
        feet: [0.0; 3],
        moved: [0.0; 3],
        velocity: [0.0; 3],
        head: Some(([0.0, 1.6, 0.0], ID)),
        hands: hands.map(|h| Some((h, ID))),
        hide_head: near_clip > 0.0,
        fingers: [open, open],
        palms: [None, None],
        eyes_shut: 0.0,
    };
    let mut pose = FoxPose::default();
    FoxDriver::default().pose(asset, &FoxRig::of(asset).expect("the rig"), &input, &mut pose);
    AvatarItem { origin: at(feet), pose, palette: 0, near_clip }
}

/// The own hand in front of a page is as sharp as without the blur, edges and all, and nothing of it smears the world
/// behind. Another player's fox in the same place belongs to that world.
#[test]
fn the_own_hands_stay_sharp_in_front_of_a_page() {
    let Some(mut r) = renderer(RenderSettings::default()) else { return };
    let mut differ = |near_clip, blur| {
        let mut s = Scene { overlays: vec![clear_page([0.9, 0.5], blur)], ..Scene::default() };
        s.environment.ambient = [0.5; 3];
        let bare = shot(&mut r, &s);
        // The eyes at the height of the hands, 45 cm behind them.
        s.avatars = vec![fox([0.0, -1.35, 0.0], [[-0.12, 1.35, -0.45], [0.12, 1.35, -0.45]], near_clip)];
        let with = shot(&mut r, &s);
        s.overlays[0].blur = 0.0;
        let sharp = shot(&mut r, &s);
        let count = |a: &Image, b: &Image| {
            let far = |(p, q): &(&[u8], &[u8])| p.iter().zip(*q).any(|(x, y)| x.abs_diff(*y) > 3);
            a.rgba.chunks(4).zip(b.rgba.chunks(4)).filter(far).count()
        };
        (count(&with, &bare), count(&with, &sharp))
    };
    let (covers, blurred) = differ(OWN_NEAR_CLIP, 1.0);
    assert!(covers > 1000 && blurred == 0, "the own hands: {covers} pixels, {blurred} of them blurred");
    let (covers, blurred) = differ(0.0, 1.0);
    assert!(covers > 1000 && blurred > 500, "another's: {covers} pixels, {blurred} of them blurred");
}

/// A white image on every face.
struct White;

impl FaceSource for White {
    fn face(&self, _: &Face) -> Option<Arc<FaceImage>> {
        FaceImage::new(8, 8, [255; 256].to_vec(), 8).map(Arc::new)
    }
}

/// Everything of the world is behind a page, blurred: another player, a picture on an object, a held thing's ghost, and
/// what is so far away that one model stands in for all of it. What is kept has its own test above.
#[test]
fn everything_of_the_world_is_blurred_behind_a_page() {
    let Some(mut r) = renderer(RenderSettings::default()) else { return };
    r.set_face_source(Arc::new(White));
    let ball = |x| item(1, at([x, 0.0, -3.0]), Shape::Sphere { radius: 0.3 }, [0.7, 0.1, 0.1]);
    let ghost = DrawItem { ghost: Some((ball(0.5).pose, 0.9)), ..ball(-0.5) };
    let shows = Shows::Picture { file: BlobRef(Hash([1; 32])), both_sides: false };
    let picture = FaceItem {
        face: Arc::new(Face { shows, size: [1.0; 2], lift: 0.0, take: None, by: MemberKey([0; 32]) }),
        pose: WorldPose { pos: at([0.0, 0.0, -3.0]), rot: DQuat::IDENTITY },
        size: [1.0; 2],
        front: false,
    };
    // 36 boxes in one cell of 16 m, 40 m away.
    let tower = (0..36u32).map(|k| {
        let p = at([f64::from(k % 6) * 1.2 + 1.0, f64::from(k / 6) * 1.2 + 1.0, -40.0]);
        let it = item(10 + u128::from(k), p, Shape::Box { half_extents: [0.55; 3] }, [0.1, 0.1, 0.6]);
        (it.id, Kept::from(KeptObject { item: Some(it), ..Default::default() }))
    });
    let empty = Scene::default;
    let things = [
        (
            "a fox",
            empty(),
            Scene { avatars: vec![fox([0.0, -1.0, -3.0], [[-0.3, 1.0, 0.0], [0.3, 1.0, 0.0]], 0.0)], ..empty() },
        ),
        ("a ghost", Scene { items: vec![ball(-0.5)], ..empty() }, Scene { items: vec![ghost], ..empty() }),
        ("a picture", empty(), Scene { faces: vec![picture], ..empty() }),
        ("a far tower", empty(), Scene { kept: tower.collect(), ..empty() }),
    ];
    // The largest difference between two pixels side by side, well inside the page.
    let step = |img: &Image| {
        let pairs = (58..122).flat_map(|y| (95..225).map(move |x| (x, y)));
        pairs
            .map(|(x, y)| (0..3).map(|k| px(img, x, y)[k].abs_diff(px(img, x + 1, y)[k])).max().unwrap())
            .max()
            .unwrap()
    };
    for (what, without, with) in things {
        let mut draw = |mut s: Scene, blur| {
            s.environment.ambient = [0.5; 3];
            s.overlays = vec![clear_page([0.9, 0.5], blur)];
            let until = std::time::Instant::now() + Duration::from_secs(60);
            loop {
                let ready = r.at_rest();
                let img = shot(&mut r, &s);
                if ready && r.at_rest() {
                    return img;
                }
                assert!(std::time::Instant::now() < until, "{what}: its simpler model is never made");
            }
        };
        let (sharp, soft) = (draw(with.clone(), 0.0), draw(with, 1.0));
        let bare = draw(without, 1.0);
        let there = soft.rgba.iter().zip(&bare.rgba).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
        let (hard, soft) = (step(&sharp), step(&soft));
        eprintln!("{what}: steps of {hard} sharp and {soft} blurred, {there} from without it");
        assert!(there >= 12, "{what} isn't behind the page: {there}");
        assert!(hard >= 40 && soft <= hard / 4, "{what} is sharp behind the page: {soft} of {hard}");
    }
}

/// What belongs to the menu stays sharp, whichever is drawn first, and so does what is in the player's hand.
#[test]
fn the_blur_lies_under_every_overlay_and_the_front_items() {
    let Some(mut r) = renderer(RenderSettings::default()) else { return };
    let ray = pe_render::scene::Overlay {
        image: Arc::new(pe_render::scene::OverlayImage { width: 4, height: 4, rgba: [0, 0, 255, 255].repeat(16) }),
        size: [0.02, 0.4],
        pose: WorldPose { pos: at([-0.15, 0.0, -1.0]), rot: DQuat::IDENTITY },
        ..clear_page([0.0; 2], 0.0)
    };
    let page = clear_page([0.9, 0.5], 1.0);
    let mut s = Scene { items: two_walls(), overlays: vec![ray.clone(), page.clone()], ..Scene::default() };
    s.front.push(item(3, at([0.1, 0.0, -0.5]), Shape::Sphere { radius: 0.02 }, [0.1, 0.1, 0.9]));
    let first = shot(&mut r, &s);
    s.overlays = vec![page, ray];
    assert_eq!(first, shot(&mut r, &s), "a ray drawn before the page is as sharp as one drawn after it");
    let (on_ray, on_ball) = (px(&first, 135, 90), px(&first, 193, 90));
    assert!(on_ray[2] > 240 && on_ray[0] < 10, "{on_ray:?}");
    assert!(on_ball[2] > 200 && on_ball[1] < 120, "{on_ball:?}");
}

/// Without MSAA the world's picture can't be read back: the page still draws, with the world sharp behind it.
#[test]
fn without_msaa_a_page_draws_and_blurs_nothing() {
    let Some(mut r) = renderer(RenderSettings { msaa: 1, ..Default::default() }) else { return };
    let scene = |blur| Scene { items: two_walls(), overlays: vec![clear_page([0.9, 0.5], blur)], ..Scene::default() };
    assert_eq!(shot(&mut r, &scene(0.0)), shot(&mut r, &scene(1.0)));
}

/// Each eye blurs its own picture, in one pass for both where the device can (the real card with
/// PE_RENDER_TEST_HARDWARE=1, as stereo.rs) or in one each. Only a part of the target is drawn, as the render scale
/// does, and nothing from the rest of it reaches a page at the picture's edge.
#[test]
fn both_eyes_blur_their_own_picture_up_to_the_drawn_edge() {
    let hardware = std::env::var_os("PE_RENDER_TEST_HARDWARE").is_some_and(|v| v == "1");
    let choice = if hardware { AdapterChoice::Any } else { AdapterChoice::SoftwareOnly };
    let Some(mut r) = TestRenderer::new(choice, RenderSettings::default()) else { return };
    println!("one pass for both eyes: {}", r.multiview_available(r.settings().msaa));
    let fov = Fov { left: -0.8, right: 0.8, up: 0.8, down: -0.8 };
    // Far apart, so that the wall's edge is at another place in each eye.
    let eye = |x: f64| Camera::placed(WorldPose { pos: at([x, 0.0, 0.0]), rot: DQuat::IDENTITY }, fov, DepthRange::VR);
    let eyes = [eye(-0.5), eye(0.5)];
    let (size, extent) = ([260u32, 250], [200u32, 197]);
    let color = r.context().device.create_texture(&wgpu::TextureDescriptor {
        label: Some("eyes"),
        size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 2 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let mut draw = |blur: f32| -> [Vec<u8>; 2] {
        // Wider and higher than the view: the patch reaches every edge of the picture.
        let s = Scene { items: two_walls(), overlays: vec![clear_page([8.0, 8.0], blur)], ..Scene::default() };
        r.render_stereo(&s, eyes, &StereoTarget { color: &color, depth: None, extent });
        [0, 1].map(|layer| read_layer(&r, &color, layer, size))
    };
    let (sharp, soft) = (draw(0.0), draw(1.0));
    let mut edges = Vec::new();
    for e in 0..2 {
        let at = |img: &[u8], x: u32, y: u32| -> [u8; 4] {
            let i = ((y * size[0] + x) * 4) as usize;
            img[i..i + 4].try_into().unwrap()
        };
        let row = |img: &[u8]| -> Vec<[u8; 4]> { (0..extent[0]).map(|x| at(img, x, 98)).collect() };
        let (a, b) = (row(&sharp[e]), row(&soft[e]));
        assert!(between(&a) <= 2 && between(&b) >= 20, "eye {e}: {} and {}", between(&a), between(&b));
        let edge = |row: &[[u8; 4]]| row.iter().position(|p| p[1] > p[0]).unwrap() as u32;
        edges.push(edge(&a));
        assert!(edge(&a).abs_diff(edge(&b)) <= 6, "eye {e}: the edge at {}, blurred at {}", edge(&a), edge(&b));
        // Up to the picture's last pixel, a blurred one lies within the range of the sharp ones it is made from, all of
        // the drawn part and at most 56 pixels away.
        for y in [0, 98, extent[1] - 1] {
            for x in (0..extent[0]).step_by(3).chain([extent[0] - 1]) {
                let (mut low, mut high) = ([255; 3], [0; 3]);
                for v in y.saturating_sub(60)..(y + 61).min(extent[1]) {
                    for u in x.saturating_sub(60)..(x + 61).min(extent[0]) {
                        let p = at(&sharp[e], u, v);
                        for k in 0..3 {
                            (low[k], high[k]) = (p[k].min(low[k]), p[k].max(high[k]));
                        }
                    }
                }
                let q = at(&soft[e], x, y);
                let within = (0..3).all(|k| q[k] >= low[k].saturating_sub(2) && q[k] <= high[k].saturating_add(2));
                assert!(within, "eye {e} at {x}, {y}: {q:?}, not {low:?} to {high:?}");
            }
        }
    }
    assert!(edges[0].abs_diff(edges[1]) > 15, "each eye's own picture: {edges:?}");
}
