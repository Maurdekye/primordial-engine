//! render.md 6, "The kept world", on a software adapter: a picture of kept objects is the picture of the same objects
//! listed anew each time. Like gpu.rs, these never draw on the user's GPU and pass (reporting themselves skipped) where
//! there is no software adapter.
//!
//! The two pictures round differently: a kept object's place is the sum of two f32 parts. So at most 1 pixel in 500 may
//! differ by more than 6 of 255 (the edges of things), and none is compared more loosely than that. Far things are
//! drawn in full here; far_things.rs compares their simpler models.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use glam::DQuat;
use pe_render::camera::{Camera, DepthRange, Fov};
use pe_render::capture::Image;
use pe_render::faces::{FaceImage, FaceItem};
use pe_render::gpu::AdapterChoice;
use pe_render::kept::KeptObject;
use pe_render::mesh::MeshSource;
use pe_render::pose::WorldPose;
use pe_render::scene::{
    DEFAULT_APPEARANCE, DrawItem, EyeView, FrameStats, LightItem, RenderSettings, Renderer, Scene, StereoTarget,
};
use pe_render::testing::{OneImage, TestRenderer};
use pe_render::wgpu;
use pe_seams::{Appearance, BlobRef, Face, Hash, Light, LightKind, ObjectId, Offset, Pos, Shape, Shows};

const SIZE: [u32; 2] = [320, 200];

#[track_caller]
fn renderer() -> Option<TestRenderer> {
    TestRenderer::new(AdapterChoice::SoftwareOnly, RenderSettings { simplify: false, ..Default::default() })
}

fn at(base: Pos, d: [f64; 3]) -> Pos {
    base.checked_add(Offset(d)).unwrap()
}

fn item(id: u128, pos: Pos, turn: f64, shape: Shape, color: [f32; 3]) -> DrawItem {
    let radius = match shape {
        Shape::Sphere { radius } => radius,
        Shape::Box { half_extents: h } => (h[0] * h[0] + h[1] * h[1] + h[2] * h[2]).sqrt(),
        Shape::Capsule { radius, half_height } => radius + half_height,
        Shape::Mesh(_) => 1.5,
        Shape::Flat { half_extents: [x, y] } => x.hypot(y),
    };
    DrawItem {
        id: ObjectId::from_u128(id),
        pose: WorldPose { pos, rot: DQuat::from_rotation_y(turn) },
        scale: [1.0; 3],
        shape,
        appearance: Appearance { base_color: [color[0], color[1], color[2], 1.0], ..DEFAULT_APPEARANCE },
        radius,
        material: None,
        outline: None,
        ghost: None,
        shadows: true,
    }
}

fn camera(base: Pos, d: [f64; 3], yaw: f64, pitch: f64) -> Camera {
    let rot = DQuat::from_rotation_y(yaw) * DQuat::from_rotation_x(pitch);
    Camera::placed(
        WorldPose { pos: at(base, d), rot },
        Fov::symmetric(1.0, SIZE[0] as f32 / SIZE[1] as f32),
        DepthRange::DESKTOP,
    )
}

/// A floor, things of three shapes strewn over 80 m, a tower 17 m behind the first camera, in a region that no part
/// of its view reaches, and lamps.
fn world(base: Pos) -> Vec<(ObjectId, KeptObject)> {
    let mut items = vec![
        item(1, at(base, [0.0, -0.5, 0.0]), 0.0, Shape::Box { half_extents: [60.0, 0.5, 60.0] }, [0.5, 0.5, 0.55]),
        item(2, at(base, [-3.0, 6.0, 17.0]), 0.3, Shape::Box { half_extents: [0.6, 6.0, 0.6] }, [0.7, 0.6, 0.3]),
    ];
    for i in 0..300u32 {
        let (a, f) = (f64::from(i) * 2.399, f64::from(i));
        let d = (f / 300.0).sqrt() * 40.0;
        let p = at(base, [a.sin() * d, 0.4 + f64::from(i % 5) * 0.3, a.cos() * d]);
        let shape = match i % 3 {
            0 => Shape::Sphere { radius: 0.35 },
            1 => Shape::Box { half_extents: [0.3, 0.4, 0.2] },
            _ => Shape::Capsule { radius: 0.2, half_height: 0.3 },
        };
        let c = |k: u32| 0.2 + 0.6 * ((i * k) % 7) as f32 / 6.0;
        items.push(item(10 + u128::from(i), p, a, shape, [c(1), c(2), c(3)]));
    }
    let mut all: Vec<(ObjectId, KeptObject)> =
        items.into_iter().map(|it| (it.id, KeptObject { item: Some(it), ..Default::default() })).collect();
    for i in 0..30u32 {
        let a = f64::from(i) * 2.399;
        let d = f64::from(i) * 1.2;
        let light =
            Light { kind: LightKind::Point, color: [1.0, 0.6 + (i % 3) as f32 * 0.2, 0.5], intensity: 3.0, range: 4.0 };
        let pose = WorldPose { pos: at(base, [a.sin() * d, 1.8, a.cos() * d]), rot: DQuat::IDENTITY };
        let id = ObjectId::from_u128(5_000 + u128::from(i));
        all.push((id, KeptObject { light: Some(LightItem { id, pose, light }), ..Default::default() }));
    }
    all
}

/// The same objects kept, and listed anew.
fn both(objects: &[(ObjectId, KeptObject)]) -> [Scene; 2] {
    let kept = Scene { kept: objects.iter().map(|(id, o)| (*id, o.clone().into())).collect(), ..Default::default() };
    let mut listed = Scene::default();
    for (_, o) in objects {
        listed.items.extend(o.item.clone());
        listed.lights.extend(o.light);
        listed.faces.extend(o.faces.iter().cloned());
    }
    [kept, listed]
}

fn capture(r: &mut Renderer, s: &Scene, cam: Camera) -> Image {
    let p = r.capture(s, cam, SIZE).expect("capture");
    p.wait(&r.context().device, Duration::from_secs(120)).expect("readback")
}

fn color_target(r: &Renderer, layers: u32) -> wgpu::Texture {
    r.context().device.create_texture(&wgpu::TextureDescriptor {
        label: Some("test target"),
        size: wgpu::Extent3d { width: SIZE[0], height: SIZE[1], depth_or_array_layers: layers },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    })
}

/// A frame drawn as the window's are.
fn frame(r: &mut Renderer, s: &Scene, camera: Camera) -> FrameStats {
    let t = color_target(r, 1);
    let color = t.create_view(&Default::default());
    r.render_views(s, &[EyeView { camera, color: &color, format: t.format(), size: SIZE }])
}

/// The pixels that differ by more than 6 of 255 in any channel.
fn differing(a: &[u8], b: &[u8]) -> usize {
    assert_eq!(a.len(), b.len());
    a.chunks(4).zip(b.chunks(4)).filter(|(x, y)| (0..3).any(|k| x[k].abs_diff(y[k]) > 6)).count()
}

fn assert_same(a: &[u8], b: &[u8], what: &str) {
    let (n, all) = (differing(a, b), a.len() / 4);
    eprintln!("{what}: {n} of {all} pixels differ");
    assert!(n * 500 <= all, "{what}: {n} of {all} pixels differ");
}

/// At rest, with the head moving and turning, with objects moving, coming and going, and far from the origin.
#[test]
fn a_kept_world_draws_what_a_listed_one_does() {
    let Some(mut r) = renderer() else { return };
    let far = at(Pos::ORIGIN, [1e12, -4e10, 7e11]);
    for (name, base) in [("at the origin", Pos::ORIGIN), ("far out", far)] {
        let mut objects = world(base);
        let views = [
            camera(base, [0.0, 1.6, 0.0], 0.0, -0.15),
            camera(base, [0.013, 1.61, 0.02], 0.02, -0.2),
            camera(base, [7.0, 2.4, -3.0], 2.1, -0.3),
            camera(base, [-20.0, 9.0, 14.0], -0.8, -0.5),
        ];
        let sky = capture(&mut r, &Scene::default(), views[0]);
        for (i, cam) in views.into_iter().enumerate() {
            for (k, (_, o)) in objects.iter_mut().enumerate().skip(2 + i).step_by(9) {
                let Some(it) = &mut o.item else { continue };
                it.pose.pos = at(it.pose.pos, [0.0, 0.2, if k % 2 == 0 { 0.5 } else { 17.0 }]);
            }
            objects.remove(40);
            let [kept, listed] = both(&objects);
            let (a, b) = (capture(&mut r, &kept, cam), capture(&mut r, &listed, cam));
            assert!(differing(&a.rgba, &sky.rgba) > 10_000, "nothing is drawn");
            assert_same(&a.rgba, &b.rgba, &format!("{name}, view {i}"));
        }
    }
}

/// What throws its shadow into the view from behind the camera does so when it is kept.
#[test]
fn a_kept_tower_behind_the_camera_casts_its_shadow() {
    let Some(mut r) = renderer() else { return };
    let objects = world(Pos::ORIGIN);
    let mut lit = 0;
    // The light comes from behind the camera, low over the tower.
    for (name, tower) in [("with the tower", true), ("without", false)] {
        let some: Vec<_> = objects.iter().filter(|(id, _)| tower || *id != ObjectId::from_u128(2)).cloned().collect();
        let [mut kept, mut listed] = both(&some);
        for s in [&mut kept, &mut listed] {
            s.environment.key_dir = [0.1, -0.25, -0.97];
        }
        let cam = camera(Pos::ORIGIN, [0.0, 1.6, 0.0], 0.0, -0.4);
        let (a, b) = (capture(&mut r, &kept, cam), capture(&mut r, &listed, cam));
        assert_same(&a.rgba, &b.rgba, name);
        let bright = a.rgba.chunks(4).map(|p| u64::from(p[0])).sum::<u64>();
        if tower {
            lit = bright;
        } else {
            assert!(bright > lit + 20_000, "the tower's shadow isn't in view: {lit} with it, {bright} without");
        }
    }
}

/// Isolation Invariance on the card: a resting world writes nothing and draws only what is in view; a thing that moves
/// writes itself. A capture in between leaves what is kept as it was.
#[test]
fn a_frame_writes_only_what_changed() {
    let Some(mut r) = renderer() else { return };
    let mut objects = world(Pos::ORIGIN);
    let cam = |x: f64| camera(Pos::ORIGIN, [x, 1.6, 0.0], 0.0, -0.1);
    let [kept, listed] = both(&objects);
    let first = frame(&mut r, &kept, cam(0.0));
    assert_eq!(first.kept_written, 302);
    assert!(first.kept > 20 && first.kept < 302, "{first:?}");
    let rest = frame(&mut r, &kept, cam(0.3));
    assert_eq!((rest.kept_written, rest.instances), (0, rest.kept));
    capture(&mut r, &listed, cam(0.0));
    assert_eq!(frame(&mut r, &kept, cam(0.0)).kept_written, 0, "the capture emptied the kept world");
    // As many again out of view: the same draws of the same things.
    let more = (0..5_000u32).map(|i| {
        let p = at(Pos::ORIGIN, [f64::from(i % 70), 0.5, 20_000.0 + f64::from(i / 70)]);
        let it = item(100_000 + u128::from(i), p, 0.0, Shape::Sphere { radius: 0.35 }, [0.5; 3]);
        (it.id, KeptObject { item: Some(it), ..Default::default() })
    });
    objects.extend(more);
    let [crowded, _] = both(&objects);
    assert_eq!(frame(&mut r, &crowded, cam(0.0)).kept_written, 5_000);
    let s = frame(&mut r, &crowded, cam(0.0));
    assert_eq!(
        (s.kept_written, s.kept, s.regions, s.draws),
        (0, first.kept, first.regions, first.draws),
        "what lies elsewhere costs something"
    );
    let it = objects[30].1.item.as_mut().unwrap();
    it.pose.pos = at(it.pose.pos, [0.0, 0.1, 0.0]);
    let [moved, _] = both(&objects);
    assert_eq!(frame(&mut r, &moved, cam(0.0)).kept_written, 1);
    let s = frame(&mut r, &Scene::default(), cam(0.0));
    assert_eq!((s.kept, s.kept_written, s.instances), (0, 0, 0));
}

/// Many things that move at once, scattered over the records alone and in pairs, go to the card in one write, and each to
/// its place: beside a renderer that is given the world as it is now, the picture is the same. A few are written one by
/// one.
#[test]
fn scattered_changes_go_to_the_card_in_one_write() {
    let Some(mut r) = renderer() else { return };
    let mut objects = world(Pos::ORIGIN);
    let cam = camera(Pos::ORIGIN, [-20.0, 9.0, 14.0], -0.8, -0.5);
    let [kept, _] = both(&objects);
    let before = capture(&mut r, &kept, cam);
    frame(&mut r, &kept, cam);
    let mut drawn = Vec::new();
    for few in [true, false] {
        let mut moved = 0;
        for (k, (_, o)) in objects.iter_mut().enumerate().skip(2) {
            if !(if few { k % 100 == 2 } else { matches!(k % 7, 0 | 1 | 3) }) {
                continue;
            }
            let Some(it) = &mut o.item else { continue };
            it.pose.pos = at(it.pose.pos, [if k % 2 == 0 { 0.4 } else { -0.7 }, 0.3, 0.0]);
            moved += 1;
        }
        let [kept, _] = both(&objects);
        let s = frame(&mut r, &kept, cam);
        // The rolling check's four go along.
        assert_eq!((s.kept_written, s.kept_writes), (moved, if few { moved + 4 } else { 1 }));
        let picture = capture(&mut r, &kept, cam);
        assert!(few || differing(&picture.rgba, &before.rgba) > 500, "nothing that moved is in view");
        drawn.push((moved, kept, picture));
    }
    // One device after the other.
    drop(r);
    let Some(mut fresh) = renderer() else { return };
    for (moved, kept, picture) in drawn {
        let anew = capture(&mut fresh, &kept, cam);
        assert_eq!(differing(&picture.rgba, &anew.rgba), 0, "{moved} moved");
    }
}

#[derive(Default)]
struct Files(Mutex<BTreeMap<BlobRef, Arc<[u8]>>>);

impl MeshSource for Files {
    fn mesh(&self, blob: &BlobRef) -> Option<Arc<[u8]>> {
        self.0.lock().unwrap().get(blob).cloned()
    }
}

/// A tetrahedron, as mesh_fog.rs writes them, with each of its triangles so many times.
fn tetrahedron(times: usize) -> Vec<u8> {
    let v = [[-0.9f32, -0.6, -0.5], [1.1, -0.6, -0.5], [-0.9, 1.0, -0.5], [-0.9, -0.6, 0.8]];
    let t = [[0u32, 2, 1], [0, 1, 3], [0, 3, 2], [1, 2, 3]].repeat(times);
    let mut out = b"PEM1".to_vec();
    out.extend((v.len() as u32).to_le_bytes());
    v.iter().flatten().for_each(|x| out.extend(x.to_le_bytes()));
    out.extend((t.len() as u32).to_le_bytes());
    t.iter().flatten().for_each(|x| out.extend(x.to_le_bytes()));
    out
}

/// A kept object whose mesh file comes later is drawn as its stand-in, then as itself, without being changed. Pictures
/// on kept objects are drawn too.
#[test]
fn a_mesh_that_comes_late_and_a_picture_are_drawn() {
    let Some(mut r) = renderer() else { return };
    let files = Arc::new(Files::default());
    r.set_mesh_source(files.clone());
    r.set_face_source(Arc::new(OneImage::new(FaceImage::new(4, 4, [230, 20, 20, 255].repeat(16), 64).unwrap())));
    let blob = BlobRef(Hash([7; 32]));
    let mesh = item(1, at(Pos::ORIGIN, [-1.0, 0.0, -5.0]), 0.5, Shape::Mesh(blob), [0.3, 0.7, 0.4]);
    let pose = WorldPose { pos: at(Pos::ORIGIN, [1.2, 0.2, -4.0]), rot: DQuat::from_rotation_y(-0.3) };
    let shows = Shows::Picture { file: blob, both_sides: false };
    let face = Face { shows, size: [1.0; 2], lift: 0.0, by: pe_seams::MemberKey([0; 32]) };
    let face = FaceItem { face: Arc::new(face), pose, size: [1.0; 2], front: false };
    let objects = vec![
        (mesh.id, KeptObject { item: Some(mesh), ..Default::default() }),
        (ObjectId::from_u128(2), KeptObject { faces: vec![face], ..Default::default() }),
    ];
    let [kept, listed] = both(&objects);
    let cam = camera(Pos::ORIGIN, [0.0; 3], 0.0, 0.0);
    let stand_in = capture(&mut r, &kept, cam);
    assert_same(&stand_in.rgba, &capture(&mut r, &listed, cam).rgba, "the stand-in and the picture");
    assert!(stand_in.rgba.chunks(4).filter(|p| p[0] > 100 && p[1] < 60).count() > 500, "the picture isn't drawn");
    files.0.lock().unwrap().insert(blob, tetrahedron(1).into());
    let itself = capture(&mut r, &kept, cam);
    assert_eq!(r.unreadable_meshes().count(), 0);
    assert!(differing(&stand_in.rgba, &itself.rgba) > 200, "still the stand-in");
    assert_same(&itself.rgba, &capture(&mut r, &listed, cam).rgba, "the mesh");
}

/// Kept objects whose mesh files are so large that they are loaded beside the frames are their stand-ins until then, and
/// then themselves, though nothing of them changes. Each is written to the card again once, not in every frame until then.
#[test]
fn a_kept_mesh_loaded_beside_the_frames_is_drawn() {
    let Some(mut r) = renderer() else { return };
    // Triangles without an area make it large. They aren't drawn, since a renderer in software would take minutes.
    let mut file = tetrahedron(1);
    let count = file.len() - 4 * 12 - 4;
    file[count..count + 4].copy_from_slice(&80_004u32.to_le_bytes());
    file.resize(file.len() + 80_000 * 12, 0);
    let file: Arc<[u8]> = file.into();
    assert!(file.len() > 128 << 10, "{} bytes are loaded at once", file.len());
    // A file for each object: they are loaded one after the other, which takes some frames.
    let blob = |k: u32| BlobRef(Hash([1 + k as u8; 32]));
    let mesh = |k: u32| {
        let place = [f64::from(k % 5) * 1.5 - 3.0, f64::from(k / 5) - 1.5, -5.0];
        let it = item(1 + u128::from(k), at(Pos::ORIGIN, place), 0.5, Shape::Mesh(blob(k)), [0.3, 0.7, 0.4]);
        (it.id, KeptObject { item: Some(it), ..Default::default() })
    };
    let [kept, listed] = both(&(0..20).map(mesh).collect::<Vec<_>>());
    let cam = camera(Pos::ORIGIN, [0.0; 3], 0.0, 0.0);
    let stand_in = capture(&mut r, &listed, cam);
    r.set_mesh_source(Arc::new(Files(Mutex::new((0..20).map(|k| (blob(k), file.clone())).collect()))));
    assert_eq!(frame(&mut r, &kept, cam).kept_written, 20);
    assert_eq!(r.meshes_loading(), 20);
    let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let mut written = 0;
    while r.meshes_loading() > 0 {
        assert!(std::time::Instant::now() < until, "they never loaded");
        written += frame(&mut r, &kept, cam).kept_written as usize;
        let loaded = 20 - r.meshes_loading();
        assert!(written <= loaded, "{written} written when {loaded} had loaded");
    }
    let itself = capture(&mut r, &kept, cam);
    assert_eq!(r.unreadable_meshes().count(), 0);
    assert!(differing(&stand_in.rgba, &itself.rgba) > 200, "still the stand-ins");
    assert_same(&itself.rgba, &capture(&mut r, &listed, cam).rgba, "the meshes");
}

/// While a building's mesh file isn't here, neither eye sees the box for it from nearby, nor its shadow, though only one of
/// them is too near. From further away both do, and a small thing has its box all along.
#[test]
fn a_box_for_a_missing_mesh_never_stands_before_the_eyes() {
    let Some(mut r) = renderer() else { return };
    let mesh = |id: u128, p: [f64; 3], radius: f32| {
        let it = item(id, at(Pos::ORIGIN, p), 0.0, Shape::Mesh(BlobRef(Hash([id as u8; 32]))), [0.7, 0.4, 0.2]);
        (it.id, KeptObject { item: Some(DrawItem { radius, ..it }), ..Default::default() })
    };
    let floor =
        item(1, at(Pos::ORIGIN, [0.0, -1.5, 0.0]), 0.0, Shape::Box { half_extents: [60.0, 0.5, 60.0] }, [0.5; 3]);
    let floor = (floor.id, KeptObject { item: Some(floor), ..Default::default() });
    let (cup, building) = (mesh(2, [-1.0, 0.0, -4.0], 0.4), mesh(3, [0.0, 0.0, -15.0], 10.0));
    // The box's middle is 15 m away, and an eye needs 15 m: the left one has 15.3 m, the right one 14.7 m.
    let mut draw = |objects: &[(ObjectId, KeptObject)], back: f64| {
        both(objects).map(|mut s| {
            // Its shadow falls toward the eyes.
            s.environment.key_dir = [0.0, -0.5, 0.86];
            let eyes = [back + 0.3, back - 0.3].map(|z| camera(Pos::ORIGIN, [0.0, 1.6, z], 0.0, -0.2));
            let color = color_target(&r, 2);
            r.render_stereo(&s, eyes, &StereoTarget { color: &color, depth: None, extent: SIZE });
            [0, 1].map(|layer| read(&r, &color, layer))
        })
    };
    let (bare, street) = (draw(std::slice::from_ref(&floor), 0.0), draw(&[floor.clone(), cup.clone()], 0.0));
    let all = [floor.clone(), cup.clone(), building];
    let (near, far) = (draw(&all, 0.0), draw(&all, 3.0));
    let far_street = draw(&[floor, cup], 3.0);
    for (k, way) in ["kept", "listed"].into_iter().enumerate() {
        for (e, eye) in ["left", "right"].into_iter().enumerate() {
            assert_eq!(differing(&near[k][e], &street[k][e]), 0, "{way}: the {eye} eye sees the building's box");
            assert!(differing(&street[k][e], &bare[k][e]) > 300, "{way}: the {eye} eye doesn't see the cup's box");
            assert!(differing(&far[k][e], &far_street[k][e]) > 3_000, "{way}: the {eye} eye misses the box from afar");
        }
    }
}

/// Both of a headset's eyes see the kept world as they see a listed one. They are turned far apart, so each sees
/// regions that the other doesn't.
#[test]
fn both_eyes_see_the_kept_world() {
    let Some(mut r) = renderer() else { return };
    let [kept, listed] = both(&world(Pos::ORIGIN));
    let eyes = [camera(Pos::ORIGIN, [-0.03, 1.6, 0.0], 1.2, -0.1), camera(Pos::ORIGIN, [0.03, 1.6, 0.0], -1.2, -0.1)];
    let mut draw = |s: &Scene| {
        let color = color_target(&r, 2);
        r.render_stereo(s, eyes, &StereoTarget { color: &color, depth: None, extent: SIZE });
        [0, 1].map(|layer| read(&r, &color, layer))
    };
    let (a, b) = (draw(&kept), draw(&listed));
    assert_same(&a[0], &b[0], "the left eye");
    assert_same(&a[1], &b[1], "the right eye");
    assert!(differing(&a[0], &a[1]) > 1_000);
}

fn read(r: &Renderer, t: &wgpu::Texture, layer: u32) -> Vec<u8> {
    let ctx = r.context();
    let row = (SIZE[0] * 4).div_ceil(256) * 256;
    let buf = ctx.device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: u64::from(row * SIZE[1]),
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let mut enc = ctx.device.create_command_encoder(&Default::default());
    enc.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture: t,
            mip_level: 0,
            origin: wgpu::Origin3d { x: 0, y: 0, z: layer },
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &buf,
            layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(SIZE[1]) },
        },
        wgpu::Extent3d { width: SIZE[0], height: SIZE[1], depth_or_array_layers: 1 },
    );
    ctx.queue.submit([enc.finish()]);
    buf.slice(..).map_async(wgpu::MapMode::Read, |_| {});
    let wait = wgpu::PollType::Wait { submission_index: None, timeout: Some(Duration::from_secs(120)) };
    ctx.device.poll(wait).expect("poll");
    let data = buf.slice(..).get_mapped_range().expect("mapped");
    data.chunks(row as usize).flat_map(|l| l[..SIZE[0] as usize * 4].to_vec()).collect()
}
