//! Shaders that players wrote (render.md 6.2), on a software adapter: what they draw, what they can't do to a picture, and
//! what shows where they can't be drawn.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use glam::DQuat;
use pe_render::camera::{Camera, DepthRange, Fov};
use pe_render::capture::Image;
use pe_render::custom::{CustomShader, CustomSource};
use pe_render::faces::{FaceImage, FaceItem, FaceSource, Has, ImageKey, ImageSource, Read};
use pe_render::gpu::AdapterChoice;
use pe_render::kept::KeptObject;
use pe_render::pose::WorldPose;
use pe_render::scene::{DEFAULT_APPEARANCE, DrawItem, EyeView, LightItem, RenderSettings, Renderer, Scene};
use pe_render::testing::{self, Need, OneImage, TestRenderer};
use pe_render::wgpu;
use pe_seams::{
    Appearance, Blend, BlobRef, Custom, Face, Hash, Light, LightKind, Material, MemberKey, ObjectId, Offset, Pos,
    Shape, Shows,
};

const SIZE: [u32; 2] = [256, 144];

/// The shaders of a test, by the first byte of their ids, and what was said of those that failed.
#[derive(Default)]
struct Shaders {
    all: Mutex<BTreeMap<Hash, Arc<CustomShader>>>,
    failed: Mutex<Vec<(Hash, String)>>,
    off: AtomicBool,
    trying: AtomicBool,
    asked: Mutex<BTreeSet<Hash>>,
    again: Mutex<Vec<Hash>>,
    lost: Mutex<Vec<Hash>>,
}

impl CustomSource for Shaders {
    fn shader(&self, id: &Hash, _: Option<MemberKey>) -> Option<Arc<CustomShader>> {
        self.asked.lock().unwrap().insert(*id);
        self.all.lock().unwrap().get(id).cloned()
    }

    fn failed(&self, id: &Hash, why: &str) {
        self.failed.lock().unwrap().push((*id, why.into()));
    }

    fn off(&self) -> bool {
        self.off.load(Ordering::Relaxed)
    }

    fn trying(&self) -> bool {
        self.trying.load(Ordering::Relaxed)
    }

    fn again(&self) -> Vec<Hash> {
        std::mem::take(&mut self.again.lock().unwrap())
    }

    fn lost(&self, drawn: &[Hash]) {
        self.lost.lock().unwrap().extend(drawn);
    }
}

fn id(k: u8) -> Hash {
    Hash([k; 32])
}

impl Shaders {
    /// `text` as the trial program writes it out, and the words of its defaults.
    fn put(&self, k: u8, text: &str) {
        let f = pe_shader::finish(text).unwrap_or_else(|e| panic!("{e}"));
        let images = vec![Read::Colour; f.images as usize];
        let shader = CustomShader { text: f.text, words: f.words, images, light: f.light, moves: f.moves };
        self.all.lock().unwrap().insert(id(k), Arc::new(shader));
    }
}

fn renderer() -> Option<(TestRenderer, Arc<Shaders>)> {
    let mut r = TestRenderer::new(AdapterChoice::SoftwareOnly, RenderSettings::default())?;
    let shaders = Arc::new(Shaders::default());
    r.set_custom_source(shaders.clone());
    // A software adapter may take as long as it likes: nothing is turned off for it.
    r.set_picture_period(1e6);
    Some((r, shaders))
}

/// A shader that returns this colour, without light. `more`: what else it has.
fn plain(color: &str, more: &str) -> String {
    format!("{more}\nfn surface(p: Pixel) -> Surface {{ var s = surface_default(p); s.color = {color}; return s; }}\n")
}

fn custom(k: u8, words: &[u32]) -> Custom {
    Custom { shader: id(k), words: words.into(), images: [].into(), has_values: true }
}

/// Its own values are blue. It needs no light, so that a pixel is the colour the shader returned.
fn material(custom: Custom) -> Material {
    Material { color: [0.0, 0.0, 1.0, 1.0], unlit: true, custom: Some(custom), ..Material::PLAIN }
}

const SQUARE: Shape = Shape::Flat { half_extents: [1.0, 1.0] };

fn item(n: u128, shape: Shape, material: Material) -> DrawItem {
    DrawItem {
        id: ObjectId::from_u128(n),
        pose: place([0.0, 0.0, -4.0]),
        scale: [1.0; 3],
        shape,
        appearance: Appearance { base_color: material.color, ..DEFAULT_APPEARANCE },
        material: Some(Arc::new(material)),
        radius: 2.0,
        outline: None,
        ghost: None,
        shadows: true,
    }
}

fn place(d: [f64; 3]) -> WorldPose {
    WorldPose { pos: Pos::ORIGIN.checked_add(Offset(d)).unwrap(), rot: DQuat::IDENTITY }
}

fn scene(items: Vec<DrawItem>) -> Scene {
    let mut s = Scene { items, ..Scene::default() };
    s.environment.ambient = [0.6; 3];
    s.environment.sky = [0.0; 3];
    s
}

/// A square, 4 m ahead, with shader `k` and these words.
fn square(k: u8, words: &[u32]) -> Scene {
    scene(vec![item(1, SQUARE, material(custom(k, words)))])
}

fn ahead() -> Camera {
    let eye = WorldPose { pos: Pos::ORIGIN, rot: DQuat::IDENTITY };
    Camera::placed(eye, Fov::symmetric(1.0, SIZE[0] as f32 / SIZE[1] as f32), DepthRange::DESKTOP)
}

fn once(r: &mut Renderer, s: &Scene) -> Image {
    let p = r.capture(s, ahead(), SIZE).expect("capture");
    p.wait(&r.context().device, Duration::from_secs(60)).expect("readback")
}

/// The picture once every pipeline is made and every image is on the card.
fn settled(r: &mut Renderer, s: &Scene) -> Image {
    for _ in 0..12_000 {
        let img = once(r, s);
        if r.at_rest() {
            return img;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("the shaders never came");
}

/// The pixel a point `x`, `y` metres off-axis at 4 m projects to.
fn at(img: &Image, x: f64, y: f64) -> [u8; 3] {
    let v = SIZE[1] as f64 / 2.0 / (4.0 * 0.5f64.tan());
    let (px, py) = ((SIZE[0] as f64 / 2.0 + x * v) as usize, (SIZE[1] as f64 / 2.0 - y * v) as usize);
    let i = (py * SIZE[0] as usize + px) * 4;
    img.rgba[i..i + 3].try_into().unwrap()
}

#[track_caller]
fn near(p: [u8; 3], want: [u8; 3], what: &str) {
    assert!((0..3).all(|k| p[k].abs_diff(want[k]) <= 2), "{what}: {p:?}, not {want:?}");
}

/// The blue of a thing's own values, lit until their own pipelines are there.
#[track_caller]
fn values(p: [u8; 3], what: &str) {
    assert!(p[0] < 10 && p[1] < 10 && p[2] > 150, "{what}: {p:?}");
}

const RED: [u8; 3] = [255, 0, 0];
const GREEN: [u8; 3] = [0, 255, 0];
const BLUE: [u8; 3] = [0, 0, 255];
const BLACK: [u8; 3] = [0, 0, 0];

/// The values show until the shader's pipelines are there. Then it draws with its inputs, each thing with its own, and
/// one that changes shows at once.
#[test]
fn a_shader_draws_with_each_thing_s_own_inputs() {
    let Some((mut r, shaders)) = renderer() else { return };
    let inputs = "struct Inputs { on: bool, tint: vec3<f32>, k: i32 }
        const DEFAULTS = Inputs(true, vec3<f32>(1.0), 0);";
    shaders.put(1, &plain("select(vec3<f32>(0.0), inputs.tint, inputs.on && inputs.k == -3)", inputs));
    let words = |on: u32, c: [f32; 3]| vec![on, c[0].to_bits(), c[1].to_bits(), c[2].to_bits(), -3i32 as u32];
    let two = |a: &[u32], b: &[u32]| {
        let mut other = item(2, SQUARE, material(custom(1, b)));
        other.pose = place([2.2, 0.0, -4.0]);
        scene(vec![item(1, SQUARE, material(custom(1, a))), other])
    };
    let (red, green) = (words(1, [1.0, 0.0, 0.0]), words(1, [0.0, 1.0, 0.0]));
    values(at(&once(&mut r, &two(&red, &green)), 0.0, 0.0), "before");
    let img = settled(&mut r, &two(&red, &green));
    near(at(&img, 0.0, 0.0), RED, "the first");
    near(at(&img, 2.2, 0.0), GREEN, "the second");
    let img = once(&mut r, &two(&words(0, [1.0; 3]), &red));
    near(at(&img, 0.0, 0.0), BLACK, "switched off");
    near(at(&img, 2.2, 0.0), RED, "another colour");
}

/// Where the text isn't there, doesn't compile here, or doesn't have the inputs that a thing gives it, the values show;
/// the source is told why once.
#[test]
fn what_can_t_be_drawn_shows_its_values() {
    let Some((mut r, shaders)) = renderer() else { return };
    values(at(&settled(&mut r, &square(1, &[])), 0.0, 0.0), "no text");
    let broken = CustomShader { text: "fn u_surface(".into(), words: 0, images: vec![], light: None, moves: false };
    shaders.all.lock().unwrap().insert(id(2), Arc::new(broken));
    for _ in 0..3 {
        values(at(&settled(&mut r, &square(2, &[])), 0.0, 0.0), "a broken text");
    }
    let failed = shaders.failed.lock().unwrap().clone();
    assert!(matches!(&failed[..], [(k, why)] if *k == id(2) && !why.is_empty()), "{failed:?}");
    shaders.put(3, &plain("vec3<f32>(1.0, 0.0, 0.0)", ""));
    values(at(&settled(&mut r, &square(3, &[5])), 0.0, 0.0), "a word too many");
    near(at(&settled(&mut r, &square(3, &[])), 0.0, 0.0), RED, "as it should be");
}

/// A loop without an end ends, and what comes after it is still done.
#[test]
fn an_endless_loop_ends() {
    let Some((mut r, shaders)) = renderer() else { return };
    let more = "fn turns() -> f32 { var x = 0.0; loop { x += 1.0; } return x; }";
    shaders.put(1, &plain("vec3<f32>(0.0, step(100.0, turns()), 0.0)", more));
    near(at(&settled(&mut r, &square(1, &[])), 0.0, 0.0), GREEN, "after a hundred turns at least");
}

/// Of solid surfaces behind each other only the nearest is worked out, in whatever order they are drawn: else a pile of
/// plates would have a pixel pay for each. They have ten shaders, the farthest the first of them, since what has one shader
/// is drawn together.
#[test]
fn a_pile_of_plates_costs_what_one_does() {
    let Some((mut r, shaders)) = renderer() else { return };
    let inputs = "struct Inputs { color: vec3<f32> }
const DEFAULTS = Inputs(vec3<f32>(0.0));
        fn turns() -> f32 { var x = 0.0; loop { x += 1.0; if x > 8000.0 { break; } } return x; }";
    (1..=10).for_each(|k| shaders.put(k, &plain("inputs.color * step(100.0, turns())", inputs)));
    const MANY: u32 = 40;
    // The last is green, the others red.
    let pile = |n: u32, apart: f64| {
        let plate = |k: u32| {
            let color = if k + 1 == n { [0, 1f32.to_bits(), 0] } else { [1f32.to_bits(), 0, 0] };
            let mut it = item(u128::from(k) + 1, SQUARE, material(custom(1 + (k * 10 / n) as u8, &color)));
            it.pose = place([0.0, 0.0, -4.0 - apart * f64::from(n - 1 - k)]);
            it
        };
        scene((0..n).map(plate).collect())
    };
    // The shortest of three. One that is over `most` is tried again and again: the machine may be busy with something else.
    let mut time = |s: &Scene, most: Duration| {
        near(at(&settled(&mut r, s), 0.0, 0.0), GREEN, "the nearest");
        let mut best = Duration::MAX;
        for n in 0..30 {
            if n >= 3 && best < most {
                break;
            }
            let from = std::time::Instant::now();
            once(&mut r, s);
            best = best.min(from.elapsed());
        }
        best
    };
    let one = time(&pile(1, 0.0), Duration::MAX);
    let backwards = time(&pile(MANY, 0.02), 6 * one);
    println!("one {one:?}, {MANY} from the back {backwards:?}");
    assert!(backwards < 6 * one, "each plate is paid for");
    // And that one isn't drawn more often than for its depth and its colour: once more than in the engine's own shader.
    let plate = item(1, SQUARE, material(custom(1, &[0, 1f32.to_bits(), 0])));
    let own = DrawItem { material: None, ..plate.clone() };
    let texture = target(&r);
    let color = texture.create_view(&Default::default());
    let mut draws = |i: DrawItem| {
        let s = scene(vec![i]);
        for _ in 0..12_000 {
            let n =
                r.render_views(&s, &[EyeView { camera: ahead(), color: &color, format: texture.format(), size: SIZE }]);
            if r.at_rest() {
                return n.draws;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("the shaders never came");
    };
    assert_eq!(draws(plate), draws(own) + 1);
}

/// Something to draw into where `Renderer::render_views` is called itself, for what it says of a picture.
fn target(r: &Renderer) -> wgpu::Texture {
    r.context().device.create_texture(&wgpu::TextureDescriptor {
        label: Some("test target"),
        size: wgpu::Extent3d { width: SIZE[0], height: SIZE[1], depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    })
}

/// In the very same place none hides another, so each plate there is worked out in full. Whoever lays them there on purpose
/// doesn't make everyone's pictures slow for long, also if they have ten shaders to share the blame: those are turned off
/// until a picture is fast again (watch.rs).
#[test]
fn plates_in_one_place_are_slow_only_for_a_moment() {
    let Some((mut r, shaders)) = renderer() else { return };
    if !r.context().device.features().contains(wgpu::Features::TIMESTAMP_QUERY) {
        return testing::skip(Need::Timestamps, "the software adapter has no timestamps");
    }
    // How long a software adapter takes depends on what else the machine does, so there each shader in a picture counts as
    // 5 ms. On a real card its own times count, and a plate has to take longer than the picture around it.
    let software = r.context().adapter.get_info().device_type == wgpu::DeviceType::Cpu;
    let most = if software { 200 } else { 12_000 };
    let turns =
        format!("fn turns() -> f32 {{ var x = 0.0; loop {{ x += 1.0; if x > {most}.0 {{ break; }} }} return x; }}");
    (1..=10).for_each(|k| shaders.put(k, &plain("vec3<f32>(0.0, step(100.0, turns()), 0.0)", &turns)));
    let plates = |n: u8| {
        let plate = |k: u8| item(u128::from(k) + 1, SQUARE, material(custom(1 + k % 10, &[])));
        scene((0..n).map(plate).collect())
    };
    let texture = target(&r);
    let color = texture.create_view(&Default::default());
    // What the next `n` pictures that the card timed took, from the shortest to the longest, ms.
    let times = |r: &mut Renderer, s: &Scene, n: usize| {
        let mut ms = Vec::new();
        for _ in 0..n * 20 {
            let eye = EyeView { camera: ahead(), color: &color, format: texture.format(), size: SIZE };
            ms.extend(r.render_views(s, &[eye]).gpu_ms.map(|ms| ms as f32));
            if ms.len() == n {
                ms.sort_by(f32::total_cmp);
                return ms;
            }
            let _ = r.context().device.poll(wgpu::PollType::wait_indefinitely());
        }
        panic!("{} of {n} pictures were timed", ms.len());
    };
    // All ten are made. The first times are still of the pictures before.
    near(at(&settled(&mut r, &plates(10)), 0.0, 0.0), GREEN, "ten plates");
    let pile = plates(40);
    let [one, slow] = if software {
        r.pretend_a_shader_takes(5.0);
        [6.0, 51.0]
    } else {
        times(&mut r, &plates(1), 5);
        let one = times(&mut r, &plates(1), 9)[4];
        times(&mut r, &pile, 5);
        [one, times(&mut r, &pile, 5)[2]]
    };
    assert!(slow > 4.0 * one, "one {one} ms, 40 in one place {slow} ms: then there is nothing to turn off");
    let draws = |r: &mut Renderer| {
        r.render_views(&pile, &[EyeView { camera: ahead(), color: &color, format: texture.format(), size: SIZE }]).draws
    };
    let all = draws(&mut r);
    // Between the two: some of the ten can stay, not all. A real card's clock follows its work, so no fixed number of plates.
    let limit = (one * slow).sqrt();
    assert!(shaders.failed.lock().unwrap().is_empty());

    // One and a half periods are too long (watch.rs). While a trial has the card, how long a picture takes says nothing.
    r.set_picture_period(limit / 1.5);
    shaders.trying.store(true, Ordering::Relaxed);
    // Longer than the search needs for its first: 15, then 12 for each step.
    times(&mut r, &pile, 120);
    assert!(shaders.failed.lock().unwrap().is_empty(), "blamed during a trial");
    shaders.trying.store(false, Ordering::Relaxed);
    times(&mut r, &pile, 300);
    let after = times(&mut r, &pile, 9)[4];
    let off = shaders.failed.lock().unwrap().clone();
    println!("one {one} ms, 40 in one place {slow} ms, then {after} ms with {} of 10 turned off", off.len());
    if software {
        // Three take 16 ms with the picture around them, four would be over the 17.5.
        assert_eq!(off.len(), 7, "{off:?}");
    } else {
        assert!(after < 1.3 * limit, "still slow");
    }
    assert!(draws(&mut r) < all, "what is turned off is still drawn with its shader");
    assert!(off.iter().all(|(_, why)| why.contains("too slow")), "{off:?}");
    // Once each at most: none is tried again and again.
    let mut ids: Vec<_> = off.iter().map(|(id, _)| *id).collect();
    ids.sort();
    ids.dedup();
    assert!(!ids.is_empty() && ids.len() == off.len(), "{off:?}");
}

/// Pixels that aren't green between two that are, in their row and in their column.
fn lone_holes(img: &Image) -> usize {
    let [w, h] = SIZE.map(|n| n as usize);
    let green = |x: usize, y: usize| img.rgba[(y * w + x) * 4 + 1] > 128;
    let inside = (1..h - 1).flat_map(|y| (1..w - 1).map(move |x| (x, y)));
    let hole = |(x, y): &(usize, usize)| {
        let (x, y) = (*x, *y);
        !green(x, y) && green(x - 1, y) && green(x + 1, y) && green(x, y - 1) && green(x, y + 1)
    };
    inside.filter(hole).count()
}

/// Drawn in two goes, a solid surface still hides and is hidden as any other, also by itself.
#[test]
fn a_solid_shader_hides_and_is_hidden() {
    let Some((mut r, shaders)) = renderer() else { return };
    shaders.put(1, &plain("vec3<f32>(0.0, 1.0, 0.0)", ""));
    shaders.put(2, &plain("vec3<f32>(1.0, 0.0, 0.0)", ""));
    let mine = |k: u8, z: f64| DrawItem {
        pose: place([0.0, 0.0, z]),
        ..item(u128::from(k), SQUARE, material(custom(k, &[])))
    };
    let small = Shape::Flat { half_extents: [0.4, 0.4] };
    let white = |z: f64| DrawItem {
        pose: place([0.0, 0.0, z]),
        ..item(9, small, Material { color: [1.0, 1.0, 1.0, 1.0], unlit: true, ..Material::PLAIN })
    };
    let mut middle = |items: Vec<DrawItem>| at(&settled(&mut r, &scene(items)), 0.0, 0.0);
    near(middle(vec![mine(1, -4.0), white(-3.5)]), [255; 3], "behind something plain");
    near(middle(vec![mine(1, -3.5), white(-4.0)]), GREEN, "before it");
    near(middle(vec![mine(1, -4.0), mine(2, -3.5)]), RED, "the nearer of two");
    near(middle(vec![mine(2, -4.0), mine(1, -3.5)]), GREEN, "and the other way round");
    // No holes in what is round or lies aslant, of a single pixel either: as many are drawn as of the same thing in the
    // engine's own shader. Also where the shader moves it.
    let moved = "fn moved(v: Vertex) -> vec3<f32> { return v.place + v.normal * 0.05 * sin(v.place.yzx * 19.0); }";
    shaders.put(3, &plain("vec3<f32>(0.0, 1.0, 0.0)", ""));
    shaders.put(4, &plain("vec3<f32>(0.0, 1.0, 0.0)", moved));
    let green = |img: &Image| img.rgba.chunks(4).filter(|c| c[1] > 128 && c[0] < 64).count();
    let engine_s = Material { color: [0.0, 1.0, 0.0, 1.0], unlit: true, ..Material::PLAIN };
    let ball = |radius: f32| (Shape::Sphere { radius }, 0.0);
    let wall = |yaw: f64| (Shape::Flat { half_extents: [1.5, 0.6] }, yaw);
    for (k, (shape, yaw)) in [ball(0.5), ball(0.7), ball(1.1), wall(0.7), wall(1.3), wall(1.5)].into_iter().enumerate()
    {
        let mut thing = DrawItem { shape, ..mine(3, -4.0) };
        thing.pose = place([-0.07 * k as f64, 0.05 * k as f64, -4.0]);
        thing.pose.rot = DQuat::from_rotation_y(yaw) * thing.pose.rot;
        let own = DrawItem { pose: thing.pose, ..item(3, thing.shape, engine_s.clone()) };
        let want = green(&settled(&mut r, &scene(vec![own])));
        assert!(want > 200, "thing {k} is in view: {want}");
        assert_eq!(green(&settled(&mut r, &scene(vec![thing.clone()]))), want, "thing {k} has holes");
        let waves = DrawItem { material: Some(Arc::new(material(custom(4, &[])))), ..thing };
        let img = settled(&mut r, &scene(vec![waves]));
        // Its outline is its own.
        assert!(green(&img) * 10 > want * 7, "thing {k}, moved: {} of about {want}", green(&img));
        assert_eq!(lone_holes(&img), 0, "thing {k}, moved, has holes");
    }
}

/// The deepest texts that could come from the program that reads them don't take the game down: each is drawn or isn't, and
/// the next one is. `pe-shader` itself writes none this deep.
#[test]
fn the_most_tangled_text_is_only_read() {
    let Some((mut r, shaders)) = renderer() else { return };
    let color = "vec3<f32>(deep(p.uv.x) * 0.0, 1.0, 0.0)";
    let written = pe_shader::finish(&plain(color, "fn deep(x: f32) -> f32 { return x; }")).unwrap();
    let x = "u_a0_x";
    let body = format!("return {x};");
    assert_eq!(written.text.matches(&body).count(), 1, "{}", written.text);
    let deep: [(&str, &dyn Fn(usize) -> String); 5] = [
        ("sum", &|n| format!("return {x}{};", format!(" + {x}").repeat(n))),
        ("minus", &|n| format!("return {}{x};", "- ".repeat(n))),
        ("brackets", &|n| format!("return {}{x}{};", "(".repeat(n), ")".repeat(n))),
        ("blocks", &|n| format!("{}{} return {x};", "if true { ".repeat(n), "}".repeat(n))),
        ("else", &|n| format!("if {x} > 9 {{ }}{} return {x};", format!(" else if {x} > 9 {{ }}").repeat(n))),
    ];
    let mut k = 0;
    for (what, within) in deep {
        let text = |n: usize| written.text.replace(&body, &within(n));
        let most = (1..600).rev().find(|n| !pe_shader::tangled(&text(*n))).unwrap();
        // naga refuses some of the deepest by itself, so also one that it reads.
        for n in [most, most.min(120)] {
            k += 1;
            let shader = CustomShader { text: text(n), words: 0, images: vec![], light: None, moves: false };
            shaders.all.lock().unwrap().insert(id(k), Arc::new(shader));
            let c = at(&settled(&mut r, &square(k, &[])), 0.0, 0.0);
            println!("{what}, {n} deep: {c:?}");
            assert!(c[1] > 200 || c[2] > 200, "{what}, {n} deep: neither it nor the plain values: {c:?}");
        }
    }
    shaders.put(99, &plain("vec3<f32>(0.0, 1.0, 0.0)", ""));
    near(at(&settled(&mut r, &square(99, &[])), 0.0, 0.0), GREEN, "the next one");
}

/// A picture that lies flat on a wall with a player's shader is seen, as on any other wall.
#[test]
fn a_picture_shows_on_the_wall_it_lies_on() {
    let Some((mut r, shaders)) = renderer() else { return };
    shaders.put(1, &plain("vec3<f32>(1.0, 0.0, 0.0)", ""));
    let green = FaceImage::read(8, 8, [0, 255, 0, 255].repeat(64), 2048, Read::Colour).unwrap();
    r.set_face_source(Arc::new(OneImage::new(green)));
    for front in [false, true] {
        let mut s = square(1, &[]);
        let shows = Shows::Picture { file: BlobRef(Hash([9; 32])), both_sides: false };
        s.faces.push(FaceItem {
            face: Arc::new(Face { shows, size: [0.6; 2], lift: 0.0, by: MemberKey([0; 32]) }),
            pose: place([0.0, 0.0, -4.0]),
            size: [0.6; 2],
            front,
        });
        if front {
            s.front = std::mem::take(&mut s.items);
        }
        let img = settled(&mut r, &s);
        // A picture is lit.
        let c = at(&img, 0.0, 0.0);
        assert!(c[1] > 150 && c[0] < 60, "the picture: {c:?}");
        near(at(&img, 0.6, 0.0), RED, "the wall beside it");
    }
}

/// A see-through surface has a tenth of what a solid one may spend: several can lie one behind the other.
#[test]
fn a_see_through_shader_has_less_to_spend() {
    let Some((mut r, shaders)) = renderer() else { return };
    // One loop spends all there is, so it runs once. A turn costs about 7: some 14,000 turns, or 1,400.
    let more = "fn turns() -> f32 { var x = 0.0; loop { x += 1.0; } return x; }
        fn told() -> vec3<f32> { let n = turns(); return vec3<f32>(step(n, 5000.0), step(5000.0, n), 0.0); }";
    shaders.put(1, &plain("told()", more));
    near(at(&settled(&mut r, &square(1, &[])), 0.0, 0.0), GREEN, "solid");
    let pane = Material { blend: Blend::Blended, ..material(custom(1, &[])) };
    near(at(&settled(&mut r, &scene(vec![item(1, SQUARE, pane)])), 0.0, 0.0), RED, "see-through");
}

/// What isn't a number is black, and too bright is only bright: neither spreads to other pixels. The same for a corner's
/// place.
#[test]
fn what_isn_t_a_number_does_no_harm() {
    let Some((mut r, shaders)) = renderer() else { return };
    let inputs = "struct Inputs { x: f32 }\nconst DEFAULTS = Inputs(0.0);";
    let moved = "fn moved(v: Vertex) -> vec3<f32> { return v.place + vec3<f32>(inputs.x, 0.0, 0.0); }";
    shaders.put(1, &plain("vec3<f32>(inputs.x, 1.0, 0.0)", &format!("{inputs}\n{moved}")));
    let img = |r: &mut Renderer, x: f32| settled(r, &square(1, &[x.to_bits()]));
    near(at(&img(&mut r, f32::NAN), 0.0, 0.0), GREEN, "not a number");
    near(at(&img(&mut r, f32::INFINITY), 0.0, 0.0), GREEN, "endless");
    near(at(&img(&mut r, -1e30), 0.0, 0.0), GREEN, "below nothing");
    near(at(&img(&mut r, 1e30), 0.0, 0.0), [255, 255, 0], "as bright as a pixel is");
}

/// A shader moves a surface, but no further than 10 cm, however far it says, and its shadow goes with it.
#[test]
fn a_shader_moves_a_surface_only_so_far() {
    let Some((mut r, shaders)) = renderer() else { return };
    let inputs = "struct Inputs { x: f32 }\nconst DEFAULTS = Inputs(0.0);";
    let moved = "fn moved(v: Vertex) -> vec3<f32> { return v.place + vec3<f32>(inputs.x, 0.0, 0.0); }";
    shaders.put(1, &plain("vec3<f32>(1.0, 0.0, 0.0)", &format!("{inputs}\n{moved}")));
    // How far to the right the square reaches: a pixel is 3 cm wide.
    let edge = |r: &mut Renderer, x: f32| {
        let img = settled(r, &square(1, &[x.to_bits()]));
        (0..400).map(|k| 0.6 + f64::from(k) * 0.005).find(|x| at(&img, *x, 0.0)[0] < 128).unwrap()
    };
    let still = edge(&mut r, 0.0);
    assert!((still - 1.0).abs() < 0.035, "{still}");
    for (x, want) in [(0.07, 0.07), (5.0, 0.1), (-5.0, -0.1)] {
        let by = edge(&mut r, x) - still;
        assert!((by - want).abs() < 0.035, "{x}: {by}");
    }
}

/// A shader's own answer to light, for the sun and for a lamp, on a solid and on a see-through surface.
#[test]
fn a_shader_answers_light_in_its_own_way() {
    let Some((mut r, shaders)) = renderer() else { return };
    let light = "fn light(p: Pixel, s: Surface, l: Lamp) -> vec3<f32> { return vec3<f32>(0.0, l.color.r, 0.0); }";
    shaders.put(1, &plain("vec3<f32>(1.0)", light));
    for blend in [Blend::Solid, Blend::Blended] {
        let lit = Material { unlit: false, blend, ..material(custom(1, &[])) };
        let mut s = scene(vec![item(1, SQUARE, lit)]);
        s.environment.ambient = [0.0; 3];
        s.environment.key_color = [0.0; 3];
        near(at(&settled(&mut r, &s), 0.0, 0.0), BLACK, "in the dark");
        s.environment.key_color = [2.0, 0.0, 0.0];
        s.environment.key_dir = [0.0, 0.0, -1.0];
        let p = at(&settled(&mut r, &s), 0.0, 0.0);
        assert!(p[0] < 3 && p[1] > 150 && p[2] < 3, "the red sun is answered in green: {p:?}");
        s.environment.key_color = [0.0; 3];
        s.lights = vec![LightItem {
            id: ObjectId::from_u128(9),
            pose: place([0.0, 0.0, -3.0]),
            light: Light { kind: LightKind::Point, color: [1.0, 0.0, 0.0], intensity: 2.0, range: 5.0 },
        }];
        let p = at(&settled(&mut r, &s), 0.0, 0.0);
        assert!(p[0] < 3 && p[1] > 100 && p[2] < 3, "and a red lamp: {p:?}");
    }
}

/// An alpha makes holes, in the shadow too.
#[test]
fn a_shader_s_holes_are_in_its_shadow() {
    let Some((mut r, shaders)) = renderer() else { return };
    let text = "fn surface(p: Pixel) -> Surface { var s = surface_default(p); s.alpha = step(p.uv.y, 0.5); return s; }";
    shaders.put(1, text);
    let wall = Material { color: [1.0; 4], ..Material::PLAIN };
    let mut wall = item(2, Shape::Box { half_extents: [3.0, 3.0, 0.1] }, wall);
    wall.pose = place([0.0, 0.0, -5.0]);
    let leaf = Material { blend: Blend::Cutout, unlit: false, ..material(custom(1, &[])) };
    let mut s = scene(vec![item(1, SQUARE, leaf), wall]);
    s.environment.ambient = [0.1; 3];
    s.environment.key_dir = [1.0, 0.0, -1.0];
    let img = settled(&mut r, &s);
    // At the wall's depth, 4.9 m, a point is this much nearer to the middle.
    let wall = |x: f64, y: f64| at(&img, x * 4.0 / 4.9, y * 4.0 / 4.9).into_iter().map(i32::from).sum::<i32>();
    let (dark, lit) = (wall(1.6, 0.5), wall(1.6, -0.5));
    assert!(lit > dark + 100, "the upper half casts a shadow, the lower doesn't: {dark}, {lit}");
}

/// One image, by a player who may be hidden. The file [`NEVER`] never comes.
struct Hiding(OneImage, AtomicBool);

const NEVER: BlobRef = BlobRef(Hash([99; 32]));

impl ImageSource for Hiding {
    fn image(&self, key: &ImageKey, side: u32, has: Option<Has>) -> Option<(u64, Arc<FaceImage>)> {
        if matches!(key, ImageKey::File(NEVER, _)) {
            return None;
        }
        self.0.image(key, side, has)
    }
}

impl FaceSource for Hiding {
    fn face(&self, face: &pe_seams::Face) -> Option<ImageKey> {
        self.0.face(face)
    }

    fn average(&self, face: &pe_seams::Face) -> Option<[f32; 3]> {
        self.0.average(face)
    }

    fn hides(&self, _: &MemberKey) -> bool {
        self.1.load(Ordering::Relaxed)
    }
}

/// A shader reads its images and sees the time. Of a player who is hidden only the values show.
#[test]
fn a_shader_reads_its_images_and_the_time() {
    let Some((mut r, shaders)) = renderer() else { return };
    let half = |k: u32| if k % 8 < 4 { [255, 0, 0, 255] } else { [0, 255, 0, 255] };
    let image = FaceImage::read(8, 8, (0..64).flat_map(half).collect(), 2048, Read::Colour).unwrap();
    let images = Arc::new(Hiding(OneImage::new(image), AtomicBool::new(false)));
    r.set_face_source(images.clone());
    let by = MemberKey([7; 32]);
    let at_time = "textureSample(t, sharp_repeat, p.uv + vec2<f32>(p.time, 0.0)).rgb";
    shaders.put(1, &plain(at_time, "var t: texture_2d<f32>;"));
    let c = Custom { images: [Some(BlobRef(Hash([9; 32])))].into(), ..custom(1, &[]) };
    let mut s = scene(vec![item(1, SQUARE, Material { by: Some(by), ..material(c) })]);
    let img = settled(&mut r, &s);
    near(at(&img, -0.5, 0.0), RED, "left");
    near(at(&img, 0.5, 0.0), GREEN, "right");
    s.time = 0.5;
    let img = settled(&mut r, &s);
    near(at(&img, -0.5, 0.0), GREEN, "half a picture on");
    images.1.store(true, Ordering::Relaxed);
    values(at(&settled(&mut r, &s), 0.5, 0.0), "hidden");
}

/// Another image in a shader's material: the one it had stays until the new one is here, two seconds at most. The first
/// time the material was drawn, its shader wasn't here.
#[test]
fn a_shader_s_image_stays_until_the_next_is_here() {
    let Some((mut r, shaders)) = renderer() else { return };
    let image = FaceImage::read(8, 8, [255, 0, 0, 255].repeat(64), 2048, Read::Values).unwrap();
    r.set_face_source(Arc::new(Hiding(OneImage::new(image), AtomicBool::new(false))));
    let with = |file: BlobRef| {
        let c = Custom { images: [Some(file)].into(), ..custom(1, &[]) };
        let it = item(1, SQUARE, Material { source: Some(ObjectId::from_u128(77)), ..material(c) });
        // At rest, so it is dressed once for each change.
        let mut s = scene(vec![]);
        s.kept.insert(it.id, KeptObject { item: Some(it), ..Default::default() }.into());
        s
    };
    let first = with(BlobRef(Hash([9; 32])));
    values(at(&once(&mut r, &first), 0.0, 0.0), "no shader yet");
    shaders.put(1, &plain("textureSample(t, sharp_repeat, p.uv).rgb", "var t: texture_2d<f32>;"));
    // Not what stands for "how it is read" while the shader isn't here.
    Arc::make_mut(shaders.all.lock().unwrap().get_mut(&id(1)).unwrap()).images = vec![Read::Values];
    near(at(&settled(&mut r, &first), 0.0, 0.0), RED, "its image");
    let next = with(NEVER);
    for _ in 0..3 {
        near(at(&once(&mut r, &next), 0.0, 0.0), RED, "the one it had");
    }
    std::thread::sleep(Duration::from_millis(2_100));
    near(at(&once(&mut r, &next), 0.0, 0.0), [255; 3], "it doesn't stay for ever");
}

/// The helpers that find a tile of an image and a direction in a panorama give the right place.
#[test]
fn a_tile_and_a_direction_are_found_in_an_image() {
    let Some((mut r, shaders)) = renderer() else { return };
    let more = "fn off(a: vec2<f32>, b: vec2<f32>) -> f32 { return max(abs(a.x - b.x), abs(a.y - b.y)); }
fn worst() -> f32 {
    var w = off(in_tile(vec2<f32>(0.5), 4u, 2u, 6u), vec2<f32>(0.625, 0.75));
    w = max(w, off(in_tile(vec2<f32>(7.25, -0.75), 4u, 2u, 9u), vec2<f32>(0.3125, 0.125)));
    w = max(w, off(in_tile(vec2<f32>(1.0), 0u, 0u, 5u), vec2<f32>(0.002)));
    w = max(w, off(in_panorama(vec3<f32>(0.0, 0.0, -2.0)), vec2<f32>(0.5)));
    w = max(w, off(in_panorama(vec3<f32>(3.0, 0.0, 0.0)), vec2<f32>(0.75, 0.5)));
    w = max(w, abs(in_panorama(vec3<f32>(0.0, 1.0, 0.01)).y));
    return w;
}";
    shaders.put(1, &plain("vec3<f32>(step(0.004, worst()), step(worst(), 0.004), 0.0)", more));
    near(at(&settled(&mut r, &square(1, &[])), 0.0, 0.0), GREEN, "every place is right");
}

/// One switch turns all of them off, from the next picture on, also for things at rest. Then the values show, and the
/// shaders are as they were when it is turned on again.
#[test]
fn all_shaders_are_turned_off_and_on_at_once() {
    let Some((mut r, shaders)) = renderer() else { return };
    shaders.put(1, &plain("vec3<f32>(1.0, 0.0, 0.0)", ""));
    let it = item(1, SQUARE, material(custom(1, &[])));
    let mut s = scene(vec![]);
    s.kept.insert(it.id, KeptObject { item: Some(it), ..Default::default() }.into());
    near(at(&settled(&mut r, &s), 0.0, 0.0), RED, "drawn");
    shaders.off.store(true, Ordering::Relaxed);
    values(at(&once(&mut r, &s), 0.0, 0.0), "off");
    assert!(r.at_rest(), "nothing is made for them");
    shaders.off.store(false, Ordering::Relaxed);
    near(at(&once(&mut r, &s), 0.0, 0.0), RED, "on again");
    assert!(shaders.failed.lock().unwrap().is_empty());
}

/// `n` images added up, a red that only all of them together make full.
fn many_images(n: usize) -> String {
    let images: String = (0..n).map(|k| format!("var t{k}: texture_2d<f32>;\n")).collect();
    let reads: String = (0..n).map(|k| format!(" c += textureSample(t{k}, sharp_repeat, p.uv).r;")).collect();
    let more = format!("{images}fn all(p: Pixel) -> f32 {{ var c = 0.0;{reads} return c; }}");
    plain(&format!("vec3<f32>(step({}.5, all(p)), 0.0, 0.0)", n - 1), &more)
}

/// A shader may read far more images than a material has maps, as far as the graphics card does. One with too many, or with
/// more inputs than there is room for, shows its values, and its source is told why.
#[test]
fn what_the_card_has_no_room_for_shows_its_values() {
    let Some((mut r, shaders)) = renderer() else { return };
    let image = FaceImage::read(8, 8, [255; 4].repeat(64), 2048, Read::Colour).unwrap();
    r.set_face_source(Arc::new(Hiding(OneImage::new(image), AtomicBool::new(false))));
    let with = |k: u8, n: usize, words: usize| {
        let c = Custom { images: vec![Some(BlobRef(Hash([9; 32]))); n].into(), ..custom(k, &vec![0; words]) };
        scene(vec![item(1, SQUARE, material(c))])
    };
    let room = r.context().device.limits().max_sampled_textures_per_shader_stage as usize - 1;
    let most = room.min(40);
    shaders.put(1, &many_images(most));
    near(at(&settled(&mut r, &with(1, most, 0)), 0.0, 0.0), RED, "as many as there is room for");
    // Two as pe-shader would never write them out, so that only the renderer can refuse them.
    let small = |more: CustomShader| {
        let f = pe_shader::finish(&plain("vec3<f32>(1.0, 0.0, 0.0)", "")).unwrap();
        Arc::new(CustomShader { text: f.text, light: None, moves: false, ..more })
    };
    let none = CustomShader { text: String::new(), words: 0, images: vec![], light: None, moves: false };
    let images = small(CustomShader { images: vec![Read::Colour; 100], ..none.clone() });
    let words = small(CustomShader { words: 20_000, ..none });
    shaders.all.lock().unwrap().extend([(id(2), images), (id(3), words)]);
    for _ in 0..3 {
        near(at(&settled(&mut r, &with(2, 100, 0)), 0.0, 0.0), BLUE, "too many images");
        near(at(&settled(&mut r, &with(3, 0, 20_000)), 0.0, 0.0), BLUE, "too many inputs");
    }
    let failed = shaders.failed.lock().unwrap().clone();
    let why = |k: u8| failed.iter().filter(|f| f.0 == id(k)).map(|f| f.1.as_str()).collect::<Vec<_>>();
    assert!(matches!(why(2)[..], [w] if w.contains("100 images")), "{failed:?}");
    assert!(matches!(why(3)[..], [w] if w.contains("79 KiB")), "{failed:?}");
}

/// Inputs whose number changes in every picture, beside others that rest: each thing has its own all the while.
#[test]
fn inputs_of_every_length_stay_apart() {
    let Some((mut r, shaders)) = renderer() else { return };
    let inputs =
        |n: usize| format!("struct Inputs {{ c: vec3<f32>, more: array<vec4<u32>, {n}> }}\nconst DEFAULTS = Inputs();");
    let words = |n: usize, c: [f32; 3]| c.into_iter().map(f32::to_bits).chain(vec![7; 4 * n]).collect::<Vec<u32>>();
    for n in 1..=8 {
        shaders.put(n as u8, &plain("inputs.c", &inputs(n)));
    }
    let two = |n: usize, k: usize| {
        let red = item(1, SQUARE, material(custom(8, &words(8, [1.0, 0.0, 0.0]))));
        let mut green = item(2, SQUARE, material(custom(n as u8, &words(n, [0.0, 1.0, k as f32 * 1e-6]))));
        green.pose = place([2.2, 0.0, -4.0]);
        scene(vec![red, green])
    };
    (1..=8).for_each(|n| _ = settled(&mut r, &two(n, 0)));
    for k in 0..40 {
        let img = once(&mut r, &two(1 + k % 7, k));
        near(at(&img, 0.0, 0.0), RED, "the one that rests");
        near(at(&img, 2.2, 0.0), GREEN, "the one that changes");
    }
}

/// When the table of inputs is full, everything in it gets a new place, and each thing still has its own inputs: the one
/// that rests too, which nobody touched.
#[test]
fn a_full_table_laid_out_anew_keeps_everyone_s_inputs() {
    let Some((mut r, shaders)) = renderer() else { return };
    let color = "struct Inputs { c: vec3<f32> }
const DEFAULTS = Inputs();";
    let text = pe_shader::finish(&plain("inputs.c", color)).unwrap().text;
    // Some 5,000 words each, of which only the first three are read, and no length comes twice, so that none finds a place
    // that another gave back. The table has room for three at first.
    let len = |k: u8| 5000 + usize::from(k);
    for k in 1..=13 {
        let words = len(k) as u32;
        let shader = CustomShader { text: text.clone(), words, images: vec![], light: None, moves: false };
        shaders.all.lock().unwrap().insert(id(k), Arc::new(shader));
    }
    let mine = |n: u128, k: u8, c: [f32; 3], x: f64| {
        let mut words = vec![0; len(k)];
        words[..3].copy_from_slice(&c.map(f32::to_bits));
        DrawItem { pose: place([x, 0.0, -4.0]), ..item(n, SQUARE, material(custom(k, &words))) }
    };
    for k in 1..=12 {
        let two = vec![mine(1, 13, [1.0, 0.0, 0.0], 0.0), mine(2, k, [0.0, 1.0, 0.0], 2.2)];
        let img = settled(&mut r, &scene(two));
        near(at(&img, 0.0, 0.0), RED, "the one that rests");
        near(at(&img, 2.2, 0.0), GREEN, "the one that changes");
    }
}

/// A lamp that doesn't reach a pixel isn't answered there, however many there are: else a `light` that gives something for
/// darkness would show the cells of the renderer's own grid.
#[test]
fn a_lamp_out_of_reach_is_never_answered() {
    let Some((mut r, shaders)) = renderer() else { return };
    let light = "fn light(p: Pixel, s: Surface, l: Lamp) -> vec3<f32> { return vec3<f32>(0.0, 0.5, 0.0); }";
    shaders.put(1, &plain("vec3<f32>(1.0)", light));
    let lamp = |n: u32, x: f64, intensity: f32, range: f32| LightItem {
        id: ObjectId::from_u128(100 + u128::from(n)),
        pose: place([x, f64::from(n / 10) * 0.1, -3.0]),
        light: Light { kind: LightKind::Point, color: [1.0; 3], intensity, range },
    };
    for blend in [Blend::Solid, Blend::Blended] {
        let lit = Material { unlit: false, blend, ..material(custom(1, &[])) };
        for many in [3, 60] {
            // With the sun: it is always answered, so what is left to see are the lamps.
            let mut s = scene(vec![item(1, SQUARE, lit.clone())]);
            s.environment.ambient = [0.0; 3];
            let alone = at(&settled(&mut r, &s), 0.0, 0.0);
            // A metre before the square, and reaching less than that.
            s.lights = (0..many).map(|n| lamp(n, f64::from(n % 10) * 0.15 - 0.7, 2.0, 0.9)).collect();
            let img = settled(&mut r, &s);
            for (x, y) in [(0.0, 0.0), (-0.7, 0.3), (0.7, -0.6), (0.4, 0.5)] {
                assert_eq!(at(&img, x, y), alone, "{blend:?}, {many} lamps out of reach, at {x}, {y}");
            }
            // The brightest, or among so many it would be the one that is left out.
            s.lights.push(lamp(99, 0.0, 50.0, 5.0));
            let p = at(&settled(&mut r, &s), 0.0, 0.0);
            assert!(p[1] > alone[1] + 10, "{blend:?}: one that reaches it, beside {many}: {p:?}, and {alone:?} alone");
        }
    }
}

/// `light` sees the same pixel as `surface`: on a back side too, its normal is toward the eye, and it knows where the
/// picture's x points.
#[test]
fn light_sees_the_same_pixel_as_surface() {
    let Some((mut r, shaders)) = renderer() else { return };
    // The colour carries what `surface` saw to `light`; nothing else shows it.
    let text =
        "fn surface(p: Pixel) -> Surface { var s = surface_default(p); s.color = p.right * 0.5 + 0.5; return s; }
        fn light(p: Pixel, s: Surface, l: Lamp) -> vec3<f32> {
            let off = distance(p.normal, s.normal) + distance(p.right, s.color * 2.0 - 1.0);
            let right = step(0.5, dot(p.normal, p.toward_eye)) * step(off, 0.01) * step(0.9, length(p.right));
            return vec3<f32>(1.0 - right, right, 0.0) * 5.0;
        }";
    shaders.put(1, text);
    for turned in [false, true] {
        let m = Material { unlit: false, both_sides: true, ..material(custom(1, &[])) };
        let mut it = item(1, SQUARE, m);
        if turned {
            it.pose.rot = DQuat::from_rotation_y(std::f64::consts::PI);
        }
        let mut s = scene(vec![it]);
        s.environment.ambient = [0.0; 3];
        let p = at(&settled(&mut r, &s), 0.3, 0.2);
        assert!(p[0] < 5 && p[1] > 240, "turned: {turned}: {p:?}");
    }
}

/// Where a player's shader isn't drawn, its values are a material's all the same: seen from both sides if it has two, and
/// without light if it needs none. While it is hidden, and for good if it is broken.
#[test]
fn what_stands_in_has_both_sides_and_its_own_light() {
    let Some((mut r, shaders)) = renderer() else { return };
    let image = FaceImage::read(1, 1, vec![255; 4], 2048, Read::Colour).unwrap();
    let images = Arc::new(Hiding(OneImage::new(image), AtomicBool::new(true)));
    r.set_face_source(images);
    let broken = CustomShader { text: "fn u_surface(".into(), words: 0, images: vec![], light: None, moves: false };
    shaders.all.lock().unwrap().insert(id(1), Arc::new(broken));
    shaders.put(2, &plain("vec3<f32>(1.0, 0.0, 0.0)", ""));
    for (k, by, what) in [(1, None, "broken"), (2, Some(MemberKey([7; 32])), "hidden")] {
        for blend in [Blend::Solid, Blend::Cutout, Blend::Blended] {
            let m = Material { both_sides: true, by, blend, ..material(custom(k, &[])) };
            let mut it = item(1, SQUARE, m);
            it.pose.rot = DQuat::from_rotation_y(std::f64::consts::PI);
            let mut s = scene(vec![it]);
            s.environment.ambient = [0.0; 3];
            s.environment.key_color = [0.0; 3];
            near(at(&settled(&mut r, &s), 0.0, 0.0), BLUE, &format!("{what}, {blend:?}, from behind and in the dark"));
        }
    }
    assert_eq!(*shaders.asked.lock().unwrap(), [id(1)].into(), "one of a player who is hidden isn't even asked for");
}

/// When the card is lost, whoever gives out the shaders hears which of them the last pictures had, captures among them: one of
/// those may have done it. One that was only drawn before that isn't named, and captures alone push none out.
#[test]
fn a_lost_card_names_the_shaders_that_were_in_view() {
    let Some((mut r, shaders)) = renderer() else { return };
    [1, 2, 3, 4].into_iter().for_each(|k| shaders.put(k, &plain("vec3<f32>(1.0, 0.0, 0.0)", "")));
    let texture = target(&r);
    let color = texture.create_view(&Default::default());
    let window = |r: &mut Renderer, k: u8| {
        let eye = EyeView { camera: ahead(), color: &color, format: texture.format(), size: SIZE };
        r.render_views(&square(k, &[]), &[eye]);
    };
    for k in [4, 3, 2, 1] {
        near(at(&settled(&mut r, &square(k, &[])), 0.0, 0.0), RED, "drawn");
        (0..6).for_each(|_| window(&mut r, k));
    }
    window(&mut r, 2);
    (0..6).for_each(|_| drop(once(&mut r, &square(3, &[]))));
    let ctx = r.context().clone();
    let _ = ctx.device.poll(wgpu::PollType::wait_indefinitely());
    lose(&ctx);
    assert!(shaders.lost.lock().unwrap().is_empty());
    drop(r);
    assert_eq!(*shaders.lost.lock().unwrap(), [id(1), id(2), id(3)], "the window's, and a capture's");
}

/// Loses the device as a reset does.
fn lose(ctx: &pe_render::gpu::GpuContext) {
    ctx.device.destroy();
    let _ = ctx.device.poll(wgpu::PollType::wait_indefinitely());
    assert!(ctx.lost().is_some());
}

/// A shader whose compiling ends with the card lost wasn't refused by the compiler: it isn't reported so, but named as one
/// that may have lost it.
#[test]
fn a_compile_that_ends_with_the_card_lost_is_no_refusal() {
    let Some((mut r, shaders)) = renderer() else { return };
    [1, 2].into_iter().for_each(|k| shaders.put(k, &plain("vec3<f32>(1.0, 0.0, 0.0)", "")));
    settled(&mut r, &square(2, &[]));
    // Its thread waits for this lock.
    let compiling = pe_render::gpu::creation_lock();
    once(&mut r, &square(1, &[]));
    let ctx = r.context().clone();
    lose(&ctx);
    drop(compiling);
    for _ in 0..200 {
        let _ = r.capture(&square(1, &[]), ahead(), SIZE);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(shaders.failed.lock().unwrap().is_empty(), "{:?}", shaders.failed.lock().unwrap());
    drop(r);
    // The other one is named too if a capture had it before everything was at rest.
    assert!(shaders.lost.lock().unwrap().contains(&id(1)));
}

/// A renderer that ends with its card in order blames nobody.
#[test]
fn a_renderer_that_just_ends_blames_nobody() {
    let Some((mut r, shaders)) = renderer() else { return };
    shaders.put(1, &plain("vec3<f32>(1.0, 0.0, 0.0)", ""));
    settled(&mut r, &square(1, &[]));
    drop(r);
    assert!(shaders.lost.lock().unwrap().is_empty());
}

/// One that couldn't be made is asked for again only once somebody has committed it anew.
#[test]
fn a_shader_that_was_given_up_is_asked_for_again_when_told() {
    let Some((mut r, shaders)) = renderer() else { return };
    let broken = CustomShader { text: "fn u_surface(".into(), words: 0, images: vec![], light: None, moves: false };
    shaders.all.lock().unwrap().insert(id(1), Arc::new(broken));
    values(at(&settled(&mut r, &square(1, &[])), 0.0, 0.0), "broken");
    shaders.put(1, &plain("vec3<f32>(1.0, 0.0, 0.0)", ""));
    values(at(&settled(&mut r, &square(1, &[])), 0.0, 0.0), "nobody asks for it");
    shaders.again.lock().unwrap().push(id(1));
    near(at(&settled(&mut r, &square(1, &[])), 0.0, 0.0), RED, "committed anew");
    assert_eq!(shaders.failed.lock().unwrap().len(), 1);
}
