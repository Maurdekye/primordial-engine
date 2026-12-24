//! What a material's maps cost (render.md 6.2), for both eyes at headset size and for a window:
//! `cargo run --release -p pe-render --example materials_timing -- [software]`.
//!
//! It draws offscreen on the best hardware adapter, so run it only when nothing else needs the GPU; `software` draws a
//! few small frames instead, to check that it works. A floor, a wall and a hundred balls fill the view, all of one
//! material; the next case has 500 small panes as well, each with an image of its own. The last ones have 1,000 and 4,000
//! small things at rest in a field before the eyes, solid, with holes or seen through, all of one material, and then behind
//! the eyes, where as many more should cost nothing. Each round
//! times every case once, so a card that speeds up or slows down meanwhile does so for all of them.

use std::collections::BTreeMap;
use std::sync::Arc;

use glam::DQuat;
use pe_render::camera::{Camera, DepthRange, Fov};
use pe_render::faces::{FaceImage, FaceSource, Has, ImageKey, ImageSource, Read, fitted};
use pe_render::gpu::{AdapterChoice, GpuContext};
use pe_render::kept::KeptObject;
use pe_render::pose::WorldPose;
use pe_render::scene::{DEFAULT_APPEARANCE, DrawItem, EyeView, RenderSettings, Renderer, Scene, StereoTarget};
use pe_render::wgpu;
use pe_seams::{Blend, BlobRef, Hash, Maps, Material, ObjectId, Offset, Pos, Shape};

const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8UnormSrgb;
const PANES: u32 = 500;

fn at(d: [f64; 3]) -> Pos {
    Pos::ORIGIN.checked_add(Offset(d)).unwrap()
}

fn file(k: u32) -> BlobRef {
    let mut h = [0; 32];
    h[..4].copy_from_slice(&k.to_le_bytes());
    BlobRef(Hash(h))
}

struct Files(BTreeMap<ImageKey, Arc<FaceImage>>);

impl ImageSource for Files {
    fn image(&self, key: &ImageKey, side: u32, has: Option<Has>) -> Option<(u64, Arc<FaceImage>)> {
        let image = self.0.get(key)?;
        let had = has.is_some_and(|h| h.side >= fitted(image.side(), side));
        (!had).then(|| (1, image.clone()))
    }
}

impl FaceSource for Files {
    fn face(&self, _: &pe_seams::Face) -> Option<ImageKey> {
        None
    }

    fn average(&self, _: &pe_seams::Face) -> Option<[f32; 3]> {
        None
    }
}

/// Pixels that differ from their neighbours, so that a card can't pack them.
fn image(side: u32, read: Read) -> FaceImage {
    let px = (0..side * side).flat_map(|i| {
        let k = i.wrapping_mul(0x9e37_79b9);
        let n = (k ^ (k >> 15)).to_le_bytes();
        match read {
            Read::Normal => [96 + n[0] / 4, 96 + n[1] / 4, 240, 255],
            _ => [128 + n[0] / 2, 128 + n[1] / 2, 128 + n[2] / 2, 64 + n[3] / 2],
        }
    });
    FaceImage::read(side, side, px.collect(), 2048, read).expect("an image")
}

/// The maps' files, 1 to 6.
fn files(side: u32) -> Files {
    let read = [Read::Opaque, Read::Normal, Read::Values, Read::Values, Read::Values, Read::Opaque];
    let maps = read.into_iter().zip(1..).map(|(r, k)| (ImageKey::File(file(k), r), Arc::new(image(side, r))));
    let small = Arc::new(image(64, Read::Colour));
    let panes = (0..PANES).map(|k| (ImageKey::File(file(100 + k), Read::Colour), small.clone()));
    // The colours of those whose alpha counts.
    let holes = [(ImageKey::File(file(1), Read::Colour), Arc::new(image(side, Read::Colour)))];
    Files(maps.chain(panes).chain(holes).collect())
}

fn maps(many: u32) -> Maps {
    let map = |k: u32| (k <= many).then(|| file(k));
    Maps { color: map(1), normal: map(2), roughness: map(3), metalness: map(4), occlusion: map(5), emissive: map(6) }
}

fn material(many: u32, blend: Blend) -> Option<Arc<Material>> {
    let plain = many == 0 && blend == Blend::Solid;
    let material = Material { blend, tile: [4.0; 2], maps: maps(many), ..Material::PLAIN };
    (!plain).then(|| Arc::new(material))
}

fn scene(material: Option<Arc<Material>>, panes: u32) -> Scene {
    let mut s = Scene::default();
    let mut add = |p: [f64; 3], shape, radius, material| {
        s.items.push(DrawItem {
            id: ObjectId::from_u128(s.items.len() as u128 + 1),
            pose: WorldPose { pos: at(p), rot: DQuat::IDENTITY },
            scale: [1.0; 3],
            shape,
            appearance: DEFAULT_APPEARANCE,
            material,
            radius,
            outline: None,
            ghost: None,
            shadows: true,
        })
    };
    add([0.0, -0.05, -8.0], Shape::Box { half_extents: [20.0, 0.05, 20.0] }, 28.3, material.clone());
    add([0.0, 6.0, -16.0], Shape::Box { half_extents: [20.0, 6.0, 0.1] }, 20.9, material.clone());
    for i in 0..100 {
        let p = [(i % 10) as f64 * 1.4 - 6.3, 0.3, -2.0 - (i / 10) as f64 * 1.3];
        add(p, Shape::Sphere { radius: 0.3 }, 0.3, material.clone());
    }
    for k in 0..panes {
        let maps = Maps { color: Some(file(100 + k)), ..Maps::default() };
        let glass = Material { blend: Blend::Blended, maps, ..Material::PLAIN };
        let p = [(k % 25) as f64 * 0.3 - 3.6, 0.5 + (k / 25) as f64 * 0.12, -1.5 - (k % 7) as f64 * 0.1];
        add(p, Shape::Flat { half_extents: [0.1, 0.05] }, 0.12, Some(Arc::new(glass)));
    }
    s
}

/// `n` small boxes at rest, 0.4 m apart in every direction or in larger worlds as dense, and farther away.
fn field(n: u32, blend: Blend) -> Scene {
    let material = Arc::new(Material { blend, maps: maps(1), ..Material::PLAIN });
    let mut s = Scene::default();
    for i in 0..n {
        let p = [(i % 20) as f64 * 0.4 - 3.8, (i / 20 % 5) as f64 * 0.4 + 0.2, -2.0 - (i / 100) as f64 * 0.4];
        let id = ObjectId::from_u128(u128::from(i) + 1);
        let item = DrawItem {
            id,
            pose: WorldPose { pos: at(p), rot: DQuat::IDENTITY },
            scale: [1.0; 3],
            shape: Shape::Box { half_extents: [0.1; 3] },
            appearance: DEFAULT_APPEARANCE,
            material: Some(material.clone()),
            radius: 0.18,
            outline: None,
            ghost: None,
            shadows: true,
        };
        s.kept.insert(id, KeptObject { item: Some(item), ..Default::default() }.into());
    }
    s
}

fn quantile(v: &mut [f64], q: f64) -> f64 {
    v.sort_by(f64::total_cmp);
    v.get(((v.len().max(1) - 1) as f64 * q).round() as usize).copied().unwrap_or(f64::NAN)
}

fn main() {
    let software = std::env::args().any(|a| a == "software");
    // The last of the sizes is a window's, drawn once; the others are an eye's.
    let (choice, rounds, frames, side, sizes) = if software {
        (AdapterChoice::SoftwareOnly, 1, 8, 128, vec![[256, 256], [256, 144]])
    } else {
        (AdapterChoice::Any, 6, 200, 2048, vec![[2016, 2240], [1920, 1080]])
    };
    let mut r = Renderer::new(GpuContext::headless(choice).expect("an adapter"), RenderSettings::default());
    r.set_face_source(Arc::new(files(side)));
    let msaa = r.settings().msaa;
    println!("{}, multiview {}, {msaa} samples", r.context().describe(), r.multiview_available(msaa));
    // Each with whether the camera is turned away from it.
    let cases = [
        ("plain", scene(material(0, Blend::Solid), 0), false),
        ("a colour map", scene(material(1, Blend::Solid), 0), false),
        ("six maps", scene(material(6, Blend::Solid), 0), false),
        ("six maps, cut-out", scene(material(6, Blend::Cutout), 0), false),
        ("six maps, see-through", scene(material(6, Blend::Blended), 0), false),
        ("plain, and 500 panes", scene(None, PANES), false),
        ("1,000 solid at rest", field(1_000, Blend::Solid), false),
        ("4,000 solid at rest", field(4_000, Blend::Solid), false),
        ("1,000 cut-out at rest", field(1_000, Blend::Cutout), false),
        ("4,000 cut-out at rest", field(4_000, Blend::Cutout), false),
        ("1,000 panes at rest", field(1_000, Blend::Blended), false),
        ("4,000 panes at rest", field(4_000, Blend::Blended), false),
        ("1,000 solid behind", field(1_000, Blend::Solid), true),
        ("4,000 solid behind", field(4_000, Blend::Solid), true),
        ("1,000 panes behind", field(1_000, Blend::Blended), true),
        ("4,000 panes behind", field(4_000, Blend::Blended), true),
    ];
    const CASES: usize = 16;
    let eye = |x: f64, z: f64, away: bool| {
        let (turned, x) = if away { (std::f64::consts::PI, -x) } else { (0.0, x) };
        WorldPose { pos: at([x, 1.6, z]), rot: DQuat::from_rotation_y(turned) * DQuat::from_rotation_x(-0.15) }
    };
    let fov = Fov { left: -0.9, right: 0.8, up: 0.85, down: -0.9 };
    let eyes =
        [false, true].map(|away| [-0.032, 0.032].map(|x| Camera::placed(eye(x, 1.0, away), fov, DepthRange::VR)));
    for (n, &size) in sizes.iter().enumerate() {
        let window = n + 1 == sizes.len();
        let color = r.context().device.create_texture(&wgpu::TextureDescriptor {
            label: Some("picture"),
            size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: if window { 1 } else { 2 } },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let view = color.create_view(&Default::default());
        let wide = Fov::symmetric(1.2, size[0] as f32 / size[1] as f32);
        let mut draw = |s: &Scene, away: bool| {
            let st = if window {
                let camera = Camera::placed(eye(0.0, 1.0, away), wide, DepthRange::DESKTOP);
                r.render_views(s, &[EyeView { camera, color: &view, format: FORMAT, size }])
            } else {
                r.render_stereo(s, eyes[usize::from(away)], &StereoTarget { color: &color, depth: None, extent: size })
            };
            let _ = r.context().device.poll(wgpu::PollType::wait_indefinitely());
            (st, r.at_rest())
        };
        // Every case's images and pipelines first, and what is far away made simpler.
        for (name, s, away) in &cases {
            let start = std::time::Instant::now();
            while !draw(s, *away).1 {
                assert!(start.elapsed().as_secs() < 300, "{name} never came to rest");
            }
        }
        let (mut gpu, mut cpu) = ([const { Vec::new() }; CASES], [const { Vec::new() }; CASES]);
        let mut draws = [0; CASES];
        for _ in 0..rounds {
            for (k, (_, s, away)) in cases.iter().enumerate() {
                for f in 0..frames {
                    let (st, _) = draw(s, *away);
                    // The first frames' times are the last case's.
                    if f >= frames / 4 {
                        gpu[k].extend(st.gpu_ms);
                        cpu[k].push(st.cpu_record_ms);
                    }
                    draws[k] = st.draws;
                }
            }
        }
        let what = if window { "a window" } else { "an eye" };
        for (k, (name, ..)) in cases.iter().enumerate() {
            println!(
                "{} x {} {what}, {name:<22} card {:>7.3} ms, p95 {:>7.3}  processor {:>7.3}  {:>4} draws ({} timed)",
                size[0],
                size[1],
                quantile(&mut gpu[k], 0.5),
                quantile(&mut gpu[k], 0.95),
                quantile(&mut cpu[k], 0.5),
                draws[k],
                gpu[k].len()
            );
        }
    }
}
