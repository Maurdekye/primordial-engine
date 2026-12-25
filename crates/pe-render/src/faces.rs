//! What objects show on a flat face of theirs (render.md 6, "Faces"): pictures, and the cards files are drawn as.
//!
//! - **In the world, not over it:** a face is lit, fogged and hidden like the object it is on, unlike an overlay.
//! - **Where the images come from:** a [`FaceSource`] the app gives the renderer, which reads and decodes files on a
//!   thread of its own. A face it has no image for yet isn't drawn: the object is, without it. The images are held on the
//!   graphics card with all others (images.rs).

use std::sync::Arc;

use pe_seams::{BlobRef, Face, MemberKey, Shows, ViewObject};

pub use crate::images::{
    AVERAGED, FaceImage, Has, ImageKey, ImageSource, LARGEST, Read, UPLOAD_PER_FRAME, Waits, fitted,
};
use crate::images::{Images, Texture};
use crate::menu::Canvas;
use crate::pose::WorldPose;

/// How far a face stands off its object's surface, metres, so the two never flicker through each other.
pub(crate) const STAND_OFF: f64 = 0.0005;

/// Where the renderer gets a face's image from. Asked every frame for every face that may be seen, on the render thread, so
/// it never blocks; it may give another image later (a pressed button's, say).
pub trait FaceSource: ImageSource {
    /// The image it shows: `None` if nothing is to be drawn there.
    fn face(&self, face: &Face) -> Option<ImageKey>;

    /// What is drawn in its place for as long as the renderer hasn't got that image whole. Asked only then.
    fn until(&self, _face: &Face) -> Option<ImageKey> {
        None
    }

    /// The average colour of what a face far away shows, linear: `None` if it shows nothing yet or is mostly see-through.
    /// It says nothing of the image being needed. Asked now and then for every far face.
    fn average(&self, face: &Face) -> Option<[f32; 3]>;

    /// Whether the player hides who made a material: its values are drawn alone, without its images (materials.rs).
    fn hides(&self, _by: &MemberKey) -> bool {
        false
    }

    /// The average of a material's image ([`FaceImage::average`]), as [`FaceSource::average`].
    fn average_of(&self, _file: &BlobRef, _read: Read) -> Option<[f32; 3]> {
        None
    }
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

/// A face with its thing's fade (instances.rs, `Instance::params`' third).
pub(crate) type Fading<'a> = (&'a FaceItem, f32);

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

/// The faces' side of the renderer: how the images they show are bound.
pub(crate) struct FaceGpu {
    bgl: wgpu::BindGroupLayout,
    pub(crate) layout: wgpu::PipelineLayout,
    sampler: wgpu::Sampler,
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
        FaceGpu { bgl, layout, sampler, source: None }
    }

    /// Wants the image of each face, `px` pixels long on the screen, and what stands in for one that isn't here. Those that
    /// show something, with the places of both, for [`FaceGpu::shown`].
    pub(crate) fn want<'a>(
        &self,
        images: &mut Images,
        faces: impl Iterator<Item = Fading<'a>>,
        px: impl Fn(&FaceItem) -> f32,
    ) -> Vec<([Option<usize>; 2], Fading<'a>)> {
        let Some(source) = &self.source else { return Vec::new() };
        let mut out = Vec::new();
        for (f, fades) in faces {
            let Some(image) = source.face(&f.face) else { continue };
            let px = px(f);
            let image = images.want(&image, px);
            let missing = images.whole(image).is_none();
            let until = missing.then(|| source.until(&f.face)).flatten().map(|k| images.want(&k, px));
            out.push(([Some(image), until], (f, fades)));
        }
        out
    }

    /// The faces that can be drawn now, each with the place of the image it is drawn with ([`FaceGpu::bind`]).
    pub(crate) fn shown<'a>(
        &self,
        device: &wgpu::Device,
        images: &Images,
        faces: Vec<([Option<usize>; 2], Fading<'a>)>,
    ) -> Vec<(usize, Fading<'a>)> {
        let drawn = faces.into_iter().filter_map(|(places, f)| {
            let (place, t) = places.into_iter().flatten().find_map(|p| Some((p, images.whole(p)?)))?;
            t.face.get_or_init(|| self.binding(device, t));
            Some((place, f))
        });
        drawn.collect()
    }

    fn binding(&self, device: &wgpu::Device, t: &Texture) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("face"),
            layout: &self.bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&t.view) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.sampler) },
            ],
        })
    }

    /// The image at a place [`FaceGpu::shown`] gave, as a face binds it.
    pub(crate) fn bind(images: &Images, place: usize) -> &wgpu::BindGroup {
        images.whole(place).and_then(|t| t.face.get()).expect("shown in this frame")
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
