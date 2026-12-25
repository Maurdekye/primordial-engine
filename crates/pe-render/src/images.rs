//! The images on the graphics card (render.md 6, "Images"): what pictures, file cards and materials show.
//!
//! - **One store, one limit.** Each image is held once, by what it shows and not by who draws it. Together they take at most
//!   [`Images::limit`].
//! - **When it is full, detail goes and nothing disappears:** the image with the most pixels for how large it looks drops to
//!   half its size, again and again, down to [`SMALLEST`]. How large one looks goes by its distance, not by where the player
//!   looks, so turning round changes nothing.
//! - **Dropping costs no reading:** the smaller levels are on the card already and are copied there. For a larger size the
//!   source reads the file again, and the smaller image is drawn until then.
//! - **A new image never costs a frame:** at most [`UPLOAD_PER_FRAME`] bytes are uploaded per frame, smallest level first,
//!   and an image is given out once it is whole.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, OnceLock};

use pe_seams::{BlobRef, Shows};

use crate::gpu::GpuContext;

/// How much is uploaded in one frame, bytes [I]: a 2048 x 2048 picture takes six frames.
pub const UPLOAD_PER_FRAME: usize = 4 << 20;
/// The longest side an image is drawn with, pixels.
pub const LARGEST: u32 = 2048;
/// The longest side of the level an image's average colour is taken from, pixels.
pub const AVERAGED: u32 = 64;
/// The longest side an image isn't halved below, pixels.
const SMALLEST: u32 = 64;
/// The frames an image is kept after it was last drawn, as a mesh blob's.
const KEEP_FRAMES: u64 = 900;
/// An image that is as it should be is asked for only every so many frames, each in its turn: whether it shows something else
/// by now, and so that its source knows it is still drawn.
const ASKED_EVERY: u64 = 16;
/// How many images are halved in one frame [I]: a new one that needs more room waits with its source for the next frames.
const HALVED_A_FRAME: usize = 16;
/// For one image to give up detail to another, it must have this many times the other's pixels for its size on screen, even
/// after both have changed: so two that are about alike don't take turns.
const CLEARLY: f32 = 1.25;

/// An image, by what it shows.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ImageKey {
    /// A picture file, by its manifest, and how it is read.
    File(BlobRef, Read),
    /// What the game itself draws: a file's card, or what stands in a picture's place until it is here, in the shape of that
    /// many millimetres. A card has one shape, so its size is left at 0.
    Drawn(Shows, [u32; 2]),
}

/// What the store has of an image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Has {
    pub version: u64,
    /// Its longest side, pixels.
    pub side: u32,
}

/// How far a source is with an image it was asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Waits {
    /// Not for the source: it has given what it has.
    No,
    /// It is ready, and there for the asking in the next frame.
    Here,
    /// It is being read, or others are read before it.
    InLine,
    /// It isn't even in line yet, since images are read again too often: others can go first.
    HeldBack,
}

/// Where the images come from. Asked for the images that are drawn, on the render thread, so it never blocks: in every frame
/// for one that isn't here as it should be, and for the others now and then.
pub trait ImageSource: Send + Sync {
    /// A new frame: what is asked for from now on is drawn in it. So a source can tell an image that is left alone from one
    /// that is drawn in every frame, however long a frame takes.
    fn frame(&self) {}

    /// `key`'s image, with a number that changes when what it shows does. It holds the level of at most `side` pixels a side
    /// ([`fitted`]), and may hold larger ones. `None` if `has` is that level already, or while it isn't made yet: it is then
    /// made for a later frame.
    fn image(&self, key: &ImageKey, side: u32, has: Option<Has>) -> Option<(u64, Arc<FaceImage>)>;

    /// How far it is with `key`, which was asked for.
    fn waits(&self, _key: &ImageKey) -> Waits {
        Waits::No
    }
}

/// The longest side left of `full` once it is halved until it is at most `side`.
pub fn fitted(full: u32, side: u32) -> u32 {
    let mut s = full.max(1);
    while s > side.max(1) {
        s /= 2;
    }
    s
}

/// What the numbers of an image are.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Read {
    /// sRGB colours with straight alpha: a picture, or the colour of a surface with holes or that is seen through.
    Colour,
    /// sRGB colours, the alpha of no meaning: a solid surface's colour, or a glow. Files may well have colours under a clear
    /// alpha there, which show.
    Opaque,
    /// Plain numbers, each channel on its own.
    Values,
    /// A direction, each part from -1 at 1 over 0 at 128 to 1 at 255. The alpha says how much shorter than one long the
    /// mean of the directions under a smaller level's pixel is, as 1 - sqrt(1 - length): where they differ, the surface is
    /// rougher from afar.
    Normal,
}

/// An image with all its smaller levels, rows from the top.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FaceImage {
    pub width: u32,
    pub height: u32,
    /// The longest side it can be had with, pixels: more than its own if it was made smaller.
    pub full: u32,
    pub read: Read,
    /// Level 0 at full size, each next at half (rounded down, at least 1), to 1 x 1.
    levels: Vec<Vec<u8>>,
}

impl FaceImage {
    /// `rgba` with its levels, none longer than `max_side`: the levels above that are dropped. `None` if the size and
    /// the bytes don't match, or it is empty.
    pub fn new(width: u32, height: u32, rgba: Vec<u8>, max_side: u32) -> Option<FaceImage> {
        FaceImage::read(width, height, rgba, max_side, Read::Colour)
    }

    /// [`FaceImage::new`], its smaller levels made as `read` says.
    pub fn read(width: u32, height: u32, mut rgba: Vec<u8>, max_side: u32, read: Read) -> Option<FaceImage> {
        if matches!(read, Read::Normal | Read::Opaque) {
            // A file's own alpha says nothing here.
            rgba.iter_mut().skip(3).step_by(4).for_each(|a| *a = 255);
        }
        let halved = |size, px: &[u8]| match read {
            Read::Colour | Read::Opaque => halved(size, px),
            Read::Values => halved_by(size, px, mean),
            Read::Normal => halved_by(size, px, mean_direction),
        };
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
        let full = fitted(width.max(height), LARGEST);
        Some(FaceImage { width: size[0], height: size[1], full, read, levels })
    }

    pub fn side(&self) -> u32 {
        self.width.max(self.height)
    }

    /// The memory all its levels take, bytes: as much again on the graphics card.
    pub fn bytes(&self) -> usize {
        self.bytes_from(0)
    }

    fn bytes_from(&self, level: usize) -> usize {
        self.levels[level..].iter().map(Vec::len).sum()
    }

    /// Its first level of at most `side`.
    fn level_within(&self, side: u32) -> usize {
        let fits = |k: &usize| self.level_size(*k).iter().all(|s| *s <= side.max(1));
        (0..self.levels.len()).find(fits).expect("the last level is one pixel")
    }

    /// Its full-size pixels.
    pub fn rgba(&self) -> &[u8] {
        &self.levels[0]
    }

    /// Its average colour, linear, if it isn't mostly see-through. From a level of at most [`AVERAGED`] a side: each
    /// smaller one lacks the last column and row of the one before if that has an odd number. Of anything but colours, the
    /// average of its numbers, 255 = 1.
    pub fn average(&self) -> Option<[f32; 3]> {
        let px = &self.levels[self.level_within(AVERAGED)];
        if !matches!(self.read, Read::Colour | Read::Opaque) {
            let sum = |k: usize| px.iter().skip(k).step_by(4).map(|v| u64::from(*v)).sum::<u64>() as f64;
            return Some([0, 1, 2].map(|k| (sum(k) / (px.len() / 4) as f64 / 255.0) as f32));
        }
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
    static LINEAR: OnceLock<[f32; 256]> = OnceLock::new();
    LINEAR.get_or_init(|| {
        std::array::from_fn(|i| {
            let s = i as f32 / 255.0;
            if s <= 0.040_45 { s / 12.92 } else { ((s + 0.055) / 1.055).powf(2.4) }
        })
    })[usize::from(v)]
}

/// `px` at half its size, averaged in linear light and weighted by alpha, so a transparent pixel's colour never bleeds. Where
/// all is clear the colours still count: a picture's preview is made so, and may be a solid surface's.
fn halved([w, h]: [u32; 2], px: &[u8]) -> ([u32; 2], Vec<u8>) {
    let size = [(w / 2).max(1), (h / 2).max(1)];
    let mut out = Vec::with_capacity(size[0] as usize * size[1] as usize * 4);
    for y in 0..size[1] {
        let rows = [(2 * y).min(h - 1), (2 * y + 1).min(h - 1)];
        for x in 0..size[0] {
            let cols = [(2 * x).min(w - 1), (2 * x + 1).min(w - 1)];
            let (mut sum, mut plain, mut alpha) = ([0f32; 3], [0f32; 3], 0f32);
            for r in rows {
                for c in cols {
                    let i = (r as usize * w as usize + c as usize) * 4;
                    let a = f32::from(px[i + 3]);
                    for ((s, p), &v) in sum.iter_mut().zip(&mut plain).zip(&px[i..i + 3]) {
                        *s += linear(v) * a;
                        *p += linear(v);
                    }
                    alpha += a;
                }
            }
            let of = |k: usize| crate::menu::srgb8(if alpha > 0.0 { sum[k] / alpha } else { plain[k] / 4.0 });
            out.extend_from_slice(&[of(0), of(1), of(2), (alpha / 4.0).round() as u8]);
        }
    }
    (size, out)
}

/// `px` at half its size, each pixel made of the four it covers.
fn halved_by([w, h]: [u32; 2], px: &[u8], of: impl Fn([[f32; 4]; 4]) -> [f32; 4]) -> ([u32; 2], Vec<u8>) {
    let size = [(w / 2).max(1), (h / 2).max(1)];
    let at = |x: u32, y: u32| {
        let i = (y.min(h - 1) as usize * w as usize + x.min(w - 1) as usize) * 4;
        [0, 1, 2, 3].map(|k| f32::from(px[i + k]))
    };
    let four = |x, y| of([at(2 * x, 2 * y), at(2 * x + 1, 2 * y), at(2 * x, 2 * y + 1), at(2 * x + 1, 2 * y + 1)]);
    let all = (0..size[1]).flat_map(|y| (0..size[0]).map(move |x| (x, y)));
    (size, all.flat_map(|(x, y)| four(x, y).map(|v| v.round().clamp(0.0, 255.0) as u8)).collect())
}

fn mean(px: [[f32; 4]; 4]) -> [f32; 4] {
    [0, 1, 2, 3].map(|k| px.iter().map(|p| p[k]).sum::<f32>() / 4.0)
}

/// The mean of four directions, made one long again, and how long it was ([`Read::Normal`]).
fn mean_direction(px: [[f32; 4]; 4]) -> [f32; 4] {
    // 128 is 0, as a flat map has it.
    let direction = |p: &[f32; 4]| glam::Vec3::new(p[0], p[1], p[2]).map(|v| (v - 128.0) / 127.0);
    let sum: glam::Vec3 =
        px.iter().map(|p| direction(p).normalize_or(glam::Vec3::Z) * (1.0 - (1.0 - p[3] / 255.0).powi(2))).sum();
    let mean = sum / 4.0;
    let d = mean.normalize_or(glam::Vec3::Z) * 127.0 + 128.0;
    // The square root, or a step of the byte would be a visible step in roughness.
    [d.x, d.y, d.z, (1.0 - (1.0 - mean.length()).max(0.0).sqrt()) * 255.0]
}

/// An image's texture.
pub(crate) struct Texture {
    texture: wgpu::Texture,
    pub view: wgpu::TextureView,
    /// No other texture's: whoever has bound this one binds anew when it changes.
    pub stamp: u64,
    /// How a face binds it (faces.rs), once one has.
    pub face: OnceLock<wgpu::BindGroup>,
    version: u64,
    side: u32,
    full: u32,
    bytes: usize,
}

/// An image on its way to the card.
struct Coming {
    image: Arc<FaceImage>,
    /// The image's level that is the texture's first.
    first: usize,
    to: Texture,
    /// The texture's level being uploaded, from the smallest, and its next row.
    next: (usize, u32),
    left: usize,
}

struct Held {
    key: ImageKey,
    whole: Option<Texture>,
    coming: Option<Coming>,
    /// The longest side it may have now.
    cap: u32,
    /// The frame in which it was let grow, while its larger image isn't here: the last one in which the source held it back.
    grows: Option<u64>,
    /// How large it looks, pixels: where it looks largest.
    px: f32,
    used: u64,
}

impl Held {
    fn newest(&self) -> Option<&Texture> {
        self.coming.as_ref().map(|c| &c.to).or(self.whole.as_ref())
    }

    fn bytes(&self) -> usize {
        let coming = self.coming.as_ref().map_or(0, |c| c.to.bytes);
        self.whole.as_ref().map_or(0, |t| t.bytes) + coming
    }

    /// Whether it isn't here yet as it should be, of at most `largest` pixels a side.
    fn open(&self, largest: u32) -> bool {
        self.coming.is_some() || self.whole.as_ref().is_none_or(|w| w.side < fitted(w.full, self.cap.min(largest)))
    }
}

/// The halvings of one frame, in one submission.
struct Halvings {
    /// How many more there may be.
    left: usize,
    copies: Option<wgpu::CommandEncoder>,
}

impl Halvings {
    fn copies(&mut self, ctx: &GpuContext) -> &mut wgpu::CommandEncoder {
        let new = || ctx.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("halve images") });
        self.copies.get_or_insert_with(new)
    }
}

/// How many of an image's pixels fall on one of the screen's, along its longest side.
fn detail(side: u32, px: f32) -> f32 {
    side as f32 / px.max(1.0)
}

/// Every image on the card. In each frame: [`Images::begin`], [`Images::want`] for each one that is drawn,
/// [`Images::settle`], and then [`Images::whole`].
#[derive(Default)]
pub(crate) struct Images {
    /// Each image keeps its place while it is held. The last place is in use.
    held: Vec<Option<Held>>,
    /// The places.
    places: BTreeMap<ImageKey, usize>,
    /// Those in use by none. The lowest is taken first, so that the list gets short again.
    free: BTreeSet<usize>,
    /// Bytes on the card, once known: by the kind of card, or as set.
    limit: Option<usize>,
    stamps: u64,
    frame: u64,
}

impl Images {
    pub fn set_limit(&mut self, bytes: usize) {
        self.limit = Some(bytes);
    }

    /// The most the images may take together, bytes [I]: a quarter of it on a card that shares the computer's memory.
    fn limit(&mut self, ctx: &GpuContext) -> usize {
        *self.limit.get_or_insert_with(|| match ctx.adapter.get_info().device_type {
            wgpu::DeviceType::DiscreteGpu => 1 << 30,
            _ => 256 << 20,
        })
    }

    /// What they take now, bytes.
    pub fn bytes(&self) -> usize {
        self.all().map(|(_, h)| h.bytes()).sum()
    }

    /// All that are held, by their places.
    fn all(&self) -> impl Iterator<Item = (usize, &Held)> {
        self.held.iter().enumerate().filter_map(|(i, h)| Some((i, h.as_ref()?)))
    }

    /// Those that are drawn in this frame.
    fn wanted(&self) -> impl Iterator<Item = (usize, &Held)> {
        self.all().filter(move |(_, h)| h.used == self.frame)
    }

    fn at(&mut self, place: usize) -> &mut Held {
        self.held[place].as_mut().expect("a place in use")
    }

    pub fn begin(&mut self, frame: u64) {
        self.frame = frame;
        for (i, place) in self.held.iter_mut().enumerate() {
            if let Some(h) = place.take_if(|h| frame - h.used > KEEP_FRAMES) {
                self.places.remove(&h.key);
                self.free.insert(i);
            }
        }
        while self.held.pop_if(|h| h.is_none()).is_some() {
            self.free.remove(&self.held.len());
        }
    }

    /// `key` is drawn in this frame, its longest side `px` pixels long on the screen. Its place, until the next frame.
    pub fn want(&mut self, key: &ImageKey, px: f32) -> usize {
        let frame = self.frame;
        if let Some(&place) = self.places.get(key) {
            let h = self.at(place);
            h.px = if h.used == frame { h.px.max(px) } else { px };
            if h.used + 1 < frame {
                // Nobody asked for it meanwhile.
                h.grows = h.grows.map(|_| frame);
            }
            h.used = frame;
            return place;
        }
        let new = Held { key: key.clone(), whole: None, coming: None, cap: LARGEST, grows: None, px, used: frame };
        let place = self.free.pop_first().unwrap_or_else(|| {
            self.held.push(None);
            self.held.len() - 1
        });
        self.held[place] = Some(new);
        self.places.insert(key.clone(), place);
        place
    }

    /// The texture of the image at `place` ([`Images::want`]), once it is whole.
    pub fn whole(&self, place: usize) -> Option<&Texture> {
        self.held.get(place)?.as_ref()?.whole.as_ref()
    }

    /// `key`'s texture, once it is whole.
    pub fn get(&self, key: &ImageKey) -> Option<&Texture> {
        self.whole(*self.places.get(key)?)
    }

    /// Takes in what is new, within the limit, and uploads up to [`UPLOAD_PER_FRAME`]: first what looks largest.
    pub fn settle(&mut self, ctx: &GpuContext, source: &dyn ImageSource) {
        source.frame();
        let largest = LARGEST.min(ctx.device.limits().max_texture_dimension_2d);
        let turn = |i: usize| (i as u64 + self.frame).is_multiple_of(ASKED_EVERY);
        let asked = self.wanted().filter(|(i, h)| h.open(largest) || turn(*i));
        let mut asked: Vec<(f32, usize)> = asked.map(|(i, h)| (h.px, i)).collect();
        asked.sort_by(|a, b| b.0.total_cmp(&a.0));
        let left = |h: &Held| h.coming.as_ref().map_or(0, |c| c.left);
        let mut waiting: usize = asked.iter().map(|(_, i)| left(self.at(*i))).sum();
        let mut halvings = Halvings { left: HALVED_A_FRAME, copies: None };
        // One waits for room: what is freed is for it, and nothing else starts or grows.
        let mut short = false;
        for &(_, i) in &asked {
            let h = self.at(i);
            let has = h.newest().map(|t| Has { version: t.version, side: t.side });
            let Some((version, image)) = source.image(&h.key, h.cap.min(largest), has) else { continue };
            // What the next frames can't upload stays with the source.
            if !short && waiting < 2 * UPLOAD_PER_FRAME {
                waiting = waiting.saturating_sub(left(h));
                short = !self.start(ctx, i, version, image, largest, &mut halvings);
                waiting += left(self.at(i));
            }
        }
        let mut room = UPLOAD_PER_FRAME;
        for &(_, i) in &asked {
            let h = self.at(i);
            if let Some(c) = &mut h.coming
                && c.upload(&ctx.queue, &mut room)
            {
                h.whole = h.coming.take().map(|c| c.to);
                h.grows = None;
            }
        }
        if !short {
            self.grow(ctx, source, &mut halvings);
        }
        if let Some(copies) = halvings.copies {
            ctx.queue.submit([copies.finish()]);
        }
    }

    /// Puts `image` on its way to `place`, and makes room for it: by halving others, or it. False if that takes more halvings
    /// than this frame has left: its room is made in part, and it is asked for again.
    fn start(
        &mut self,
        ctx: &GpuContext,
        place: usize,
        version: u64,
        image: Arc<FaceImage>,
        largest: u32,
        halvings: &mut Halvings,
    ) -> bool {
        let limit = self.limit(ctx);
        let h = self.at(place);
        h.coming = None;
        let (px, mut cap) = (h.px, h.cap.min(largest));
        loop {
            let first = image.level_within(cap);
            let side = image.level_size(first).into_iter().max().expect("two");
            let fits = self.bytes() + image.bytes_from(first) <= limit;
            let other = if fits { None } else { self.most_detailed(Some(place)) };
            match other {
                // What can't be made smaller itself takes from whoever still can.
                Some((other, d)) if d > detail(side, px) || side / 2 < SMALLEST => {
                    if halvings.left == 0 {
                        return false;
                    }
                    self.halve(ctx, other, halvings);
                }
                _ if !fits && side / 2 >= SMALLEST => cap = side / 2,
                _ => {
                    self.stamps += 1;
                    let coming = Coming::new(ctx, version, image, first, self.stamps);
                    let h = self.at(place);
                    (h.cap, h.coming) = (cap, Some(coming));
                    return true;
                }
            }
        }
    }

    /// The image with the most detail that can still be halved, but `not` this one, and how much it has.
    fn most_detailed(&self, not: Option<usize>) -> Option<(usize, f32)> {
        self.all()
            .filter(|(i, _)| Some(*i) != not)
            .filter_map(|(i, h)| Some((i, detail(h.newest().filter(|t| t.side / 2 >= SMALLEST)?.side, h.px))))
            .max_by(|a, b| a.1.total_cmp(&b.1))
    }

    /// Whether an image that is drawn is on its way to the card.
    pub fn busy(&self) -> bool {
        self.wanted().any(|(_, h)| h.coming.is_some())
    }

    /// Whether one that is drawn is still to come from `source`.
    pub fn waits(&self, ctx: &GpuContext, source: &dyn ImageSource) -> bool {
        let largest = LARGEST.min(ctx.device.limits().max_texture_dimension_2d);
        self.wanted().any(|(_, h)| h.open(largest) && source.waits(&h.key) != Waits::No)
    }

    /// Drops the image at `place` to half its size.
    fn halve(&mut self, ctx: &GpuContext, place: usize, halvings: &mut Halvings) {
        halvings.left = halvings.left.saturating_sub(1);
        self.stamps += 1;
        let stamp = self.stamps;
        let h = self.at(place);
        let Some(side) = h.newest().map(|t| t.side / 2) else { return };
        (h.cap, h.grows) = (side, None);
        if let Some(c) = h.coming.take() {
            // Begun again from the image, unless what is whole is as good.
            let as_good = h.whole.as_ref().is_some_and(|w| w.version == c.to.version && w.side >= side);
            if !as_good {
                let first = c.image.level_within(side);
                h.coming = Some(Coming::new(ctx, c.to.version, c.image, first, stamp));
            }
        } else if let Some(w) = &h.whole {
            h.whole = Some(w.half(ctx, stamp, halvings.copies(ctx)));
        }
    }

    /// Lets the image that is drawn with the least detail have its next larger size, if there is room or others have clearly
    /// more: one at a time, besides those that the source holds back.
    fn grow(&mut self, ctx: &GpuContext, source: &dyn ImageSource, halvings: &mut Halvings) {
        let frame = self.frame;
        if self.wanted().any(|(_, h)| h.coming.is_some()) {
            return;
        }
        for h in self.held.iter_mut().flatten().filter(|h| h.used == frame) {
            let Some(since) = h.grows else { continue };
            // The frames are counted from when the source has nothing more to do for it.
            match source.waits(&h.key) {
                Waits::No | Waits::Here => {}
                Waits::InLine => {
                    h.grows = Some(frame);
                    return;
                }
                Waits::HeldBack => {
                    h.grows = Some(frame);
                    continue;
                }
            }
            if frame - since <= KEEP_FRAMES {
                return;
            }
            // Its file can't be read any more: this is all there is, and it isn't asked for larger.
            h.grows = None;
            if let Some(w) = &mut h.whole {
                (w.full, h.cap) = (w.side, w.side);
            }
        }
        // The least detail first: the first that can grow does.
        let mut blurred: Vec<(f32, usize, u32, usize)> = (self.wanted())
            .filter_map(|(i, h)| {
                let w = h.whole.as_ref().filter(|w| w.side < w.full && h.grows.is_none())?;
                Some((detail(w.side, h.px), i, w.side, w.doubled()))
            })
            .collect();
        if blurred.is_empty() {
            return;
        }
        blurred.sort_by(|a, b| a.0.total_cmp(&b.0));
        let limit = self.limit(ctx);
        let taken = self.bytes();
        // At the limit most are blurred, and what the others can free is worked out once a frame, not for each.
        let mut most = self.most_detailed(None).map_or(0.0, |(_, d)| d);
        for (d, place, side, bytes) in blurred {
            let over = (taken + bytes).saturating_sub(limit);
            let above = 4.0 * d * CLEARLY;
            if over > 0 && above >= most {
                continue;
            }
            let Some(others) = self.can_free(place, above, over) else {
                most = 0.0;
                continue;
            };
            let now = others.len().min(halvings.left);
            others[..now].iter().for_each(|i| self.halve(ctx, *i, halvings));
            if now < others.len() {
                // The next frames make the rest of its room.
                return;
            }
            let h = self.at(place);
            (h.cap, h.grows) = (2 * side + 1, Some(frame));
            return;
        }
    }

    /// The images other than the one at `place` to halve so that `bytes` are free: none with less detail than `above`, those
    /// with the most first. `None` if they don't suffice.
    fn can_free(&self, place: usize, above: f32, bytes: usize) -> Option<Vec<usize>> {
        let mut free = Vec::new();
        if bytes == 0 {
            return Some(free);
        }
        let mut others: Vec<(f32, usize, usize)> = (self.all())
            .filter(|(i, _)| *i != place)
            .filter_map(|(i, h)| {
                let w = h.whole.as_ref().filter(|w| w.side / 2 >= SMALLEST)?;
                Some((detail(w.side, h.px), i, w.first()))
            })
            .filter(|(d, ..)| *d > above)
            .collect();
        others.sort_by(|a, b| b.0.total_cmp(&a.0));
        let mut left = bytes;
        for (_, i, freed) in others {
            free.push(i);
            left = left.saturating_sub(freed);
            if left == 0 {
                return Some(free);
            }
        }
        None
    }
}

impl Texture {
    fn empty(
        ctx: &GpuContext,
        [width, height]: [u32; 2],
        levels: usize,
        format: wgpu::TextureFormat,
    ) -> (wgpu::Texture, wgpu::TextureView) {
        let texture = ctx.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("image"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: levels as u32,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&Default::default());
        (texture, view)
    }

    /// Its largest level, bytes: what halving it frees.
    fn first(&self) -> usize {
        self.texture.width() as usize * self.texture.height() as usize * 4
    }

    /// The most it can take at twice its size, bytes. Where a side was odd, that is more than four times what it takes now:
    /// counted for less, it would be let grow into room that isn't there, again in every frame.
    fn doubled(&self) -> usize {
        (2 * self.texture.width() as usize + 1) * (2 * self.texture.height() as usize + 1) * 4 + self.bytes
    }

    /// All its levels but the first, copied on the card.
    fn half(&self, ctx: &GpuContext, stamp: u64, to: &mut wgpu::CommandEncoder) -> Texture {
        let (w, h) = ((self.texture.width() / 2).max(1), (self.texture.height() / 2).max(1));
        let levels = self.texture.mip_level_count() - 1;
        let (texture, view) = Texture::empty(ctx, [w, h], levels as usize, self.texture.format());
        for k in 0..levels {
            let level = |texture, mip_level| wgpu::TexelCopyTextureInfo {
                texture,
                mip_level,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            };
            let size = wgpu::Extent3d { width: (w >> k).max(1), height: (h >> k).max(1), depth_or_array_layers: 1 };
            to.copy_texture_to_texture(level(&self.texture, k + 1), level(&texture, k), size);
        }
        Texture {
            texture,
            view,
            stamp,
            face: OnceLock::new(),
            side: w.max(h),
            bytes: self.bytes - self.first(),
            version: self.version,
            full: self.full,
        }
    }
}

impl Coming {
    fn new(ctx: &GpuContext, version: u64, image: Arc<FaceImage>, first: usize, stamp: u64) -> Coming {
        let size = image.level_size(first);
        let levels = image.levels.len() - first;
        let format = match image.read {
            Read::Colour | Read::Opaque => wgpu::TextureFormat::Rgba8UnormSrgb,
            Read::Values | Read::Normal => wgpu::TextureFormat::Rgba8Unorm,
        };
        let (texture, view) = Texture::empty(ctx, size, levels, format);
        let bytes = image.bytes_from(first);
        let side = size[0].max(size[1]);
        let to = Texture { texture, view, stamp, face: OnceLock::new(), version, side, full: image.full, bytes };
        Coming { image, first, to, next: (levels - 1, 0), left: bytes }
    }

    /// Goes on uploading, by at most `room` bytes, or one row if that is more. True once it is whole.
    fn upload(&mut self, queue: &wgpu::Queue, room: &mut usize) -> bool {
        while *room > 0 {
            let (level, row) = self.next;
            let [w, h] = self.image.level_size(self.first + level);
            let pitch = w as usize * 4;
            let rows = ((*room / pitch).max(1) as u32).min(h - row);
            let (from, bytes) = (row as usize * pitch, rows as usize * pitch);
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &self.to.texture,
                    mip_level: level as u32,
                    origin: wgpu::Origin3d { x: 0, y: row, z: 0 },
                    aspect: wgpu::TextureAspect::All,
                },
                &self.image.levels[self.first + level][from..from + bytes],
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 4), rows_per_image: None },
                wgpu::Extent3d { width: w, height: rows, depth_or_array_layers: 1 },
            );
            *room = room.saturating_sub(bytes);
            self.left -= bytes;
            self.next = match (row + rows == h, level) {
                (false, _) => (level, row + rows),
                (true, 0) => return true,
                (true, _) => (level - 1, 0),
            };
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use pe_seams::Hash;

    use super::*;
    use crate::gpu::AdapterChoice;
    use crate::scene::RenderSettings;
    use crate::testing::TestRenderer;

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
        assert_eq!((small.width, small.height, small.full), (16, 4, 64));
        assert!(FaceImage::new(2, 2, vec![0; 15], 8).is_none() && FaceImage::new(0, 2, vec![], 8).is_none());
    }

    /// Black and white average to the middle of the light, not of the numbers; a clear pixel gives no colour.
    #[test]
    fn halving_averages_light() {
        let (_, p) = halved([2, 1], &[0, 0, 0, 255, 255, 255, 255, 255]);
        assert!((187..=189).contains(&p[0]) && p[3] == 255, "{p:?}");
        let (_, p) = halved([2, 1], &[255, 0, 0, 255, 0, 255, 0, 0]);
        assert_eq!(p, [255, 0, 0, 128]);
        let (_, p) = halved([2, 1], &[0, 255, 0, 0, 0, 255, 0, 0]);
        assert_eq!(p, [0, 255, 0, 0], "all clear, and the colour is kept");
        // Where the alpha says nothing, each pixel counts alike, in every level and in the average.
        let px = |k: u32| if k.is_multiple_of(2) { [255, 0, 0, 255] } else { [0, 255, 0, 0] };
        let i = FaceImage::read(4, 4, (0..16).flat_map(px).collect(), 2048, Read::Opaque).unwrap();
        for l in &i.levels[1..] {
            assert!(l.chunks(4).all(|p| p[0].abs_diff(188) <= 1 && p[1].abs_diff(188) <= 1 && p[3] == 255), "{l:?}");
        }
        let c = i.average().expect("it isn't clear");
        assert!((c[0] - 0.5).abs() < 0.01 && (c[1] - 0.5).abs() < 0.01, "{c:?}");
    }

    /// Directions stay one long in every level, and where they differed the alpha says how much. Numbers are averaged as
    /// they are.
    #[test]
    fn smaller_levels_of_directions_and_of_numbers() {
        // Two that lean 53 degrees to the left and to the right: their mean is 0.6 long and straight up.
        let lean = |x: u32| if x.is_multiple_of(2) { [230, 128, 204, 7] } else { [26, 128, 204, 7] };
        let i = FaceImage::read(4, 4, (0..16).flat_map(lean).collect(), 2048, Read::Normal).unwrap();
        assert!(i.rgba().chunks(4).all(|p| p[3] == 255), "the file's own alpha counts for nothing");
        for k in 1..3 {
            for p in i.levels[k].chunks(4) {
                assert!(p[0].abs_diff(128) <= 1 && p[1] == 128 && p[2] >= 254, "{p:?}");
                let length = 1.0 - (1.0 - f32::from(p[3]) / 255.0).powi(2);
                assert!((length - 0.6).abs() < 0.02, "level {k}: {length}");
            }
        }
        let flat = FaceImage::read(4, 4, [128, 128, 255, 255].repeat(16), 2048, Read::Normal).unwrap();
        assert!((0..3).all(|k| flat.levels[k].chunks(4).all(|p| p == [128, 128, 255, 255])));
        let half = |x: u32| if x.is_multiple_of(2) { [0, 0, 100, 255] } else { [255, 0, 100, 0] };
        let i = FaceImage::read(4, 4, (0..16).flat_map(half).collect(), 2048, Read::Values).unwrap();
        assert!(i.levels[1].chunks(4).all(|p| p == [128, 0, 100, 128]));
    }

    /// Of all of the picture, whatever its size, and by how much of each pixel there is.
    #[test]
    fn an_average_is_of_the_whole_picture() {
        let half = |k: u32| if k % 8 < 4 { [255, 0, 51, 0] } else { [0, 0, 51, 0] };
        let i = FaceImage::read(8, 8, (0..64).flat_map(half).collect(), 2048, Read::Values).unwrap();
        assert_eq!(i.average(), Some([0.5, 0.0, 0.2]), "numbers as they are, whatever the alpha");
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

    /// Images of any size a test names, read as pe-app reads them: with a new version when it says so.
    #[derive(Default)]
    struct Files {
        sides: BTreeMap<ImageKey, u32>,
        version: u64,
        reads: Mutex<Vec<(ImageKey, u32)>>,
        /// Those of which nothing larger is read for now.
        held_back: Vec<ImageKey>,
        /// Those that are still to be read.
        in_line: Vec<ImageKey>,
        /// Those that are ready since the last frame.
        ready: Vec<ImageKey>,
        asked: std::sync::atomic::AtomicUsize,
        frames: std::sync::atomic::AtomicU64,
    }

    impl ImageSource for Files {
        fn frame(&self) {
            self.frames.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }

        fn image(&self, key: &ImageKey, side: u32, has: Option<Has>) -> Option<(u64, Arc<FaceImage>)> {
            self.asked.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let full = *self.sides.get(key)?;
            let gives = fitted(full, side);
            if has.is_some_and(|h| h.version == self.version && h.side >= gives) {
                return None;
            }
            if has.is_some() && self.waits(key) != Waits::No {
                return None;
            }
            self.reads.lock().unwrap().push((key.clone(), gives));
            let px = vec![90; full as usize * full as usize * 4];
            Some((self.version, Arc::new(FaceImage::new(full, full, px, side).unwrap())))
        }

        fn waits(&self, key: &ImageKey) -> Waits {
            match key {
                k if self.held_back.contains(k) => Waits::HeldBack,
                k if self.in_line.contains(k) => Waits::InLine,
                k if self.ready.contains(k) => Waits::Here,
                _ => Waits::No,
            }
        }
    }

    fn key(k: u8) -> ImageKey {
        ImageKey::File(BlobRef(Hash([k; 32])), Read::Colour)
    }

    struct Store {
        images: Images,
        files: Files,
        frame: u64,
        /// Whose device they are on.
        on: TestRenderer,
    }

    impl Store {
        /// With room for `mb` megabytes, and a file for each side.
        #[track_caller]
        fn new(mb: f64, sides: &[u32]) -> Option<Store> {
            let on = TestRenderer::new(AdapterChoice::SoftwareOnly, RenderSettings::default())?;
            let mut images = Images::default();
            images.set_limit((mb * f64::from(1 << 20)) as usize);
            let sides = sides.iter().enumerate().map(|(k, s)| (key(k as u8), *s)).collect();
            Some(Store { images, files: Files { sides, ..Files::default() }, frame: 0, on })
        }

        /// `frames` frames in which each of `drawn` looks that many pixels large. It never holds more than its limit.
        #[track_caller]
        fn run(&mut self, frames: u32, drawn: &[(u8, f32)]) {
            for _ in 0..frames {
                self.frame += 1;
                self.images.begin(self.frame);
                for (k, px) in drawn {
                    self.images.want(&key(*k), *px);
                }
                self.images.settle(self.on.context(), &self.files);
                assert!(self.images.bytes() <= self.images.limit.unwrap(), "over its limit");
            }
        }

        /// The sides of the first `n` files' textures, 0 where there is none.
        fn sides(&self, n: u8) -> Vec<u32> {
            (0..n).map(|k| self.images.get(&key(k)).map_or(0, |t| t.side)).collect()
        }
    }

    /// Four pictures of 512 take 5.3 MB. With room for 2.8, those that look small are halved and the one that looks large
    /// isn't; nothing is read again for it, and nothing disappears.
    #[test]
    fn past_the_limit_what_looks_small_loses_detail() {
        let Some(mut s) = Store::new(2.8, &[512; 4]) else { return };
        s.run(8, &[(0, 900.0), (1, 60.0), (2, 200.0), (3, 90.0)]);
        let sides = s.sides(4);
        assert_eq!(sides[0], 512, "{sides:?}");
        assert!(sides[1] <= sides[3] && sides[3] <= sides[2] && sides[2] <= 256 && sides[1] >= SMALLEST, "{sides:?}");
        let reads = |k| s.files.reads.lock().unwrap().iter().filter(|r| r.0 == key(k)).count();
        assert_eq!((reads(0), reads(2)), (1, 1), "halving reads nothing");
    }

    /// Many small ones among a few that look large: the limit holds, though the small ones have more detail than they need
    /// even at their smallest.
    #[test]
    fn many_small_images_keep_to_the_limit() {
        let Some(mut s) = Store::new(1.5, &[256; 40]) else { return };
        let drawn: Vec<(u8, f32)> = (0..40).map(|k| (k, if k < 8 { 400.0 } else { 4.0 })).collect();
        // `run` checks the limit in every frame.
        s.run(60, &drawn);
        assert!(s.sides(40).iter().all(|n| *n >= SMALLEST), "{:?}", s.sides(40));
    }

    /// A large picture comes among 200 small ones at the limit. Its room takes 72 halvings: they are spread over frames, and
    /// what they free isn't given to others meanwhile.
    #[test]
    fn a_large_new_image_waits_for_its_room() {
        let mut files = vec![128; 200];
        files.push(1024);
        let Some(mut s) = Store::new(17.5, &files) else { return };
        let mut drawn: Vec<(u8, f32)> = (0..200).map(|k| (k, 20.0)).collect();
        s.run(12, &drawn);
        assert_eq!(s.sides(200), [128; 200]);
        drawn.push((200, 1000.0));
        let mut frames = 0;
        while s.sides(201)[200] == 0 {
            let before = s.sides(200);
            s.run(1, &drawn);
            let halved = before.iter().zip(s.sides(200)).filter(|(a, b)| *a != b).count();
            // The number itself: compared with the constant, any would do.
            assert!(halved <= 16, "{halved} in one frame");
            assert!(before.iter().zip(s.sides(200)).all(|(a, b)| b <= *a && b >= SMALLEST), "one grew");
            frames += 1;
            assert!(frames < 30, "it never comes");
        }
        assert_eq!(s.sides(201)[200], 1024, "whole, for how large it looks");
    }

    /// What is out of view for a while keeps its size, and so does the rest, whichever way the player looks.
    #[test]
    fn turning_round_changes_no_size() {
        let Some(mut s) = Store::new(2.8, &[512; 4]) else { return };
        let all = [(0, 900.0), (1, 60.0), (2, 200.0), (3, 90.0)];
        s.run(30, &all);
        let (before, reads) = (s.sides(4), s.files.reads.lock().unwrap().len());
        s.run(100, &all[..2]);
        s.run(100, &all[2..]);
        s.run(30, &all);
        assert_eq!((s.sides(4), s.files.reads.lock().unwrap().len()), (before, reads));
    }

    /// The player walks from one picture to another: the detail follows, once, and doesn't go to and fro where both look
    /// alike.
    #[test]
    fn detail_follows_the_player() {
        let Some(mut s) = Store::new(2.1, &[512; 2]) else { return };
        s.run(20, &[(0, 900.0), (1, 60.0)]);
        assert_eq!(s.sides(2)[0], 512);
        assert!(s.sides(2)[1] < 512);
        s.run(20, &[(0, 60.0), (1, 900.0)]);
        assert!(s.sides(2)[0] < 512);
        assert_eq!(s.sides(2)[1], 512);
        let (before, reads) = (s.sides(2), s.files.reads.lock().unwrap().len());
        for k in 0..50 {
            s.run(1, &[(0, 300.0 + (k % 2) as f32 * 60.0), (1, 330.0)]);
        }
        assert_eq!((s.sides(2), s.files.reads.lock().unwrap().len()), (before, reads), "they take turns");
    }

    /// With room again, what was made smaller comes back whole, and the smaller one is there until then.
    #[test]
    fn with_room_again_all_detail_comes_back() {
        // 300 is halved to 150 and 75, and an odd size comes back too.
        let Some(mut s) = Store::new(0.3, &[300, 301]) else { return };
        s.run(10, &[(0, 100.0), (1, 100.0)]);
        assert!(s.sides(2).iter().all(|n| (75..=150).contains(n)), "{:?}", s.sides(2));
        s.images.set_limit(64 << 20);
        for _ in 0..12 {
            s.run(1, &[(0, 100.0), (1, 100.0)]);
            assert!(s.sides(2).iter().all(|n| *n >= 75), "one is gone: {:?}", s.sides(2));
        }
        assert_eq!(s.sides(2), [300, 301]);
    }

    /// While the source holds one back, however long, the others get their detail, and it gets its own afterwards. One the
    /// source doesn't answer for is as good as it gets.
    #[test]
    fn one_that_is_held_back_comes_back_whole_later() {
        let Some(mut s) = Store::new(0.3, &[300, 301, 302]) else { return };
        let all = [(0, 900.0), (1, 100.0), (2, 100.0)];
        s.run(12, &all);
        let small = s.sides(3);
        assert!(small[1..].iter().all(|n| (75..=151).contains(n)), "{small:?}");
        s.images.set_limit(64 << 20);
        s.files.held_back = vec![key(1), key(2)];
        s.run(KEEP_FRAMES as u32 + 50, &all);
        assert_eq!(s.sides(3), [300, small[1], small[2]]);
        s.files.held_back = vec![key(2)];
        s.run(12, &all);
        assert_eq!(s.sides(3), [300, 301, small[2]], "the third is still held back");
        s.files.held_back.clear();
        s.run(12, &all);
        assert_eq!(s.sides(3), [300, 301, 302]);
    }

    /// The source has many others to read first: however long that takes, it gets its detail afterwards. Nothing else is
    /// asked to grow meanwhile, since the line would only get longer.
    #[test]
    fn one_whose_file_is_still_in_line_isn_t_given_up() {
        let Some(mut s) = Store::new(0.3, &[300, 301]) else { return };
        let all = [(0, 900.0), (1, 800.0)];
        s.run(12, &all);
        let small = s.sides(2);
        assert!(small.iter().all(|n| (75..=151).contains(n)), "{small:?}");
        s.images.set_limit(64 << 20);
        s.files.in_line = vec![key(0), key(1)];
        s.run(KEEP_FRAMES as u32 + 50, &all);
        assert_eq!(s.sides(2), small);
        assert_eq!(s.images.all().filter(|(_, h)| h.grows.is_some()).count(), 1, "one at a time");
        s.files.in_line.clear();
        s.run(12, &all);
        assert_eq!(s.sides(2), [300, 301]);
    }

    /// An image of an odd size takes more than four times its half. With room for four times but not for that, it stays as it
    /// is: it isn't let grow and put back, frame after frame.
    #[test]
    fn an_odd_image_that_doesn_t_fit_is_left_alone() {
        let Some(mut s) = Store::new(0.3, &[301]) else { return };
        s.run(6, &[(0, 400.0)]);
        assert_eq!(s.sides(1), [150]);
        let seen = |s: &Store| (s.images.get(&key(0)).unwrap().stamp, s.files.reads.lock().unwrap().len());
        let before = seen(&s);
        // It takes 119,680 bytes now, and 482,084 at full size: both are here until the larger is whole.
        s.images.set_limit(600_000);
        s.run(60, &[(0, 400.0)]);
        assert_eq!((s.sides(1), seen(&s)), (vec![150], before));
        s.images.set_limit(119_680 + 482_084);
        s.run(6, &[(0, 400.0)]);
        assert_eq!(s.sides(1), [301], "with room it grows");
    }

    /// An image that shows something else gets a new texture under a new stamp, and the old one is drawn until it is whole.
    #[test]
    fn a_new_version_takes_the_old_one_s_place() {
        let Some(mut s) = Store::new(64.0, &[1024]) else { return };
        s.run(3, &[(0, 500.0)]);
        let stamp = |s: &Store| s.images.get(&key(0)).expect("drawn").stamp;
        let old = stamp(&s);
        s.run(3, &[(0, 500.0)]);
        assert_eq!(stamp(&s), old);
        s.files.version = 1;
        // Asked for when it is its turn; 5.3 MB are two frames more.
        let mut frames = 0;
        while stamp(&s) == old {
            s.run(1, &[(0, 500.0)]);
            frames += 1;
            assert!(frames <= ASKED_EVERY + 1, "it still shows the old one");
        }
        assert!(frames >= 2, "drawn before it was whole");
    }

    /// What a picture is taken of waits for the images that are still to be read, also for those held back: but not for one
    /// that is as it should be, nor for one that isn't here.
    #[test]
    fn an_image_that_is_still_to_be_read_is_waited_for() {
        let Some(mut s) = Store::new(64.0, &[256]) else { return };
        let waits = |s: &Store| s.images.waits(s.on.context(), &s.files);
        s.run(3, &[(0, 500.0), (9, 500.0)]);
        assert!(!waits(&s), "one is whole, and the other isn't here");
        s.files.held_back = vec![key(0), key(9)];
        assert!(waits(&s));
        s.files.held_back = vec![key(0)];
        assert!(!waits(&s), "that one is whole");
        s.files.in_line = vec![key(9)];
        assert!(waits(&s));
        // It is read while the frame is still being drawn: the picture lacks it, and the next ones bring it.
        (s.files.in_line, s.files.ready) = (vec![], vec![key(9)]);
        assert!(waits(&s));
        s.files.sides.insert(key(9), 128);
        s.run(2, &[(0, 500.0), (9, 500.0)]);
        assert_eq!((waits(&s), s.images.get(&key(9)).map(|t| t.side)), (false, Some(128)));
        s.run(1, &[(0, 500.0)]);
        assert!(!waits(&s), "it isn't drawn any more");
        assert_eq!(s.files.frames.load(std::sync::atomic::Ordering::Relaxed), s.frame, "its source counts the frames");
    }

    /// Images that are as they should be cost their source next to nothing: each is asked for in its turn.
    #[test]
    fn at_rest_only_a_few_are_asked_for() {
        let Some(mut s) = Store::new(64.0, &[64; 200]) else { return };
        let drawn: Vec<(u8, f32)> = (0..200).map(|k| (k, 50.0)).collect();
        s.run(4, &drawn);
        assert!(s.sides(200).iter().all(|n| *n == 64));
        let asked = |s: &Store| s.files.asked.load(std::sync::atomic::Ordering::Relaxed);
        let before = asked(&s);
        s.run(1, &drawn);
        assert!(asked(&s) - before <= 13, "{} in one frame", asked(&s) - before);
        s.run(ASKED_EVERY as u32 - 1, &drawn);
        assert_eq!(asked(&s) - before, 200, "each once");
    }

    /// One nothing draws any more is let go, and so is its place: at the end of the list at once, before that to the next.
    #[test]
    fn what_isn_t_drawn_goes_after_a_while() {
        let Some(mut s) = Store::new(64.0, &[64; 4]) else { return };
        s.run(1, &[(0, 50.0), (1, 50.0), (2, 50.0)]);
        s.run(KEEP_FRAMES as u32, &[(1, 50.0)]);
        assert_eq!(s.sides(3), [64; 3]);
        s.run(1, &[(1, 50.0)]);
        assert_eq!((s.sides(3), s.images.held.len()), (vec![0, 64, 0], 2));
        s.run(1, &[(1, 50.0), (3, 50.0)]);
        assert_eq!((s.sides(4), s.images.held.len()), (vec![0, 64, 0, 64], 2));
    }
}
