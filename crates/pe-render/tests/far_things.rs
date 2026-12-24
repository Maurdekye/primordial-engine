//! render.md 6, "Far things", on a software adapter: what is far away is drawn from fewer triangles, and far cells as one
//! model each, and it looks the same.
//! Like gpu.rs, these never draw on the user's GPU and pass (reporting themselves skipped) where there is no software
//! adapter.

use std::sync::Arc;
use std::time::{Duration, Instant};

use glam::DQuat;
use pe_render::camera::{Camera, DepthRange, Fov};
use pe_render::gpu::AdapterChoice;
use pe_render::kept::{Kept, KeptObject};
use pe_render::mesh::MeshSource;
use pe_render::pose::WorldPose;
use pe_render::scene::{DEFAULT_APPEARANCE, DrawItem, EyeView, FrameStats, RenderSettings, Renderer, Scene};
use pe_render::testing::TestRenderer;
use pe_render::wgpu;
use pe_seams::{Appearance, BlobRef, Hash, ObjectId, Offset, Pos, Shape};

const SIZE: [u32; 2] = [640, 400];
const VASE: BlobRef = BlobRef(Hash([3; 32]));

fn at(d: [f64; 3]) -> Pos {
    Pos::ORIGIN.checked_add(Offset(d)).unwrap()
}

/// A turned vase of 9,600 triangles, 1 m high, as a mesh file.
struct Vase(Arc<[u8]>);

impl Vase {
    fn new() -> Vase {
        let (n, rows) = (80u32, 60u32);
        let mut out = b"PEM1".to_vec();
        out.extend((n * (rows + 1)).to_le_bytes());
        for r in 0..=rows {
            let h = r as f32 / rows as f32;
            let w = 0.25 + 0.12 * (h * 9.0).sin();
            for k in 0..n {
                let a = std::f32::consts::TAU * k as f32 / n as f32;
                [w * a.cos(), h - 0.5, w * a.sin()].iter().for_each(|x| out.extend(x.to_le_bytes()));
            }
        }
        out.extend((2 * n * rows).to_le_bytes());
        for r in 0..rows {
            for k in 0..n {
                let (a, b) = (r * n + k, r * n + (k + 1) % n);
                [a, a + n, b, b, a + n, b + n].iter().for_each(|i| out.extend(i.to_le_bytes()));
            }
        }
        Vase(out.into())
    }
}

impl MeshSource for Vase {
    fn mesh(&self, blob: &BlobRef) -> Option<Arc<[u8]>> {
        (*blob == VASE).then(|| self.0.clone())
    }
}

#[track_caller]
fn renderer() -> Option<TestRenderer> {
    let mut r = TestRenderer::new(AdapterChoice::SoftwareOnly, RenderSettings::default())?;
    r.set_mesh_source(Arc::new(Vase::new()));
    Some(r)
}

/// A place every `step` metres, from `near` to `far` metres away.
fn places(step: f64, near: f64, far: f64) -> Vec<[f64; 2]> {
    let n = (far / step).ceil() as i32;
    let at = |k: i32| (f64::from(k) + 0.5) * step;
    let all = (-n..n).flat_map(|x| (-n..n).map(move |z| [at(x), at(z)]));
    all.filter(|p| (near..far).contains(&p[0].hypot(p[1]))).collect()
}

/// 16 things in a 16 m cell, some near: enough for stand-ins.
fn many() -> Vec<[f64; 2]> {
    places(4.0, 10.0, 100.0)
}

/// One thing in a 16 m cell, all far: too few for stand-ins, so only their own models are simpler. That goes by the
/// distance to a thing's cell, which is up to 128 times as wide as a small thing: nearer ones are drawn in full.
fn one_each() -> Vec<[f64; 2]> {
    places(16.0, 550.0, 700.0)
}

/// A floor with balls, capsules and vases on it, about `tall` metres high. Everything `scale` times as large and as far.
fn world(places: &[[f64; 2]], tall: f32, scale: f64) -> Scene {
    let k = scale as f32;
    let item = |id: u128, p: [f64; 3], shape, radius, size: f32, color: [f32; 3]| {
        let it = DrawItem {
            id: ObjectId::from_u128(id),
            pose: WorldPose { pos: at(p.map(|x| x * scale)), rot: DQuat::from_rotation_y(id as f64) },
            scale: [size; 3],
            shape,
            appearance: Appearance { base_color: [color[0], color[1], color[2], 1.0], ..DEFAULT_APPEARANCE },
            radius,
            material: None,
            outline: None,
            ghost: None,
            shadows: true,
        };
        (it.id, Kept::from(KeptObject { item: Some(it), ..Default::default() }))
    };
    let half = [200.0 * k, 0.5 * k, 200.0 * k];
    let mut all = vec![item(1, [0.0, -0.5, 0.0], Shape::Box { half_extents: half }, 283.0 * k, 1.0, [0.5; 3])];
    for (i, [x, z]) in (0..).zip(places.iter().copied()) {
        let c = |n: u32| 0.2 + 0.6 * ((i * n) % 7) as f32 / 6.0;
        let (shape, up, radius, size) = match i % 3 {
            0 => (Shape::Sphere { radius: tall / 3.0 * k }, tall / 3.0, tall / 3.0 * k, 1.0),
            1 => (
                Shape::Capsule { radius: tall / 6.0 * k, half_height: tall / 3.0 * k },
                tall / 2.0,
                tall / 2.0 * k,
                1.0,
            ),
            _ => (Shape::Mesh(VASE), tall / 2.0, tall * k * 2.0 / 3.0, tall * k),
        };
        all.push(item(10 + u128::from(i), [x, f64::from(up), z], shape, radius, size, [c(1), c(2), c(3)]));
    }
    Scene { kept: all.into_iter().collect(), ..Default::default() }
}

fn camera(scale: f64, turn: f64) -> Camera {
    let rot = DQuat::from_rotation_y(turn) * DQuat::from_rotation_x(-0.1);
    Camera::placed(
        WorldPose { pos: at([0.0, 1.7 * scale, 0.0]), rot },
        Fov::symmetric(1.0, SIZE[0] as f32 / SIZE[1] as f32),
        DepthRange::DESKTOP,
    )
}

/// The same picture as the game draws it, once every simpler model is made, and with everything in full. With their
/// numbers.
fn pictures(r: &mut Renderer, s: &Scene, camera: Camera) -> [(Vec<u8>, FrameStats); 2] {
    [picture(r, s, camera, true, true), picture(r, s, camera, false, true)]
}

/// A picture and its numbers, simplified or in full, at once or once every simpler model is made.
fn picture(r: &mut Renderer, s: &Scene, camera: Camera, simplify: bool, wait: bool) -> (Vec<u8>, FrameStats) {
    r.set_simplify(simplify);
    let t = r.context().device.create_texture(&wgpu::TextureDescriptor {
        label: Some("test target"),
        size: wgpu::Extent3d { width: SIZE[0], height: SIZE[1], depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let color = t.create_view(&Default::default());
    let until = Instant::now() + Duration::from_secs(if wait { 60 } else { 0 });
    let mut last = !wait;
    let stats = loop {
        let stats = r.render_views(s, &[EyeView { camera, color: &color, format: t.format(), size: SIZE }]);
        // Or hundreds of pictures wait for a slow adapter.
        r.context().device.poll(wgpu::PollType::wait_indefinitely()).expect("poll");
        // One more after the last model came.
        if last {
            break stats;
        }
        last = r.at_rest();
        assert!(Instant::now() < until, "the simpler models are never made");
        std::thread::sleep(Duration::from_millis(5));
    };
    (read(r, &t), stats)
}

fn read(r: &Renderer, t: &wgpu::Texture) -> Vec<u8> {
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
        t.as_image_copy(),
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

/// How many pixels differ by more than `by` of 255 in any channel, in a thousand.
fn differing(a: &[u8], b: &[u8], by: u8) -> f64 {
    assert_eq!(a.len(), b.len());
    let n = a.chunks(4).zip(b.chunks(4)).filter(|(x, y)| (0..3).any(|k| x[k].abs_diff(y[k]) > by)).count();
    n as f64 * 4_000.0 / a.len() as f64
}

/// Draws `s` simplified and in full, and checks that both look the same: what differs plainly is at most a quarter of what
/// the things cover, against the floor alone. With the numbers of both pictures.
fn look_the_same(r: &mut Renderer, s: &Scene, cam: Camera, what: &str) -> [FrameStats; 2] {
    let [(a, few), (b, all)] = pictures(r, s, cam);
    let (bare, _) = picture(r, &floor_of(s), cam, false, false);
    let (slight, plain, cover) = (differing(&a, &b, 12), differing(&a, &b, 50), differing(&b, &bare, 50));
    eprintln!(
        "{what}: {} of {} triangles, {} stand-ins; of 1,000 pixels {slight:.2} differ, {plain:.2} plainly, of {cover:.2}",
        few.kept_triangles, all.kept_triangles, few.stand_ins
    );
    assert!(cover > 2.0 && plain * 4.0 < cover && slight < 20.0, "{what}: {slight}, {plain} and {cover}");
    [few, all]
}

/// `s` without all but its floor.
fn floor_of(s: &Scene) -> Scene {
    let id = ObjectId::from_u128(1);
    Scene { kept: [(id, s.kept.get(&id).unwrap().clone())].into_iter().collect(), ..Default::default() }
}

/// Far balls, capsules and models have a fraction of their triangles, and the picture is the same but for the shading of
/// single pixels at their edges.
#[test]
fn far_things_are_drawn_from_fewer_triangles_and_look_the_same() {
    let Some(mut r) = renderer() else { return };
    let (alone, dense) = (world(&one_each(), 1.8, 1.0), world(&many(), 1.8, 1.0));
    for turn in [0.0, 2.0, 4.0] {
        let [few, all] = look_the_same(&mut r, &alone, telescope(1.0, turn), &format!("alone, turned {turn}"));
        assert_eq!((few.kept, few.stand_ins), (all.kept, 0), "a thing is missing");
        assert!(few.kept_triangles * 3 < all.kept_triangles);
        let [few, all] = look_the_same(&mut r, &dense, camera(1.0, turn), &format!("many, turned {turn}"));
        assert!(few.stand_ins > 0 && few.kept < all.kept);
    }
}

/// Mirrored ones too, on their own and as one model for many. Each thing here is its own mirror image.
#[test]
fn far_mirrored_things_look_the_same() {
    let Some(mut r) = renderer() else { return };
    let s = world(&many(), 1.8, 1.0);
    let mirror = |k: &Kept| {
        let mut o = KeptObject::clone(k);
        if let Some(it) = &mut o.item {
            it.scale[0] = -it.scale[0];
        }
        Kept::from(o)
    };
    let mirrored = Scene { kept: s.kept.iter().map(|(id, k)| (*id, mirror(k))).collect(), ..Default::default() };
    let [(right, _), _] = pictures(&mut r, &s, camera(1.0, 2.0));
    let [few, all] = look_the_same(&mut r, &mirrored, camera(1.0, 2.0), "mirrored");
    assert!(few.stand_ins > 0 && few.kept < all.kept);
    let (picture, _) = picture(&mut r, &mirrored, camera(1.0, 2.0), true, true);
    let plain = differing(&picture, &right, 50);
    assert!(plain < 1.0, "of 1,000 pixels {plain:.2} differ plainly from what isn't mirrored");
}

/// It goes by pixels, never by metres: a tenth and ten times the size, seen as large, is drawn from few triangles too.
#[test]
fn a_small_and_a_giant_player_get_the_same() {
    let Some(mut r) = renderer() else { return };
    for scale in [0.1, 10.0] {
        let s = world(&one_each(), 1.8, scale);
        let [few, all] = look_the_same(&mut r, &s, telescope(scale, 1.0), &format!("at {scale}"));
        assert!(few.kept_triangles * 3 < all.kept_triangles, "at {scale}");
    }
}

/// Towers of boxes on a floor, `far` metres away, the `leaning` upper boxes of the middle one in a wall beside it.
fn towers(far: f64, leaning: usize) -> Scene {
    let item = |id: u128, p: [f64; 3], half: [f32; 3], color: [f32; 3]| {
        let it = DrawItem {
            id: ObjectId::from_u128(id),
            pose: WorldPose { pos: at(p), rot: DQuat::IDENTITY },
            scale: [1.0; 3],
            shape: Shape::Box { half_extents: half },
            appearance: Appearance { base_color: [color[0], color[1], color[2], 1.0], ..DEFAULT_APPEARANCE },
            radius: half.iter().map(|h| h * h).sum::<f32>().sqrt(),
            material: None,
            outline: None,
            ghost: None,
            shadows: true,
        };
        (it.id, Kept::from(KeptObject { item: Some(it), ..Default::default() }))
    };
    let mut all = vec![item(1, [0.0, -0.5, 0.0], [600.0, 0.5, 600.0], [0.3, 0.45, 0.3])];
    for t in 0..7usize {
        for k in 0..100usize {
            let moved = t == 3 && k + leaning >= 100;
            let (x, z) = ((t as f64 - 3.0) * 12.0, -far);
            let (a, b, c) = ((k % 2) as f64, (k / 2 % 2) as f64, (k / 4) as f64);
            let (row, up) = (((99 - k) % 4) as f64, ((99 - k) / 4) as f64);
            let p = if moved { [x + 4.0 + row, 0.5 + up, z + 3.0] } else { [x + a, 0.5 + c, z + b] };
            all.push(item(10 + (t * 100 + k) as u128, p, [0.48; 3], [0.8, 0.25 + 0.1 * t as f32, 0.2]));
        }
    }
    Scene { kept: all.into_iter().collect(), ..Default::default() }
}

/// As many pixels to a metre at 300 m as this small picture has at 35: hardly too few for the stand-ins.
fn telescope(scale: f64, turn: f64) -> Camera {
    let pose = WorldPose { pos: at([0.0, 12.0 * scale, 0.0]), rot: DQuat::from_rotation_y(turn) };
    Camera::placed(pose, Fov::symmetric(0.125, SIZE[0] as f32 / SIZE[1] as f32), DepthRange::DESKTOP)
}

/// A far field of towers is a few models, and looks as it does box by box.
#[test]
fn far_towers_are_a_few_models_and_look_the_same() {
    let Some(mut r) = renderer() else { return };
    for far in [150.0, 300.0, 550.0] {
        let s = towers(far, 0);
        let cam = Camera::placed(
            WorldPose { pos: at([0.0, 12.0, 0.0]), rot: DQuat::IDENTITY },
            Fov::symmetric(1.0, SIZE[0] as f32 / SIZE[1] as f32),
            DepthRange::DESKTOP,
        );
        let [(a, few), (b, _)] = pictures(&mut r, &s, cam);
        let (slight, plain) = (differing(&a, &b, 12), differing(&a, &b, 50));
        eprintln!("{far} m: {few:?}, {slight:.1} of 1,000 pixels differ, {plain:.1} plainly");
        // How much the towers cover, as they are and as models.
        let (bare, _) = picture(&mut r, &floor_of(&s), cam, false, false);
        let (cover, seen) = (differing(&b, &bare, 30), differing(&a, &bare, 30));
        eprintln!("{far} m: the towers cover {cover:.2} of 1,000 pixels, their models {seen:.2}");
        assert!(cover > 0.2 && (0.6..1.6).contains(&(seen / cover)), "at {far} m {seen} instead of {cover}");
        assert!(few.stand_ins > 0 && few.kept <= 1, "{few:?}");
        assert!(slight < 15.0 && plain < 5.0, "at {far} m {slight} and {plain} of 1,000 pixels");
    }
}

/// A tower 300 m away falls: from the first picture on, no box is missing, doubled or in its old place, while the
/// stand-ins it was in are gone and until there are new ones.
#[test]
fn a_far_tower_falls_as_it_does_near() {
    let Some(mut r) = renderer() else { return };
    let cam = telescope(1.0, 0.0);
    let still = towers(300.0, 0);
    let (_, st) = picture(&mut r, &still, cam, true, true);
    eprintln!("still: {st:?}");
    for step in 1..=10 {
        let (was, _) = picture(&mut r, &towers(300.0, (step - 1) * 8), cam, false, false);
        let s = towers(300.0, step * 8);
        let (a, st) = picture(&mut r, &s, cam, true, false);
        let (b, _) = picture(&mut r, &s, cam, false, false);
        let plain = differing(&a, &b, 50);
        eprintln!("step {step}: {} on their own, {} stand-ins, {plain:.1}", st.kept, st.stand_ins);
        // The eight boxes cover about 5 of 1,000 pixels where they were and are.
        assert!(plain < 1.5, "step {step}: {plain} of 1,000 pixels");
        assert!(differing(&was, &b, 50) > 3.5, "too little to see in step {step}");
    }
    let s = towers(300.0, 80);
    let [(a, st), (b, _)] = pictures(&mut r, &s, cam);
    eprintln!("fallen: {st:?}, {:.1}", differing(&a, &b, 50));
    assert!(differing(&a, &b, 50) < 5.0);
}
