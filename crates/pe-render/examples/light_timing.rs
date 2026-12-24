//! How long the GPU takes to draw a scene by its number of lights (render.md 6), on the desktop and for a headset:
//! `cargo run --release -p pe-render --example light_timing -- [software] [part of a case's name]`.
//!
//! It draws offscreen on the best hardware adapter, so run it only when nothing else needs the GPU; `software` draws a
//! few small frames on the software adapter instead, to check that it works. It uses only what the renderer had before
//! the light grid, so the same file times an older tree for comparison.
//!
//! With part of a name (`headset`, `headset, 8 lamps`) only the cases that have it are drawn.
//!
//! Each case prints the median and the 95th percentile of the frames' GPU times, and the median of the CPU time spent
//! on a frame, its submit included (picking the lights, building the grid and uploading it are in it).

use glam::DQuat;
use pe_render::camera::{Camera, DepthRange, Fov};
use pe_render::gpu::{AdapterChoice, GpuContext};
use pe_render::pose::WorldPose;
use pe_render::scene::{
    DEFAULT_APPEARANCE, DrawItem, EyeView, FrameStats, LightItem, RenderSettings, Renderer, Scene, StereoTarget,
};
use pe_render::wgpu;
use pe_seams::{Light, LightKind, ObjectId, Offset, Pos, Shape};

const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8UnormSrgb;

fn at(d: [f64; 3]) -> Pos {
    Pos::ORIGIN.checked_add(Offset(d)).unwrap()
}

/// A lamp: where it stands, and its range (0: it has no end).
type Lamp = ([f64; 3], f32);

/// `n` lamps in rows over the floor in view, each lighting its own few metres.
fn spread(n: usize) -> Vec<Lamp> {
    let side = (n as f64).sqrt().ceil();
    (0..n)
        .map(|i| {
            let (x, z) = ((i as f64 % side + 0.5) / side, ((i as f64 / side).floor() + 0.5) / side);
            ([(x - 0.5) * 14.0, 1.2, -1.0 - z * 14.0], 2.5)
        })
        .collect()
}

fn cases() -> Vec<(&'static str, Vec<Lamp>)> {
    let together =
        |n: usize, range: f32| (0..n).map(move |i| ([(i % 8) as f64 * 0.1, 1.5, -4.0 - (i / 8) as f64 * 0.1], range));
    // A ring of them round the camera, 1 m from it.
    let round = |n: usize| {
        (0..n).map(move |i| {
            let a = i as f64 * 2.4;
            ([a.sin(), 1.6 + ((i % 7) as f64 - 3.0) * 0.2, 1.0 + a.cos()], 4.0)
        })
    };
    vec![
        ("no lamp", spread(0)),
        ("1 lamp", spread(1)),
        ("4 lamps", spread(4)),
        ("8 lamps", spread(8)),
        ("12 lamps", spread(12)),
        ("16 lamps", spread(16)),
        ("17 lamps", spread(17)),
        ("64 lamps", spread(64)),
        ("256 lamps", spread(256)),
        ("4 overlapping", together(4, 12.0).collect()),
        ("8 overlapping", together(8, 12.0).collect()),
        ("16 overlapping", together(16, 12.0).collect()),
        ("64 overlapping", together(64, 12.0).collect()),
        ("256 overlapping", together(256, 12.0).collect()),
        ("64 round you", round(64).collect()),
        ("256 round you", round(256).collect()),
        ("64 without end", together(64, 0.0).collect()),
    ]
}

/// A floor and a wall that fill the view, and a hundred balls.
fn scene(lamps: &[Lamp]) -> Scene {
    let mut s = Scene::default();
    let mut add = |p: [f64; 3], shape, radius| {
        s.items.push(DrawItem {
            id: ObjectId::NONE,
            pose: WorldPose { pos: at(p), rot: DQuat::IDENTITY },
            scale: [1.0; 3],
            shape,
            appearance: DEFAULT_APPEARANCE,
            material: None,
            radius,
            outline: None,
            ghost: None,
            shadows: true,
        })
    };
    add([0.0, -0.05, -8.0], Shape::Box { half_extents: [20.0, 0.05, 20.0] }, 28.3);
    add([0.0, 6.0, -16.0], Shape::Box { half_extents: [20.0, 6.0, 0.1] }, 20.9);
    for i in 0..100 {
        add([(i % 10) as f64 * 1.4 - 6.3, 0.3, -2.0 - (i / 10) as f64 * 1.3], Shape::Sphere { radius: 0.3 }, 0.3);
    }
    for (i, (p, range)) in lamps.iter().enumerate() {
        let color = [1.0, 0.5 + (i % 3) as f32 * 0.25, 0.4 + (i % 4) as f32 * 0.2];
        s.lights.push(LightItem {
            id: ObjectId::NONE,
            pose: WorldPose { pos: at(*p), rot: DQuat::IDENTITY },
            light: Light { kind: LightKind::Point, color, intensity: 2.0, range: *range },
        });
    }
    s
}

fn texture(r: &Renderer, size: [u32; 2], layers: u32) -> wgpu::Texture {
    r.context().device.create_texture(&wgpu::TextureDescriptor {
        label: Some("light timing"),
        size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: layers },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    })
}

fn quantile(v: &mut [f64], q: f64) -> f64 {
    v.sort_by(f64::total_cmp);
    v.get(((v.len().max(1) - 1) as f64 * q).round() as usize).copied().unwrap_or(f64::NAN)
}

/// Draw `frames` frames, waiting for each before the next, and report the later three quarters of them.
fn time(r: &mut Renderer, name: &str, frames: usize, mut draw: impl FnMut(&mut Renderer) -> FrameStats) {
    let (mut gpu, mut cpu, mut lights) = (Vec::new(), Vec::new(), 0);
    for k in 0..frames {
        let st = draw(r);
        let _ = r.context().device.poll(wgpu::PollType::wait_indefinitely());
        if k >= frames / 4 {
            gpu.extend(st.gpu_ms);
            cpu.push(st.cpu_record_ms);
            lights = st.lights;
        }
    }
    println!(
        "{name:<26} {lights:>4} lights  gpu {:>7.3} ms, p95 {:>7.3}  cpu {:>6.3} ms  ({} timed)",
        quantile(&mut gpu, 0.5),
        quantile(&mut gpu, 0.95),
        quantile(&mut cpu, 0.5),
        gpu.len(),
    );
}

fn main() {
    let software = std::env::args().any(|a| a == "software");
    let (choice, frames, desktop, eye) = if software {
        (AdapterChoice::SoftwareOnly, 8, [320, 180], [256, 256])
    } else {
        (AdapterChoice::Any, 400, [2560, 1440], [2016, 2240])
    };
    let mut r = Renderer::new(GpuContext::headless(choice).expect("an adapter"), RenderSettings::default());
    println!("{}, multiview {}", r.context().describe(), r.multiview_available(r.settings().msaa));

    let head = |x: f64, fov, depth| {
        let pose = WorldPose { pos: at([x, 1.6, 1.0]), rot: DQuat::from_rotation_x(-0.25) };
        Camera::placed(pose, fov, depth)
    };
    let flat = texture(&r, desktop, 1);
    let view = flat.create_view(&Default::default());
    let window = head(0.0, Fov::symmetric(1.2, desktop[0] as f32 / desktop[1] as f32), DepthRange::DESKTOP);
    let both = texture(&r, eye, 2);
    let wide = Fov { left: -0.9, right: 0.8, up: 0.85, down: -0.9 };
    let eyes = [head(-0.032, wide, DepthRange::VR), head(0.032, wide, DepthRange::VR)];
    let part = std::env::args().skip(1).find(|a| a != "software").unwrap_or_default();
    for (name, lamps) in cases() {
        // A view fades its lights over from the last case's: a frame with none makes it start afresh.
        let none = scene(&[]);
        r.render_views(&none, &[EyeView { camera: window, color: &view, format: FORMAT, size: desktop }]);
        r.render_stereo(&none, eyes, &StereoTarget { color: &both, depth: None, extent: eye });
        let s = scene(&lamps);
        let (on_desktop, in_headset) = (format!("desktop, {name}"), format!("headset, {name}"));
        if on_desktop.contains(&part) {
            time(&mut r, &on_desktop, frames, |r| {
                r.render_views(&s, &[EyeView { camera: window, color: &view, format: FORMAT, size: desktop }])
            });
        }
        if in_headset.contains(&part) {
            time(&mut r, &in_headset, frames, |r| {
                r.render_stereo(&s, eyes, &StereoTarget { color: &both, depth: None, extent: eye })
            });
        }
    }
}
