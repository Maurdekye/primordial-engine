//! render.md 6 on a software adapter: mesh blobs draw as their own triangles, a mirroring scale draws the mirror
//! image (not the inside), a mesh's stand-in takes its scale once, and the fog and the white void. Like gpu.rs, these
//! never draw on the user's GPU and pass (reporting themselves skipped) where there is no software adapter.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use glam::DQuat;
use pe_render::camera::{Camera, DepthRange, Fov};
use pe_render::capture::Image;
use pe_render::gpu::AdapterChoice;
use pe_render::mesh::MeshSource;
use pe_render::pose::WorldPose;
use pe_render::scene::{DEFAULT_APPEARANCE, DrawItem, RenderSettings, Renderer, Scene};
use pe_render::testing::TestRenderer;
use pe_seams::{Appearance, BlobRef, Hash, ObjectId, Offset, Pos, Shape};

const SIZE: [u32; 2] = [256, 144];

#[track_caller]
fn renderer() -> Option<TestRenderer> {
    TestRenderer::new(AdapterChoice::SoftwareOnly, RenderSettings::default())
}

/// A mesh v1 blob (world-model.md 3.2).
fn pem1(vertices: &[[f32; 3]], triangles: &[[u32; 3]]) -> Vec<u8> {
    let mut b = b"PEM1".to_vec();
    b.extend((vertices.len() as u32).to_le_bytes());
    for c in vertices.iter().flatten() {
        b.extend(c.to_le_bytes());
    }
    b.extend((triangles.len() as u32).to_le_bytes());
    for i in triangles.iter().flatten() {
        b.extend(i.to_le_bytes());
    }
    b
}

/// The test's blob store.
#[derive(Default)]
struct Blobs(BTreeMap<BlobRef, Arc<[u8]>>);

impl MeshSource for Blobs {
    fn mesh(&self, blob: &BlobRef) -> Option<Arc<[u8]>> {
        self.0.get(blob).cloned()
    }
}

fn blob_ref(n: u8) -> BlobRef {
    BlobRef(Hash([n; 32]))
}

fn at(d: [f64; 3]) -> Pos {
    Pos::ORIGIN.checked_add(Offset(d)).unwrap()
}

fn item(id: u128, pos: [f64; 3], rot: DQuat, scale: [f32; 3], shape: Shape, radius: f32) -> DrawItem {
    DrawItem {
        id: ObjectId::from_u128(id),
        pose: WorldPose { pos: at(pos), rot },
        scale,
        shape,
        appearance: Appearance { base_color: [0.7, 0.45, 0.3, 1.0], ..DEFAULT_APPEARANCE },
        radius,
        material: None,
        outline: None,
        ghost: None,
        shadows: true,
    }
}

/// At the origin, looking down -z, with an infinite far plane.
fn camera() -> Camera {
    Camera::placed(
        WorldPose { pos: Pos::ORIGIN, rot: DQuat::IDENTITY },
        Fov::symmetric(1.0, SIZE[0] as f32 / SIZE[1] as f32),
        DepthRange::DESKTOP,
    )
}

fn capture(r: &mut Renderer, s: &Scene) -> Image {
    let p = r.capture(s, camera(), SIZE).expect("capture");
    p.wait(&r.context().device, Duration::from_secs(60)).expect("readback")
}

fn pixel(img: &Image, x: usize, y: usize) -> [u8; 4] {
    let i = (y * SIZE[0] as usize + x) * 4;
    img.rgba[i..i + 4].try_into().unwrap()
}

fn differs(a: [u8; 4], b: [u8; 4], by: u8) -> bool {
    a.iter().zip(&b).any(|(x, y)| x.abs_diff(*y) > by)
}

/// The largest difference of any channel of any pixel between two images.
fn largest_difference(a: &Image, b: &Image) -> u8 {
    a.rgba.iter().zip(&b.rgba).map(|(x, y)| x.abs_diff(*y)).max().unwrap_or(0)
}

/// The pixel a point `x`, `y` metres off-axis at `depth` metres projects to (vertical fov 1 rad).
fn project(x: f64, y: f64, depth: f64) -> (usize, usize) {
    let t = 0.5f64.tan();
    let aspect = SIZE[0] as f64 / SIZE[1] as f64;
    let (h, v) = (SIZE[0] as f64 / 2.0, SIZE[1] as f64 / 2.0);
    ((h + x / depth / (t * aspect) * h) as usize, (v - y / depth / t * v) as usize)
}

/// A right triangle facing the camera, filling the lower-left half of a 2 m square: its bounding stand-in (a box in
/// its bounding sphere) would cover the upper-right half too.
fn triangle() -> Vec<u8> {
    pem1(&[[-1.0, -1.0, 0.0], [1.0, -1.0, 0.0], [-1.0, 1.0, 0.0]], &[[0, 1, 2]])
}

#[test]
fn a_mesh_draws_its_own_triangles_not_its_stand_in() {
    let Some(mut r) = renderer() else { return };
    let mut blobs = Blobs::default();
    blobs.0.insert(blob_ref(1), triangle().into());
    r.set_mesh_source(Arc::new(blobs));
    let mut s = Scene::default();
    s.environment.ambient = [0.5; 3];
    s.items.push(item(1, [0.0, 0.0, -4.0], DQuat::IDENTITY, [1.0; 3], Shape::Mesh(blob_ref(1)), 2f32.sqrt()));
    let img = capture(&mut r, &s);
    let sky = pixel(&img, 2, 2);
    let (lx, ly) = project(-0.5, -0.5, 4.0);
    let (ux, uy) = project(0.6, 0.6, 4.0);
    assert!(differs(pixel(&img, lx, ly), sky, 8), "the triangle's lower-left isn't drawn");
    assert!(!differs(pixel(&img, ux, uy), sky, 1), "the upper-right, outside the triangle, is drawn: a stand-in?");
    assert_eq!(r.unreadable_meshes().count(), 0);
}

/// A unit ball of `seg` by `rings` faces, as a display mesh with a ball's smooth normals.
fn ball(seg: u32, rings: u32) -> pe_mesh::DisplayMesh {
    let mut m = pe_mesh::DisplayMesh::default();
    for r in 0..=rings {
        let (sy, cy) = (std::f32::consts::PI * r as f32 / rings as f32).sin_cos();
        for s in 0..=seg {
            let (sx, cx) = (std::f32::consts::TAU * s as f32 / seg as f32).sin_cos();
            m.positions.push([sy * cx, cy, -sy * sx]);
        }
    }
    m.normals = m.positions.clone();
    let row = seg + 1;
    for (r, s) in (0..rings).flat_map(|r| (0..seg).map(move |s| (r, s))) {
        let a = r * row + s;
        // At a pole one of the two triangles has no area.
        if r + 1 < rings {
            m.triangles.push([a, a + row, a + row + 1]);
        }
        if r > 0 {
            m.triangles.push([a, a + row + 1, a + 1]);
        }
    }
    m
}

/// A scene with one mesh of radius 1, close enough that its facets would show.
fn lit(shape: Shape) -> Scene {
    let mut s = Scene::default();
    s.environment.ambient = [0.2; 3];
    s.items.push(item(1, [0.0, 0.0, -3.0], DQuat::IDENTITY, [1.0; 3], shape, 1.0));
    s
}

/// The average difference of a channel between two images.
fn average_difference(a: &Image, b: &Image) -> f64 {
    let sum: u64 = a.rgba.iter().zip(&b.rgba).map(|(x, y)| u64::from(x.abs_diff(*y))).sum();
    sum as f64 / a.rgba.len() as f64
}

/// A display mesh is lit by the normals it holds: a coarse ball looks round, much nearer the built-in ball than the
/// same triangles as a collision mesh, which are drawn as facets.
#[test]
fn a_display_mesh_is_shaded_by_its_own_normals() {
    let Some(mut r) = renderer() else { return };
    let m = ball(32, 16);
    let mut blobs = Blobs::default();
    blobs.0.insert(blob_ref(1), m.to_bytes().expect("writes").into());
    blobs.0.insert(blob_ref(2), pem1(&m.positions, &m.triangles).into());
    r.set_mesh_source(Arc::new(blobs));
    let round = capture(&mut r, &lit(Shape::Sphere { radius: 1.0 }));
    let smooth = capture(&mut r, &lit(Shape::Mesh(blob_ref(1))));
    let faceted = capture(&mut r, &lit(Shape::Mesh(blob_ref(2))));
    assert_eq!(r.unreadable_meshes().count(), 0);
    let (s, f) = (average_difference(&smooth, &round), average_difference(&faceted, &round));
    assert!(s < 0.5, "the smooth ball differs from the built-in one by {s} on average");
    assert!(f > 4.0 * s.max(0.05), "facets differ by {f}, the smooth ball by {s}: no difference in shading");
}

/// A large mesh never holds a frame up: it is loaded beside the frames, its object a stand-in until then. One that
/// can't be read stays a stand-in, and says why.
#[test]
fn a_large_mesh_loads_beside_the_frames() {
    let Some(mut r) = renderer() else { return };
    let good = ball(256, 128).to_bytes().expect("writes");
    assert!(good.len() > 512 << 10, "{} bytes isn't large", good.len());
    let mut bad = good.clone();
    let at = bad.len() - 1;
    bad[at] = 0xff;
    let mut blobs = Blobs::default();
    blobs.0.insert(blob_ref(1), good.into());
    blobs.0.insert(blob_ref(2), bad.into());
    r.set_mesh_source(Arc::new(blobs));
    let round = capture(&mut r, &lit(Shape::Sphere { radius: 1.0 }));
    let mut load = |blob| {
        let first = capture(&mut r, &lit(Shape::Mesh(blob)));
        assert_eq!(r.meshes_loading(), 1, "the first frame loads it beside itself");
        let until = std::time::Instant::now() + Duration::from_secs(60);
        loop {
            let img = capture(&mut r, &lit(Shape::Mesh(blob)));
            if r.meshes_loading() == 0 {
                return (first, img);
            }
            assert!(std::time::Instant::now() < until, "it never loaded");
        }
    };
    let (before, after) = load(blob_ref(1));
    let (_, broken) = load(blob_ref(2));
    let (b, a) = (average_difference(&before, &round), average_difference(&after, &round));
    assert!(b > 4.0 * a.max(0.05), "before it loaded it differs from a ball by {b}, after by {a}");
    assert_eq!(largest_difference(&broken, &before), 0, "the broken one is still the stand-in");
    let why: Vec<_> = r.unreadable_meshes().map(|(b, e)| (*b, *e)).collect();
    let out_of_range = pe_render::mesh::MeshError::Display(pe_mesh::MeshError::IndexOutOfRange);
    assert_eq!(why, [(blob_ref(2), out_of_range)]);
}

/// A wedge: a closed, lopsided solid, so its mirror image differs from it and its inside would show if culled the wrong
/// way. And that mirror image.
fn wedges() -> [Vec<u8>; 2] {
    let v = [[-0.6f32, -0.4, -0.3], [0.8, -0.4, -0.3], [-0.6, 0.7, -0.3], [-0.6, -0.4, 0.4]];
    let t = [[0u32, 2, 1], [0, 1, 3], [0, 3, 2], [1, 2, 3]];
    [pem1(&v, &t), pem1(&v.map(|[x, y, z]| [-x, y, z]), &t.map(|[a, b, c]| [a, c, b]))]
}

/// A mirroring scale (one negative axis) draws the mirror image, as a mesh whose vertices are mirrored in the blob
/// does; and a built-in box drawn at a mirroring scale is the same box, not its inside.
#[test]
fn a_mirroring_scale_draws_the_mirror_image_not_the_inside() {
    let Some(mut r) = renderer() else { return };
    let [wedge, mirror_image] = wedges();
    let flat = pe_render::mesh::read_mesh(&wedge).expect("reads");
    let mut blobs = Blobs::default();
    blobs.0.insert(blob_ref(2), wedge.into());
    blobs.0.insert(blob_ref(3), mirror_image.into());
    r.set_mesh_source(Arc::new(blobs));
    let rot = DQuat::from_rotation_y(0.6) * DQuat::from_rotation_x(0.3);
    let scene = |shape: Shape, mirrored: bool| {
        let mut s = Scene::default();
        let x = if mirrored { -1.0 } else { 1.0 };
        s.items.push(item(1, [0.0, 0.0, -3.0], rot, [x, 1.0, 1.0], shape, 1.2));
        s
    };
    let scaled = capture(&mut r, &scene(Shape::Mesh(blob_ref(2)), true));
    let built = capture(&mut r, &scene(Shape::Mesh(blob_ref(3)), false));
    let sky = pixel(&scaled, 2, 2);
    let drawn = scaled.rgba.chunks(4).filter(|p| differs((*p).try_into().unwrap(), sky, 8)).count();
    assert!(drawn > 1500, "the mirrored wedge covers only {drawn} px");
    let d = largest_difference(&scaled, &built);
    assert!(d <= 2, "the mirrored wedge differs from the mirrored blob by up to {d}");

    let cube = Shape::Box { half_extents: [0.5, 0.4, 0.3] };
    // The same wedge as a display mesh, with each face's own normal, mirrors the same way.
    let mut blobs = Blobs::default();
    let wedge = pe_mesh::DisplayMesh {
        triangles: (0..flat.positions.len() as u32 / 3).map(|t| [3 * t, 3 * t + 1, 3 * t + 2]).collect(),
        positions: flat.positions,
        normals: flat.normals,
        ..Default::default()
    };
    blobs.0.insert(blob_ref(4), wedge.to_bytes().expect("writes").into());
    r.set_mesh_source(Arc::new(blobs));
    let display = capture(&mut r, &scene(Shape::Mesh(blob_ref(4)), true));
    let d = largest_difference(&display, &built);
    assert!(d <= 2, "the mirrored display mesh differs from the mirrored blob by up to {d}");

    let plain = capture(&mut r, &scene(cube, false));
    let mirrored = capture(&mut r, &scene(cube, true));
    let d = largest_difference(&plain, &mirrored);
    assert!(d <= 2, "a box at a mirroring scale differs from it by up to {d}: drawn inside out?");
}

/// A mirrored thing's shadow, outline and ghost are those of its mirror image too.
#[test]
fn a_mirrored_thing_is_right_in_every_pass() {
    let Some(mut r) = renderer() else { return };
    let [wedge, mirror_image] = wedges();
    r.set_mesh_source(Arc::new(Blobs([(blob_ref(2), wedge.into()), (blob_ref(3), mirror_image.into())].into())));
    let rot = DQuat::from_rotation_y(0.6) * DQuat::from_rotation_x(0.3);
    let scene = |shape: Shape, x: f32, passes: [bool; 3]| {
        let mut s = Scene::default();
        s.environment.key_dir = [0.3, -0.8, -0.5];
        let [shadows, outline, ghost] = passes;
        let ground = Shape::Box { half_extents: [4.0, 0.1, 4.0] };
        s.items.push(item(1, [0.0, -1.0, -4.0], DQuat::IDENTITY, [1.0; 3], ground, 6.0));
        s.items.push(DrawItem {
            outline: outline.then_some([1.0, 0.5, 0.0, 1.0]),
            ghost: ghost.then_some((WorldPose { pos: at([-1.2, 0.2, -3.5]), rot }, 0.6)),
            shadows,
            ..item(2, [0.5, 0.0, -3.0], rot, [x, 1.0, 1.0], shape, 1.2)
        });
        s
    };
    for (shape, mirror_image) in [
        (Shape::Mesh(blob_ref(2)), Shape::Mesh(blob_ref(3))),
        (Shape::Box { half_extents: [0.5, 0.4, 0.3] }, Shape::Box { half_extents: [0.5, 0.4, 0.3] }),
        (Shape::Capsule { radius: 0.3, half_height: 0.3 }, Shape::Capsule { radius: 0.3, half_height: 0.3 }),
        (Shape::Sphere { radius: 0.5 }, Shape::Sphere { radius: 0.5 }),
    ] {
        let all = capture(&mut r, &scene(shape, -1.0, [true; 3]));
        let right = capture(&mut r, &scene(mirror_image, 1.0, [true; 3]));
        // Edges fall between the samples a little differently: a ball's sides are drawn from other corners.
        let off = all.rgba.chunks(4).zip(right.rgba.chunks(4));
        let off = off.filter(|(a, b)| differs((*a).try_into().unwrap(), (*b).try_into().unwrap(), 8)).count();
        assert!(off <= 20, "{shape:?}: {off} pixels aren't its mirror image's");
        for (pass, name) in ["shadow", "outline", "ghost"].into_iter().enumerate() {
            let without = capture(&mut r, &scene(shape, -1.0, std::array::from_fn(|k| k != pass)));
            let d = largest_difference(&all, &without);
            assert!(d > 20, "{shape:?}: the {name} isn't seen: {d}");
        }
    }
}

/// A flat shape has one front, where its own Z axis points: a scale turns it over with Z alone, mirroring or not.
#[test]
fn a_flat_shape_faces_where_its_own_axis_points() {
    let Some(mut r) = renderer() else { return };
    let square = Shape::Flat { half_extents: [1.0, 1.0] };
    for scale in [[1.0, 1.0, 1.0], [-1.0, 1.0, 1.0], [1.0, 1.0, -1.0], [-1.0, 1.0, -1.0], [-1.0, -1.0, -1.0]] {
        for turned in [false, true] {
            let rot = DQuat::from_rotation_y(if turned { std::f64::consts::PI } else { 0.0 });
            let mut s = Scene::default();
            s.environment.ambient = [0.5; 3];
            s.items.push(item(1, [0.0, 0.0, -4.0], rot, scale, square, 1.5));
            let img = capture(&mut r, &s);
            let seen = differs(pixel(&img, SIZE[0] as usize / 2, SIZE[1] as usize / 2), pixel(&img, 2, 2), 8);
            assert_eq!(seen, (scale[2] > 0.0) != turned, "at {scale:?}, turned round: {turned}");
        }
    }
}

/// A mesh with no blob yet draws as a box inside its bounding sphere, and its scale counts once: `radius` already
/// holds it (as the view gives it), so a mesh of radius 1 at scale 2 is the box a radius-2 sphere holds.
#[test]
fn a_mesh_stand_in_takes_its_scale_once() {
    let Some(mut r) = renderer() else { return };
    let rot = DQuat::from_rotation_y(0.5);
    let mut held = Scene::default();
    held.items.push(item(1, [0.0, 0.0, -6.0], rot, [2.0; 3], Shape::Mesh(blob_ref(9)), 2.0));
    let mut boxed = Scene::default();
    let h = 2.0 / 3f32.sqrt();
    boxed.items.push(item(1, [0.0, 0.0, -6.0], rot, [1.0; 3], Shape::Box { half_extents: [h; 3] }, 2.0));
    let a = capture(&mut r, &held);
    let b = capture(&mut r, &boxed);
    let d = largest_difference(&a, &b);
    assert!(d <= 2, "the stand-in differs from the box in its bounding sphere by up to {d}");
}

/// The white void: at a veil of 1, every pixel past arm's length is the sky's; within it the hands still show.
#[test]
fn a_full_veil_is_all_sky_but_the_hands() {
    let Some(mut r) = renderer() else { return };
    let mut s = Scene::default();
    s.environment.sky = [0.8, 0.83, 0.86];
    s.environment.veil = 1.0;
    let floor = Shape::Box { half_extents: [3.0, 0.05, 3.0] };
    s.items.push(item(1, [0.0, -1.0, -3.0], DQuat::IDENTITY, [1.0; 3], floor, 3.0));
    s.items.push(item(2, [0.4, 0.0, -2.0], DQuat::IDENTITY, [1.0; 3], Shape::Sphere { radius: 0.3 }, 0.3));
    let img = capture(&mut r, &s);
    let sky = pixel(&img, 2, 2);
    let off = img.rgba.chunks(4).filter(|p| differs((*p).try_into().unwrap(), sky, 1)).count();
    assert_eq!(off, 0, "{off} pixels aren't the sky's colour under a full veil");
    // A hand, 35 cm from the eye, shows faintly in the void.
    s.items.push(item(3, [-0.1, 0.0, -0.35], DQuat::IDENTITY, [1.0; 3], Shape::Sphere { radius: 0.04 }, 0.04));
    let hand = capture(&mut r, &s);
    let (x, y) = project(-0.1, 0.0, 0.35);
    assert!(differs(pixel(&hand, x, y), sky, 8), "the hand is lost in the void");
    s.environment.veil = 0.0;
    let open = capture(&mut r, &s);
    let (x, y) = project(0.4, 0.0, 2.0);
    assert!(differs(pixel(&open, x, y), sky, 8), "with no veil the ball is drawn");
}

/// Fog: a surface far past the fog's reach is the sky's colour, a near one keeps its own, and with no fog the far
/// one is drawn as before.
#[test]
fn fog_hides_the_far_and_keeps_the_near() {
    let Some(mut r) = renderer() else { return };
    let mut s = Scene::default();
    s.environment.sky = [0.8, 0.83, 0.86];
    s.environment.ambient = [0.4; 3];
    s.items.push(item(1, [0.0, 0.0, -60.0], DQuat::IDENTITY, [1.0; 3], Shape::Sphere { radius: 6.0 }, 6.0));
    s.items.push(item(2, [-0.25, 0.0, -1.5], DQuat::IDENTITY, [1.0; 3], Shape::Sphere { radius: 0.1 }, 0.1));
    let clear = capture(&mut r, &s);
    // At 3/60 per metre a surface 54 m away keeps e^-7.3 of its colour, 1.4 m away 99.5 %.
    s.environment.fog_density = 3.0 / 60.0;
    let fogged = capture(&mut r, &s);
    let sky = pixel(&fogged, 2, 2);
    let (fx, fy) = project(0.0, 0.0, 60.0);
    let (nx, ny) = project(-0.25, 0.0, 1.5);
    assert!(differs(pixel(&clear, fx, fy), sky, 8), "without fog the far ball is drawn");
    assert!(!differs(pixel(&fogged, fx, fy), sky, 1), "in fog the far ball is the sky's colour");
    assert!(!differs(pixel(&fogged, nx, ny), pixel(&clear, nx, ny), 3), "in fog the near ball keeps its colour");
}
