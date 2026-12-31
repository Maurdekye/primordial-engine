//! render.md 6, "What comes and goes with its place", on a software adapter: it fades in and out, and whatever else comes
//! or goes does so at once. Like gpu.rs, these never draw on the user's GPU and pass (reporting themselves skipped) where
//! there is no software adapter.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use glam::DQuat;
use pe_render::LocalPresentation;
use pe_render::camera::{Camera, DepthRange, Fov};
use pe_render::capture::Image;
use pe_render::display::{DisplayLayer, DisplaySettings, FrameInput};
use pe_render::edge::Edge;
use pe_render::faces::{FaceImage, FaceItem};
use pe_render::gpu::AdapterChoice;
use pe_render::kept::{KeptObject, Passing, SceneKeeper};
use pe_render::pose::WorldPose;
use pe_render::scene::{DEFAULT_APPEARANCE, DrawItem, LightItem, RenderSettings, Scene};
use pe_render::testing::{OneImage, TestRenderer};
use pe_seams::{
    Appearance, Blend, BlobRef, DomainId, Drawn, Face, Frame, FrameView, Hash, Health, HostTime, Light, LightKind,
    Maps, Material, MemberKey, ObjectClass, ObjectId, Offset, Pos, RigTransform, Shape, Shows, ViewCounters, ViewFlags,
    ViewObject, ViewPlaces,
};

const SIZE: [u32; 2] = [256, 144];
const BOX: Shape = Shape::Box { half_extents: [0.9, 0.6, 0.2] };

#[track_caller]
fn renderer(fades: bool, shadow_size: u32) -> Option<TestRenderer> {
    let settings = RenderSettings { simplify: false, shadow_size, fades, ..Default::default() };
    TestRenderer::new(AdapterChoice::SoftwareOnly, settings)
}

fn at(d: [f64; 3]) -> WorldPose {
    WorldPose { pos: Pos::ORIGIN.checked_add(Offset(d)).unwrap(), rot: DQuat::IDENTITY }
}

fn item(id: u128, d: [f64; 3], shape: Shape, material: Option<Material>) -> KeptObject {
    let color = material.as_ref().map_or([0.8, 0.3, 0.2, 1.0], |m| m.color);
    let item = DrawItem {
        id: ObjectId::from_u128(id),
        pose: at(d),
        scale: [1.0; 3],
        shape,
        appearance: Appearance { base_color: color, ..DEFAULT_APPEARANCE },
        material: material.map(Arc::new),
        radius: 2.0,
        outline: None,
        ghost: None,
        shadows: true,
    };
    KeptObject { item: Some(item), ..Default::default() }
}

fn picture() -> KeptObject {
    let shows = Shows::Picture { file: BlobRef(Hash([7; 32])), both_sides: false };
    let face = Face { shows, size: [1.6, 1.2], lift: 0.0, by: MemberKey([0; 32]) };
    let face = FaceItem { face: Arc::new(face), pose: at([0.0, 0.0, -3.0]), size: [1.6, 1.2], front: false };
    KeptObject { faces: vec![face], ..Default::default() }
}

/// What is always there, and `thing` if it is.
fn scene(always: &[KeptObject], thing: Option<(&KeptObject, Passing)>) -> Scene {
    let mut s = Scene::default();
    for (k, o) in always.iter().enumerate() {
        s.kept.insert(ObjectId::from_u128(900 + k as u128), o.clone().into());
    }
    if let Some((o, passing)) = thing {
        s.kept.insert(ObjectId::from_u128(1), KeptObject { passing, ..o.clone() }.into());
    }
    s
}

fn ahead() -> Camera {
    Camera::placed(at([0.0; 3]), Fov::symmetric(0.9, SIZE[0] as f32 / SIZE[1] as f32), DepthRange::DESKTOP)
}

fn draw(r: &mut TestRenderer, s: &Scene, cam: Camera, clock: f64) -> Image {
    r.set_clock(Some(Duration::from_secs_f64(clock)));
    let p = r.capture(s, cam, SIZE).expect("capture");
    p.wait(&r.context().device, Duration::from_secs(120)).expect("readback")
}

/// `s` once all its pipelines and images are there.
fn ready(r: &mut TestRenderer, s: &Scene, cam: Camera, clock: f64) -> Image {
    let start = Instant::now();
    let mut last = draw(r, s, cam, clock);
    let mut same = 0;
    while same < 5 {
        assert!(start.elapsed() < Duration::from_secs(120), "nothing comes to rest");
        std::thread::sleep(Duration::from_millis(20));
        let next = draw(r, s, cam, clock);
        same = if r.at_rest() && next.rgba == last.rgba { same + 1 } else { 0 };
        last = next;
    }
    last
}

fn off(a: &[u8], b: &[u8]) -> f64 {
    (0..3).map(|k| f64::from(a[k].abs_diff(b[k]))).sum()
}

/// The same of the light itself, in which a see-through thing is mixed with what is behind it.
fn light_off(a: &[u8], b: &[u8]) -> f64 {
    let light = |v: u8| (f64::from(v) / 255.0).powf(2.2);
    (0..3).map(|k| (light(a[k]) - light(b[k])).abs()).sum()
}

/// Of the pixels that `full` has and `empty` doesn't, how much is there in `now`: as many of them, or for a see-through
/// thing as far towards it on average. And how many of them are neither one nor the other.
fn there(now: &Image, full: &Image, empty: &Image) -> (f64, f64) {
    let (mut n, mut all, mut part, mut between) = (0.0, 0.0, 0.0, 0.0);
    for ((a, f), e) in now.rgba.chunks(4).zip(full.rgba.chunks(4)).zip(empty.rgba.chunks(4)) {
        if off(f, e) < 60.0 {
            continue;
        }
        let far = light_off(f, e);
        n += 1.0;
        all += far;
        part += light_off(a, e).min(far);
        between += f64::from(off(a, e) > 9.0 && off(a, f) > 9.0);
    }
    assert!(n > 2_000.0, "{n} pixels to compare");
    (part / all, between / n)
}

fn close(a: &Image, b: &Image, what: &str) {
    let n = a.rgba.chunks(4).zip(b.rgba.chunks(4)).filter(|(x, y)| off(x, y) > 9.0).count();
    assert!(n <= 20, "{what}: {n} pixels differ");
}

/// Each kind of surface thins out pixel by pixel, and a see-through one as a whole, from nothing to all and back.
#[test]
fn what_comes_or_goes_with_its_place_fades() {
    let Some(mut r) = renderer(true, 0) else { return };
    r.set_face_source(Arc::new(OneImage::new(FaceImage::new(4, 4, [230, 20, 20, 255].repeat(16), 64).unwrap())));
    let of = |blend: Blend, both_sides: bool| {
        let m = Material { color: [0.8, 0.3, 0.2, 1.0], blend, both_sides, ..Material::PLAIN };
        // Through the holes of a two-sided box its back would be seen.
        let shape = if both_sides { Shape::Flat { half_extents: [0.9, 0.6] } } else { BOX };
        item(1, [0.0, 0.0, -3.0], shape, Some(m))
    };
    let kinds = [
        ("plain", item(1, [0.0, 0.0, -3.0], BOX, None), true),
        ("two-sided", of(Blend::Solid, true), true),
        ("cut out", of(Blend::Cutout, false), true),
        ("see-through", of(Blend::Blended, false), false),
        ("a picture", picture(), true),
    ];
    let behind = [item(9, [0.0, 0.0, 40.0], BOX, None)];
    let cam = ahead();
    // The clock starts again during the third's.
    for (k, (name, thing, holes)) in kinds.iter().enumerate() {
        let t = [100.0, 200.0, 4095.85, 5000.0, 9000.0][k];
        let empty = ready(&mut r, &scene(&behind, None), cam, t - 50.0);
        let full = ready(&mut r, &scene(&behind, Some((thing, Passing::Stays))), cam, t - 40.0);
        close(&draw(&mut r, &scene(&behind, None), cam, t - 30.0), &empty, name);
        let come = scene(&behind, Some((thing, Passing::Came)));
        let go = scene(&behind, Some((thing, Passing::Leaves)));
        close(&draw(&mut r, &come, cam, t), &empty, &format!("{name}, as it comes"));
        for (after, part) in [(0.075, 0.25), (0.15, 0.5), (0.225, 0.75)] {
            let (much, between) = there(&draw(&mut r, &come, cam, t + after), &full, &empty);
            assert!((much - part).abs() < 0.08, "{name}, {after} s after it came: {much:.3} of it is there");
            assert!(!holes || between < 0.05, "{name}: {between:.3} of its pixels are half there");
        }
        for after in [0.31, 0.32, 5.0] {
            close(&draw(&mut r, &come, cam, t + after), &full, &format!("{name}, {after} s after it came"));
        }
        close(&draw(&mut r, &go, cam, t + 10.0), &full, &format!("{name}, as it goes"));
        let (much, _) = there(&draw(&mut r, &go, cam, t + 10.1), &full, &empty);
        assert!((much - 2.0 / 3.0).abs() < 0.08, "{name}, 0.1 s after it went: {much:.3} of it is there");
        // It comes back before it is gone, and goes on from there.
        let (much, _) = there(&draw(&mut r, &come, cam, t + 10.15), &full, &empty);
        assert!((much - 0.5).abs() < 0.08, "{name}, as it comes back: {much:.3} of it is there");
        close(&draw(&mut r, &come, cam, t + 10.31), &full, &format!("{name}, back"));
        close(&draw(&mut r, &go, cam, t + 20.0), &full, name);
        for after in [0.31, 0.32, 5.0] {
            close(&draw(&mut r, &go, cam, t + 20.0 + after), &empty, &format!("{name}, {after} s after it went"));
        }
    }
}

/// A shadow thins out with its thing.
#[test]
fn a_shadow_fades_with_its_thing() {
    let Some(mut r) = renderer(true, 1024) else { return };
    let floor = [item(9, [0.0, -1.0, -4.0], Shape::Box { half_extents: [20.0, 0.1, 20.0] }, None)];
    // Out of the picture, over what is looked at.
    let thing = item(1, [0.0, 6.0, -4.0], Shape::Box { half_extents: [1.5, 0.2, 1.5] }, None);
    let mut cam = ahead();
    cam.pose.rot = DQuat::from_rotation_x(-0.35);
    let lit = |thing| {
        let mut s = scene(&floor, thing);
        s.environment.key_dir = [0.0, -1.0, 0.01];
        s
    };
    let empty = ready(&mut r, &lit(None), cam, 10.0);
    let full = ready(&mut r, &lit(Some((&thing, Passing::Stays))), cam, 20.0);
    draw(&mut r, &lit(None), cam, 30.0);
    let come = lit(Some((&thing, Passing::Came)));
    close(&draw(&mut r, &come, cam, 40.0), &empty, "as it comes");
    let (much, _) = there(&draw(&mut r, &come, cam, 40.15), &full, &empty);
    assert!((0.25..0.75).contains(&much), "half way there: {much:.3} of its shadow");
    close(&draw(&mut r, &come, cam, 40.31), &full, "there");
}

/// Until what draws things that fade is made, one with a material is drawn as ever, never in its plain colours.
#[test]
fn a_thing_keeps_its_look_until_fades_are_ready() {
    let Some(mut r) = renderer(false, 1024) else { return };
    r.set_face_source(Arc::new(OneImage::new(FaceImage::new(4, 4, [20, 200, 30, 255].repeat(16), 64).unwrap())));
    let maps = Maps { color: Some(BlobRef(Hash([7; 32]))), ..Maps::default() };
    let behind = [item(9, [0.0, 0.0, -6.0], Shape::Box { half_extents: [3.0, 2.0, 0.1] }, None)];
    let cam = ahead();
    // By the second one the plain things' pipelines are there, and the materials' aren't.
    for (k, blend) in [Blend::Solid, Blend::Cutout].into_iter().enumerate() {
        r.set_fades(false);
        let t = 100.0 * (k + 1) as f64;
        let m = Material { color: [1.0; 4], blend, maps, ..Material::PLAIN };
        let thing = item(1, [0.0, 0.0, -3.0], BOX, Some(m));
        let full = ready(&mut r, &scene(&behind, Some((&thing, Passing::Stays))), cam, t);
        let green = full.rgba.chunks(4).filter(|p| p[1] > 60 && p[0] < p[1] / 2).count();
        assert!(green > 2_000, "{blend:?}: the texture is seen on {green} pixels");
        // In the picture in which fades come on nothing of theirs can be there: it is only asked for.
        r.set_fades(true);
        let go = scene(&behind, Some((&thing, Passing::Leaves)));
        close(&draw(&mut r, &go, cam, t + 1.0), &full, &format!("{blend:?}, as it goes"));
    }
}

/// Where the view says that this machine has only a part of the world, fades are on without anybody switching them on, and what
/// it names as gone with its place fades out. In a world that is here whole nothing does.
#[test]
fn a_view_of_a_part_of_the_world_fades_what_goes() {
    for in_part in [true, false] {
        let Some(mut r) = renderer(false, 0) else { return };
        let (mut keeper, mut display) = (SceneKeeper::default(), DisplayLayer::new(DisplaySettings::default()));
        let mut picture = |f: u64, ids: &[u128], gone: &[u128]| {
            let now = HostTime(f as i64 * 16_666_667);
            let with_place = Arc::new(gone.iter().map(|&n| ObjectId::from_u128(n)).collect());
            let places = ViewPlaces {
                ends: Default::default(),
                me: Pos::ORIGIN,
                ranged: true,
                around: 2,
                cells: Arc::default(),
                with_place,
            };
            let mut v = FrameView::clone(&view(f, now, ids.iter().map(|&n| object(n, 0.0)).collect()));
            v.places = in_part.then_some(places);
            let v = Arc::new(v);
            let local = LocalPresentation { display_time: now, hands: [None, None] };
            let volumes = [ahead().volume()];
            let d = display.frame(FrameInput { view: &v, display_time: now, volumes: &volumes, local: &local });
            keeper.set_edge(Edge::of(&v));
            keeper.picture(&v, &d, &Default::default(), &Default::default())
        };
        let (here, empty) = (picture(1, &[1], &[]), Scene::default());
        let there = ready(&mut r, &here, ahead(), 10.0);
        let bare = draw(&mut r, &empty, ahead(), 20.0);
        ready(&mut r, &here, ahead(), 30.0);
        let goes = picture(2, &[], &[1]);
        assert_eq!(goes.kept.len(), usize::from(in_part));
        draw(&mut r, &goes, ahead(), 40.0);
        let half = draw(&mut r, &goes, ahead(), 40.15);
        let off = |a: &Image, b: &Image| a.rgba.iter().zip(&b.rgba).filter(|(x, y)| x.abs_diff(**y) > 24).count();
        assert!(off(&there, &bare) > 300, "it is seen: {}", off(&there, &bare));
        if in_part {
            assert!(off(&half, &there) > 50 && off(&half, &bare) > 50, "half of it is there");
        } else {
            assert_eq!(off(&half, &bare), 0, "gone at once");
        }
    }
}

/// A new renderer (as VR starts, or after the card was reset) shows at once what came long ago.
#[test]
fn a_new_renderer_fades_nothing_in() {
    let Some(mut r) = renderer(true, 0) else { return };
    let thing = item(1, [0.0, 0.0, -3.0], BOX, None);
    let cam = ahead();
    // At one and the same moment, until what draws fading things is there: only then would it show.
    let come = ready(&mut r, &scene(&[], Some((&thing, Passing::Came))), cam, 10.0);
    let full = draw(&mut r, &scene(&[], Some((&thing, Passing::Stays))), cam, 20.0);
    close(&come, &full, "it is there");
    assert!(come.rgba.chunks(4).filter(|p| p[0] > p[2] + 40).count() > 2_000, "and is seen");
}

/// With fades off, the picture is today's: what comes is there and what goes is gone, whatever it is marked as.
#[test]
fn without_fades_everything_comes_and_goes_at_once() {
    let Some(mut r) = renderer(false, 1024) else { return };
    let thing = item(1, [0.0, 0.0, -3.0], BOX, None);
    let behind = [item(9, [0.0, 0.0, 40.0], BOX, None)];
    let cam = ahead();
    let empty = draw(&mut r, &scene(&behind, None), cam, 1.0);
    let full = draw(&mut r, &scene(&behind, Some((&thing, Passing::Stays))), cam, 2.0);
    assert_ne!(full.rgba, empty.rgba);
    draw(&mut r, &scene(&behind, None), cam, 3.0);
    let come = scene(&behind, Some((&thing, Passing::Came)));
    let go = scene(&behind, Some((&thing, Passing::Leaves)));
    for t in [4.0, 4.1] {
        assert_eq!(draw(&mut r, &come, cam, t).rgba, full.rgba, "at {t}");
    }
    for t in [5.0, 5.1] {
        assert_eq!(draw(&mut r, &go, cam, t).rgba, empty.rgba, "at {t}");
    }
    assert!(r.at_rest(), "it makes nothing for fades");
}

/// A lamp goes out towards the edge of what is there, whether the renderer keeps it or draws it once, and comes up from
/// dark with its place; without an edge, the picture is today's to the bit.
#[test]
fn a_lamp_goes_out_towards_the_edge() {
    let lamp_at = at([0.0, 0.0, -1.0]);
    let light = Light { kind: LightKind::Point, color: [1.0; 3], intensity: 6.0, range: 8.0 };
    let id = ObjectId::from_u128(1);
    let lamp = KeptObject { light: Some(LightItem { id, pose: lamp_at, light }), ..Default::default() };
    let wall = [item(9, [0.0, 0.0, -3.0], Shape::Box { half_extents: [3.0, 2.0, 0.1] }, None)];
    // Cells of 1 m, so that a step or two of the player is the whole of it. The camera stays where it is.
    let edge = |x: f64| Edge {
        me: at([x, 0.0, -1.0]).pos,
        cells: Arc::new(BTreeMap::from([(id, lamp_at.pos.cell(-10).unwrap())])),
        ..Default::default()
    };
    let mean = |i: &Image| {
        i.rgba.chunks(4).map(|p| p[..3].iter().map(|v| f64::from(*v)).sum::<f64>()).sum::<f64>() / i.rgba.len() as f64
    };
    for fades in [false, true] {
        let Some(mut r) = renderer(fades, 0) else { return };
        let mut show = |s: &Scene| ready(&mut r, s, ahead(), 1.0);
        let full = show(&scene(&wall, Some((&lamp, Passing::Stays))));
        let dark = show(&scene(&wall, None));
        assert!(mean(&full) > mean(&dark) + 5.0, "the lamp lights the wall: {} {}", mean(&full), mean(&dark));
        for listed in [false, true] {
            let what = format!("fades {fades}, listed {listed}");
            let mut lit = |edge: Edge, up: Option<f32>| {
                let mut s = if listed { scene(&wall, None) } else { scene(&wall, Some((&lamp, Passing::Stays))) };
                s.lights.extend(lamp.light.filter(|_| listed));
                s.edge = edge;
                s.dawning.extend(up.map(|up| (id, up)));
                show(&s)
            };
            assert!(lit(Edge::default(), None).rgba == full.rgba, "{what}: no edge");
            assert!(lit(edge(0.9), None).rgba == full.rgba, "{what}: near");
            assert!(lit(edge(2.1), None).rgba == dark.rgba, "{what}: out");
            let half = mean(&lit(edge(1.5), None));
            assert!(mean(&dark) + 1.0 < half && half < mean(&full) - 1.0, "{what}: halfway {half}");
            let up = lit(Edge::default(), Some(0.5));
            assert_eq!(up.rgba == full.rgba, !fades, "{what}: coming up");
            assert!(mean(&up) > mean(&dark) + 1.0, "{what}: coming up from dark");
        }
    }
}

fn object(id: u128, x: f64) -> ViewObject {
    let shape = Shape::Sphere { radius: 0.3 };
    ViewObject {
        id: ObjectId::from_u128(id),
        class: ObjectClass::World,
        pos: at([x, 0.0, -3.0]).pos,
        rotation: [0.0, 0.0, 0.0, 1.0],
        scale: [1.0; 3],
        linear_velocity: [0.0; 3],
        angular_velocity: [0.0; 3],
        shape: Some(shape),
        drawn: Some(Drawn::plain(shape, 0.3)),
        light: None,
        sound: None,
        face: None,
        hand_of: None,
        body_of: None,
        radius: 0.3,
        file: None,
        held_by: None,
        grip: None,
        fingers: None,
        version: None,
        flags: ViewFlags::default(),
    }
}

fn view(frame: u64, now: HostTime, objects: Vec<ViewObject>) -> Arc<FrameView> {
    Arc::new(FrameView {
        frame: Frame(frame),
        domain: DomainId(0),
        sim_time: now,
        final_frame: None,
        health: Health::Agreed,
        local_rig: RigTransform { pos: Pos::ORIGIN, rotation: [0.0, 0.0, 0.0, 1.0], scale: 1.0 },
        objects: objects.into(),
        effects: vec![],
        retracted: vec![],
        counters: ViewCounters::default(),
        changes: vec![],
        activations: vec![],
        activations_retracted: vec![],
        hits: vec![],
        hits_from: None,
        unlisted_corrections: None,
        heads: vec![],
        places: None,
    })
}

/// Only what is named as having come or gone with its place is marked, whichever views were skipped; what left is let go
/// after its fade, and the rolling check finds nothing wrong meanwhile.
#[test]
fn the_keeper_marks_what_came_or_went_with_its_place() {
    let mut keeper = SceneKeeper::default();
    let mut display = DisplayLayer::new(DisplaySettings::default());
    let mut f = 0;
    let mut show = |keeper: &mut SceneKeeper, ids: &[u128]| {
        f += 1;
        let now = HostTime(f as i64 * 16_666_667);
        let v = view(f, now, ids.iter().map(|&n| object(n, n as f64)).collect());
        let volumes = [ahead().volume()];
        let local = LocalPresentation { display_time: now, hands: [None, None] };
        let d = display.frame(FrameInput { view: &v, display_time: now, volumes: &volumes, local: &local });
        let s = keeper.picture(&v, &d, &Default::default(), &Default::default());
        s.kept.iter().map(|(id, o)| (id.to_u128(), o.passing)).collect::<Vec<_>>()
    };
    let with = |ids: &[u128]| Arc::new(ids.iter().map(|&n| ObjectId::from_u128(n)).collect::<BTreeSet<_>>());
    use Passing::{Came, Leaves, Stays};
    assert_eq!(show(&mut keeper, &[1, 2]), [(1, Stays), (2, Stays)]);
    // 3 came with its place, 4 was made beside the player.
    keeper.set_with_place(with(&[3]));
    assert_eq!(show(&mut keeper, &[1, 2, 3, 4]), [(1, Stays), (2, Stays), (3, Came), (4, Stays)]);
    keeper.set_with_place(with(&[]));
    assert_eq!(show(&mut keeper, &[1, 2, 3, 4]), [(1, Stays), (2, Stays), (3, Came), (4, Stays)]);
    // 1 and 3 leave with their place, 2 is removed.
    keeper.set_with_place(with(&[1, 3]));
    assert_eq!(show(&mut keeper, &[4]), [(1, Leaves), (3, Leaves), (4, Stays)]);
    // 3 is back.
    assert_eq!(show(&mut keeper, &[3, 4]), [(1, Leaves), (3, Came), (4, Stays)]);
    let start = Instant::now();
    while show(&mut keeper, &[3, 4]).len() > 2 {
        assert!(start.elapsed() < Duration::from_secs(20), "it is never let go");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(start.elapsed() > Duration::from_millis(300), "it is let go before its fade is over");
    assert_eq!(keeper.missed, 0, "the rolling check");
}

/// A lamp that comes with its place comes up, once and for as long as a fade; one that is made there is simply lit. The
/// edge reaches the picture.
#[test]
fn the_keeper_brings_up_the_lamps_that_came_with_their_place() {
    let mut keeper = SceneKeeper::default();
    let mut display = DisplayLayer::new(DisplaySettings::default());
    let mut f = 0;
    let mut show = |keeper: &mut SceneKeeper, ids: &[u128]| {
        f += 1;
        let now = HostTime(f as i64 * 16_666_667);
        let light = Some(Light { kind: LightKind::Point, color: [1.0; 3], intensity: 6.0, range: 8.0 });
        let lamps = ids.iter().map(|&n| ViewObject { light, ..object(n, n as f64) }).collect();
        let v = view(f, now, lamps);
        let volumes = [ahead().volume()];
        let local = LocalPresentation { display_time: now, hands: [None, None] };
        let d = display.frame(FrameInput { view: &v, display_time: now, volumes: &volumes, local: &local });
        keeper.picture(&v, &d, &Default::default(), &Default::default())
    };
    let ids = |s: &Scene| s.dawning.keys().map(|id| id.to_u128()).collect::<Vec<_>>();
    assert!(show(&mut keeper, &[1]).dawning.is_empty(), "nothing came with its place");
    let me = at([7.0, 0.0, 0.0]).pos;
    let with_place = Arc::new([2, 3].map(ObjectId::from_u128).into_iter().collect());
    keeper.set_edge(Edge { me, with_place, ..Default::default() });
    let start = Instant::now();
    let s = show(&mut keeper, &[1, 2, 4]);
    assert_eq!((ids(&s), s.edge.me), (vec![2], me));
    let mut last = 0.0;
    loop {
        let s = show(&mut keeper, &[1, 2, 4]);
        let Some(up) = s.dawning.get(&ObjectId::from_u128(2)) else { break };
        assert!((last..=1.0).contains(up), "{last} and then {up}");
        assert!(start.elapsed() < Duration::from_secs(20), "it never comes up");
        last = *up;
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(start.elapsed() >= Duration::from_millis(300), "it is up before its fade is over");
    assert_eq!(keeper.missed, 0, "the rolling check");
}
