//! A player's shader tried on this machine's graphics card before the game draws with it (render.md 6.3).
//!
//! It runs in a program of its own, the game started once more with a flag (pe-app's `shader_trial.rs`): a driver whose
//! compiler takes minutes over a text, or fails on it, and a card that gives up on a picture end that program and not the
//! game.
//!
//! - **What is drawn:** a plate over the whole picture, with the shader's own defaults, in the key light and that of four
//!   lamps, once for each way a material can be drawn: solid, with holes, see-through. Those are different pipelines.
//! - **In steps,** 16, 64 and 256 pixels wide, and a small one for both eyes. One that would take longer than
//!   [`Limits::step`] isn't drawn, or for both eyes a smaller one is; only the smallest is drawn in any case. A card works
//!   on one thing at a time, so while it is at a picture of the trial's, the game's waits. After each it pauses for
//!   [`PAUSE`], and the game gets its turn.
//! - **Nothing fails for being slow,** neither to compile nor to draw. What fails is what the driver refuses or breaks on,
//!   and what loses the card.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use glam::DQuat;
use pe_seams::{Blend, BlobRef, Custom, Hash, Light, LightKind, Material, ObjectId, Offset, Pos, Shape};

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
/// How often the card is asked whether it is done. Only the caller has a limit, on the whole.
const ASK: Duration = Duration::from_secs(5);
/// So many pictures at most until the card has said three times how long one took.
const TIMED: usize = 20;
/// Between two pictures of the trial's [I]: about one of the game's.
const PAUSE: Duration = Duration::from_millis(12);
const SHADER: Hash = Hash([1; 32]);

/// How far a trial goes.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// A picture of the trial's that would take longer than this, ms, isn't drawn: the game's own would wait for it.
    pub step: f32,
}

impl Default for Limits {
    /// [I]
    fn default() -> Limits {
        Limits { step: 50.0 }
    }
}

struct Only {
    shader: Arc<CustomShader>,
    why: Mutex<Option<String>>,
}

impl CustomSource for Only {
    fn shader(&self, _: &Hash) -> Option<Arc<CustomShader>> {
        Some(self.shader.clone())
    }

    fn failed(&self, _: &Hash, why: &str) {
        self.why.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(|| why.into());
    }
}

/// Draws `shader` with `words` as its inputs. Returns what a headset picture full of it would take on this card, ms: solid,
/// with holes, see-through. Or why the game is not to draw it.
pub fn try_out(ctx: GpuContext, shader: CustomShader, words: &[u32], limits: Limits) -> Result<[f32; 3], String> {
    let images = shader.images.len();
    let only = Arc::new(Only { shader: Arc::new(shader), why: Mutex::new(None) });
    let mut r = Renderer::new(ctx, RenderSettings::default());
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
    let mut t = Trying { r, only, limits };
    let mut took = [0.0; 3];
    for (took, blend) in took.iter_mut().zip([Blend::Solid, Blend::Cutout, Blend::Blended]) {
        *took = t.look(&scene(custom.clone(), blend))?;
    }
    Ok(took)
}

/// How wide the picture for both eyes is: the second step, or the first where that would take longer than `limits` lets it.
fn both_eyes(per_pixel: f32, limits: &Limits) -> u32 {
    let ms = per_pixel * (2 * STEPS[1] * STEPS[1]) as f32;
    if ms > limits.step { STEPS[0] } else { STEPS[1] }
}

struct Trying {
    r: Renderer,
    only: Arc<Only>,
    limits: Limits,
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
        let mut per_pixel = 0.0;
        for (k, side) in STEPS.into_iter().enumerate() {
            let t = texture(&self.r, side, 1);
            let color = t.create_view(&Default::default());
            let eye = [EyeView { camera: ahead(), color: &color, format: CAPTURE_FORMAT, size: [side; 2] }];
            if k == 0 {
                self.settle(|r| r.render_views(scene, &eye).gpu_ms)?;
            }
            let ms = self.time(|r| r.render_views(scene, &eye).gpu_ms)?;
            per_pixel = ms / (side * side) as f32;
            if STEPS.get(k + 1).is_some_and(|n| per_pixel * (n * n) as f32 > self.limits.step) {
                break;
            }
        }
        if self.r.multiview_available(RenderSettings::default().msaa) {
            let side = both_eyes(per_pixel, &self.limits);
            let t = texture(&self.r, side, 2);
            let target = StereoTarget { color: &t, depth: None, extent: [side; 2] };
            self.settle(|r| r.render_stereo(scene, [ahead(); 2], &target).gpu_ms)?;
        }
        Ok(per_pixel * HEADSET)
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

    /// What a picture takes: the middle one of three. Each tells the time of one before it. On a card that says no times, how
    /// long it was waited for.
    fn time(&mut self, mut draw: impl FnMut(&mut Renderer) -> Option<f64>) -> Result<f32, String> {
        self.one(&mut draw)?;
        self.one(&mut draw)?;
        let (mut ms, mut waited) = (Vec::new(), Vec::new());
        while ms.len() < 3 && waited.len() < TIMED {
            let (took, wait) = self.one(&mut draw)?;
            ms.extend(took.map(|ms| ms as f32));
            waited.push(wait);
        }
        if ms.is_empty() {
            ms = waited;
        }
        ms.sort_by(f32::total_cmp);
        Ok(ms[ms.len() / 2])
    }

    /// Draws one picture and waits until the card is done with it, however long that takes: what the card says a picture took,
    /// if it does, and how long this waited, ms.
    fn one(&mut self, draw: &mut impl FnMut(&mut Renderer) -> Option<f64>) -> Result<(Option<f64>, f32), String> {
        let ms = draw(&mut self.r);
        let from = Instant::now();
        while !self.r.context().finish(ASK) {}
        let waited = from.elapsed().as_secs_f32() * 1e3;
        std::thread::sleep(PAUSE);
        if let Some(why) = self.r.context().lost() {
            return Err(format!("the graphics card gave up on it: {why}"));
        }
        match self.only.why.lock().unwrap_or_else(|e| e.into_inner()).clone() {
            Some(why) => Err(why),
            None => Ok((ms, waited)),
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Where the second step was too slow to draw, the picture for both eyes isn't drawn that wide either. Red: always as wide
    /// as the second step.
    #[test]
    fn a_slow_shader_s_picture_for_both_eyes_is_the_smallest() {
        let limits = Limits { step: 50.0 };
        // What a pixel may take so that `side` x `side` of them, `eyes` times, take `ms`.
        let pixel = |ms: f32, side: u32, eyes: u32| ms / (side * side * eyes) as f32;
        assert_eq!(both_eyes(pixel(1.0, 64, 2), &limits), 64);
        assert_eq!(both_eyes(pixel(49.0, 64, 2), &limits), 64);
        assert_eq!(both_eyes(pixel(49.0, 64, 1), &limits), 16, "drawn for one eye, and too slow for two");
        assert_eq!(both_eyes(pixel(51.0, 64, 1), &limits), 16, "not drawn for one eye");
        assert_eq!(both_eyes(pixel(1e4, 16, 1), &limits), 16);
    }
}
