//! render.md 6.2, materials beyond plain colours, on a software adapter: pictures on every shape the right way up, bumps
//! lit from the right side, holes with their shadows, see-through things in order, and what shows while a picture isn't
//! there.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use glam::DQuat;
use pe_render::camera::{Camera, DepthRange, Fov};
use pe_render::capture::Image;
use pe_render::faces::{FaceImage, FaceSource, Has, ImageKey, ImageSource, Read, fitted};
use pe_render::gpu::AdapterChoice;
use pe_render::kept::{Kept, KeptObject};
use pe_render::mesh::MeshSource;
use pe_render::pose::WorldPose;
use pe_render::scene::{DEFAULT_APPEARANCE, DrawItem, LightItem, RenderSettings, Renderer, Scene};
use pe_render::testing::TestRenderer;
use pe_seams::{
    Appearance, Blend, BlobRef, Hash, Light, LightKind, Maps, Material, MemberKey, ObjectId, Offset, Pos, Shape,
};

const SIZE: [u32; 2] = [256, 144];

fn file(k: u8) -> BlobRef {
    BlobRef(Hash([k; 32]))
}

/// The images of a test's materials, each with its version, and the player it hides.
#[derive(Default)]
struct Files {
    images: Mutex<BTreeMap<ImageKey, (u64, Arc<FaceImage>)>>,
    hidden: Mutex<Option<MemberKey>>,
}

impl Files {
    fn put(&self, k: u8, image: FaceImage) {
        let mut images = self.images.lock().unwrap();
        let version = images.len() as u64 + images.values().map(|i| i.0).max().unwrap_or(0) + 1;
        if image.read == Read::Colour {
            let (w, h) = (image.width, image.height);
            let solid = FaceImage::read(w, h, image.rgba().to_vec(), 2048, Read::Opaque).unwrap();
            images.insert(ImageKey::File(file(k), Read::Opaque), (version, Arc::new(solid)));
        }
        images.insert(ImageKey::File(file(k), image.read), (version, Arc::new(image)));
    }
}

impl ImageSource for Files {
    fn image(&self, key: &ImageKey, side: u32, has: Option<Has>) -> Option<(u64, Arc<FaceImage>)> {
        let (version, image) = self.images.lock().unwrap().get(key)?.clone();
        let had = has.is_some_and(|h| h.version == version && h.side >= fitted(image.side(), side));
        (!had).then_some((version, image))
    }
}

impl FaceSource for Files {
    fn face(&self, _: &pe_seams::Face) -> Option<ImageKey> {
        None
    }

    fn average(&self, _: &pe_seams::Face) -> Option<[f32; 3]> {
        None
    }

    fn hides(&self, by: &MemberKey) -> bool {
        *self.hidden.lock().unwrap() == Some(*by)
    }
}

struct Meshes(BTreeMap<BlobRef, Arc<[u8]>>);

impl MeshSource for Meshes {
    fn mesh(&self, blob: &BlobRef) -> Option<Arc<[u8]>> {
        self.0.get(blob).cloned()
    }
}

#[track_caller]
fn renderer() -> Option<(TestRenderer, Arc<Files>)> {
    let mut r = TestRenderer::new(AdapterChoice::SoftwareOnly, RenderSettings::default())?;
    let files = Arc::new(Files::default());
    r.set_face_source(files.clone());
    Some((r, files))
}

/// `side` x `side` pixels, each by its place from the top left.
fn image(side: u32, read: Read, of: impl Fn(u32, u32) -> [u8; 4]) -> FaceImage {
    let px = (0..side * side).flat_map(|i| of(i % side, i / side)).collect();
    FaceImage::read(side, side, px, 2048, read).unwrap()
}

/// Red top left, green top right, blue bottom left; bottom right yellow, or clear.
fn quarters(clear: bool) -> FaceImage {
    image(64, Read::Colour, |x, y| match (x < 32, y < 32) {
        (true, true) => [230, 20, 20, 255],
        (false, true) => [20, 230, 20, 255],
        (true, false) => [20, 20, 230, 255],
        (false, false) if clear => [230, 230, 20, 0],
        (false, false) => [230, 230, 20, 255],
    })
}

fn material(set: impl FnOnce(&mut Material)) -> Option<Arc<Material>> {
    let mut m = Material { color: [1.0; 4], ..Material::PLAIN };
    set(&mut m);
    Some(Arc::new(m))
}

fn with_color_map(k: u8) -> Option<Arc<Material>> {
    material(|m| m.maps.color = Some(file(k)))
}

fn place(d: [f64; 3]) -> WorldPose {
    WorldPose { pos: Pos::ORIGIN.checked_add(Offset(d)).unwrap(), rot: DQuat::IDENTITY }
}

/// White, 4 m ahead.
fn item(id: u128, shape: Shape, material: Option<Arc<Material>>) -> DrawItem {
    let color = material.as_ref().map_or([1.0; 4], |m| m.color);
    DrawItem {
        id: ObjectId::from_u128(id),
        pose: place([0.0, 0.0, -4.0]),
        scale: [1.0; 3],
        shape,
        appearance: Appearance { base_color: color, ..DEFAULT_APPEARANCE },
        material,
        radius: 2.0,
        outline: None,
        ghost: None,
        shadows: true,
    }
}

const SQUARE: Shape = Shape::Flat { half_extents: [1.0, 1.0] };

fn scene(items: Vec<DrawItem>) -> Scene {
    let mut s = Scene { items, ..Scene::default() };
    s.environment.ambient = [0.6; 3];
    s
}

fn camera() -> Camera {
    let eye = WorldPose { pos: Pos::ORIGIN, rot: DQuat::IDENTITY };
    Camera::placed(eye, Fov::symmetric(1.0, SIZE[0] as f32 / SIZE[1] as f32), DepthRange::DESKTOP)
}

fn once(r: &mut Renderer, s: &Scene) -> Image {
    let p = r.capture(s, camera(), SIZE).expect("capture");
    p.wait(&r.context().device, Duration::from_secs(60)).expect("readback")
}

/// The picture once the pipelines for materials are made and every image is on the card.
fn settled(r: &mut Renderer, s: &Scene) -> Image {
    for _ in 0..12_000 {
        let img = once(r, s);
        if r.at_rest() {
            return img;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("the materials never came");
}

/// The pixel a point `x`, `y` metres off-axis at 4 m projects to.
fn at(img: &Image, x: f64, y: f64) -> [u8; 3] {
    let v = SIZE[1] as f64 / 2.0 / (4.0 * 0.5f64.tan());
    let (px, py) = ((SIZE[0] as f64 / 2.0 + x * v) as usize, (SIZE[1] as f64 / 2.0 - y * v) as usize);
    let i = (py * SIZE[0] as usize + px) * 4;
    img.rgba[i..i + 3].try_into().unwrap()
}

/// The primary colours in it: those channels over half the brightest.
fn hue(p: [u8; 3]) -> [bool; 3] {
    let most = p.into_iter().max().unwrap();
    assert!(most > 40, "something is drawn: {p:?}");
    p.map(|c| c > most / 2)
}

const RED: [bool; 3] = [true, false, false];
const GREEN: [bool; 3] = [false, true, false];
const BLUE: [bool; 3] = [false, false, true];
const YELLOW: [bool; 3] = [true, true, false];

fn brightness(p: [u8; 3]) -> i32 {
    p.into_iter().map(i32::from).sum()
}

/// On every shape a player can make, looked at from its front, and on a box from above and below: whole, upright and not
/// mirrored.
#[test]
fn a_picture_is_upright_on_every_shape() {
    let Some((mut r, files)) = renderer() else { return };
    files.put(1, quarters(false));
    let half_pi = std::f64::consts::FRAC_PI_2;
    let cases = [
        ("square", SQUARE, DQuat::IDENTITY),
        ("box", Shape::Box { half_extents: [1.0; 3] }, DQuat::IDENTITY),
        ("box, its right side", Shape::Box { half_extents: [1.0; 3] }, DQuat::from_rotation_y(-half_pi)),
        ("box, its back", Shape::Box { half_extents: [1.0; 3] }, DQuat::from_rotation_y(2.0 * half_pi)),
        ("box, its top", Shape::Box { half_extents: [1.0; 3] }, DQuat::from_rotation_x(half_pi)),
        ("box, its bottom", Shape::Box { half_extents: [1.0; 3] }, DQuat::from_rotation_x(-half_pi)),
        ("sphere", Shape::Sphere { radius: 1.0 }, DQuat::IDENTITY),
        ("capsule", Shape::Capsule { radius: 0.5, half_height: 0.5 }, DQuat::IDENTITY),
    ];
    for (what, shape, rot) in cases {
        let mut it = item(1, shape, with_color_map(1));
        it.pose.rot = rot;
        let img = settled(&mut r, &scene(vec![it]));
        let seen = [[-0.2, 0.2], [0.2, 0.2], [-0.2, -0.2], [0.2, -0.2]].map(|[x, y]| hue(at(&img, x, y)));
        assert_eq!(seen, [RED, GREEN, BLUE, YELLOW], "{what}");
    }
}

/// Repeated twice across and once down, and moved by a quarter.
#[test]
fn a_picture_repeats_and_slides() {
    let Some((mut r, files)) = renderer() else { return };
    files.put(1, quarters(false));
    let tiled = |offset, clamp| {
        let m = material(|m| (m.maps.color, m.tile, m.offset, m.clamp) = (Some(file(1)), [2.0, 1.0], offset, clamp));
        scene(vec![item(1, SQUARE, m)])
    };
    let img = settled(&mut r, &tiled([0.0; 2], false));
    let row = |img: &Image| [-0.75, -0.25, 0.25, 0.75].map(|x| hue(at(img, x, 0.5)));
    assert_eq!(row(&img), [RED, GREEN, RED, GREEN]);
    let img = settled(&mut r, &tiled([0.5, 0.0], false));
    assert_eq!(row(&img), [GREEN, RED, GREEN, RED], "half a picture on");
    let img = settled(&mut r, &tiled([0.0; 2], true));
    assert_eq!(row(&img), [RED, GREEN, GREEN, GREEN], "its last pixel goes on");
}

/// What shows before the image is there, and for a player who hides who made it, is the value alone; and an image that is
/// swapped is the new one.
#[test]
fn the_values_show_until_the_image_does() {
    let Some((mut r, files)) = renderer() else { return };
    let by = MemberKey([7; 32]);
    let m = material(|m| (m.maps.color, m.by, m.color) = (Some(file(1)), Some(by), [1.0, 1.0, 0.0, 1.0]));
    let s = scene(vec![item(1, SQUARE, m)]);
    let first = once(&mut r, &s);
    assert_eq!(hue(at(&first, -0.5, 0.5)), YELLOW, "in the very first picture");
    let without = settled(&mut r, &s);
    assert_eq!(hue(at(&without, -0.5, 0.5)), YELLOW, "and with its pipelines made");
    files.put(1, quarters(false));
    let img = settled(&mut r, &s);
    assert_eq!(hue(at(&img, -0.5, 0.5)), RED);
    *files.hidden.lock().unwrap() = Some(by);
    let img = settled(&mut r, &s);
    assert_eq!(hue(at(&img, -0.5, 0.5)), YELLOW, "hidden");
    *files.hidden.lock().unwrap() = None;
    files.put(1, image(8, Read::Colour, |_, _| [20, 230, 20, 255]));
    // One that is here is asked for in every 16th picture.
    (0..16).for_each(|_| _ = once(&mut r, &s));
    let img = settled(&mut r, &s);
    assert_eq!(hue(at(&img, -0.5, 0.5)), GREEN, "swapped");
}

/// Another image in a material that is seen: the one it had stays until the new one is here, and nothing shows in between,
/// kept or loose. One that never comes gives way to the values after two seconds.
#[test]
fn an_image_stays_until_the_next_is_here() {
    let Some((mut r, files)) = renderer() else { return };
    files.put(1, image(64, Read::Colour, |_, _| [230, 20, 20, 255]));
    let shows = |k: u8| {
        let m = |m: &mut Material| {
            (m.source, m.color) = (Some(ObjectId::from_u128(77)), [1.0, 1.0, 0.0, 1.0]);
            m.maps.color = Some(file(k));
        };
        item(1, SQUARE, material(m))
    };
    // Each picture looks at a few things at rest again. With so many others, not at the one the test is about.
    let others: Vec<(ObjectId, Kept)> = (1_000..3_000)
        .map(|id| {
            let far = DrawItem { pose: place([0.0, 0.0, 50.0]), ..item(id, SQUARE, None) };
            (far.id, KeptObject { item: Some(far), ..Default::default() }.into())
        })
        .collect();
    for kept in [false, true] {
        let with = |k: u8| {
            let mut s = scene(vec![]);
            if kept {
                let it = KeptObject { item: Some(shows(k)), ..Default::default() };
                s.kept.insert(ObjectId::from_u128(1), it.into());
                others.iter().for_each(|(id, it)| drop(s.kept.insert(*id, it.clone())));
            } else {
                s.items.push(shows(k));
            }
            s
        };
        let look = |img: &Image| hue(at(img, 0.02, 0.02));
        assert_eq!(look(&settled(&mut r, &with(1))), RED, "kept: {kept}");
        let new = if kept { 4 } else { 2 };
        // One in between never comes, and what is seen is still the first.
        for k in [new + 1, new] {
            for _ in 0..3 {
                assert_eq!(look(&once(&mut r, &with(k))), RED, "kept: {kept}, {k} isn't here");
            }
        }
        files.put(new, image(64, Read::Colour, |_, _| [20, 230, 20, 255]));
        let start = Instant::now();
        loop {
            let img = once(&mut r, &with(new));
            if look(&img) == GREEN {
                break;
            }
            assert_eq!(look(&img), RED, "nothing else in between");
            assert!(start.elapsed() < Duration::from_secs(2), "kept: {kept}, it never came");
        }
        // The very same scene: a thing at rest isn't looked at again meanwhile.
        let nine = with(9);
        assert_eq!(look(&once(&mut r, &nine)), GREEN);
        std::thread::sleep(Duration::from_millis(2_100));
        assert_eq!(look(&once(&mut r, &nine)), YELLOW, "kept: {kept}, it doesn't stay for ever");
    }
}

/// The alpha of a solid surface's colour and of a glow says nothing, also far away, where a pixel covers much of the
/// image.
#[test]
fn colours_under_a_clear_alpha_show_on_a_solid_surface() {
    let Some((mut r, files)) = renderer() else { return };
    // Mostly clear, with some that isn't, of another colour.
    files.put(
        1,
        image(64, Read::Colour, |x, y| if (x + y).is_multiple_of(16) { [230, 20, 20, 255] } else { [20, 230, 20, 0] }),
    );
    for tile in [1.0, 40.0] {
        let map = material(|m| (m.maps.color, m.tile) = (Some(file(1)), [tile; 2]));
        let img = settled(&mut r, &scene(vec![item(1, SQUARE, map)]));
        assert_eq!(hue(at(&img, 0.1, -0.1)), GREEN, "{tile} times across");
        let mut glows = item(1, SQUARE, material(|m| (m.maps.emissive, m.tile) = (Some(file(1)), [tile; 2])));
        glows.appearance.emissive = [1.0; 3];
        let mut dark = scene(vec![glows]);
        (dark.environment.ambient, dark.environment.key_color) = ([0.0; 3], [0.0; 3]);
        assert_eq!(hue(at(&settled(&mut r, &dark), 0.1, -0.1)), GREEN, "a glow, {tile} times across");
    }
}

/// A two-metre square as a mesh file, with or without tangents, and with vertex colours if given.
fn square_file(tangents: bool, colours: &[[u8; 4]]) -> Arc<[u8]> {
    let m = pe_mesh::DisplayMesh {
        positions: vec![[-1.0, -1.0, 0.0], [1.0, -1.0, 0.0], [1.0, 1.0, 0.0], [-1.0, 1.0, 0.0]],
        normals: vec![[0.0, 0.0, 1.0]; 4],
        uv: vec![[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]],
        tangents: if tangents { vec![[1.0, 0.0, 0.0, 1.0]; 4] } else { Vec::new() },
        colours: colours.to_vec(),
        triangles: vec![[0, 1, 2], [0, 2, 3]],
    };
    m.to_bytes().expect("a mesh").into()
}

/// A map whose bumps all lean one way is lit from there: with the mesh's tangents, with those worked out from the picture,
/// on a mirrored thing, with the picture tiled backwards, from behind, and with its green the other way up.
#[test]
fn bumps_are_lit_from_the_side_they_lean_to() {
    let Some((mut r, files)) = renderer() else { return };
    let (given, worked_out) = (file(10), file(11));
    r.set_mesh_source(Arc::new(Meshes(
        [(given, square_file(true, &[])), (worked_out, square_file(false, &[]))].into(),
    )));
    // Leaning to the picture's right (0.6, 0, 0.8), and to its top.
    files.put(1, image(4, Read::Normal, |_, _| [204, 128, 230, 255]));
    files.put(2, image(4, Read::Normal, |_, _| [128, 204, 230, 255]));
    let mut lit_from = |shape: Shape, map: u8, change: &dyn Fn(&mut Material, &mut DrawItem)| {
        let mut m = Material { color: [1.0; 4], ..Material::PLAIN };
        m.maps.normal = Some(file(map));
        let mut it = item(1, shape, None);
        change(&mut m, &mut it);
        it.material = Some(Arc::new(m));
        let mut side = |key_dir: [f32; 3]| {
            let mut s = scene(vec![it.clone()]);
            s.environment.ambient = [0.02; 3];
            s.environment.key_dir = key_dir;
            brightness(at(&settled(&mut r, &s), 0.3, 0.3))
        };
        // The light travels away from where it comes from.
        let [left, right, below, above] =
            [[0.7, 0.0, -0.7], [-0.7, 0.0, -0.7], [0.0, 0.7, -0.7], [0.0, -0.7, -0.7]].map(&mut side);
        match (right - left, above - below) {
            (x, y) if x > 60 && y.abs() < 20 => "right",
            (x, y) if x < -60 && y.abs() < 20 => "left",
            (x, y) if y > 60 && x.abs() < 20 => "above",
            (x, y) if y < -60 && x.abs() < 20 => "below",
            other => panic!("{other:?}"),
        }
    };
    let turned = |it: &mut DrawItem| it.pose.rot = DQuat::from_rotation_y(std::f64::consts::PI);
    for shape in [SQUARE, Shape::Box { half_extents: [1.0; 3] }, Shape::Mesh(given), Shape::Mesh(worked_out)] {
        assert_eq!(lit_from(shape, 1, &|_, _| {}), "right", "{shape:?}");
        assert_eq!(lit_from(shape, 2, &|_, _| {}), "above", "{shape:?}");
        assert_eq!(lit_from(shape, 2, &|m, _| m.green_down = true), "below", "{shape:?}");
        assert_eq!(lit_from(shape, 1, &|m, _| m.tile = [-1.0, 1.0]), "left", "{shape:?}, tiled backwards");
    }
    for shape in [SQUARE, Shape::Box { half_extents: [1.0; 3] }, Shape::Mesh(given), Shape::Mesh(worked_out)] {
        // The mirrored picture leans the other way; upwards stays upwards.
        assert_eq!(lit_from(shape, 1, &|_, it| it.scale = [-1.0, 1.0, 1.0]), "left", "{shape:?}, mirrored");
        assert_eq!(lit_from(shape, 2, &|_, it| it.scale = [-1.0, 1.0, 1.0]), "above", "{shape:?}, mirrored");
        if matches!(shape, Shape::Box { .. }) {
            continue;
        }
        // A bump is a hollow from behind. The picture's right is on the left there.
        let behind = |m: &mut Material, it: &mut DrawItem| {
            m.both_sides = true;
            turned(it);
        };
        assert_eq!(lit_from(shape, 1, &behind), "right", "{shape:?}, from behind");
        assert_eq!(lit_from(shape, 2, &behind), "below", "{shape:?}, from behind");
    }
}

/// Each map multiplies its value: green for the roughness, blue for the metalness, red for the occlusion, which dims the
/// ambient light alone.
#[test]
fn each_map_reads_its_own_channel() {
    let Some((mut r, files)) = renderer() else { return };
    let only = |k: usize| image(4, Read::Values, move |_, _| [0, 1, 2, 3].map(|c| if c == k { 255 } else { 0 }));
    let without = |k: usize| image(4, Read::Values, move |_, _| [0, 1, 2, 3].map(|c| if c == k { 0 } else { 255 }));
    for k in 0..3 {
        files.put(1 + k as u8, only(k));
        files.put(11 + k as u8, without(k));
    }
    let mut drawn = |maps: Maps| {
        let mut it = item(1, SQUARE, material(|m| m.maps = maps));
        (it.appearance.roughness, it.appearance.metalness) = (0.5, 1.0);
        let mut s = scene(vec![it]);
        // Straight on, so that a polished square mirrors the light at its middle.
        s.environment.key_dir = [0.0, 0.0, -1.0];
        let lit = at(&settled(&mut r, &s), 0.02, 0.02);
        // And in the ambient light alone, which can't be told beside a light that strong.
        s.environment.key_color = [0.0; 3];
        [lit, at(&settled(&mut r, &s), 0.02, 0.02)]
    };
    let plain = drawn(Maps::default());
    let near = |a: [[u8; 3]; 2], b: [[u8; 3]; 2]| (0..6).all(|k| a[k / 3][k % 3].abs_diff(b[k / 3][k % 3]) <= 2);
    let (red, green, blue) = (Some(file(1)), Some(file(2)), Some(file(3)));
    assert!(near(drawn(Maps { roughness: green, ..Maps::default() }), plain), "full green leaves the roughness");
    assert!(near(drawn(Maps { metalness: blue, ..Maps::default() }), plain));
    assert!(near(drawn(Maps { occlusion: red, ..Maps::default() }), plain));
    let (red, green, blue) = (Some(file(11)), Some(file(12)), Some(file(13)));
    for maps in [
        Maps { roughness: green, ..Maps::default() },
        Maps { metalness: blue, ..Maps::default() },
        Maps { occlusion: red, ..Maps::default() },
    ] {
        assert!(!near(drawn(maps), plain), "{maps:?}");
    }
}

/// An unlit surface shows its colour, whatever light there is, and a glow map says where a thing glows.
#[test]
fn an_unlit_surface_needs_no_light_and_a_glow_map_glows() {
    let Some((mut r, files)) = renderer() else { return };
    files.put(1, quarters(false));
    let mut dark = scene(vec![item(1, SQUARE, material(|m| (m.maps.color, m.unlit) = (Some(file(1)), true)))]);
    dark.environment.ambient = [0.0; 3];
    dark.environment.key_color = [0.0; 3];
    let img = settled(&mut r, &dark);
    let p = at(&img, -0.5, 0.5);
    assert!((0..3).all(|k| p[k].abs_diff([230, 20, 20][k]) <= 2), "the file's own pixel: {p:?}");
    let mut glows = item(1, SQUARE, material(|m| m.maps.emissive = Some(file(1))));
    glows.appearance.emissive = [1.0; 3];
    dark.items = vec![glows];
    let img = settled(&mut r, &dark);
    assert_eq!([at(&img, -0.5, 0.5), at(&img, 0.5, 0.5)].map(hue), [RED, GREEN]);
}

/// A hole shows what is behind it, casts no shadow, and hides nothing; the rest does all three.
#[test]
fn a_cut_out_surface_has_holes_and_so_has_its_shadow() {
    let Some((mut r, files)) = renderer() else { return };
    files.put(1, quarters(true));
    // The leaf at 4 m, and a white wall a metre behind it, which the light meets straight on.
    let mut wall = item(2, Shape::Box { half_extents: [3.0, 3.0, 0.1] }, None);
    wall.pose = place([0.0, 0.0, -5.0]);
    let leaf = item(1, SQUARE, material(|m| (m.maps.color, m.blend) = (Some(file(1)), Blend::Cutout)));
    let mut s = scene(vec![leaf, wall]);
    s.environment.ambient = [0.1; 3];
    s.environment.key_dir = [0.0, 0.0, -1.0];
    let img = settled(&mut r, &s);
    assert_eq!(hue(at(&img, -0.5, 0.5)), RED);
    let (hole, open) = (brightness(at(&img, 0.4, -0.4)), brightness(at(&img, 1.6, 0.0)));
    assert!((hole - open).abs() < 30, "through the hole the wall is lit: {hole}, beside it {open}");
    // From the side the leaf's shadow is seen beside it, with a cutoff of nothing too: what is wholly clear isn't there.
    s.environment.key_dir = [1.0, 0.0, -1.0];
    s.items[0].material = material(|m| (m.maps.color, m.blend, m.cutoff) = (Some(file(1)), Blend::Cutout, 0.0));
    let least = settled(&mut r, &s);
    s.items[0].material = material(|m| (m.maps.color, m.blend) = (Some(file(1)), Blend::Cutout));
    let img = settled(&mut r, &s);
    // At the wall's depth, 4.9 m, a point is this much nearer to the middle.
    for (img, cutoff) in [(&img, 0.5), (&least, 0.0)] {
        let wall = |x: f64, y: f64| brightness(at(img, x * 4.0 / 4.9, y * 4.0 / 4.9));
        let (dark, lit) = (wall(1.6, 0.5), wall(1.6, -0.5));
        assert!(lit > dark + 100, "cutoff {cutoff}: the shadow has the hole: {lit} in it, {dark} beside it");
    }
}

/// Two panes, a green one nearer than a red one, in either order of the scene, kept or loose: the nearer one's colour is
/// over the other's. What is behind both shows through.
#[test]
fn see_through_things_are_drawn_far_to_near() {
    let Some((mut r, _)) = renderer() else { return };
    let pane = |id: u128, z: f64, color: [f32; 3]| {
        let m = material(|m| {
            (m.blend, m.unlit) = (Blend::Blended, true);
            m.color = [color[0], color[1], color[2], 0.5];
        });
        DrawItem { pose: place([0.0, 0.0, z]), ..item(id, SQUARE, m) }
    };
    let (red, green) = (|id| pane(id, -5.0, [1.0, 0.0, 0.0]), |id| pane(id, -4.0, [0.0, 1.0, 0.0]));
    let back = |s: &mut Scene| s.environment.sky = [0.0, 0.0, 1.0];
    // Half green over a quarter red over a quarter blue, in linear light.
    let want = [137i32, 188, 137];
    let right = |img: &Image, what: &str| {
        let p = at(img, 0.0, 0.0);
        assert!((0..3).all(|k| (i32::from(p[k]) - want[k]).abs() <= 3), "{what}: {p:?}");
    };
    for (what, items) in [("near first", vec![green(1), red(2)]), ("far first", vec![red(1), green(2)])] {
        let mut s = scene(items.clone());
        back(&mut s);
        right(&settled(&mut r, &s), what);
        // One of them kept, then both.
        for loose in [1, 0] {
            let mut s = scene(items[..loose].to_vec());
            back(&mut s);
            for it in &items[loose..] {
                s.kept.insert(it.id, KeptObject { item: Some(it.clone()), ..Default::default() }.into());
            }
            right(&settled(&mut r, &s), &format!("{what}, {} kept", 2 - loose));
        }
    }
}

/// Clear glass shines where it mirrors a light, as solid glass does, and lets all else through. It casts no shadow.
#[test]
fn clear_glass_shines_and_casts_no_shadow() {
    let Some((mut r, _)) = renderer() else { return };
    let mut wall = item(2, Shape::Box { half_extents: [3.0, 3.0, 0.1] }, None);
    wall.pose = place([0.0, 0.0, -5.0]);
    wall.appearance.base_color = [0.2, 0.2, 0.2, 1.0];
    let mut glass = item(1, SQUARE, material(|m| (m.blend, m.color) = (Blend::Blended, [1.0, 1.0, 1.0, 0.0])));
    glass.appearance.roughness = 0.2;
    let mut s = scene(vec![wall.clone()]);
    s.environment.key_dir = [0.0, 0.0, -1.0];
    let without = settled(&mut r, &s);
    s.items.push(glass);
    let with = settled(&mut r, &s);
    let gain = |x: f64, y: f64| brightness(at(&with, x, y)) - brightness(at(&without, x, y));
    assert!(gain(0.02, 0.02) > 60, "the light in the glass: {}", gain(0.02, 0.02));
    assert!(gain(0.9, 0.9).abs() < 20, "clear, and no shadow behind it: {}", gain(0.9, 0.9));
}

/// A thing with two sides shows from behind, and a one-sided one doesn't; a see-through ball shows its back through its
/// front.
#[test]
fn both_sides_are_drawn_where_the_material_says_so() {
    let Some((mut r, files)) = renderer() else { return };
    files.put(1, quarters(false));
    let from_behind = |both| {
        let mut it = item(1, SQUARE, material(|m| (m.maps.color, m.both_sides) = (Some(file(1)), both)));
        it.pose.rot = DQuat::from_rotation_y(std::f64::consts::PI);
        scene(vec![it])
    };
    let img = settled(&mut r, &from_behind(false));
    assert_eq!(at(&img, -0.5, 0.5), at(&img, 3.0, 0.0), "the sky");
    let img = settled(&mut r, &from_behind(true));
    assert_eq!([at(&img, -0.5, 0.5), at(&img, 0.5, 0.5)].map(hue), [GREEN, RED], "mirrored");
    let mut ball = |both| {
        let m = material(|m| {
            (m.blend, m.both_sides, m.unlit) = (Blend::Blended, both, true);
            m.color = [0.0, 1.0, 0.0, 0.5];
        });
        let mut s = scene(vec![item(1, Shape::Sphere { radius: 1.0 }, m)]);
        s.environment.sky = [0.0; 3];
        i32::from(at(&settled(&mut r, &s), 0.0, 0.0)[1])
    };
    // Half, and half of the rest: 0.5 and 0.75 in linear light.
    let (one, two) = (ball(false), ball(true));
    assert!((one - 188).abs() <= 3 && (two - 225).abs() <= 3, "{one}, {two}");
}

/// A mesh's own colours multiply the material's, also where the object has none.
#[test]
fn a_mesh_s_own_colours_show() {
    let Some((mut r, _)) = renderer() else { return };
    let (red, green) = ([255, 0, 0, 255], [0, 255, 0, 255]);
    let mesh = square_file(false, &[red, green, green, red]);
    r.set_mesh_source(Arc::new(Meshes([(file(10), mesh)].into())));
    let img = settled(&mut r, &scene(vec![item(1, Shape::Mesh(file(10)), None)]));
    assert_eq!([at(&img, -0.93, 0.0), at(&img, 0.93, 0.0)].map(hue), [RED, GREEN]);
}

/// The lamps light a see-through surface as they light a solid one: with a full alpha both look the same.
#[test]
fn a_full_alpha_looks_solid() {
    let Some((mut r, _)) = renderer() else { return };
    let mut drawn = |blend| {
        let m = material(|m| (m.blend, m.both_sides) = (blend, true));
        let mut s = scene(vec![item(1, SQUARE, m)]);
        let lamp = |k: u128| LightItem {
            id: ObjectId::from_u128(100 + k),
            pose: place([k as f64 - 1.0, 0.7, -3.0]),
            light: Light { kind: LightKind::Point, color: [1.0, 0.4, 0.2], intensity: 2.0, range: 5.0 },
        };
        s.lights = (0..3).map(lamp).collect();
        settled(&mut r, &s)
    };
    let (solid, blended) = (drawn(Blend::Solid), drawn(Blend::Blended));
    for [x, y] in [[-0.8, 0.5], [0.0, 0.0], [0.6, -0.7]] {
        let (a, b) = (at(&solid, x, y), at(&blended, x, y));
        assert!((0..3).all(|k| a[k].abs_diff(b[k]) <= 1), "{a:?} and {b:?}");
    }
}
