//! render.md 6, "Faces", on a software adapter: a picture draws the right way up on its object, hidden and cut out as a
//! solid thing is, from its front only unless it says otherwise; a card draws on both sides. Like gpu.rs, these never
//! draw on the user's GPU and pass (reporting themselves skipped) where there is no software adapter.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use glam::DQuat;
use pe_render::camera::{Camera, DepthRange, Fov};
use pe_render::capture::Image;
use pe_render::faces::{FaceImage, FaceItem, FaceSource, Has, ImageKey, ImageSource, Read, UPLOAD_PER_FRAME};
use pe_render::gpu::AdapterChoice;
use pe_render::pose::WorldPose;
use pe_render::scene::{DEFAULT_APPEARANCE, DrawItem, RenderSettings, Renderer, Scene};
use pe_render::testing::{OneImage, TestRenderer};
use pe_seams::{BlobRef, Face, Hash, ObjectId, Offset, Pos, Shape, Shows};

const SIZE: [u32; 2] = [256, 144];

#[track_caller]
fn renderer(image: FaceImage) -> Option<(TestRenderer, Arc<OneImage>)> {
    let mut r = TestRenderer::new(AdapterChoice::SoftwareOnly, RenderSettings::default())?;
    let one = Arc::new(OneImage::new(image));
    r.set_face_source(one.clone());
    Some((r, one))
}

/// 64 x 64: red top left, green top right, blue bottom left, clear bottom right.
fn quarters() -> FaceImage {
    let px = (0..64 * 64).flat_map(|i| match (i % 64 < 32, i / 64 < 32) {
        (true, true) => [230, 20, 20, 255],
        (false, true) => [20, 230, 20, 255],
        (true, false) => [20, 20, 230, 255],
        (false, false) => [255, 255, 255, 0],
    });
    FaceImage::new(64, 64, px.collect(), 2048).unwrap()
}

/// A 2 m face 4 m ahead, turned by `yaw`.
fn face(both_sides: bool, yaw: f64) -> FaceItem {
    let shows = Shows::Picture { file: BlobRef(Hash([1; 32])), both_sides };
    let pos = Pos::ORIGIN.checked_add(Offset([0.0, 0.0, -4.0])).unwrap();
    FaceItem {
        face: Arc::new(Face { shows, size: [2.0; 2], lift: 0.0, by: pe_seams::MemberKey([0; 32]) }),
        pose: WorldPose { pos, rot: DQuat::from_rotation_y(yaw) },
        size: [2.0; 2],
        front: false,
    }
}

fn scene(faces: Vec<FaceItem>) -> Scene {
    let mut s = Scene { faces, ..Scene::default() };
    s.environment.ambient = [0.6; 3];
    s
}

fn capture(r: &mut Renderer, s: &Scene) -> Image {
    let eye = WorldPose { pos: Pos::ORIGIN, rot: DQuat::IDENTITY };
    let cam = Camera::placed(eye, Fov::symmetric(1.0, SIZE[0] as f32 / SIZE[1] as f32), DepthRange::DESKTOP);
    let p = r.capture(s, cam, SIZE).expect("capture");
    p.wait(&r.context().device, Duration::from_secs(60)).expect("readback")
}

/// The pixel a point `x`, `y` metres off-axis at 4 m projects to.
fn at(img: &Image, x: f64, y: f64) -> [u8; 3] {
    let v = SIZE[1] as f64 / 2.0 / (4.0 * 0.5f64.tan());
    let (px, py) = ((SIZE[0] as f64 / 2.0 + x * v) as usize, (SIZE[1] as f64 / 2.0 - y * v) as usize);
    let i = (py * SIZE[0] as usize + px) * 4;
    img.rgba[i..i + 3].try_into().unwrap()
}

/// Which channel stands out by at least 40, if one does.
fn hue(p: [u8; 3]) -> Option<usize> {
    let k = (0..3).max_by_key(|&k| p[k])?;
    (0..3).all(|j| j == k || p[k] >= p[j].saturating_add(40)).then_some(k)
}

#[test]
fn a_picture_is_the_right_way_up_and_its_clear_part_is_a_hole() {
    let Some((mut r, _)) = renderer(quarters()) else { return };
    let img = capture(&mut r, &scene(vec![face(false, 0.0)]));
    let sky = at(&img, 2.0, 0.0);
    assert_eq!(hue(at(&img, -0.5, 0.5)), Some(0), "red, top left");
    assert_eq!(hue(at(&img, 0.5, 0.5)), Some(1), "green, top right");
    assert_eq!(hue(at(&img, -0.5, -0.5)), Some(2), "blue, bottom left");
    assert_eq!(at(&img, 0.5, -0.5), sky, "clear, bottom right");
    assert_eq!(at(&img, 0.0, 1.3), sky, "past its edge");
}

#[test]
fn a_picture_shows_from_behind_only_when_it_says_so() {
    let Some((mut r, _)) = renderer(quarters()) else { return };
    let turned = std::f64::consts::PI;
    let img = capture(&mut r, &scene(vec![face(false, turned)]));
    assert_eq!(at(&img, -0.5, 0.5), at(&img, 2.0, 0.0), "nothing from behind");
    let img = capture(&mut r, &scene(vec![face(true, turned)]));
    assert_eq!(hue(at(&img, 0.5, 0.5)), Some(0), "red is on the right, mirrored");
    assert_eq!(hue(at(&img, -0.5, 0.5)), Some(1));
}

/// A ball before the picture hides it, and one behind it is hidden, whichever comes first in the scene.
#[test]
fn a_picture_hides_and_is_hidden() {
    let Some((mut r, _)) = renderer(quarters()) else { return };
    let ball = |id: u128, d: [f64; 3], colour: [f32; 4]| DrawItem {
        id: ObjectId::from_u128(id),
        pose: WorldPose { pos: Pos::ORIGIN.checked_add(Offset(d)).unwrap(), rot: DQuat::IDENTITY },
        scale: [1.0; 3],
        shape: Shape::Sphere { radius: 0.2 },
        appearance: pe_seams::Appearance { base_color: colour, ..DEFAULT_APPEARANCE },
        radius: 0.2,
        material: None,
        outline: None,
        ghost: None,
        shadows: true,
    };
    let mut s = scene(vec![face(false, 0.0)]);
    // On the lines of sight to the red quarter's middle and the green one's.
    s.items.push(ball(1, [-0.375, 0.375, -3.0], [0.05, 0.05, 0.9, 1.0]));
    s.items.push(ball(2, [0.625, 0.625, -5.0], [0.9, 0.05, 0.05, 1.0]));
    let img = capture(&mut r, &s);
    assert_eq!(hue(at(&img, -0.5, 0.5)), Some(2), "the ball before it");
    assert_eq!(hue(at(&img, 0.5, 0.5)), Some(1), "not the ball behind it");
}

/// A picture too large for one frame's upload isn't drawn until it is whole, and then is; no image, no face.
#[test]
fn a_large_picture_comes_once_it_is_whole() {
    let side = 2048u32;
    let red = FaceImage::new(side, side, [230, 20, 20, 255].repeat((side * side) as usize), side).unwrap();
    let frames = red.bytes().div_ceil(UPLOAD_PER_FRAME);
    assert!(frames > 2);
    let Some((mut r, one)) = renderer(red) else { return };
    let s = scene(vec![face(false, 0.0)]);
    let first = capture(&mut r, &s);
    assert_eq!(at(&first, 0.0, 0.0), at(&first, 2.0, 0.0), "drawn half uploaded");
    let last = (1..=frames).map(|_| capture(&mut r, &s)).last().unwrap();
    assert_eq!(hue(at(&last, 0.0, 0.0)), Some(0));
    one.set(None);
    let gone = capture(&mut r, &s);
    assert_eq!(at(&gone, 0.0, 0.0), at(&gone, 2.0, 0.0));
}

/// A face that shows the first image, and the second once it is pressed: until that is there, the first stands in.
struct Pressed(AtomicBool, [Arc<FaceImage>; 2]);

impl Pressed {
    fn key(second: bool) -> ImageKey {
        ImageKey::File(BlobRef(Hash([second.into(); 32])), Read::Colour)
    }
}

impl ImageSource for Pressed {
    fn image(&self, key: &ImageKey, _: u32, has: Option<Has>) -> Option<(u64, Arc<FaceImage>)> {
        has.is_none().then(|| (1, self.1[usize::from(*key == Pressed::key(true))].clone()))
    }
}

impl FaceSource for Pressed {
    fn face(&self, _: &Face) -> Option<ImageKey> {
        Some(Pressed::key(self.0.load(Ordering::Relaxed)))
    }

    fn until(&self, _: &Face) -> Option<ImageKey> {
        self.0.load(Ordering::Relaxed).then(|| Pressed::key(false))
    }

    fn average(&self, _: &Face) -> Option<[f32; 3]> {
        None
    }
}

/// While a large new image is on its way to the card, the old one is drawn, in every frame.
#[test]
fn a_pressed_face_keeps_its_old_image_until_the_new_one_is_whole() {
    let Some(mut r) = TestRenderer::new(AdapterChoice::SoftwareOnly, RenderSettings::default()) else { return };
    let image =
        |side: u32, px: [u8; 4]| Arc::new(FaceImage::new(side, side, px.repeat((side * side) as usize), side).unwrap());
    let source =
        Arc::new(Pressed(AtomicBool::new(false), [image(64, [20, 230, 20, 255]), image(2048, [230, 20, 20, 255])]));
    let frames = source.1[1].bytes().div_ceil(UPLOAD_PER_FRAME);
    r.set_face_source(source.clone());
    let s = scene(vec![face(false, 0.0)]);
    let mut drawn = || hue(at(&capture(&mut r, &s), 0.0, 0.0));
    assert_eq!(drawn(), Some(1), "green");
    source.0.store(true, Ordering::Relaxed);
    let seen: Vec<_> = (0..=frames).map(|_| drawn()).collect();
    let green = seen.iter().take_while(|h| **h == Some(1)).count();
    assert!(green > 1 && green < seen.len() && seen[green..].iter().all(|h| *h == Some(0)), "{seen:?}");
}
