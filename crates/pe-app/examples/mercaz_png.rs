//! The Mercaz (pe-world `preset::mercaz`) drawn with the engine's own renderer and read back to PNGs (never a screen
//! capture), from the places its VRChat version was photographed from, or timed as a headset draws it:
//!
//! `cargo run -p pe-app --release --example mercaz_png -- <out dir> [gpu]`
//! `cargo run -p pe-app --release --example mercaz_png -- time`
//!
//! The world is the preset with two members, stepped a second on pe-replica so the view is what a session draws. It draws
//! on the software adapter unless told `gpu`; `time` always uses the hardware one, so run it only when nothing else does.

use std::sync::Arc;
use std::time::{Duration, Instant};

use glam::{DMat3, DQuat, DVec3};
use pe_app::look::MeshStore;
use pe_render::camera::{Camera, DepthRange, Fov};
use pe_render::gpu::{AdapterChoice, GpuContext};
use pe_render::pose::WorldPose;
use pe_render::scene::{RenderSettings, Renderer, Scene, StereoTarget};
use pe_render::wgpu;
use pe_replica::mock::MockClock;
use pe_replica::{PeWorld, ReplicaConfig, ReplicaImpl};
use pe_seams::test_util::TestKeys;
use pe_seams::{DomainId, EntrySource, Frame, Hash, HostTime, LineId, Offset, Pos, Replica, SignedEntry};
use pe_world::preset::{Preset, Session, m1_session};
use pe_world::{BlobStore, perm};

struct Empty;

impl EntrySource for Empty {
    fn entries_at(&self, _frame: Frame) -> Option<&[SignedEntry]> {
        Some(&[])
    }
    fn kept_from(&self) -> Frame {
        Frame(0)
    }
    fn take_changed_from(&mut self) -> Option<Frame> {
        None
    }
}

/// A camera at `p` looking at `to` (drawing only, so the standard library's trig).
fn look(p: [f64; 3], to: [f64; 3]) -> WorldPose {
    let back = (DVec3::from(p) - DVec3::from(to)).normalize();
    let right = DVec3::Y.cross(back).normalize();
    let rot = DQuat::from_mat3(&DMat3::from_cols(right, back.cross(right), back));
    WorldPose { pos: Pos::ORIGIN.checked_add(Offset(p)).expect("in range"), rot }
}

/// (name, camera, what it looks at, the vertical field of view in degrees). The first six are the VRChat version's.
const SHOTS: [(&str, [f64; 3], [f64; 3], f32); 11] = [
    ("avenue", [28.0, 1.85, 28.0], [22.671, 3.62, 3.6388], 56.36),
    ("detail", [12.0, 2.05, -12.5], [31.3505, 3.625, 3.2504], 54.17),
    ("rooftop", [-64.0, 32.5, 41.5], [-44.5821, 30.6931, 25.8578], 46.8),
    ("street", [20.5, 1.95, 19.8], [0.4001, 5.881, 5.4633], 58.72),
    ("walkway", [-34.95, 11.75, 20.8], [-34.9008, 12.5616, -4.1868], 58.72),
    ("aerial", [-227.8973, 233.8359, 220.0779], [-213.1661, 219.4965, 205.8521], 34.71),
    ("arrival", [8.0, 1.85, 0.0], [-8.0, 9.6, -34.0], 60.0),
    ("skyline", [150.0, 20.0, 150.0], [0.0, 15.0, 0.0], 50.0),
    ("room", [39.8, 1.9, 17.5], [39.8, 1.7, 8.0], 75.0),
    ("behind-the-room", [39.8, 1.9, 24.0], [39.8, 3.0, 14.0], 75.0),
    ("sukkah", [32.8, 1.7, -2.6], [32.8, 1.45, 8.0], 60.0),
];

fn time(renderer: &mut Renderer, scene: &Scene) {
    let size = [2016, 2240];
    let both = renderer.context().device.create_texture(&wgpu::TextureDescriptor {
        label: Some("both eyes"),
        size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 2 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let fov = Fov { left: -0.9, right: 0.8, up: 0.85, down: -0.9 };
    println!(
        "both eyes at {size:?}, {}, multiview {}",
        renderer.context().describe(),
        renderer.multiview_available(renderer.settings().msaa)
    );
    for (name, p, to, _) in SHOTS {
        let head = look(p, to);
        let eye = |x: f64| Camera::placed(head.moved(head.rot * DVec3::X * x), fov, DepthRange::VR);
        let (mut gpu, mut cpu, mut seen) = (Vec::new(), Vec::new(), (0, 0));
        for k in 0..400 {
            let target = StereoTarget { color: &both, depth: None, extent: size };
            let st = renderer.render_stereo(scene, [eye(-0.032), eye(0.032)], &target);
            let _ = renderer.context().device.poll(wgpu::PollType::wait_indefinitely());
            if k >= 100 {
                gpu.extend(st.gpu_ms);
                cpu.push(st.cpu_record_ms);
                seen = (st.lights, st.lights_left_out);
            }
        }
        let mid = |v: &mut Vec<f64>, q: f64| {
            v.sort_by(f64::total_cmp);
            v.get(((v.len().max(1) - 1) as f64 * q) as usize).copied().unwrap_or(f64::NAN)
        };
        println!(
            "{name:<16} gpu {:.2} ms (p95 {:.2})  cpu {:.2} ms (p95 {:.2})  {} lamps, {} left out",
            mid(&mut gpu, 0.5),
            mid(&mut gpu, 0.95),
            mid(&mut cpu, 0.5),
            mid(&mut cpu, 0.95),
            seen.0,
            seen.1
        );
    }
}

fn main() {
    let out = std::path::PathBuf::from(std::env::args().nth(1).unwrap_or_else(|| ".".into()));
    let timing = out.as_os_str() == "time";
    let hardware = timing || std::env::args().any(|a| a == "gpu");
    let keys = TestKeys::new(3, 2);
    let s = Session {
        seed: 5,
        origin: Pos::ORIGIN,
        preset: Preset::Mercaz,
        line: LineId(Hash([7; 32])),
        rate: pe_seams::SimRate::DEFAULT,
        gravity: pe_world::GRAVITY,
        agree: b"pe-agree's settings".to_vec(),
        members: vec![(keys.key(0), perm::ADMIN | perm::EDIT), (keys.key(1), perm::EDIT)],
    };
    let began = Instant::now();
    let blobs = BlobStore::default();
    let world = m1_session(&s, blobs.clone()).expect("the city");
    eprintln!("the world: {} ms", began.elapsed().as_millis());
    let clock = MockClock { rate: pe_seams::SimRate::DEFAULT, start: HostTime(1_000_000_000) };
    let config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(clock));
    let began = Instant::now();
    let mut r = ReplicaImpl::new(PeWorld::new(world, DomainId(0)), config).expect("a replica");
    eprintln!("its replica: {} ms", began.elapsed().as_millis());
    r.advance(Frame(30), &mut Empty);
    let began = Instant::now();
    r.advance(Frame(90), &mut Empty);
    let step = began.elapsed().as_secs_f64() * 1e3 / 60.0;
    let began = Instant::now();
    let view = r.view();
    eprintln!("a step: {step:.2} ms; its view: {:.2} ms", began.elapsed().as_secs_f64() * 1e3);
    let mut scene = Scene::simulated(&view);
    scene.environment = pe_app::look::of(Preset::Mercaz).expect("its look").environment;
    eprintln!("{} drawn items, {} lights", scene.items.len(), scene.lights.len());
    let choice = if hardware { AdapterChoice::Any } else { AdapterChoice::SoftwareOnly };
    let ctx = GpuContext::headless(choice).expect("an adapter");
    eprintln!("adapter: {}", ctx.describe());
    let mut renderer = Renderer::new(ctx, RenderSettings::default());
    let meshes = MeshStore::default();
    meshes.follow(&blobs);
    renderer.set_mesh_source(Arc::new(meshes));
    if timing {
        time(&mut renderer, &scene);
        return;
    }
    let size = [1280, 800];
    for (name, p, to, fov) in SHOTS {
        let mut scene = scene.clone();
        if name == "aerial" {
            // As the VRChat version's own picture of it.
            scene.environment.fog_density = 0.0;
        }
        let lens = Fov::symmetric(fov.to_radians(), size[0] as f32 / size[1] as f32);
        let cam = Camera::placed(look(p, to), lens, DepthRange::DESKTOP);
        let img = renderer
            .capture(&scene, cam, size)
            .expect("capture")
            .wait(&renderer.context().device, Duration::from_secs(300))
            .expect("readback");
        let path = out.join(format!("pe-{name}.png"));
        std::fs::write(&path, img.encode_png()).expect("write");
        eprintln!("wrote {}", path.display());
    }
}
