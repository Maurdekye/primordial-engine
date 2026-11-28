//! Draw the home's starter set (pe-world `preset::home::starter`), with the pool table at (0, 0, -4), with the engine's
//! own renderer, on the software adapter, from a few cameras, and write each frame read back to a PNG: the readback
//! for the pool table's review (never a screen capture). `cargo run -p pe-app --release --example pool_png -- <out dir>`.
//!
//! The world is the home with two members, stepped a second on pe-replica so the view is what a session draws.

use std::sync::Arc;
use std::time::Duration;

use pe_render::camera::{Camera, DepthRange, Fov};
use pe_render::gpu::{AdapterChoice, GpuContext};
use pe_render::pose::WorldPose;
use pe_render::scene::{RenderSettings, Renderer, Scene};
use pe_replica::mock::MockClock;
use pe_replica::{PeWorld, ReplicaConfig, ReplicaImpl};
use pe_seams::test_util::TestKeys;
use pe_seams::{DomainId, EntrySource, FinalCut, Frame, Hash, HostTime, LineId, Offset, Pos, Replica, SignedEntry};
use pe_world::preset::{Preset, Session, m1_session_with};
use pe_world::{BlobStore, perm};

struct Empty;

impl EntrySource for Empty {
    fn final_cut(&self) -> Option<&FinalCut> {
        None
    }
    fn entries_at(&self, _frame: Frame) -> Option<&[SignedEntry]> {
        Some(&[])
    }
    fn kept_from(&self) -> Frame {
        Frame(0)
    }
    fn keep_final_from(&mut self, _cv: Frame, _floor: Frame) {}
    fn take_changed_from(&mut self) -> Option<Frame> {
        None
    }
}

fn at(d: [f64; 3]) -> Pos {
    Pos::ORIGIN.checked_add(Offset(d)).expect("in range")
}

/// A yaw about +y then a pitch down about the turned x axis (drawing only, so the standard library's trig).
fn look(p: [f64; 3], yaw: f64, pitch: f64) -> WorldPose {
    let (sy, cy) = (yaw / 2.0).sin_cos();
    let (sp, cp) = (-pitch / 2.0).sin_cos();
    let rot = pe_render::pose::quat([(cy * sp) as f32, (sy * cp) as f32, (-sy * sp) as f32, (cy * cp) as f32]);
    WorldPose { pos: at(p), rot }
}

fn main() {
    let out = std::path::PathBuf::from(std::env::args().nth(1).unwrap_or_else(|| ".".into()));
    let keys = TestKeys::new(3, 2);
    let s = Session {
        seed: 5,
        origin: Pos::ORIGIN,
        preset: Preset::Home,
        line: LineId(Hash([7; 32])),
        rate: pe_seams::SimRate::DEFAULT,
        gravity: pe_world::GRAVITY,
        agree: b"pe-agree's settings".to_vec(),
        members: vec![(keys.key(0), perm::ADMIN | perm::EDIT), (keys.key(1), perm::EDIT)],
    };
    let starter = pe_world::preset::home::starter();
    let world = m1_session_with(&s, BlobStore::default(), Some(&starter)).expect("the home");
    let clock = MockClock { rate: pe_seams::SimRate::DEFAULT, start: HostTime(1_000_000_000) };
    let config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(clock));
    let mut r = ReplicaImpl::new(PeWorld::new(world, DomainId(0)), config).expect("a replica");
    r.advance(Frame(60), &mut Empty);
    let view = r.view();
    let scene = Scene::simulated(&view);
    eprintln!("{} drawn items, {} lights", scene.items.len(), scene.lights.len());
    let ctx = GpuContext::headless(AdapterChoice::SoftwareOnly).expect("software adapter");
    eprintln!("adapter: {}", ctx.describe());
    let mut renderer = Renderer::new(ctx, RenderSettings::default());
    // (name, camera position, yaw about +y, pitch down), radians; a yaw of 0 looks along -z. The table is at (0, 0, -4).
    let shots: [(&str, [f64; 3], f64, f64); 4] = [
        ("home", [0.0, 3.0, 3.0], 0.0, 0.35),
        ("table-top", [0.0, 3.6, -4.0], 0.0, std::f64::consts::FRAC_PI_2),
        ("table-side", [0.0, 1.6, -1.6], 0.0, 0.45),
        ("rack", [0.9, 1.3, -4.0], std::f64::consts::FRAC_PI_2, 0.5),
    ];
    let size = [1280, 720];
    for (name, p, yaw, pitch) in shots {
        let cam = Camera::placed(look(p, yaw, pitch), Fov::symmetric(1.1, 16.0 / 9.0), DepthRange::DESKTOP);
        let img = renderer
            .capture(&scene, cam, size)
            .expect("capture")
            .wait(&renderer.context().device, Duration::from_secs(120))
            .expect("readback");
        let path = out.join(format!("pool-{name}.png"));
        std::fs::write(&path, img.encode_png()).expect("write");
        eprintln!("wrote {}", path.display());
    }
}
