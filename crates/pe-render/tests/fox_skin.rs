//! render.md 8.5 on a software adapter: the fox draws skinned, in its palette, where its origin is (taken from the
//! anchor in f64: the same picture a megametre out), an unposed fox draws nothing, and the player's own fox is
//! drawn without its head and with nothing of it in their eyes.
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

/// The fox standing, at rest in its idle clip.
fn posed() -> FoxPose {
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
    s.avatars.push(AvatarItem {
        origin: at([eye[0], eye[1] - 0.9, eye[2] - 4.0]),
        pose,
        palette,
        own: false,
        share: 1.0,
        leaves: false,
    });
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
        s.avatars.push(AvatarItem {
            origin: at([0.0; 3]),
            pose: posed_with(grip),
            palette: 0,
            own: false,
            share: 1.0,
            leaves: false,
        });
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
    let fox = capture(&mut r, &scene([0.0; 3], posed(), 0), [0.0; 3]);
    let n = covered(&fox, &empty, 2);
    // A 1.8 m figure at 4 m fills a few hundred pixels of this frame (vertical fov 1 rad: ~33 px per metre).
    assert!(n > 300 && n < 5_000, "{n} pixels covered");
    // Another palette: the same pixels covered, some in another colour.
    let other = capture(&mut r, &scene([0.0; 3], posed(), 3), [0.0; 3]);
    // (A colour near the sky's at an edge can count differently: within 2 %.)
    let m = covered(&other, &empty, 2);
    assert!(m.abs_diff(n) * 50 <= n, "{m} pixels covered in palette 3, {n} in palette 0");
    assert!(largest_difference(&fox, &other) > 10, "palettes 0 and 3 drew the same colours");
    // A palette past the last wraps (never reads past the colours).
    let wrapped = capture(&mut r, &scene([0.0; 3], posed(), 3 + 7), [0.0; 3]);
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
            material: None,
            radius: 5.7,
            outline: None,
            ghost: None,
            shadows: true,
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
    with.avatars.push(AvatarItem {
        origin: at([2.5, 0.0, 0.0]),
        pose: posed(),
        palette: 0,
        own: false,
        share: 1.0,
        leaves: false,
    });
    let (a, b) = (shot(&mut r, &bare), shot(&mut r, &with));
    let darker = a.rgba.chunks(4).zip(b.rgba.chunks(4)).filter(|(x, y)| (x[0] as i32 - y[0] as i32) > 8).count();
    let lighter = a.rgba.chunks(4).zip(b.rgba.chunks(4)).filter(|(x, y)| (y[0] as i32 - x[0] as i32) > 8).count();
    assert!(darker > 100, "the fox's shadow darkens only {darker} px of the floor");
    assert_eq!(lighter, 0, "nothing in view is lighter: the fox itself is out of view");
}

/// A player's fox thins out pixel by pixel as they come or go with their place, and its shadow with it. Where fades are off
/// it is all there, and one whose player is gone isn't.
#[test]
fn a_fox_fades_with_its_place() {
    let floor = DrawItem {
        id: ObjectId::from_u128(1),
        pose: WorldPose { pos: at([0.0, -2.15, -4.0]), rot: DQuat::IDENTITY },
        scale: [1.0; 3],
        shape: Shape::Box { half_extents: [6.0, 0.05, 3.0] },
        appearance: DEFAULT_APPEARANCE,
        material: None,
        radius: 7.0,
        outline: None,
        ghost: None,
        shadows: true,
    };
    // The camera is above the fox's head and the light low from the left: a long shadow on the floor, seen from above.
    let with = |foxes: &[(f32, bool)]| {
        let mut s = Scene::default();
        s.environment.ambient = [0.2; 3];
        s.environment.key_dir = [1.5, -1.0, 0.0];
        s.items.push(floor.clone());
        s.avatars.extend(foxes.iter().map(|&(share, leaves)| AvatarItem {
            origin: at([0.0, -2.1, -4.0]),
            pose: posed(),
            palette: 0,
            own: false,
            share,
            leaves,
        }));
        s
    };
    // What of the picture the fox covers, and what only its shadow does: the floor's colour, but darker.
    let [mut there, mut bare] = [(); 2].map(|()| None::<Image>);
    for fades in [true, false] {
        let Some(mut r) =
            TestRenderer::new(AdapterChoice::SoftwareOnly, RenderSettings { fades, ..Default::default() })
        else {
            return;
        };
        let mut shot = |foxes: &[(f32, bool)]| {
            let start = std::time::Instant::now();
            loop {
                let image = capture(&mut r, &with(foxes), [0.0; 3]);
                if r.at_rest() {
                    return capture(&mut r, &with(foxes), [0.0; 3]);
                }
                assert!(start.elapsed() < Duration::from_secs(120), "nothing comes to rest: {}", image.rgba.len());
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        let (all, none) = (shot(&[(1.0, false)]), shot(&[]));
        if !fades {
            assert_eq!(
                largest_difference(&all, there.as_ref().unwrap()),
                0,
                "one that is all there, with fades and without"
            );
            assert_eq!(largest_difference(&none, bare.as_ref().unwrap()), 0);
            assert_eq!(largest_difference(&shot(&[(0.3, false)]), &all), 0, "without fades it is there at once");
            assert_eq!(largest_difference(&shot(&[(0.3, true)]), &none), 0, "and gone at once");
            continue;
        }
        // The fox is within 0.6 m of the middle (20 pixels); farther right there is only its shadow.
        // Of the part: the share of pixels as with the whole fox, as without it, and how far they are towards the whole.
        let part = |now: &Image, shadow: bool| {
            let (mut n, mut like_all, mut like_none, mut way) = (0, 0, 0, 0.0);
            for (i, ((x, a), b)) in now.rgba.chunks(4).zip(all.rgba.chunks(4)).zip(none.rgba.chunks(4)).enumerate() {
                let beside = i % SIZE[0] as usize > SIZE[0] as usize / 2 + 20;
                let off = |p: &[u8], q: &[u8]| (0..3).map(|k| p[k].abs_diff(q[k])).max().unwrap();
                if beside == shadow && off(a, b) > 24 {
                    n += 1;
                    like_all += u32::from(off(x, a) <= 8);
                    like_none += u32::from(off(x, b) <= 8);
                    way += (f64::from(b[1]) - f64::from(x[1])) / (f64::from(b[1]) - f64::from(a[1]));
                }
            }
            assert!(n > 150, "{n} pixels, shadow {shadow}");
            [f64::from(like_all) / f64::from(n), f64::from(like_none) / f64::from(n), way / f64::from(n)]
        };
        let mut last = [0.0; 2];
        for share in [0.0f32, 0.25, 0.5, 0.75, 1.0] {
            for leaves in [false, true] {
                let now = shot(&[(share, leaves)]);
                let [fox, gone, _] = part(&now, false);
                // Through a missing grain of the cloak one sees the body or the cloak's far side, which are thinned too:
                // up to three layers. And the light falls through the same gaps, so some of what is there is brighter.
                let s = f64::from(share);
                assert!((s * s..=s + 0.05).contains(&fox), "{share} of the fox: {fox}");
                assert!(((1.0 - s).powi(3)..=1.0 - s + 0.05).contains(&gone), "{share}: the floor through it: {gone}");
                // Its edge is soft, so its darkness counts and not its pixels.
                let [_, _, dark] = part(&now, true);
                assert!(fox >= last[0] && dark >= last[1] - 0.02, "{share}: {fox} {dark} after {last:?}");
                last = [fox, dark];
            }
            if share == 0.0 {
                assert_eq!(largest_difference(&shot(&[(0.0, false)]), &none), 0, "nothing of it, nor of its shadow");
            }
            if share == 0.5 {
                assert!((0.1..0.95).contains(&last[1]), "half of its shadow: {last:?}");
            }
        }
        // Beside others that are whole, whatever the order.
        assert_eq!(largest_difference(&shot(&[(1.0, false), (0.0, true)]), &all), 0);
        assert_eq!(largest_difference(&shot(&[(0.0, true), (1.0, false)]), &all), 0);
        // Beside the own fox, whose slot and mesh are others: one that is gone changes nothing, one that is there does.
        let mut beside_own = |share: f32| {
            let mut s = with(&[(1.0, false), (share, false)]);
            (s.avatars[0].own, s.avatars[0].origin) = (true, at([-1.0, -2.1, -4.0]));
            capture(&mut r, &s, [0.0; 3])
        };
        let (own, both) = (beside_own(0.0), beside_own(1.0));
        let mut s = with(&[(1.0, false)]);
        (s.avatars[0].own, s.avatars[0].origin) = (true, at([-1.0, -2.1, -4.0]));
        assert_eq!(largest_difference(&own, &capture(&mut r, &s, [0.0; 3])), 0, "the own fox and one that is gone");
        assert!(largest_difference(&own, &both) > 24, "the own fox and one that is there");
        (there, bare) = (Some(all), Some(none));
    }
}

#[test]
fn an_unposed_fox_draws_nothing() {
    let Some(mut r) = renderer() else { return };
    let empty = capture(&mut r, &Scene::default(), [0.0; 3]);
    let unposed = capture(&mut r, &scene([0.0; 3], FoxPose::default(), 0), [0.0; 3]);
    assert_eq!(largest_difference(&empty, &unposed), 0);
}

#[test]
fn the_own_fox_is_drawn_without_its_head_and_its_shadow_with_it() {
    let Some(mut r) = renderer() else { return };
    let of = |own: bool| {
        let mut s = scene([0.0; 3], posed(), 0);
        s.avatars[0].own = own;
        s
    };
    let empty = capture(&mut r, &Scene::default(), [0.0; 3]);
    let [whole, headless] = [false, true].map(|own| covered(&capture(&mut r, &of(own), [0.0; 3]), &empty, 2));
    // The head and ears are a fair part of a fox seen from behind.
    assert!(headless + 20 < whole, "headless {headless}, whole {whole}");

    // Its shadow on a floor, seen from a metre above where a low light throws the head's and the shoulders': the fox
    // itself, 2 m away, is out of the picture.
    let mut shot = |own: Option<bool>| {
        let mut s = Scene::default();
        s.environment.ambient = [0.2; 3];
        s.environment.key_dir = [0.8, -0.6, 0.0];
        s.items.push(DrawItem {
            id: ObjectId::from_u128(1),
            pose: WorldPose { pos: at([0.0, -0.5, 0.0]), rot: DQuat::IDENTITY },
            scale: [1.0; 3],
            shape: Shape::Box { half_extents: [5.0, 0.5, 5.0] },
            appearance: DEFAULT_APPEARANCE,
            material: None,
            radius: 7.1,
            outline: None,
            ghost: None,
            shadows: true,
        });
        if let Some(own) = own {
            s.avatars.push(AvatarItem {
                origin: at([0.0; 3]),
                pose: posed(),
                palette: 0,
                own,
                share: 1.0,
                leaves: false,
            });
        }
        let cam = Camera::placed(
            WorldPose { pos: at([2.1, 1.0, 0.0]), rot: DQuat::from_rotation_x(-std::f64::consts::FRAC_PI_2) },
            Fov::symmetric(1.2, SIZE[0] as f32 / SIZE[1] as f32),
            DepthRange::DESKTOP,
        );
        r.capture(&s, cam, SIZE).expect("capture").wait(&r.context().device, Duration::from_secs(60)).expect("readback")
    };
    let (bare, others, own) = (shot(None), shot(Some(false)), shot(Some(true)));
    let shadow = covered(&others, &bare, 8);
    assert!(shadow > 1000, "the picture shows the shadow: {shadow} px");
    assert_eq!(largest_difference(&others, &own), 0, "the own shadow is the whole fox's");
}

#[test]
fn a_megametre_out_the_fox_is_the_same_picture() {
    let Some(mut r) = renderer() else { return };
    let near = capture(&mut r, &scene([0.0; 3], posed(), 0), [0.0; 3]);
    let far_eye = [1.0e6, 2.0e3, -3.0e6];
    let far = capture(&mut r, &scene(far_eye, posed(), 0), far_eye);
    // Only the anchor-relative offset reaches the GPU: f32 at a megametre would be off by a decimetre.
    assert!(largest_difference(&near, &far) <= 2, "differs by {}", largest_difference(&near, &far));
}

/// The shadow drawn is the whole fox's, but the player sees their own collar and neck pressed down under where those
/// are. With the sun behind them, nothing of the fox is between it and what they see looking down.
#[test]
fn the_own_neck_is_not_in_the_shadow_of_the_collar_it_was_pressed_down_from() {
    let fox = AvatarAsset::fox();
    let rig = FoxRig::of(fox).expect("the rig");
    let turn = DQuat::from_rotation_x(-1.2);
    let eye = glam::DVec3::new(0.0, 1.62, 0.03) + turn * glam::DVec3::new(0.0, 0.075, -0.08);
    let input = FoxInput {
        time: 1.0,
        feet: [0.0; 3],
        moved: [0.0; 3],
        velocity: [0.0; 3],
        head: Some((eye.as_vec3().to_array(), turn.as_quat().to_array())),
        hands: [None, None],
        fingers: [None, None],
        palms: [None, None],
        eyes_shut: 0.0,
    };
    let mut pose = FoxPose::default();
    FoxDriver::default().pose(fox, &rig, &input, &mut pose);
    let cam = Camera::placed(
        WorldPose { pos: at(eye.to_array()), rot: turn },
        Fov::symmetric(1.4, SIZE[0] as f32 / SIZE[1] as f32),
        DepthRange::VR,
    );
    let shot = |shadow_size: u32, fox: bool| {
        let settings = RenderSettings { shadow_size, ..RenderSettings::default() };
        let mut r = TestRenderer::new(AdapterChoice::SoftwareOnly, settings)?;
        let mut s = Scene::default();
        s.environment.key_dir = [0.0, -0.7, -1.0];
        if fox {
            s.avatars.push(AvatarItem {
                origin: at([0.0; 3]),
                pose: pose.clone(),
                palette: 0,
                own: true,
                share: 1.0,
                leaves: false,
            });
        }
        let shot = r.capture(&s, cam, SIZE).expect("capture");
        Some(shot.wait(&r.context().device, Duration::from_secs(60)).expect("readback"))
    };
    let (Some(sky), Some(lit), Some(shadowed)) = (shot(0, false), shot(0, true), shot(2048, true)) else { return };
    let (body, dark) = (covered(&lit, &sky, 2), covered(&shadowed, &lit, 8));
    assert!(body > 5000, "the body is in the picture: {body} px");
    assert!(dark * 5 < body, "{dark} of the body's {body} px are in shadow");
}

/// A paw 15 cm from the eye is drawn whole, not dissolved (the user's verisimilitude rule).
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
        fingers: [None, None],
        palms: [None, None],
        eyes_shut: 0.0,
    };
    FoxDriver::default().pose(fox, &rig, &input, &mut pose);
    let mut shot = |own: Option<bool>| {
        let mut s = Scene::default();
        s.environment.ambient = [0.5; 3];
        if let Some(own) = own {
            s.avatars.push(AvatarItem {
                origin: at([0.0; 3]),
                pose: pose.clone(),
                palette: 0,
                own,
                share: 1.0,
                leaves: false,
            });
        }
        capture(&mut r, &s, eye)
    };
    let (empty, own) = (shot(None), shot(Some(true)));
    let left = covered(&own, &empty, 2);
    let all = (SIZE[0] * SIZE[1]) as usize;
    assert!(left > all / 20, "the paw is missing: {left} of {all} px");
}
