//! What a picture of a resting world costs by its number of objects, kept on the card and listed anew each time
//! (render.md 6, "The kept world"): `cargo run --release -p pe-render --example kept_timing -- [software] [most]`.
//!
//! It draws offscreen on the best hardware adapter, so run it only when nothing else needs the GPU; `software` draws on
//! the software adapter instead, where only the processor's times and the counts mean anything. `most`: the most
//! objects.
//!
//! The objects have five meshes. "In view" strews them over the ground, one for each 10 m2, and looks over them from
//! above their edge; "elsewhere" puts all but 100 of them 20 km away; "one hall" stacks them, all boxes, in towers
//! over a square of 40 m, with the player at its edge. The head moves and turns a little in every picture.
//!
//! "Far" is as the game draws them, with simpler models and stand-ins for far cells, once those are made; "kept" draws
//! each in full, and "listed" writes each anew too.
//!
//! `-- moving` instead: some of 4,000 things in view move in every picture, scattered over the records.

use glam::DQuat;
use pe_render::camera::{Camera, DepthRange, Fov};
use pe_render::gpu::{AdapterChoice, GpuContext};
use pe_render::kept::KeptObject;
use pe_render::pose::WorldPose;
use pe_render::scene::{DEFAULT_APPEARANCE, DrawItem, EyeView, RenderSettings, Renderer, Scene};
use pe_render::wgpu;
use pe_seams::{ObjectId, Offset, Pos, Shape};

const SIZE: [u32; 2] = [1920, 1080];
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8UnormSrgb;

fn at(d: [f64; 3]) -> Pos {
    Pos::ORIGIN.checked_add(Offset(d)).unwrap()
}

#[derive(Clone, Copy, PartialEq)]
enum Lie {
    Elsewhere,
    InView,
    Hall,
}

/// The `i`th thing of a world that lies like this.
fn thing(i: usize, lie: Lie) -> KeptObject {
    // Strewn by the golden angle round the origin.
    let (a, d) = (i as f64 * 2.399_963, (i as f64 * 10.0 / std::f64::consts::PI).sqrt());
    let shape = match i % 5 {
        0 if lie != Lie::Hall => Shape::Sphere { radius: 0.3 },
        1 | 2 => Shape::Box { half_extents: [0.3, 0.4, 0.2] },
        _ if lie == Lie::Hall => Shape::Box { half_extents: [0.3, 0.4, 0.2] },
        k => Shape::Capsule { radius: 0.2, half_height: 0.2 * (k - 2) as f32 },
    };
    let id = ObjectId::from_u128((i as u128 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15_f39c_c060_5ced_c835));
    let away = if lie == Lie::Elsewhere && i >= 100 { 20_000.0 } else { 0.0 };
    let place = match lie {
        // 40 by 40 towers, a metre apart.
        Lie::Hall => [(i % 40) as f64 - 19.5, 0.4 + (i / 1_600) as f64 * 0.8, (i / 40 % 40) as f64 - 40.0],
        _ => [a.cos() * d, 0.4, a.sin() * d + away],
    };
    let turn = if lie == Lie::Hall { 0.0 } else { a };
    let pose = WorldPose { pos: at(place), rot: DQuat::from_rotation_y(turn) };
    let item = DrawItem {
        id,
        pose,
        scale: [1.0; 3],
        shape,
        appearance: DEFAULT_APPEARANCE,
        material: None,
        radius: 0.7,
        outline: None,
        ghost: None,
        shadows: true,
    };
    KeptObject { item: Some(item), ..Default::default() }
}

fn quantile(v: &mut [f64], q: f64) -> f64 {
    v.sort_by(f64::total_cmp);
    v.get(((v.len().max(1) - 1) as f64 * q).round() as usize).copied().unwrap_or(f64::NAN)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let software = args.iter().any(|a| a == "software");
    let most = args.iter().find_map(|a| a.parse().ok()).unwrap_or(100_000);
    let choice = if software { AdapterChoice::SoftwareOnly } else { AdapterChoice::Any };
    let ctx = GpuContext::headless(choice).expect("an adapter");
    println!("{}", ctx.describe());
    let size = if software { [320, 180] } else { SIZE };
    let color = ctx.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("kept timing"),
        size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let color = color.create_view(&Default::default());
    let mut r = Renderer::new(ctx, RenderSettings::default());
    let (frames, warm) = if software { (12, 4) } else { (400, 100) };
    if args.iter().any(|a| a == "moving") {
        return moving(&mut r, &color, size, frames);
    }
    println!("ms, median / 95th percentile");
    for lie in [Lie::Elsewhere, Lie::InView, Lie::Hall] {
        for n in [100, 1_000, 4_000, 20_000, 100_000, 1_000_000].into_iter().filter(|n| *n <= most) {
            let objects: Vec<KeptObject> = (0..n).map(|i| thing(i, lie)).collect();
            for mode in ["far", "kept", "listed"] {
                r.set_simplify(mode == "far");
                let mut s = Scene::default();
                if mode != "listed" {
                    s.kept = objects.iter().map(|o| (o.item.as_ref().unwrap().id, o.clone().into())).collect();
                } else {
                    s.items = objects.iter().filter_map(|o| o.item.clone()).collect();
                }
                let edge = (n as f64 * 10.0 / std::f64::consts::PI).sqrt();
                let (mut cpu, mut listing, mut gpu, mut last) = (Vec::new(), Vec::new(), Vec::new(), None);
                let (start, mut ready, mut k) = (std::time::Instant::now(), 0.0, 0);
                while k < frames {
                    let f = k as f64;
                    let rot = DQuat::from_rotation_y((f * 0.05).sin() * 0.05) * DQuat::from_rotation_x(-0.15);
                    let from = match lie {
                        Lie::Elsewhere => [0.0, 1.7, 8.0],
                        Lie::InView => [0.0, 6.0, edge],
                        Lie::Hall => [0.0, 1.7, 3.0],
                    };
                    let pos = at([from[0] + (f * 0.03).sin() * 0.1, from[1], from[2]]);
                    let aspect = size[0] as f32 / size[1] as f32;
                    let camera =
                        Camera::placed(WorldPose { pos, rot }, Fov::symmetric(1.2, aspect), DepthRange::DESKTOP);
                    let st = r.render_views(&s, &[EyeView { camera, color: &color, format: FORMAT, size }]);
                    let _ = r.context().device.poll(wgpu::PollType::wait_indefinitely());
                    // The same picture again until the stand-ins are made, 2 minutes at most.
                    if k == warm && ready == 0.0 {
                        if !r.at_rest() && start.elapsed().as_secs() < 120 {
                            continue;
                        }
                        ready = start.elapsed().as_secs_f64();
                    }
                    k += 1;
                    if k > warm {
                        cpu.push(st.cpu_record_ms);
                        listing.push(st.prepare_ms);
                        gpu.extend(st.gpu_ms);
                    }
                    last = Some(st);
                }
                let st = last.expect("frames were drawn");
                println!(
                    "{:<9} {n:>7} {mode:<6}  processor {:>7.3} / {:>7.3}, of it listing {:>7.3}  card {:>7.3} / {:>7.3}  {:>6} drawn, {:>4} draws, \
                     {:>4} regions, {:>4} stand-ins, {:>9} triangles, ready after {ready:.1} s",
                    match lie {
                        Lie::Elsewhere => "elsewhere",
                        Lie::InView => "in view",
                        Lie::Hall => "one hall",
                    },
                    quantile(&mut cpu, 0.5),
                    quantile(&mut cpu, 0.95),
                    quantile(&mut listing, 0.5),
                    quantile(&mut gpu, 0.5),
                    quantile(&mut gpu, 0.95),
                    st.instances,
                    st.draws,
                    st.regions,
                    st.stand_ins,
                    st.kept_triangles,
                );
            }
        }
    }
}

/// What a picture costs in which some of 4,000 things move, none beside another in the records.
fn moving(r: &mut Renderer, color: &wgpu::TextureView, size: [u32; 2], frames: usize) {
    println!("4,000 things in view, some move in every picture; ms, median / 95th percentile / longest");
    let mut objects: Vec<KeptObject> = (0..4_000).map(|i| thing(i, Lie::InView)).collect();
    objects.sort_by_key(|o| o.item.as_ref().map(|it| it.id));
    let kept = objects.iter().map(|o| (o.item.as_ref().unwrap().id, o.clone().into())).collect();
    let mut s = Scene { kept, ..Default::default() };
    let rot = DQuat::from_rotation_x(-0.15);
    let aspect = size[0] as f32 / size[1] as f32;
    let camera =
        Camera::placed(WorldPose { pos: at([0.0, 6.0, 113.0]), rot }, Fov::symmetric(1.2, aspect), DepthRange::DESKTOP);
    for some in [0, 5, 10, 30, 100, 500, 2_000] {
        let (mut cpu, mut listing, mut submit) = (Vec::new(), Vec::new(), Vec::new());
        for k in 0..frames {
            for o in objects.iter_mut().step_by(4_000 / some.max(1)).take(some) {
                let it = o.item.as_mut().expect("a thing");
                it.pose.rot *= DQuat::from_rotation_y(0.01);
                s.kept.insert(it.id, o.clone().into());
            }
            let st = r.render_views(&s, &[EyeView { camera, color, format: FORMAT, size }]);
            let _ = r.context().device.poll(wgpu::PollType::wait_indefinitely());
            if k >= frames / 4 {
                assert_eq!(st.kept_written as usize, some);
                cpu.push(st.cpu_record_ms);
                listing.push(st.prepare_ms);
                submit.push(st.submit_ms);
            }
        }
        let show = |v: &mut Vec<f64>| {
            format!("{:>7.3} / {:>7.3} / {:>7.3}", quantile(v, 0.5), quantile(v, 0.95), quantile(v, 1.0))
        };
        println!(
            "{some:>5} move  processor {}  of it listing {}  handing over {}",
            show(&mut cpu),
            show(&mut listing),
            show(&mut submit)
        );
    }
}
