//! render.md 8.5 on a software adapter: the fox draws skinned, in its palette, where its origin is (taken from the
//! anchor in f64: the same picture a megametre out), an unposed fox draws nothing, and a hidden head is not drawn.
//! Like gpu.rs, these never draw on the user's GPU and pass (reporting themselves skipped) where there is no software
//! adapter.

use std::time::Duration;

use glam::DQuat;
use pe_render::avatar::AvatarAsset;
use pe_render::camera::{Camera, DepthRange, Fov};
use pe_render::capture::Image;
use pe_render::fox::{FoxDriver, FoxInput, FoxPose, FoxRig, fingers_from_grip};

const ID: [f32; 4] = [0.0, 0.0, 0.0, 1.0];
use pe_render::gpu::AdapterChoice;
use pe_render::pose::WorldPose;
use pe_render::scene::{DEFAULT_APPEARANCE, DrawItem, RenderSettings, Renderer, Scene};
use pe_render::skin::AvatarItem;
use pe_render::testing::TestRenderer;
use pe_seams::{ObjectId, Offset, Pos, Shape};

const SIZE: [u32; 2] = [256, 144];

#[track_caller]
fn renderer() -> Option<TestRenderer> {
    TestRenderer::new(AdapterChoice::SoftwareOnly, RenderSettings::default())
}

fn at(d: [f64; 3]) -> Pos {
    Pos::ORIGIN.checked_add(Offset(d)).unwrap()
}

/// At `eye`, looking down -z.
fn camera(eye: [f64; 3]) -> Camera {
    Camera::placed(
        WorldPose { pos: at(eye), rot: DQuat::IDENTITY },
        Fov::symmetric(1.0, SIZE[0] as f32 / SIZE[1] as f32),
        DepthRange::DESKTOP,
    )
}

fn capture(r: &mut Renderer, s: &Scene, eye: [f64; 3]) -> Image {
    let p = r.capture(s, camera(eye), SIZE).expect("capture");
    p.wait(&r.context().device, Duration::from_secs(60)).expect("readback")
}

/// The fox standing, at rest in its idle clip, its head hidden or not.
fn posed(hide_head: bool) -> FoxPose {
    let fox = AvatarAsset::fox();
    let rig = FoxRig::of(fox).expect("the rig");
    let mut p = FoxPose::default();
    let input = FoxInput {
        time: 1.0,
        feet: [0.0; 3],
        moved: [0.0; 3],
        velocity: [0.0; 3],
        head: None,
        hands: [None, None],
        hide_head,
        fingers: [None, None],
        palms: [None, None],
        eyes_shut: 0.0,
    };
    FoxDriver::default().pose(fox, &rig, &input, &mut p);
    p
}

/// A scene with one fox whose feet are 0.9 m below and 4 m ahead of `eye`.
fn scene(eye: [f64; 3], pose: FoxPose, palette: u32) -> Scene {
    let mut s = Scene::default();
    s.environment.ambient = [0.5; 3];
    s.avatars.push(AvatarItem { origin: at([eye[0], eye[1] - 0.9, eye[2] - 4.0]), pose, palette, near_clip: 0.0 });
    s
}

/// Pixels that differ from `sky` by more than `by` in any channel.
fn covered(img: &Image, sky: &Image, by: u8) -> usize {
    img.rgba
        .chunks(4)
        .zip(sky.rgba.chunks(4))
        .filter(|(a, b)| a.iter().zip(*b).any(|(x, y)| x.abs_diff(*y) > by))
        .count()
}

fn largest_difference(a: &Image, b: &Image) -> u8 {
    a.rgba.iter().zip(&b.rgba).map(|(x, y)| x.abs_diff(*y)).max().unwrap_or(0)
}

/// The paw closes: the same fox, hands forward, drawn with an open hand and a fist, seen up close from in front.
#[test]
fn a_fist_draws_closed() {
    let Some(mut r) = renderer() else { return };
    let fox = AvatarAsset::fox();
    let rig = FoxRig::of(fox).expect("the rig");
    let hands = [Some(([-0.25, 1.1, -0.35], ID)), Some(([0.25, 1.1, -0.35], ID))];
    let posed_with = |grip: f32| {
        let f = Some(fingers_from_grip(grip));
        let input = FoxInput {
            time: 1.0,
            feet: [0.0; 3],
            moved: [0.0; 3],
            velocity: [0.0; 3],
            head: Some(([0.0, 1.6, 0.0], ID)),
            hands,
            hide_head: false,
            fingers: [f, f],
            palms: [None, None],
            eyes_shut: 0.0,
        };
        let mut p = FoxPose::default();
        FoxDriver::default().pose(fox, &rig, &input, &mut p);
        p
    };
    // 0.6 m in front of the hands, looking back at them (+Z).
    let cam = Camera::placed(
        WorldPose { pos: at([0.0, 1.1, -0.95]), rot: DQuat::from_rotation_y(std::f64::consts::PI) },
        Fov::symmetric(1.0, SIZE[0] as f32 / SIZE[1] as f32),
        DepthRange::DESKTOP,
    );
    let shot = |r: &mut Renderer, grip: f32| {
        let mut s = Scene::default();
        s.environment.ambient = [0.5; 3];
        s.avatars.push(AvatarItem { origin: at([0.0; 3]), pose: posed_with(grip), palette: 0, near_clip: 0.0 });
        r.capture(&s, cam, SIZE).expect("capture").wait(&r.context().device, Duration::from_secs(60)).expect("readback")
    };
    let (open, fist) = (shot(&mut r, 0.0), shot(&mut r, 1.0));
    let changed = covered(&fist, &open, 8);
    assert!(changed > 200, "the fist changes only {changed} px");
}

#[test]
fn the_fox_draws_skinned_in_its_palette() {
    let Some(mut r) = renderer() else { return };
    let empty = capture(&mut r, &Scene::default(), [0.0; 3]);
    let fox = capture(&mut r, &scene([0.0; 3], posed(false), 0), [0.0; 3]);
    let n = covered(&fox, &empty, 2);
    // A 1.8 m figure at 4 m fills a few hundred pixels of this frame (vertical fov 1 rad: ~33 px per metre).
    assert!(n > 300 && n < 5_000, "{n} pixels covered");
    // Another palette: the same pixels covered, some in another colour.
    let other = capture(&mut r, &scene([0.0; 3], posed(false), 3), [0.0; 3]);
    // (A colour near the sky's at an edge can count differently: within 2 %.)
    let m = covered(&other, &empty, 2);
    assert!(m.abs_diff(n) * 50 <= n, "{m} pixels covered in palette 3, {n} in palette 0");
    assert!(largest_difference(&fox, &other) > 10, "palettes 0 and 3 drew the same colours");
    // A palette past the last wraps (never reads past the colours).
    let wrapped = capture(&mut r, &scene([0.0; 3], posed(false), 3 + 7), [0.0; 3]);
    assert_eq!(largest_difference(&other, &wrapped), 0);
}

/// The fox casts its shadow: a fox out of view, lit from the side, darkens the floor in view (the shadow pass's draw).
#[test]
fn the_fox_casts_a_shadow() {
    let Some(mut r) = renderer() else { return };
    let floor = |s: &mut Scene| {
        s.environment.ambient = [0.2; 3];
        s.environment.key_dir = [-1.0, -1.0, 0.0];
        s.items.push(DrawItem {
            id: ObjectId::from_u128(1),
            pose: WorldPose { pos: at([0.0, -0.05, 0.0]), rot: DQuat::IDENTITY },
            scale: [1.0; 3],
            shape: Shape::Box { half_extents: [4.0, 0.05, 4.0] },
            appearance: DEFAULT_APPEARANCE,
            radius: 5.7,
            outline: None,
            ghost: None,
        });
    };
    // 4 m above the floor looking straight down: the floor in view spans about 1.8 m either side in x. The fox
    // stands at x 2.5, out of view; the light falls at 45 degrees toward -x, so its shadow reaches x 0.7.
    let cam = Camera::placed(
        WorldPose { pos: at([0.0, 4.0, 0.0]), rot: DQuat::from_rotation_x(-std::f64::consts::FRAC_PI_2) },
        Fov::symmetric(0.5, SIZE[0] as f32 / SIZE[1] as f32),
        DepthRange::DESKTOP,
    );
    let shot = |r: &mut Renderer, s: &Scene| {
        r.capture(s, cam, SIZE).expect("capture").wait(&r.context().device, Duration::from_secs(60)).expect("readback")
    };
    let mut bare = Scene::default();
    floor(&mut bare);
    let mut with = Scene::default();
    floor(&mut with);
    with.avatars.push(AvatarItem { origin: at([2.5, 0.0, 0.0]), pose: posed(false), palette: 0, near_clip: 0.0 });
    let (a, b) = (shot(&mut r, &bare), shot(&mut r, &with));
    let darker = a.rgba.chunks(4).zip(b.rgba.chunks(4)).filter(|(x, y)| (x[0] as i32 - y[0] as i32) > 8).count();
    let lighter = a.rgba.chunks(4).zip(b.rgba.chunks(4)).filter(|(x, y)| (y[0] as i32 - x[0] as i32) > 8).count();
    assert!(darker > 100, "the fox's shadow darkens only {darker} px of the floor");
    assert_eq!(lighter, 0, "nothing in view is lighter: the fox itself is out of view");
}

#[test]
fn an_unposed_fox_draws_nothing() {
    let Some(mut r) = renderer() else { return };
    let empty = capture(&mut r, &Scene::default(), [0.0; 3]);
    let unposed = capture(&mut r, &scene([0.0; 3], FoxPose::default(), 0), [0.0; 3]);
    assert_eq!(largest_difference(&empty, &unposed), 0);
}

#[test]
fn a_hidden_head_is_not_drawn() {
    let Some(mut r) = renderer() else { return };
    let empty = capture(&mut r, &Scene::default(), [0.0; 3]);
    let whole = covered(&capture(&mut r, &scene([0.0; 3], posed(false), 0), [0.0; 3]), &empty, 2);
    let headless = covered(&capture(&mut r, &scene([0.0; 3], posed(true), 0), [0.0; 3]), &empty, 2);
    // The head and ears are a fair part of a fox seen from behind.
    assert!(headless + 20 < whole, "headless {headless}, whole {whole}");
}

#[test]
fn a_megametre_out_the_fox_is_the_same_picture() {
    let Some(mut r) = renderer() else { return };
    let near = capture(&mut r, &scene([0.0; 3], posed(false), 0), [0.0; 3]);
    let far_eye = [1.0e6, 2.0e3, -3.0e6];
    let far = capture(&mut r, &scene(far_eye, posed(false), 0), far_eye);
    // Only the anchor-relative offset reaches the GPU: f32 at a megametre would be off by a decimetre.
    assert!(largest_difference(&near, &far) <= 2, "differs by {}", largest_difference(&near, &far));
}

/// The own fox in a headset (12-21 point 1c): with the eye at its neck looking down, its collar and clasp, a few
/// centimetres to 25 cm away, block the view. Drawn with a near clip, they are gone, and the body farther than that
/// (the legs, the torso and the cloak's lining) is still drawn.
#[test]
fn the_own_fox_draws_nothing_near_the_eye() {
    let Some(mut r) = renderer() else { return };
    let cam = Camera::placed(
        WorldPose { pos: at([0.0, 1.62, -0.06]), rot: DQuat::from_rotation_x(-1.2) },
        Fov::symmetric(1.4, SIZE[0] as f32 / SIZE[1] as f32),
        DepthRange::VR,
    );
    let shot = |r: &mut Renderer, s: &Scene| {
        r.capture(s, cam, SIZE).expect("capture").wait(&r.context().device, Duration::from_secs(60)).expect("readback")
    };
    let empty = shot(&mut r, &Scene::default());
    let with = |near_clip: f32| {
        let mut s = Scene::default();
        s.environment.ambient = [0.5; 3];
        s.avatars.push(AvatarItem { origin: at([0.0; 3]), pose: posed(true), palette: 0, near_clip });
        s
    };
    // The mantle's blue and the clasp's gold in palette 0; the lining is tan and the fur dark.
    let collar = |img: &Image| {
        let blue_or_gold = |p: &&[u8]| {
            let [r, g, b] = [p[0] as i32, p[1] as i32, p[2] as i32];
            (b > r + 50 && b > g + 40) || r > b + 70
        };
        img.rgba.chunks(4).filter(blue_or_gold).count()
    };
    let (whole, clipped) = (shot(&mut r, &with(0.0)), shot(&mut r, &with(0.25)));
    let all = (SIZE[0] * SIZE[1]) as usize;
    let (before, after, body) = (collar(&whole), collar(&clipped), covered(&clipped, &empty, 2));
    eprintln!("of {all} px: collar {before} unclipped, {after} clipped; body {body} clipped");
    assert!(before > all / 10, "unclipped, the collar is in the view: {before} of {all} px");
    assert!(after * 50 < before, "clipped, the collar is gone: {after} px left of {before}");
    assert!(body > all / 20, "clipped, the body farther away is still drawn: {body} of {all} px");
}

/// The near clip leaves the own hands alone: a paw 15 cm from the eye is drawn whole, not dissolved (the user's
/// verisimilitude rule).
#[test]
fn the_own_hand_is_drawn_close_to_the_eye() {
    let Some(mut r) = renderer() else { return };
    let eye = [0.0, 1.7, 0.0];
    let fox = AvatarAsset::fox();
    let rig = FoxRig::of(fox).expect("the rig");
    let mut pose = FoxPose::default();
    // The left hand upright ahead of the eye, its fingers up and its palm to the eye (the grip's -Y to +Y, +X to +Z).
    let half = std::f32::consts::FRAC_1_SQRT_2;
    let input = FoxInput {
        time: 1.0,
        feet: [0.0; 3],
        moved: [0.0; 3],
        velocity: [0.0; 3],
        head: Some(([0.0, 1.7, 0.0], ID)),
        hands: [Some(([0.0, 1.7, -0.15], [half, 0.0, half, 0.0])), None],
        hide_head: true,
        fingers: [None, None],
        palms: [None, None],
        eyes_shut: 0.0,
    };
    FoxDriver::default().pose(fox, &rig, &input, &mut pose);
    let mut shot = |near_clip: Option<f32>| {
        let mut s = Scene::default();
        s.environment.ambient = [0.5; 3];
        if let Some(near_clip) = near_clip {
            s.avatars.push(AvatarItem { origin: at([0.0; 3]), pose: pose.clone(), palette: 0, near_clip });
        }
        capture(&mut r, &s, eye)
    };
    let (empty, clipped) = (shot(None), shot(Some(0.25)));
    let left = covered(&clipped, &empty, 2);
    let all = (SIZE[0] * SIZE[1]) as usize;
    assert!(left > all / 20, "the near clip took the paw: {left} of {all} px left");
}
