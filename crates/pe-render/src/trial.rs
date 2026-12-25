//! A player's shader tried on this machine's graphics card before the game draws with it (render.md 6.3).
//!
//! It runs in a program of its own, the game started once more with a flag (pe-app's `shader_trial.rs`): a driver whose
//! compiler takes minutes over a text, or fails on it, and a card that gives up on a picture end that program and not the
//! game.
//!
//! - **What is drawn:** a plate over the whole picture, with the shader's own defaults, in the key light and that of four
//!   lamps, once for each way a material can be drawn: solid, with holes, see-through. Those are different pipelines.
//! - **In steps,** 16, 64 and 256 pixels wide. When the next would take longer than [`Limits::step`], it isn't drawn: a
//!   card works on one thing at a time, so while it is at a picture of the trial's, the game's waits. After each it pauses
//!   for [`PAUSE`], and the game gets its turn. Nothing says beforehand how long the smallest takes: when it is over
//!   [`Limits::wait`] twice in a row, that is all.
//! - **It has seen one case.** A shader can be fast with its defaults and slow later, on fifty layers or in a hundred
//!   lamps' light. That is what the budget of a pixel and `watch.rs` are for. What the trial rules out is a single picture
//!   that takes so long that neither has a chance.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use glam::DQuat;
use pe_seams::{Blend, BlobRef, Custom, Hash, Light, LightKind, Material, MemberKey, ObjectId, Offset, Pos, Shape};

use crate::camera::{Camera, DepthRange, Fov};
use crate::capture::CAPTURE_FORMAT;
use crate::custom::{CustomShader, CustomSource};
use crate::faces::{FaceImage, Read};
use crate::gpu::GpuContext;
use crate::pose::WorldPose;
use crate::scene::{DEFAULT_APPEARANCE, DrawItem, EyeView, LightItem, RenderSettings, Renderer, Scene, StereoTarget};
use crate::testing::OneImage;

/// The widths of the steps, pixels.
const STEPS: [u32; 3] = [16, 64, 256];
/// The pixels of a headset picture, both eyes: what a time is worked out for.
const HEADSET: f32 = 2.0 * 2016.0 * 2240.0;
/// How long the card may work on what it was given before the trial gives up on it. The caller has a limit on the whole.
const STUCK: Duration = Duration::from_secs(5);
/// Between two pictures of the trial's [I]: about one of the game's.
const PAUSE: Duration = Duration::from_millis(12);
const SHADER: Hash = Hash([1; 32]);

/// What a shader may take, ms.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// A headset picture that it fills.
    pub picture: f32,
    /// One picture of the trial's. Whatever takes longer than a few ms for the largest is over `picture` already; the rest is
    /// room for what a small one costs whatever is on it.
    pub step: f32,
    /// How long the trial may wait for the card to be done with a picture, once. The game's own work is in it, so it is only
    /// for what no other can explain.
    pub wait: f32,
}

impl Default for Limits {
    /// [I] By our estimate a shader that spends the whole budget of a pixel on each takes about 100 ms on a fast card.
    fn default() -> Limits {
        Limits { picture: 500.0, step: 50.0, wait: 200.0 }
    }
}

struct Only {
    shader: Arc<CustomShader>,
    why: Mutex<Option<String>>,
}

impl CustomSource for Only {
    fn shader(&self, _: &Hash, _: Option<MemberKey>) -> Option<Arc<CustomShader>> {
        Some(self.shader.clone())
    }

    fn failed(&self, _: &Hash, why: &str) {
        self.why.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(|| why.into());
    }
}

/// Draws `shader` with `words` as its inputs. Returns what a headset picture full of it would take on this card, ms: solid,
/// with holes, see-through. Or why the game is not to draw it.
pub fn try_out(ctx: GpuContext, shader: CustomShader, words: &[u32], limits: Limits) -> Result<[f32; 3], String> {
    if !ctx.device.features().contains(wgpu::Features::TIMESTAMP_QUERY) {
        return Err("this graphics card can't say how long it takes over a picture".into());
    }
    let images = shader.images.len();
    let only = Arc::new(Only { shader: Arc::new(shader), why: Mutex::new(None) });
    let mut r = Renderer::new(ctx, RenderSettings::default());
    // Whether it is too slow is said here.
    r.set_picture_period(f32::MAX / 2.0);
    r.set_custom_source(only.clone());
    let pixels = (0..256u32).flat_map(|k| [(k % 16) as u8 * 16, 128, 255, 255]).collect();
    let image = FaceImage::read(16, 16, pixels, 16, Read::Colour).ok_or("the trial's own image can't be made")?;
    r.set_face_source(Arc::new(OneImage::new(image)));
    let custom = Custom {
        shader: SHADER,
        words: words.into(),
        images: vec![Some(BlobRef(Hash([2; 32]))); images].into(),
        has_values: true,
    };
    let mut t = Trying { r, only, limits, waits: 0 };
    let mut took = [0.0; 3];
    for (took, blend) in took.iter_mut().zip([Blend::Solid, Blend::Cutout, Blend::Blended]) {
        *took = t.look(&scene(custom.clone(), blend))?;
    }
    Ok(took)
}

struct Trying {
    r: Renderer,
    only: Arc<Only>,
    limits: Limits,
    /// The pictures in a row that took longer than [`Limits::wait`].
    waits: u32,
}

impl Trying {
    /// All steps of one way to draw it, and a small picture for both eyes at once, which is one more pipeline.
    fn look(&mut self, scene: &Scene) -> Result<f32, String> {
        let texture = |r: &Renderer, side: u32, layers: u32| {
            r.context().device.create_texture(&wgpu::TextureDescriptor {
                label: Some("trial"),
                size: wgpu::Extent3d { width: side, height: side, depth_or_array_layers: layers },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: CAPTURE_FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            })
        };
        let mut whole = 0.0;
        for (k, side) in STEPS.into_iter().enumerate() {
            let t = texture(&self.r, side, 1);
            let color = t.create_view(&Default::default());
            let eye = [EyeView { camera: ahead(), color: &color, format: CAPTURE_FORMAT, size: [side; 2] }];
            if k == 0 {
                self.settle(|r| r.render_views(scene, &eye).gpu_ms)?;
            }
            let ms = self.time(|r| r.render_views(scene, &eye).gpu_ms)?;
            let per_pixel = ms / (side * side) as f32;
            whole = per_pixel * HEADSET;
            if let Some(next) = STEPS.get(k + 1).filter(|n| per_pixel * (**n * **n) as f32 > self.limits.step) {
                let why = format!("{ms:.0} ms for {side} x {side} pixels, so {next} x {next} weren't tried");
                return Err(format!("it is too slow here: {why}"));
            }
        }
        if whole > self.limits.picture {
            return Err(format!("it is too slow here: a headset picture full of it would take {whole:.0} ms"));
        }
        if self.r.multiview_available(RenderSettings::default().msaa) {
            let t = texture(&self.r, STEPS[1], 2);
            let target = StereoTarget { color: &t, depth: None, extent: [STEPS[1]; 2] };
            self.settle(|r| r.render_stereo(scene, [ahead(); 2], &target).gpu_ms)?;
        }
        Ok(whole)
    }

    /// Draws until every pipeline is there, and once more with them.
    fn settle(&mut self, mut draw: impl FnMut(&mut Renderer) -> Option<f64>) -> Result<(), String> {
        loop {
            self.one(&mut draw)?;
            if self.r.at_rest() {
                return self.one(&mut draw).map(drop);
            }
        }
    }

    /// What a picture takes: the middle one of three. Each tells the time of one before it.
    fn time(&mut self, mut draw: impl FnMut(&mut Renderer) -> Option<f64>) -> Result<f32, String> {
        self.one(&mut draw)?;
        self.one(&mut draw)?;
        let (mut ms, until) = (Vec::new(), Instant::now() + STUCK);
        while ms.len() < 3 {
            ms.extend(self.one(&mut draw)?.map(|ms| ms as f32));
            if Instant::now() > until {
                break;
            }
        }
        ms.sort_by(f32::total_cmp);
        ms.get(ms.len() / 2)
            .copied()
            .ok_or_else(|| "this graphics card doesn't say how long it takes over a picture".into())
    }

    fn one(&mut self, draw: &mut impl FnMut(&mut Renderer) -> Option<f64>) -> Result<Option<f64>, String> {
        let ms = draw(&mut self.r);
        let from = Instant::now();
        let done = self.r.context().finish(STUCK);
        let waited = from.elapsed().as_secs_f32() * 1e3;
        self.waits = if waited > self.limits.wait { self.waits + 1 } else { 0 };
        std::thread::sleep(PAUSE);
        if let Some(why) = self.r.context().lost() {
            return Err(format!("the graphics card gave up on it: {why}"));
        }
        if !done {
            return Err(format!("the graphics card took longer than {} s over one picture", STUCK.as_secs()));
        }
        if self.waits > 1 {
            return Err(format!(
                "it is too slow here: a small picture of it keeps the graphics card busy for {waited:.0} ms"
            ));
        }
        match self.only.why.lock().unwrap_or_else(|e| e.into_inner()).clone() {
            Some(why) => Err(why),
            None => Ok(ms),
        }
    }
}

fn place(d: [f64; 3]) -> WorldPose {
    WorldPose { pos: Pos::ORIGIN.checked_add(Offset(d)).expect("a few metres off the origin"), rot: DQuat::IDENTITY }
}

fn ahead() -> Camera {
    Camera::placed(place([0.0; 3]), Fov::symmetric(1.0, 1.0), DepthRange::DESKTOP)
}

/// A plate that fills the picture, and what shines on it.
fn scene(custom: Custom, blend: Blend) -> Scene {
    let material = Material { blend, both_sides: true, custom: Some(custom), ..Material::PLAIN };
    let plate = DrawItem {
        id: ObjectId::from_u128(1),
        pose: place([0.0, 0.0, -2.0]),
        scale: [1.0; 3],
        shape: Shape::Flat { half_extents: [4.0, 4.0] },
        appearance: DEFAULT_APPEARANCE,
        material: Some(Arc::new(material)),
        radius: 6.0,
        outline: None,
        ghost: None,
        shadows: true,
    };
    let lamp = |k: u32| LightItem {
        id: ObjectId::from_u128(u128::from(k) + 2),
        pose: place([f64::from(k % 2) - 0.5, f64::from(k / 2) - 0.5, -1.0]),
        light: Light { kind: LightKind::Point, color: [1.0; 3], intensity: 1.0, range: 10.0 },
    };
    Scene { items: vec![plate], lights: (0..4).map(lamp).collect(), ..Scene::default() }
}
