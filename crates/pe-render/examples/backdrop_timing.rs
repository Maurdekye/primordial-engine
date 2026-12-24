//! What the blurred world behind the menu costs (render.md 8.2), for both eyes at headset size:
//! `cargo run --release -p pe-render --example backdrop_timing -- [software]`.
//!
//! It draws offscreen on the best hardware adapter, so run it only when nothing else needs the GPU; `software` draws a
//! few small frames instead, to check that it works. Each round times every case once, so a card that speeds up or
//! slows down meanwhile does so for all of them.

use std::sync::Arc;

use glam::DQuat;
use pe_render::camera::{Camera, DepthRange, Fov};
use pe_render::gpu::{AdapterChoice, GpuContext};
use pe_render::pose::WorldPose;
use pe_render::scene::{
    DEFAULT_APPEARANCE, DrawItem, Overlay, OverlayImage, RenderSettings, Renderer, Scene, StereoTarget,
};
use pe_render::wgpu;
use pe_seams::{ObjectId, Offset, Pos, Shape};

fn at(d: [f64; 3]) -> Pos {
    Pos::ORIGIN.checked_add(Offset(d)).unwrap()
}

/// A floor and a wall that fill the view, and a hundred balls. `pages`: the menu's two, with their blur.
fn scene(pages: Option<f32>) -> Scene {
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
    let image = Arc::new(OverlayImage { width: 867, height: 900, rgba: vec![0; 867 * 900 * 4] });
    for x in pages.map(|_| [-0.548, 0.548]).into_iter().flatten() {
        s.overlays.push(Overlay {
            image: image.clone(),
            pose: WorldPose { pos: at([x, 1.4, 0.1]), rot: DQuat::from_rotation_y(-x) },
            size: [0.578, 0.6],
            radius: Some(0.856),
            blur: pages.unwrap_or(0.0),
        });
    }
    s
}

fn quantile(v: &mut [f64], q: f64) -> f64 {
    v.sort_by(f64::total_cmp);
    v.get(((v.len().max(1) - 1) as f64 * q).round() as usize).copied().unwrap_or(f64::NAN)
}

fn main() {
    let software = std::env::args().any(|a| a == "software");
    let (choice, rounds, frames, eyes_px) = if software {
        (AdapterChoice::SoftwareOnly, 1, 8, vec![[256, 256]])
    } else {
        (AdapterChoice::Any, 6, 200, vec![[2016, 2240], [2688, 2880]])
    };
    let mut r = Renderer::new(GpuContext::headless(choice).expect("an adapter"), RenderSettings::default());
    let msaa = r.settings().msaa;
    println!("{}, multiview {}, {msaa} samples", r.context().describe(), r.multiview_available(msaa));
    let fov = Fov { left: -0.9, right: 0.8, up: 0.85, down: -0.9 };
    let head = |x: f64| {
        let pose = WorldPose { pos: at([x, 1.6, 1.0]), rot: DQuat::from_rotation_x(-0.15) };
        Camera::placed(pose, fov, DepthRange::VR)
    };
    let eyes = [head(-0.032), head(0.032)];
    let cases = [
        ("menu closed", scene(None)),
        ("two pages, no blur", scene(Some(0.0))),
        ("two pages, blurred", scene(Some(0.75))),
    ];
    for size in eyes_px {
        let color = r.context().device.create_texture(&wgpu::TextureDescriptor {
            label: Some("eyes"),
            size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 2 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let mut gpu = [const { Vec::new() }; 3];
        for _ in 0..rounds {
            for (k, (_, s)) in cases.iter().enumerate() {
                for f in 0..frames {
                    let st = r.render_stereo(s, eyes, &StereoTarget { color: &color, depth: None, extent: size });
                    let _ = r.context().device.poll(wgpu::PollType::wait_indefinitely());
                    // The first frames' times are the last case's.
                    if f >= frames / 4 {
                        gpu[k].extend(st.gpu_ms);
                    }
                }
            }
        }
        for ((name, _), ms) in cases.iter().zip(&mut gpu) {
            println!(
                "{} x {} an eye, {name:<20} gpu {:>7.3} ms, p95 {:>7.3}  ({} timed)",
                size[0],
                size[1],
                quantile(ms, 0.5),
                quantile(ms, 0.95),
                ms.len()
            );
        }
    }
}
