//! What objects show on a flat face of theirs (render.md 6, "Faces"): pictures, and the cards files are drawn as.
//!
//! - **In the world, not over it:** a face is lit, fogged and hidden like the object it is on, unlike an overlay.
//! - **Where the images come from:** a [`FaceSource`] the app gives the renderer, which reads and decodes files on a
//!   thread of its own. A face it has no image for yet isn't drawn: the object is, without it.
//! - **A new image never costs a frame:** at most [`UPLOAD_PER_FRAME`] bytes are uploaded per frame, smallest level
//!   first, and the face is drawn once its texture is whole.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::sync::Arc;

use pe_seams::{Face, Shows, ViewObject};

use crate::menu::{Canvas, srgb8};
use crate::pose::WorldPose;

/// How much face texture one frame uploads, bytes [I]: a 2048 x 2048 picture takes six frames.
pub const UPLOAD_PER_FRAME: usize = 4 << 20;
/// How far a face stands off its object's surface, metres, so the two never flicker through each other.
pub(crate) const STAND_OFF: f64 = 0.0005;
/// The frames an image is kept after it was last drawn, as a mesh blob's.
const KEEP_FRAMES: u64 = 900;
/// The longest side of the level a picture's average colour is taken from, pixels.
pub const AVERAGED: u32 = 64;

/// Where the renderer gets a face's image from. Asked every frame for every face in the scene, on the render thread, so
/// it never blocks; it may give another image later (a file's progress, then its picture).
pub trait FaceSource: Send + Sync {
    fn face(&self, face: &Face) -> Option<Arc<FaceImage>>;

    /// The average colour of what a face far away shows, linear: `None` if it shows nothing yet or is mostly see-through.
    /// Unlike [`FaceSource::face`] it says nothing of the image being needed. Asked now and then for every far face.
    fn average(&self, face: &Face) -> Option<[f32; 3]> {
        self.face(face)?.average()
    }
}

/// An image with all its smaller levels: sRGB with straight alpha, rows from the top.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FaceImage {
    pub width: u32,
    pub height: u32,
    /// Level 0 at full size, each next at half (rounded down, at least 1), to 1 x 1.
    levels: Vec<Vec<u8>>,
}

impl FaceImage {
    /// `rgba` with its levels, none longer than `max_side`: the levels above that are dropped. `None` if the size and
    /// the bytes don't match, or it is empty.
    pub fn new(width: u32, height: u32, rgba: Vec<u8>, max_side: u32) -> Option<FaceImage> {
        if width == 0 || height == 0 || rgba.len() as u64 != u64::from(width) * u64::from(height) * 4 {
            return None;
        }
        let (mut size, mut level) = ([width, height], rgba);
        while size[0].max(size[1]) > max_side.max(1) {
            (size, level) = halved(size, &level);
        }
        let mut levels = vec![level];
        let mut s = size;
        while s != [1, 1] {
            let (next, level) = halved(s, levels.last().expect("one at least"));
            s = next;
            levels.push(level);
        }
        Some(FaceImage { width: size[0], height: size[1], levels })
    }

    /// The memory all its levels take, bytes: as much again on the graphics card.
    pub fn bytes(&self) -> usize {
        self.levels.iter().map(Vec::len).sum()
    }

    /// Its full-size pixels.
    pub fn rgba(&self) -> &[u8] {
        &self.levels[0]
    }

    /// Its average colour, linear, if it isn't mostly see-through. From a level of at most [`AVERAGED`] a side: each
    /// smaller one lacks the last column and row of the one before if that has an odd number.
    pub fn average(&self) -> Option<[f32; 3]> {
        let k = (0..self.levels.len()).find(|&k| self.level_size(k).iter().all(|s| *s <= AVERAGED))?;
        let px = &self.levels[k];
        let (mut sum, mut alpha) = ([0f32; 3], 0f32);
        for p in px.as_chunks::<4>().0 {
            let a = f32::from(p[3]);
            sum.iter_mut().zip(p).for_each(|(s, &v)| *s += linear(v) * a);
            alpha += a;
        }
        (alpha >= 128.0 * (px.len() / 4) as f32).then(|| sum.map(|s| s / alpha))
    }

    fn level_size(&self, level: usize) -> [u32; 2] {
        [(self.width >> level).max(1), (self.height >> level).max(1)]
    }
}

/// An sRGB byte's light, by a table.
fn linear(v: u8) -> f32 {
    static LINEAR: std::sync::OnceLock<[f32; 256]> = std::sync::OnceLock::new();
    LINEAR.get_or_init(|| {
        std::array::from_fn(|i| {
            let s = i as f32 / 255.0;
            if s <= 0.040_45 { s / 12.92 } else { ((s + 0.055) / 1.055).powf(2.4) }
        })
    })[usize::from(v)]
}

/// `px` at half its size, averaged in linear light and weighted by alpha, so a transparent pixel's colour never bleeds.
fn halved([w, h]: [u32; 2], px: &[u8]) -> ([u32; 2], Vec<u8>) {
    let size = [(w / 2).max(1), (h / 2).max(1)];
    let mut out = Vec::with_capacity(size[0] as usize * size[1] as usize * 4);
    for y in 0..size[1] {
        let rows = [(2 * y).min(h - 1), (2 * y + 1).min(h - 1)];
        for x in 0..size[0] {
            let cols = [(2 * x).min(w - 1), (2 * x + 1).min(w - 1)];
            let (mut sum, mut alpha) = ([0f32; 3], 0f32);
            for r in rows {
                for c in cols {
                    let i = (r as usize * w as usize + c as usize) * 4;
                    let a = f32::from(px[i + 3]);
                    for (s, &v) in sum.iter_mut().zip(&px[i..i + 3]) {
                        *s += linear(v) * a;
                    }
                    alpha += a;
                }
            }
            let un = |v: f32| if alpha > 0.0 { srgb8(v / alpha) } else { 0 };
            out.extend_from_slice(&[un(sum[0]), un(sum[1]), un(sum[2]), (alpha / 4.0).round() as u8]);
        }
    }
    (size, out)
}

/// One face to draw, posed.
#[derive(Clone, Debug, PartialEq)]
pub struct FaceItem {
    pub face: Arc<Face>,
    /// The face's centre; it looks along the pose's +Z, X to the right and Y up.
    pub pose: WorldPose,
    /// Width and height, metres, the object's scale applied.
    pub size: [f32; 2],
    /// Drawn with the player's own hands and what they hold (render.md 8.1).
    pub front: bool,
}

/// The faces `o` shows, drawn at `pose` and `scale`: a picture's one, a card's front and back.
pub fn faces_of(o: &ViewObject, pose: WorldPose, scale: [f32; 3], front: bool, out: &mut Vec<FaceItem>) {
    let Some(face) = &o.face else { return };
    let s = scale.map(f32::abs);
    let size = [face.size[0] * s[0], face.size[1] * s[1]];
    let off = f64::from(face.lift * s[2]) + STAND_OFF;
    let mut put = |rot: glam::DQuat| {
        let pose = WorldPose { pos: pose.pos, rot }.moved(rot * glam::DVec3::new(0.0, 0.0, off));
        out.push(FaceItem { face: face.clone(), pose, size, front });
    };
    put(pose.rot);
    if let Shows::Card { .. } = face.shows {
        put(pose.rot * glam::DQuat::from_rotation_y(std::f64::consts::PI));
    }
}

/// An image on the graphics card, or on its way there.
struct Held {
    image: Arc<FaceImage>,
    texture: wgpu::Texture,
    bind: wgpu::BindGroup,
    /// The level being uploaded, from the smallest, and its next row; `None` once whole.
    next: Option<(usize, u32)>,
    used: u64,
}

/// The faces' side of the renderer: their textures, and how they are bound.
pub(crate) struct FaceGpu {
    bgl: wgpu::BindGroupLayout,
    pub(crate) layout: wgpu::PipelineLayout,
    sampler: wgpu::Sampler,
    held: Vec<Held>,
    pub(crate) source: Option<Arc<dyn FaceSource>>,
}

impl FaceGpu {
    pub(crate) fn new(device: &wgpu::Device, globals: &wgpu::BindGroupLayout, shadow: &wgpu::BindGroupLayout) -> Self {
        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("face"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("face"),
            bind_group_layouts: &[Some(globals), Some(shadow), Some(&bgl)],
            immediate_size: 0,
        });
        // Seen from the side as often as not: anisotropic, or a picture on a wall you stand along is a smear.
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("face"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            anisotropy_clamp: 8,
            ..Default::default()
        });
        FaceGpu { bgl, layout, sampler, held: Vec::new(), source: None }
    }

    /// Asks for each face's image, uploads up to [`UPLOAD_PER_FRAME`] of what isn't on the card yet, and gives the faces
    /// that can be drawn, each with the index of its texture ([`FaceGpu::bind`]).
    pub(crate) fn prepare<'a>(
        &mut self,
        ctx: &crate::gpu::GpuContext,
        faces: impl Iterator<Item = &'a FaceItem>,
        frame: u64,
    ) -> Vec<(usize, &'a FaceItem)> {
        self.held.retain(|h| frame - h.used <= KEEP_FRAMES);
        let Some(source) = self.source.clone() else { return Vec::new() };
        let largest = ctx.device.limits().max_texture_dimension_2d;
        let mut shown = Vec::new();
        let mut left = UPLOAD_PER_FRAME;
        let mut at: HashMap<*const FaceImage, usize> =
            self.held.iter().enumerate().map(|(k, h)| (Arc::as_ptr(&h.image), k)).collect();
        for f in faces {
            let Some(image) = source.face(&f.face) else { continue };
            if image.width.max(image.height) > largest {
                continue;
            }
            let k = match at.entry(Arc::as_ptr(&image)) {
                Entry::Occupied(k) => *k.get(),
                Entry::Vacant(k) => {
                    let new = self.hold(&ctx.device, image);
                    self.held.push(new);
                    *k.insert(self.held.len() - 1)
                }
            };
            let h = &mut self.held[k];
            h.used = frame;
            h.upload(&ctx.queue, &mut left);
            if h.next.is_none() {
                shown.push((k, f));
            }
        }
        shown
    }

    fn hold(&self, device: &wgpu::Device, image: Arc<FaceImage>) -> Held {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("face"),
            size: wgpu::Extent3d { width: image.width, height: image.height, depth_or_array_layers: 1 },
            mip_level_count: image.levels.len() as u32,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = texture.create_view(&Default::default());
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("face"),
            layout: &self.bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.sampler) },
            ],
        });
        let next = Some((image.levels.len() - 1, 0));
        Held { image, texture, bind, next, used: 0 }
    }

    pub(crate) fn bind(&self, k: usize) -> &wgpu::BindGroup {
        &self.held[k].bind
    }
}

impl Held {
    /// Goes on uploading, by at most `left` bytes, or one row if that is more.
    fn upload(&mut self, queue: &wgpu::Queue, left: &mut usize) {
        while let Some((level, row)) = self.next {
            if *left == 0 {
                return;
            }
            let [w, h] = self.image.level_size(level);
            let pitch = w as usize * 4;
            let rows = ((*left / pitch).max(1) as u32).min(h - row);
            let from = row as usize * pitch;
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &self.texture,
                    mip_level: level as u32,
                    origin: wgpu::Origin3d { x: 0, y: row, z: 0 },
                    aspect: wgpu::TextureAspect::All,
                },
                &self.image.levels[level][from..from + rows as usize * pitch],
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 4), rows_per_image: None },
                wgpu::Extent3d { width: w, height: rows, depth_or_array_layers: 1 },
            );
            *left = left.saturating_sub(rows as usize * pitch);
            self.next = match (row + rows == h, level) {
                (false, _) => Some((level, row + rows)),
                (true, 0) => None,
                (true, _) => Some((level - 1, 0)),
            };
        }
    }
}

// ---- the card a file is drawn as ------------------------------------------------------------------------------------

/// A card's image, pixels: 3 wide to 4 high, as pe-app makes it.
pub const CARD_PX: [u32; 2] = [384, 512];

/// What the drawing on a card shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CardIcon {
    File,
    Picture,
    Sound,
    Video,
}

const PAPER: [f32; 3] = [0.83, 0.79, 0.70];
const INK: [f32; 3] = [0.035, 0.032, 0.03];
const FAINT: [f32; 3] = [0.25, 0.23, 0.20];

impl CardIcon {
    /// Its band's colour, linear.
    fn colour(self) -> [f32; 3] {
        match self {
            CardIcon::File => [0.36, 0.35, 0.33],
            CardIcon::Picture => [0.10, 0.24, 0.40],
            CardIcon::Sound => [0.46, 0.22, 0.06],
            CardIcon::Video => [0.30, 0.10, 0.27],
        }
    }
}

/// A file's card: a drawing of what it is, its `name` on up to three lines, `line` under it (its size, or why it isn't
/// shown), and while it is still arriving, a bar filled `arrived` of the way. One that plays has its buttons in place of
/// the drawing, `playing` or not.
pub fn card(icon: CardIcon, name: &str, line: &str, arrived: Option<f32>, playing: Option<bool>) -> FaceImage {
    let [w, h] = CARD_PX;
    let mut c = Canvas::new([w, h]);
    c.fill([0, 0, w, h], PAPER, 1.0);
    c.fill([0, 0, w, 250], icon.colour(), 1.0);
    match playing {
        None => draw_icon(&mut c, icon),
        Some(playing) => draw_buttons(&mut c, icon, playing),
    }
    for (i, l) in wrapped(name, 34.0, w as f32 - 48.0, 3).iter().enumerate() {
        let top = 268 + 44 * i as u32;
        c.text_left([12, top, w - 12, top + 44], l, 34.0, INK);
    }
    c.text_left([12, 412, w - 12, 448], line, 26.0, FAINT);
    if let Some(part) = arrived {
        let (left, right) = (28u32, w - 28);
        c.fill([left, 464, right, 480], FAINT, 0.35);
        let to = left + ((right - left) as f32 * part.clamp(0.0, 1.0)) as u32;
        c.fill([left, 464, to, 480], icon.colour(), 1.0);
    }
    c.outline([3.0, 3.0, w as f32 - 3.0, h as f32 - 3.0], 6.0, FAINT, 0.6);
    let image = c.image();
    FaceImage::new(image.width, image.height, image.rgba, w.max(h)).expect("a canvas's image has its size")
}

/// What a picture's place shows while it has no picture: `line`, and a bar filled `arrived` of the way. In the shape of a
/// face `size` metres large.
pub fn notice(size: [f32; 2], line: &str, arrived: Option<f32>) -> FaceImage {
    let ratio = (size[0] / size[1].max(1e-6)).clamp(0.25, 4.0);
    let [w, h] = if ratio >= 1.0 { [512, (512.0 / ratio) as u32] } else { [(512.0 * ratio) as u32, 512] };
    let mut c = Canvas::new([w, h]);
    c.fill([0, 0, w, h], [0.45, 0.43, 0.39], 1.0);
    c.text_centred([8, h / 2 - 28, w - 8, h / 2 + 12], line, 30.0, INK);
    if let Some(part) = arrived {
        let (left, right) = (w / 6, w - w / 6);
        c.fill([left, h / 2 + 20, right, h / 2 + 32], FAINT, 0.4);
        let to = left + ((right - left) as f32 * part.clamp(0.0, 1.0)) as u32;
        c.fill([left, h / 2 + 20, to, h / 2 + 32], INK, 0.8);
    }
    let image = c.image();
    FaceImage::new(image.width, image.height, image.rgba, w.max(h)).expect("a canvas's image has its size")
}

/// A button on the card of something that plays.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CardButton {
    /// Play, or pause.
    Play,
    /// Back to its start.
    Restart,
}

impl CardButton {
    /// Its middle and radius on the card, pixels.
    fn disc(self) -> ([f32; 2], f32) {
        match self {
            CardButton::Play => ([256.0, 126.0], 72.0),
            CardButton::Restart => ([102.0, 126.0], 52.0),
        }
    }

    /// The button at `uv` of a card: 0..1 across from the left and down from the top.
    pub fn at(uv: [f64; 2]) -> Option<CardButton> {
        let p = [uv[0] * f64::from(CARD_PX[0]), uv[1] * f64::from(CARD_PX[1])];
        [CardButton::Play, CardButton::Restart].into_iter().find(|b| {
            let (c, r) = b.disc();
            (p[0] - f64::from(c[0])).hypot(p[1] - f64::from(c[1])) <= f64::from(r)
        })
    }
}

fn draw_buttons(c: &mut Canvas, icon: CardIcon, playing: bool) {
    let ([x, y], r) = CardButton::Play.disc();
    c.fill_disc([x, y], r, PAPER, 1.0);
    let bar = |c: &mut Canvas, x: f32, y: f32, w: f32, h: f32| {
        c.fill_poly(&[[x, y - h], [x + w, y - h], [x + w, y + h], [x, y + h]], icon.colour(), 1.0);
    };
    if playing {
        bar(c, x - 30.0, y, 20.0, 34.0);
        bar(c, x + 10.0, y, 20.0, 34.0);
    } else {
        c.fill_poly(&[[x - 22.0, y - 40.0], [x + 44.0, y], [x - 22.0, y + 40.0]], icon.colour(), 1.0);
    }
    let ([x, y], r) = CardButton::Restart.disc();
    c.fill_disc([x, y], r, PAPER, 1.0);
    bar(c, x - 26.0, y, 9.0, 25.0);
    c.fill_poly(&[[x + 24.0, y - 25.0], [x - 14.0, y], [x + 24.0, y + 25.0]], icon.colour(), 1.0);
}

fn draw_icon(c: &mut Canvas, icon: CardIcon) {
    let (x, y) = (CARD_PX[0] as f32 / 2.0, 128.0);
    match icon {
        // A sheet with a folded corner and lines of writing.
        CardIcon::File => {
            let sheet = [[-58.0, -78.0], [26.0, -78.0], [58.0, -46.0], [58.0, 78.0], [-58.0, 78.0]];
            c.fill_poly(&sheet.map(|[a, b]: [f32; 2]| [x + a, y + b]), PAPER, 1.0);
            c.fill_poly(&[[x + 26.0, y - 78.0], [x + 58.0, y - 46.0], [x + 26.0, y - 46.0]], FAINT, 1.0);
            for (k, len) in [70.0, 84.0, 84.0, 52.0].into_iter().enumerate() {
                let at = y - 20.0 + 24.0 * k as f32;
                c.stroke(&[[x - 40.0, at], [x - 40.0 + len, at]], false, 7.0, FAINT, 1.0);
            }
        }
        // Hills and a sun in a frame.
        CardIcon::Picture => {
            c.fill_poly(
                &[[x - 86.0, y - 64.0], [x + 86.0, y - 64.0], [x + 86.0, y + 64.0], [x - 86.0, y + 64.0]],
                PAPER,
                1.0,
            );
            c.fill_disc([x + 42.0, y - 26.0], 15.0, [0.75, 0.42, 0.06], 1.0);
            let hills = [[-74.0, 52.0], [-26.0, -18.0], [6.0, 26.0], [30.0, 4.0], [74.0, 52.0]];
            c.fill_poly(&hills.map(|[a, b]: [f32; 2]| [x + a, y + b]), icon.colour(), 1.0);
        }
        // Two joined notes.
        CardIcon::Sound => {
            c.stroke(
                &[[x - 34.0, y + 46.0], [x - 34.0, y - 62.0], [x + 52.0, y - 80.0], [x + 52.0, y + 28.0]],
                false,
                12.0,
                PAPER,
                1.0,
            );
            c.stroke(&[[x - 34.0, y - 36.0], [x + 52.0, y - 54.0]], false, 12.0, PAPER, 1.0);
            c.fill_disc([x - 52.0, y + 48.0], 24.0, PAPER, 1.0);
            c.fill_disc([x + 34.0, y + 30.0], 24.0, PAPER, 1.0);
        }
        // A screen with a play mark.
        CardIcon::Video => {
            c.fill_poly(
                &[[x - 92.0, y - 62.0], [x + 92.0, y - 62.0], [x + 92.0, y + 62.0], [x - 92.0, y + 62.0]],
                PAPER,
                1.0,
            );
            c.fill_poly(&[[x - 24.0, y - 36.0], [x + 40.0, y], [x - 24.0, y + 36.0]], icon.colour(), 1.0);
        }
    }
}

/// `text` on at most `lines` lines no wider than `max` at `px`: broken after a space, `-`, `_` or `.` where one is near
/// enough, else anywhere. What doesn't fit stays on the last line, for the drawing to cut.
fn wrapped(text: &str, px: f32, max: f32, lines: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text.trim();
    while !rest.is_empty() {
        if out.len() + 1 == lines || crate::labels::text_width(rest, px) <= max {
            out.push(rest.to_string());
            break;
        }
        // The longest start that fits: found by its width, which only grows.
        let ends: Vec<usize> = rest.char_indices().map(|(i, _)| i).skip(1).chain([rest.len()]).collect();
        let fits = ends.partition_point(|&e| crate::labels::text_width(&rest[..e], px) <= max).max(1);
        let end = ends[fits - 1];
        let brk = rest[..end].rfind([' ', '-', '_', '.']).map(|i| i + 1).filter(|&i| i * 2 >= end).unwrap_or(end);
        out.push(rest[..brk].trim_end().to_string());
        rest = rest[brk..].trim_start();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_image_halves_to_one_pixel_and_drops_what_is_too_large() {
        let i = FaceImage::new(5, 3, [200, 100, 0, 255].repeat(15), 8).unwrap();
        let sizes: Vec<_> = (0..i.levels.len()).map(|k| i.level_size(k)).collect();
        assert_eq!(sizes, [[5, 3], [2, 1], [1, 1]]);
        for (k, l) in i.levels.iter().enumerate() {
            assert_eq!(l.len() as u32, i.level_size(k)[0] * i.level_size(k)[1] * 4);
            assert!(l.chunks(4).all(|p| p[0].abs_diff(200) <= 1 && p[1].abs_diff(100) <= 1 && p[3] == 255), "{l:?}");
        }
        let small = FaceImage::new(64, 16, vec![9; 64 * 16 * 4], 20).unwrap();
        assert_eq!((small.width, small.height), (16, 4));
        assert!(FaceImage::new(2, 2, vec![0; 15], 8).is_none() && FaceImage::new(0, 2, vec![], 8).is_none());
    }

    /// Black and white average to the middle of the light, not of the numbers; a clear pixel gives no colour.
    #[test]
    fn halving_averages_light() {
        let (_, p) = halved([2, 1], &[0, 0, 0, 255, 255, 255, 255, 255]);
        assert!((187..=189).contains(&p[0]) && p[3] == 255, "{p:?}");
        let (_, p) = halved([2, 1], &[255, 0, 0, 255, 0, 255, 0, 0]);
        assert_eq!(p, [255, 0, 0, 128]);
    }

    /// Of all of the picture, whatever its size, and by how much of each pixel there is.
    #[test]
    fn an_average_is_of_the_whole_picture() {
        for [w, h] in [[256, 64], [300, 100], [480, 270], [511, 511], [1920, 1080], [2, 1], [1000, 1]] {
            let half = |k: u32| if k % w < w / 2 { [255, 0, 0, 255] } else { [0, 0, 255, 255] };
            let i = FaceImage::new(w, h, (0..w * h).flat_map(half).collect(), 2048).unwrap();
            let c = i.average().unwrap();
            assert!((c[0] - 0.5).abs() < 0.03 && c[1] == 0.0 && (c[2] - 0.5).abs() < 0.03, "{w} x {h}: {c:?}");
        }
        let glass = |clear: usize| {
            let px = |k: usize| if k < clear { [255, 0, 0, 0] } else { [0, 255, 0, 255] };
            FaceImage::new(8, 8, (0..64).flat_map(px).collect(), 2048).unwrap().average()
        };
        assert_eq!((glass(30), glass(34)), (Some([0.0, 1.0, 0.0]), None));
    }

    #[test]
    fn a_long_name_takes_three_lines_and_loses_nothing_before_the_last() {
        let name = "holiday_photos_from_the_summer_house_by_the_lake_final_version_2.jpeg";
        let lines = wrapped(name, 34.0, 336.0, 3);
        assert_eq!(lines.len(), 3);
        assert_eq!(lines.concat(), name);
        assert!(lines[..2].iter().all(|l| crate::labels::text_width(l, 34.0) <= 336.0), "{lines:?}");
        assert_eq!(wrapped("song.ogg", 34.0, 336.0, 3), ["song.ogg"]);
        assert_eq!(wrapped(&"W".repeat(40), 34.0, 336.0, 3).concat().len(), 40, "with nowhere to break");
        assert!(wrapped("", 34.0, 336.0, 3).is_empty());
    }

    #[test]
    fn a_card_shows_its_kind_and_how_much_has_arrived() {
        let a = card(CardIcon::Sound, "song.ogg", "3.4 MB", Some(0.5), None);
        assert_eq!([a.width, a.height], CARD_PX);
        let at = |i: &FaceImage, x: u32, y: u32| {
            let k = ((y * i.width + x) * 4) as usize;
            i.rgba()[k..k + 4].to_vec()
        };
        assert_ne!(at(&a, 60, 472), at(&a, 340, 472), "the bar is half full");
        let whole = card(CardIcon::Sound, "song.ogg", "3.4 MB", None, None);
        assert_eq!(at(&whole, 60, 472), at(&whole, 340, 472));
        assert_ne!(at(&whole, 20, 20), at(&card(CardIcon::Video, "song.ogg", "3.4 MB", None, None), 20, 20));
        assert!(whole.rgba().chunks(4).all(|p| p[3] == 255), "no hole in a card");
    }

    /// A press lands on the button it is drawn over, and nowhere else.
    #[test]
    fn a_player_s_buttons_are_where_they_are_drawn() {
        let of = |b: CardButton| {
            let ([x, y], _) = b.disc();
            [f64::from(x) / f64::from(CARD_PX[0]), f64::from(y) / f64::from(CARD_PX[1])]
        };
        for b in [CardButton::Play, CardButton::Restart] {
            assert_eq!(CardButton::at(of(b)), Some(b));
        }
        assert_eq!(CardButton::at([0.5, 0.7]), None, "its name");
        assert_eq!(CardButton::at([0.02, 0.02]), None);
        let c = |p| card(CardIcon::Sound, "song.ogg", "3.4 MB", None, p);
        assert!(c(Some(true)) != c(Some(false)) && c(Some(true)) != c(None));
    }
}
