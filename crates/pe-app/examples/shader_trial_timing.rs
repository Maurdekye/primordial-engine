//! What the trial of a player's shader does to the game's own pictures (render.md 6.3), on this machine's graphics card:
//! `cargo run --release -p pe-app --example shader_trial_timing -- <the game's program> [software] [stuck] [reset]`.
//! `PE_RENDER_BACKEND=dx12` has it draw as the window on Windows does; without it, as the headset does.
//!
//! It draws a headset's picture 90 times a second, offscreen, and meanwhile has the game's program try shaders on the same
//! card: a plain one, one that spends all a pixel may, and one that is a long text. With `stuck` also one without our limit
//! on its work, which keeps the card busy for some tenths of a second with a single small picture. For each it says how long
//! the pictures took from the start of their drawing until the card was done with them, beside those without a trial. One
//! that passes is then put on a thing in the picture, and it says how long the renderer takes to make its own pipelines, and
//! how long the pictures take meanwhile.
//!
//! Run it only when nothing else needs the card. `stuck` is calculated to stay far from the two seconds after which a driver
//! resets the card. `reset` is meant to go past them, to see whether the game's own card survives it: every other program that
//! draws on that machine may lose its picture too.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use glam::DQuat;
use pe_app::shader_trial::{Tried, try_apart};
use pe_render::camera::{Camera, DepthRange, Fov};
use pe_render::custom::{CustomShader, CustomSource};
use pe_render::gpu::{AdapterChoice, Card, GpuContext};
use pe_render::pose::WorldPose;
use pe_render::scene::{DEFAULT_APPEARANCE, DrawItem, RenderSettings, Renderer, Scene, StereoTarget};
use pe_render::wgpu;
use pe_seams::{Custom, Hash, Material, MemberKey, ObjectId, Offset, Pos, Shape};

const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8UnormSrgb;
const PERIOD: Duration = Duration::from_nanos(1_000_000_000 / 90);
/// How long the pictures without a trial are timed, before the first and after the last.
const ALONE: Duration = Duration::from_secs(5);

fn at(d: [f64; 3]) -> Pos {
    Pos::ORIGIN.checked_add(Offset(d)).expect("a few metres off the origin")
}

/// A floor, a wall and a hundred balls, as in pe-render's timings.
fn scene() -> Scene {
    let mut s = Scene::default();
    let mut add = |p: [f64; 3], shape, radius| {
        s.items.push(DrawItem {
            id: ObjectId::from_u128(s.items.len() as u128 + 1),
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
    s
}

/// A shader whose colour is this, after `more` in its `surface`.
fn shader(more: &str, color: &str) -> CustomShader {
    let text = format!(
        "fn surface(p: Pixel) -> Surface {{\n    var s = surface_default(p);\n{more}    s.color = vec3<f32>({color});\n    \
         return s;\n}}\n"
    );
    let f = pe_shader::finish(&text).unwrap_or_else(|e| panic!("{e}"));
    CustomShader { text: f.text, words: f.words, images: vec![], light: f.light, moves: f.moves }
}

/// `stuck` and `reset`: with those, which would take a software adapter hours.
fn shaders(stuck: bool, reset: bool) -> Vec<(&'static str, CustomShader)> {
    let long: String = (0..800)
        .map(|k| format!("    x = sin(x * {}.5 + p.uv.y) + f32({k}u ^ u32(x * 100.0)) * 0.001;\n", k % 97))
        .collect();
    let forever = "    var x = p.uv.x;\n    loop { x = sin(x + 1.0); if x > 2.0 { break; } }\n";
    // The renderer's budget isn't in a text of our own making, so this one can be as slow as a driver's fault.
    let endless = |turns: u32| {
        let mut s = shader(forever, "x");
        let calls = s.text.matches("fn u_surface(").count();
        assert_eq!(calls, 1, "the name the renderer calls, once");
        s.text = s.text.replacen("fn u_surface(", "fn u_first(", 1);
        s.text += &format!(
            "\nfn u_surface(p: u_Pixel) -> u_Surface {{\n    var s = u_first(p);\n    var x = s.color.x;\n    \
             for (var k = 0u; k < {turns}u; k += 1u) {{ x = sin(x + 1.0); }}\n    s.color.y += x * 0.001;\n    \
             return s;\n}}\n"
        );
        s
    };
    let mut all = vec![
        ("a plain one", shader("", "p.uv, 0.0")),
        ("all a pixel may spend", shader(forever, "x")),
        ("a text of 800 lines", shader(&format!("    var x = p.uv.x;\n{long}"), "x")),
    ];
    if stuck {
        all.push(("too slow, without a budget", endless(10_000_000)));
    }
    if reset {
        all.push(("one that resets the card", endless(4_000_000_000)));
    }
    all
}

/// The shader that is on a thing in the picture, by its number, and why the renderer gave one up.
#[derive(Default)]
struct Shown {
    shader: Mutex<Option<(Hash, Arc<CustomShader>)>>,
    failed: Mutex<Option<String>>,
}

impl CustomSource for Shown {
    fn shader(&self, id: &Hash, _: Option<MemberKey>) -> Option<Arc<CustomShader>> {
        self.shader.lock().expect("no panic").as_ref().filter(|(i, _)| i == id).map(|(_, s)| s.clone())
    }

    fn failed(&self, _: &Hash, why: &str) {
        *self.failed.lock().expect("no panic") = Some(why.into());
    }
}

/// A picture's time, ms: from the start of its drawing until the card was done with it.
struct Pictures {
    r: Renderer,
    color: wgpu::Texture,
    extent: [u32; 2],
    scene: Scene,
    next: Instant,
    shown: Arc<Shown>,
}

impl Pictures {
    fn new(choice: AdapterChoice, extent: [u32; 2]) -> Pictures {
        let mut r = Renderer::new(GpuContext::headless(choice).expect("an adapter"), RenderSettings::default());
        // None is turned off for being slow here.
        r.set_picture_period(f32::MAX / 2.0);
        let shown = Arc::new(Shown::default());
        r.set_custom_source(shown.clone());
        let color = r.context().device.create_texture(&wgpu::TextureDescriptor {
            label: Some("picture"),
            size: wgpu::Extent3d { width: extent[0], height: extent[1], depth_or_array_layers: 2 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        Pictures { r, color, extent, scene: scene(), next: Instant::now(), shown }
    }

    fn one(&mut self) -> f64 {
        if let Some(wait) = self.next.checked_duration_since(Instant::now()) {
            std::thread::sleep(wait);
        }
        let from = Instant::now();
        self.next = from + PERIOD;
        let fov = Fov { left: -0.9, right: 0.8, up: 0.85, down: -0.9 };
        let eyes = [-0.032, 0.032].map(|x| {
            let pose = WorldPose { pos: at([x, 1.6, 1.0]), rot: DQuat::from_rotation_x(-0.15) };
            Camera::placed(pose, fov, DepthRange::VR)
        });
        let target = StereoTarget { color: &self.color, depth: None, extent: self.extent };
        self.r.render_stereo(&self.scene, eyes, &target);
        assert!(self.r.context().finish(Duration::from_secs(20)), "the card hangs");
        if let Some(why) = self.r.context().lost() {
            println!(
                "THE GAME'S OWN CARD WAS LOST after {:.0} ms in that picture: {why}",
                from.elapsed().as_secs_f64() * 1e3
            );
            std::process::exit(1);
        }
        from.elapsed().as_secs_f64() * 1e3
    }

    fn during(&mut self, mut goes_on: impl FnMut() -> bool) -> Vec<f64> {
        let mut took = Vec::new();
        while goes_on() {
            took.push(self.one());
        }
        took
    }

    fn alone(&mut self) -> Vec<f64> {
        let until = Instant::now() + ALONE;
        self.during(|| Instant::now() < until)
    }

    /// The pictures while the renderer makes the pipelines of `shader`, the `k`-th, which a small plate has.
    fn making(&mut self, k: u8, shader: CustomShader) -> Vec<f64> {
        let id = Hash([k; 32]);
        let custom =
            Custom { shader: id, words: vec![0; shader.words as usize].into(), images: [].into(), has_values: true };
        *self.shown.shader.lock().expect("no panic") = Some((id, Arc::new(shader)));
        self.scene.items.push(DrawItem {
            id: ObjectId::from_u128(1 << 64),
            pose: WorldPose { pos: at([0.0, 1.6, -2.0]), rot: DQuat::IDENTITY },
            scale: [1.0; 3],
            shape: Shape::Flat { half_extents: [0.2, 0.2] },
            appearance: DEFAULT_APPEARANCE,
            material: Some(Arc::new(Material { custom: Some(custom), ..Material::PLAIN })),
            radius: 0.3,
            outline: None,
            ghost: None,
            shadows: true,
        });
        // The first one asks for it.
        let mut took = vec![self.one()];
        while !self.r.at_rest() {
            took.push(self.one());
        }
        self.scene.items.pop();
        took
    }
}

fn say(what: &str, mut took: Vec<f64>) {
    took.sort_by(f64::total_cmp);
    let at = |q: f64| took.get(((took.len().max(1) - 1) as f64 * q).round() as usize).copied().unwrap_or(f64::NAN);
    let over = |ms: f64| took.iter().filter(|t| **t > ms).count();
    println!(
        "{what:<28} {:>5} pictures: middle {:>6.2} ms, 99 in 100 {:>6.2}, longest {:>7.2}; over 11 ms {:>4}, over 22 ms {:>4}",
        took.len(),
        at(0.5),
        at(0.99),
        at(1.0),
        over(PERIOD.as_secs_f64() * 1e3),
        over(PERIOD.as_secs_f64() * 2e3),
    );
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let game = PathBuf::from(args.first().expect("the game's program, such as target/release/pe-app"));
    assert!(game.is_file(), "there is no {}", game.display());
    let has = |word: &str| args.iter().any(|a| a == word);
    let software = has("software");
    let (choice, extent) =
        if software { (AdapterChoice::SoftwareOnly, [128, 144]) } else { (AdapterChoice::Any, [2016, 2240]) };
    let mut p = Pictures::new(choice, extent);
    let card = Card::of(&p.r.context().adapter.get_info());
    println!("{} ({card})", p.r.context().describe());
    while !p.r.at_rest() || p.one() > 1e3 {
        p.one();
    }
    say("no trial", p.alone());
    for (k, (name, shader)) in shaders(!software && has("stuck"), !software && has("reset")).into_iter().enumerate() {
        let (tell, told) = mpsc::channel();
        let game = game.clone();
        let own = shader.clone();
        let from = Instant::now();
        let trial = std::thread::spawn(move || {
            let tried = try_apart(Path::new(&game), card, &shader, &[], &|| false);
            let _ = tell.send(());
            tried
        });
        let took = p.during(|| told.try_recv() == Err(mpsc::TryRecvError::Empty));
        let tried = trial.join().expect("the trial's thread");
        say(name, took);
        println!("    after {:.1} s: {tried:?}", from.elapsed().as_secs_f64());
        if matches!(tried, Tried::Fine(_)) {
            let from = Instant::now();
            let took = p.making(k as u8 + 1, own);
            let failed = p.shown.failed.lock().expect("no panic").take();
            say("  its own pipelines", took);
            println!(
                "    made in {:.1} s{}",
                from.elapsed().as_secs_f64(),
                failed.map_or(String::new(), |w| format!(": {w}"))
            );
        }
    }
    say("no trial, afterwards", p.alone());
}
