//! Menus (render.md 8.2): flat panels of buttons in the world, aimed at with a pointer's ray. Pure CPU: a panel's
//! image, where its buttons are, which button a ray hits, and the ray and cursor that show the aim. The caller (pe-app)
//! owns what the buttons do, where the panels sit, and puts them in `Scene::overlays`.
//!
//! - **The look:** the armillary dash uses transparent panels with straight gold guides. Other panels keep a dark
//!   frosted veil edged in gold. Both use warm chalk text and gold highlights for hover and press.
//! - **A panel** keeps its plain image. Hover, press and text edits repaint individual rows until the layout changes.
//! - **Hit-testing** is in the panel's own plane: its quad lies in the pose's XY plane, facing +Z (`Overlay`). A ray
//!   hits only from the front.

use std::sync::Arc;

use ab_glyph::{Font, PxScale, ScaleFont, point};
use glam::{DQuat, DVec3};
use pe_seams::Pos;

use crate::labels::{font, text_width};
use crate::pose::{WorldPose, offset_vec};
use crate::scene::{Overlay, OverlayImage};

/// A panel's width in pixels; its height follows from its rows.
pub const PANEL_PX: u32 = 480;
/// The width multiplier of a dashboard page.
pub const DASH_WIDTH: u32 = 2;
/// Metres per pixel at a rig scale of 1: a panel is 0.36 m wide.
pub const METRES_PER_PX: f64 = 0.00075;
const TEXT_PX: f32 = 30.0;
const ROW_PX: u32 = 64;
const LINE_PX: u32 = 40;
const MARGIN_PX: u32 = 16;
pub(crate) const GAP_PX: u32 = 10;

/// One button: its caller's id, its label, and whether it can be pressed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Button {
    pub id: u32,
    pub label: String,
    pub enabled: bool,
}

impl Button {
    pub fn new(id: u32, label: impl Into<String>) -> Button {
        Button { id, label: label.into(), enabled: true }
    }
}

/// What a panel shows: an optional title, its buttons, then lines of text (a status, a code).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PanelSpec {
    /// The lines start at the left edge instead of being centred (the Index's fields).
    pub left: bool,
    pub title: Option<String>,
    pub buttons: Vec<Button>,
    pub lines: Vec<String>,
}

/// A panel's layout in pixels: each button's rectangle (left, top, right, bottom), and the image's size.
#[derive(Clone, Debug, PartialEq)]
pub struct Layout {
    pub size: [u32; 2],
    pub title: Option<[u32; 4]>,
    pub buttons: Vec<[u32; 4]>,
    pub lines: Vec<[u32; 4]>,
}

/// Where everything goes, top to bottom.
pub fn layout(spec: &PanelSpec) -> Layout {
    layout_at_width(spec, PANEL_PX)
}

fn layout_at_width(spec: &PanelSpec, w: u32) -> Layout {
    let mut y = MARGIN_PX;
    let row = |y: &mut u32, h: u32| {
        let r = [MARGIN_PX, *y, w - MARGIN_PX, *y + h];
        *y += h + GAP_PX;
        r
    };
    let title = spec.title.as_ref().map(|_| row(&mut y, if w == DASH_WIDTH * PANEL_PX { 72 } else { LINE_PX }));
    let buttons = spec.buttons.iter().map(|_| row(&mut y, ROW_PX)).collect();
    let lines = spec.lines.iter().map(|_| row(&mut y, LINE_PX)).collect();
    let h = (y - GAP_PX + MARGIN_PX).max(2 * MARGIN_PX);
    Layout { size: [w, h], title, buttons, lines }
}

/// The colours, linear RGB (the approved mock-ups' sRGB: gold #F5D27A, chalk #F2E9D8, ink #17283C, veil #0D1724).
pub(crate) const GOLD: [f32; 3] = [0.913, 0.645, 0.194];
pub(crate) const CHALK: [f32; 3] = [0.888, 0.815, 0.687];
pub(crate) const INK: [f32; 3] = [0.0086, 0.0212, 0.0451];
pub(crate) const VEIL: ([f32; 3], f32) = ([0.004, 0.0086, 0.0176], 0.86);
const BUTTON: ([f32; 3], f32) = (INK, 0.9);
const HOVER: f32 = 0.16;
const PRESSED: f32 = 0.38;
const TEXT: [f32; 3] = CHALK;
const DIM: [f32; 3] = [0.20, 0.19, 0.17];
pub(crate) const DASH_DIM: [f32; 3] = [0.50, 0.46, 0.39];

/// A line's text colour (pe-app's lag readout, render.md 8.2): the panel's own text colour, or a traffic light for
/// how good a value is. Linear RGB, as the canvas takes it; distinct from the inspector's purple and the agents' teal.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tone {
    #[default]
    Plain,
    Good,
    Fair,
    Bad,
}

impl Tone {
    pub fn rgb(self) -> [f32; 3] {
        match self {
            Tone::Plain => TEXT,
            Tone::Good => [0.10, 0.78, 0.16],
            Tone::Fair => [0.95, 0.76, 0.05],
            // Lifted from 0.09/0.06 for contrast on the veil, about 7:1: small saturated red smears in a headset's
            // lenses (@gnosarium-ux's L1).
            Tone::Bad => [0.95, 0.22, 0.16],
        }
    }
}

/// The panel's image with `hover` and `pressed` (button ids) shown.
pub fn render(spec: &PanelSpec, hover: Option<u32>, pressed: Option<u32>) -> OverlayImage {
    render_toned(spec, &[], hover, pressed)
}

/// As [`render`], each line `i` in `tones[i]`'s colour ([`Tone::Plain`] past the end).
pub fn render_toned(spec: &PanelSpec, tones: &[Tone], hover: Option<u32>, pressed: Option<u32>) -> OverlayImage {
    render_at_width(spec, tones, hover, pressed, PANEL_PX)
}

fn render_at_width(
    spec: &PanelSpec,
    tones: &[Tone],
    hover: Option<u32>,
    pressed: Option<u32>,
    width: u32,
) -> OverlayImage {
    let l = layout_at_width(spec, width);
    let mut c = panel_frame(&l);
    paint_panel(&mut c, &l, spec, tones, hover, pressed);
    c.image()
}

fn panel_frame(l: &Layout) -> Canvas {
    let mut c = Canvas::new(l.size);
    let (w, h) = (l.size[0] as f32, l.size[1] as f32);
    if l.size[0] == DASH_WIDTH * PANEL_PX {
        c.reading_plate();
    } else {
        c.fill([0, 0, l.size[0], l.size[1]], VEIL.0, VEIL.1);
        c.outline([1.5, 1.5, w - 1.5, h - 1.5], 1.6, GOLD, 0.85);
    }
    if let Some(r) = l.title {
        let y = r[3] as f32 + GAP_PX as f32 / 2.0;
        c.stroke(&[[r[0] as f32, y], [r[2] as f32, y]], false, 1.2, GOLD, 0.6);
    }
    c
}

fn paint_panel(c: &mut Canvas, l: &Layout, spec: &PanelSpec, tones: &[Tone], hover: Option<u32>, pressed: Option<u32>) {
    if let (Some(t), Some(r)) = (&spec.title, l.title) {
        title(c, r, t);
    }
    for (b, &r) in spec.buttons.iter().zip(&l.buttons) {
        button(c, r, b, hover, pressed);
    }
    for (i, (t, &r)) in spec.lines.iter().zip(&l.lines).enumerate() {
        line(c, r, t, spec.left, tones.get(i).copied().unwrap_or_default());
    }
}

fn title(c: &mut Canvas, r: [u32; 4], t: &str) {
    c.text_centred(r, t, if c.outlined_text { 60. } else { TEXT_PX }, GOLD);
}

fn button(c: &mut Canvas, r: [u32; 4], b: &Button, hover: Option<u32>, pressed: Option<u32>) {
    if !c.outlined_text {
        c.fill(r, BUTTON.0, BUTTON.1);
    }
    let glow = if !b.enabled {
        0.0
    } else if pressed == Some(b.id) {
        PRESSED
    } else if hover == Some(b.id) {
        HOVER
    } else {
        0.0
    };
    if glow > 0.0 {
        c.fill(r, GOLD, glow);
    }
    let edge = [r[0] as f32 + 0.5, r[1] as f32 + 0.5, r[2] as f32 - 0.5, r[3] as f32 - 0.5];
    if c.outlined_text {
        c.guides(r, b.enabled, glow);
    } else {
        c.outline(edge, 1.2, GOLD, if b.enabled { 0.45 } else { 0.15 });
    }
    let muted = if c.outlined_text { DASH_DIM } else { DIM };
    c.text_centred(r, &b.label, if c.outlined_text { 50. } else { TEXT_PX }, if b.enabled { TEXT } else { muted });
}

fn line(c: &mut Canvas, r: [u32; 4], t: &str, left: bool, tone: Tone) {
    let caption = if c.outlined_text { 38. } else { TEXT_PX * 0.8 };
    let rgb = tone.rgb();
    if left {
        c.text_left(r, t, caption, rgb);
    } else {
        c.text_centred(r, t, caption, rgb);
    }
}

/// The text size of [`lettering`], and its rows' height, in pixels.
pub const LETTERING_PX: f32 = 44.0;
const LETTERING_ROW_PX: u32 = 60;

/// Lines of text alone in the dash's lettering, with nothing behind them (the user, 2026-12-19: no background panels):
/// light, with a dark contour and a soft shadow, so they read on a bright world as on a dark one.
pub fn lettering(lines: &[String]) -> OverlayImage {
    let widest = lines.iter().map(|l| text_width(l, LETTERING_PX)).fold(0.0, f32::max);
    let w = widest.ceil() as u32 + 2 * (GAP_PX + MARGIN_PX);
    let mut c = Canvas::instrument([w, (LETTERING_ROW_PX * lines.len() as u32).max(1)]);
    for (i, l) in lines.iter().enumerate() {
        let top = LETTERING_ROW_PX * i as u32;
        c.text_centred([0, top, w, top + LETTERING_ROW_PX], l, LETTERING_PX, TEXT);
    }
    c.image()
}

/// The button at a point of the panel (`uv`: 0..1 across from the left, 0..1 down from the top), if any. A disabled
/// button is never hit.
pub fn button_at(spec: &PanelSpec, uv: [f64; 2]) -> Option<u32> {
    button_at_width(spec, uv, PANEL_PX)
}

fn button_at_width(spec: &PanelSpec, uv: [f64; 2], width: u32) -> Option<u32> {
    let l = layout_at_width(spec, width);
    let (x, y) = (uv[0] * l.size[0] as f64, uv[1] * l.size[1] as f64);
    spec.buttons.iter().zip(&l.buttons).find_map(|(b, r)| {
        let inside = x >= r[0] as f64 && x < r[2] as f64 && y >= r[1] as f64 && y < r[3] as f64;
        (inside && b.enabled).then_some(b.id)
    })
}

/// The unhighlighted image outlives the bounded hover cache. Keep the frame underneath
/// in linear colour so a fresh draw never blends over old lettering or rounded sRGB.
#[derive(Clone, Debug)]
struct PanelBase {
    spec: PanelSpec,
    tones: Vec<Tone>,
    layout: Layout,
    frame: Canvas,
    plain: Arc<OverlayImage>,
}

impl PanelBase {
    fn new(layout: Layout, spec: &PanelSpec, tones: &[Tone]) -> Self {
        let frame = panel_frame(&layout);
        let mut c = frame.clone();
        paint_panel(&mut c, &layout, spec, tones, None, None);
        Self { spec: spec.clone(), tones: tones.to_vec(), layout, frame, plain: Arc::new(c.image()) }
    }

    fn update(&mut self, spec: &PanelSpec, tones: &[Tone]) {
        let (l, old, old_tones) = (&self.layout, &self.spec, &self.tones);
        let image = Arc::make_mut(&mut self.plain);
        if old.title != spec.title
            && let (Some(t), Some(r)) = (&spec.title, l.title)
        {
            self.frame.patch(image, r, |c| title(c, r, t));
        }
        for ((before, b), &r) in old.buttons.iter().zip(&spec.buttons).zip(&l.buttons) {
            if before != b {
                self.frame.patch(image, r, |c| button(c, r, b, None, None));
            }
        }
        for (i, (t, &r)) in spec.lines.iter().zip(&l.lines).enumerate() {
            if old.lines[i] != *t || old.left != spec.left || old_tones.get(i) != tones.get(i) {
                self.frame.patch(image, r, |c| line(c, r, t, spec.left, tones.get(i).copied().unwrap_or_default()));
            }
        }
        self.spec.clone_from(spec);
        self.tones.clear();
        self.tones.extend_from_slice(tones);
    }

    fn highlight(&mut self, hover: Option<u32>, pressed: Option<u32>) -> Arc<OverlayImage> {
        let (l, spec) = (&self.layout, &self.spec);
        let mut image = self.plain.clone();
        for (b, &r) in spec.buttons.iter().zip(&l.buttons) {
            if b.enabled && (hover == Some(b.id) || pressed == Some(b.id)) {
                self.frame.patch(Arc::make_mut(&mut image), r, |c| button(c, r, b, hover, pressed));
            }
        }
        image
    }
}

/// A panel image as made for one hover and press of the cached content.
type Cached = (Option<u32>, Option<u32>, Arc<OverlayImage>);

/// The hover and press states a panel keeps images of, for one content: a pointer moving across the buttons and back
/// draws each state once.
const CACHED_STATES: usize = 16;

/// A panel in the world: its content, where it sits, and its images, made once per content and hover and press.
#[derive(Clone, Debug)]
pub struct MenuPanel {
    pub spec: PanelSpec,
    /// The panel's centre and orientation (its face toward +Z).
    pub pose: WorldPose,
    /// The rig's scale: the panel is `METRES_PER_PX` per pixel times this.
    pub scale: f64,
    /// Each line's colour ([`render_toned`]); none means the panel's text colour.
    pub tones: Vec<Tone>,
    /// The content the images were made for, and the images, newest last.
    base: Option<PanelBase>,
    cache: Vec<Cached>,
    width: u32,
}

impl MenuPanel {
    pub fn new(spec: PanelSpec, pose: WorldPose, scale: f64) -> MenuPanel {
        Self::at_width(spec, pose, scale, PANEL_PX)
    }

    pub(crate) fn dashboard(spec: PanelSpec, pose: WorldPose, scale: f64) -> MenuPanel {
        Self::at_width(spec, pose, scale, DASH_WIDTH * PANEL_PX)
    }

    fn at_width(spec: PanelSpec, pose: WorldPose, scale: f64, width: u32) -> MenuPanel {
        MenuPanel { spec, pose, scale, tones: Vec::new(), base: None, cache: Vec::new(), width }
    }

    pub(crate) fn layout(&self) -> Layout {
        layout_at_width(&self.spec, self.width)
    }

    /// Its size in metres.
    pub fn size(&self) -> [f64; 2] {
        let l = self.layout();
        [l.size[0] as f64 * METRES_PER_PX * self.scale, l.size[1] as f64 * METRES_PER_PX * self.scale]
    }

    /// The overlay this frame, with `hover` and `pressed` shown.
    pub fn overlay(&mut self, hover: Option<u32>, pressed: Option<u32>) -> Overlay {
        if self.base.as_ref().is_none_or(|b| b.spec != self.spec || b.tones != self.tones) {
            self.cache.clear();
            let layout = self.layout();
            match &mut self.base {
                Some(base) if base.layout == layout => base.update(&self.spec, &self.tones),
                _ => self.base = Some(PanelBase::new(layout, &self.spec, &self.tones)),
            }
        }
        let base = self.base.as_mut().expect("the panel has been drawn");
        let image = if hover.is_none() && pressed.is_none() {
            base.plain.clone()
        } else if let Some((_, _, img)) = self.cache.iter().find(|(h, p, _)| *h == hover && *p == pressed) {
            img.clone()
        } else {
            let img = base.highlight(hover, pressed);
            if self.cache.len() == CACHED_STATES {
                self.cache.remove(0);
            }
            self.cache.push((hover, pressed, img.clone()));
            img
        };
        let size = base.layout.size.map(|n| (n as f64 * METRES_PER_PX * self.scale) as f32);
        Overlay { radius: None, blur: 0.0, image, pose: self.pose, size }
    }

    /// Where a ray from `origin` along `dir` meets the panel's front: its distance and the point's uv.
    pub fn hit(&self, origin: Pos, dir: DVec3) -> Option<RayHit> {
        hit_quad(&self.pose, self.size(), origin, dir)
    }

    /// The enabled button a ray points at, with the hit.
    pub fn aimed(&self, origin: Pos, dir: DVec3) -> Option<(u32, RayHit)> {
        let h = self.hit(origin, dir)?;
        self.button_at(h.uv).map(|b| (b, h))
    }

    /// A changing list can replace a button at the same coordinates before picking.
    /// Leave the surface solid but inert until the replacement has been drawn.
    pub(crate) fn drawn_button_at(&self, uv: [f64; 2]) -> Option<u32> {
        if self.base.as_ref()?.spec != self.spec {
            return None;
        }
        self.button_at(uv)
    }

    pub(crate) fn button_at(&self, uv: [f64; 2]) -> Option<u32> {
        button_at_width(&self.spec, uv, self.width)
    }
}

/// Where a ray met a quad.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RayHit {
    /// Along the ray, in the ray direction's units (metres for a unit direction).
    pub distance: f64,
    /// 0..1 across from the left, 0..1 down from the top.
    pub uv: [f64; 2],
    pub point: Pos,
}

/// A ray against a quad of `size` lying in `pose`'s XY plane, facing +Z: hit only from the front, within the quad.
pub fn hit_quad(pose: &WorldPose, size: [f64; 2], origin: Pos, dir: DVec3) -> Option<RayHit> {
    let inv = pose.rot.normalize().inverse();
    let o = inv * offset_vec(origin - pose.pos);
    let d = inv * dir;
    if o.z <= 0.0 || d.z >= -1e-9 {
        return None;
    }
    let t = -o.z / d.z;
    let p = o + d * t;
    let uv = [p.x / size[0] + 0.5, 0.5 - p.y / size[1]];
    if !(0.0..=1.0).contains(&uv[0]) || !(0.0..=1.0).contains(&uv[1]) {
        return None;
    }
    Some(RayHit { distance: t, uv, point: pose.moved(pose.rot * DVec3::new(p.x, p.y, 0.0)).pos })
}

/// The ray drawn from a hand: a thin quad from `from` to `to`, turned to face `eye` as far as its direction allows.
/// `None` if it is too short to see.
pub fn ray_overlay(from: Pos, to: Pos, eye: Pos, width: f64) -> Option<Overlay> {
    let along = offset_vec(to - from);
    let len = along.length();
    if len < 1e-3 {
        return None;
    }
    let x = along / len;
    let mid = WorldPose { pos: from, rot: DQuat::IDENTITY }.moved(along * 0.5).pos;
    let to_eye = offset_vec(eye - mid);
    let z = (to_eye - x * to_eye.dot(x)).try_normalize().unwrap_or_else(|| x.any_orthonormal_vector());
    let y = z.cross(x);
    let rot = DQuat::from_mat3(&glam::DMat3::from_cols(x, y, z));
    Some(Overlay {
        radius: None,
        blur: 0.0,
        image: solid_image(),
        pose: WorldPose { pos: mid, rot },
        size: [len as f32, width as f32],
    })
}

/// The cursor: a small disc at `at`, facing `eye`.
pub fn cursor_overlay(at: Pos, eye: Pos, diameter: f64) -> Overlay {
    let z = offset_vec(eye - at).try_normalize().unwrap_or(DVec3::Z);
    let rot = DQuat::from_rotation_arc(DVec3::Z, z);
    Overlay {
        radius: None,
        blur: 0.0,
        image: disc_image(),
        pose: WorldPose { pos: at, rot },
        size: [diameter as f32; 2],
    }
}

fn solid_image() -> Arc<OverlayImage> {
    static IMG: std::sync::OnceLock<Arc<OverlayImage>> = std::sync::OnceLock::new();
    IMG.get_or_init(|| Arc::new(OverlayImage { width: 2, height: 2, rgba: [235, 240, 255, 200].repeat(4) })).clone()
}

fn disc_image() -> Arc<OverlayImage> {
    static IMG: std::sync::OnceLock<Arc<OverlayImage>> = std::sync::OnceLock::new();
    IMG.get_or_init(|| {
        let n = 32u32;
        let mut rgba = Vec::with_capacity((n * n * 4) as usize);
        for y in 0..n {
            for x in 0..n {
                let (dx, dy) = (x as f32 + 0.5 - n as f32 / 2.0, y as f32 + 0.5 - n as f32 / 2.0);
                let r = (dx * dx + dy * dy).sqrt() / (n as f32 / 2.0);
                let a = ((1.0 - r) * 8.0).clamp(0.0, 1.0);
                rgba.extend_from_slice(&[255, 255, 255, (a * 255.0).round() as u8]);
            }
        }
        Arc::new(OverlayImage { width: n, height: n, rgba })
    })
    .clone()
}

/// `text` as it fits in `max` pixels at `px`: whole, or cut with an ellipsis.
fn fit(text: &str, px: f32, max: f32) -> String {
    if text_width(text, px) <= max {
        return text.to_string();
    }
    let mut chars: Vec<char> = text.chars().collect();
    loop {
        let t = format!("{}…", chars.iter().collect::<String>());
        if chars.is_empty() || text_width(&t, px) <= max {
            return t;
        }
        chars.pop();
    }
}

// ---- the menus' input and output: what a caller's UI gets each frame ------------------------------------------------

/// One pointer's ray this frame, in the world: a hand's aim (VR) or the mouse's ray (the window).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct UiRay {
    /// Which pointer: 0 the left hand, 1 the right hand, 2 the mouse.
    pub pointer: usize,
    pub origin: Pos,
    /// Unit length.
    pub dir: DVec3,
    /// The select is held.
    pub pressed: bool,
    /// Presses since the last frame the UI saw.
    pub clicks: u32,
}

impl UiRay {
    /// A hand's pointer from its aim pose in the rig frame (xr.md 5.7: the ray points along the pose's -Z).
    pub fn from_rig(
        pointer: usize,
        rig: &pe_seams::RigTransform,
        aim: &pe_seams::RigPose,
        pressed: bool,
        clicks: u32,
    ) -> UiRay {
        let w = crate::pose::rig_to_world(rig, aim);
        UiRay { pointer, origin: w.pos, dir: (w.rot * DVec3::NEG_Z).normalize(), pressed, clicks }
    }

    /// The point `len` along the ray.
    pub fn at(&self, len: f64) -> Pos {
        WorldPose { pos: self.origin, rot: DQuat::IDENTITY }.moved(self.dir * len).pos
    }
}

/// A main panel's pose: `ahead` in front of the head along its level forward and `down` below it (both times the
/// rig's scale), upright, facing the head.
pub fn place_in_front(head: &WorldPose, ahead: f64, down: f64, scale: f64) -> WorldPose {
    let f = head.rot * DVec3::NEG_Z;
    let level = DVec3::new(f.x, 0.0, f.z).try_normalize().unwrap_or(DVec3::NEG_Z);
    let rot = DQuat::from_rotation_arc(DVec3::NEG_Z, level);
    WorldPose { pos: head.moved(level * ahead * scale + DVec3::NEG_Y * down * scale).pos, rot }
}

/// A side panel's pose: beside `main`, `across` to its right (negative: its left), turned `turn_deg` toward the head.
pub fn place_beside(main: &WorldPose, across: f64, turn_deg: f64) -> WorldPose {
    let rot = main.rot * DQuat::from_rotation_y((-across.signum() * turn_deg).to_radians());
    WorldPose { pos: main.moved(main.rot * DVec3::new(across, 0.0, 0.0)).pos, rot }
}

/// The wrist button's pose from the left hand's grip pose (xr.md 5.7): on the back of the wrist, as a watch. OpenXR's
/// grip pose has the wrist along +Y and the back of the left hand along -X (xr.md 5.1), so it sits 9 cm along +Y and
/// 3.5 cm out along -X, its face along -X. It reads with the forearm across the chest: its text runs toward the
/// fingers (-Y), its top is on the little finger's side (+Z).
pub fn wrist_place(grip: &WorldPose, scale: f64) -> WorldPose {
    let rot = DQuat::from_mat3(&glam::DMat3::from_cols(DVec3::NEG_Y, DVec3::Z, DVec3::NEG_X));
    WorldPose {
        pos: grip.moved(grip.rot * DVec3::new(-0.035, 0.09, 0.0) * scale).pos,
        rot: (grip.rot * rot).normalize(),
    }
}

/// What a UI gets each drawn frame.
#[derive(Clone, Debug)]
pub struct UiInput {
    /// The playspace used to draw this frame, or the free camera in a bodyless window.
    pub parent: WorldPose,
    /// In a bodyless window the camera itself is the parent, instead of the rig at the feet.
    pub camera_parent: bool,
    pub now: pe_seams::HostTime,
    /// The head (VR) or the camera (the window), in the world.
    pub head: WorldPose,
    /// The rig's scale: panels are sized by it.
    pub scale: f64,
    /// The width of the window's picture against its height; nothing reads it in VR.
    pub aspect: f64,
    pub rays: Vec<UiRay>,
    /// The menu was toggled since the last frame (a controller's menu button, the window's key).
    pub toggled: bool,
    /// The left hand's grip pose in the world (VR), for a wrist button; `None` in the window or while untracked.
    pub wrist: Option<WorldPose>,
    /// Draw each ray from its origin (VR); the window's mouse ray isn't drawn.
    pub draw_rays: bool,
    /// The newest frame view the frame is drawn from (the Index reads which objects a local hand holds and what its ray
    /// meets); `None` in tests that need none.
    pub view: Option<std::sync::Arc<pe_seams::view::FrameView>>,
    /// The window's page turns since the last frame (the R key), for the held Index; in VR the holding hand's trigger
    /// turns its page instead, so this is 0.
    pub turns: u32,
    /// The keys typed since the last frame while the UI took the keyboard ([`UiOutput::text`]), in order. Only the
    /// window has a keyboard: empty in VR.
    pub typed: Vec<Typed>,
    /// The input has a keyboard (the window; VR has none): a text field may take it ([`UiOutput::text`]).
    pub keyboard: bool,
}

/// A key typed into a text field that has the keyboard: the window's, or the in-game one ([`crate::keyboard`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Typed {
    /// A printable character, as the keyboard layout gives it.
    Char(char),
    Backspace,
    Enter,
    /// The field lets go of the keyboard.
    Escape,
    /// Ctrl+V: paste.
    Paste,
    /// The caret goes one character back or on.
    Left,
    Right,
    /// The caret goes to before this character, counted from the start.
    Caret(usize),
    /// The whole text goes.
    Clear,
}

/// What a UI gives back: its overlays, drawn after the notices, and which pointers' presses it took (the window then
/// doesn't also grab with them).
#[derive(Clone, Debug, Default)]
pub struct UiOutput {
    pub overlays: Vec<Overlay>,
    pub took: [bool; 3],
    /// A text field has the keyboard: from the next frame the window sends its keys as [`UiInput::typed`] instead of
    /// its controls (no walking, flying or shortcuts while the player types; Tab still toggles the menu).
    pub text: bool,
    /// What the window's hand holds has a panel that the mouse presses: it stays in the hand without the button, until a
    /// click that no panel took ([`crate::desktop_hand::MouseGrip`]). In VR the other hand presses, and nothing reads this.
    pub stays: bool,
    /// The mouse points at that panel: the window's hand stays where it last pointed beside it, since what it holds is
    /// drawn over the panel.
    pub over: bool,
    /// The menu is open: nothing may stand in front of it.
    pub menu_open: bool,
    /// What the left and the right hand feel of the UI in this frame. Each event is in one frame only, however long a
    /// button is held; it stays on this machine and is no part of the world.
    pub felt: [Option<Pulse>; 2],
}

/// A short vibration of a controller, by what it says; pe-xr knows how long and how strong each is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pulse {
    /// The ray came to another key.
    Tick,
    /// Something was pressed, picked up or let go.
    Press,
}

/// A caller's UI over the menus: pe-app's.
pub trait Ui: Send {
    fn frame(&mut self, input: &UiInput) -> UiOutput;
}

/// A text run read directly from an in-process render, before the final clip to its box.
#[cfg(debug_assertions)]
#[derive(Debug)]
pub struct RenderedText {
    pub text: String,
    pub shown: String,
    pub pixels: f32,
    pub outside_box: bool,
}

#[cfg(debug_assertions)]
thread_local! {
    static TEXT_AUDIT: std::cell::RefCell<Option<Vec<RenderedText>>> = const { std::cell::RefCell::new(None) };
}

/// Collect the label fits from a synchronous CPU render on the current thread in debug builds.
#[cfg(debug_assertions)]
pub fn audit_rendered_text<T>(draw: impl FnOnce() -> T) -> (T, Vec<RenderedText>) {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            TEXT_AUDIT.with(|a| a.borrow_mut().take());
        }
    }
    TEXT_AUDIT.with(|a| {
        let mut audit = a.borrow_mut();
        assert!(audit.is_none(), "text audits cannot nest");
        *audit = Some(Vec::new());
    });
    let _reset = Reset;
    let image = draw();
    let text = TEXT_AUDIT.with(|a| a.borrow_mut().take().expect("audit started above"));
    (image, text)
}

/// A small link of chain, for a value a script's link drives (the Index; logic.md 3.7). The font has no such glyph, so a
/// panel's text draws it: a character of the private use area, as wide as the font's missing glyph.
pub const LINK_MARK: char = '\u{E000}';

/// How much of the pixel centred at (`x`, `y`) the link mark covers, in a box `w` wide and `h` high from (0, 0): two
/// upright rings side by side, overlapping by less than half.
fn link_mark(x: f32, y: f32, w: f32, h: f32) -> f32 {
    let (stroke, rx, ry) = ((h * 0.11).max(1.0), w * 0.27, h * 0.24);
    let ring = |cx: f32| {
        // A stadium's outline: the distance to its core segment, less its radius.
        let r = rx.min(ry);
        let (dx, dy) = (((x - cx).abs() - (rx - r)).max(0.0), ((y - h / 2.0).abs() - (ry - r)).max(0.0));
        let off = ((dx * dx + dy * dy).sqrt() - r).abs();
        (stroke / 2.0 + 0.5 - off).clamp(0.0, 1.0)
    };
    ring(w * 0.35).max(ring(w * 0.65))
}

/// Linear to sRGB through a table of 4097 steps: within one 8-bit step of the exact curve, and no `powf` per channel (a
/// dial image is 640 x 384).
pub(crate) fn srgb8(l: f32) -> u8 {
    static LUT: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
    let lut = LUT.get_or_init(|| {
        (0..=4096)
            .map(|i| {
                let l = i as f32 / 4096.0;
                let s = if l <= 0.003_130_8 { l * 12.92 } else { 1.055 * l.powf(1.0 / 2.4) - 0.055 };
                (s * 255.0).round() as u8
            })
            .collect()
    });
    lut[(l.clamp(0.0, 1.0) * 4096.0).round() as usize]
}

/// An image being drawn: premultiplied linear RGBA. [`crate::gnomon`] adds its lines and shapes.
#[derive(Clone, Debug)]
pub(crate) struct Canvas {
    pub(crate) size: [u32; 2],
    pub(crate) outlined_text: bool,
    pub(crate) px: Vec<[f32; 4]>,
}

impl Canvas {
    pub(crate) fn new(size: [u32; 2]) -> Canvas {
        Canvas { size, outlined_text: false, px: vec![[0.0; 4]; (size[0] * size[1]) as usize] }
    }

    pub(crate) fn instrument(size: [u32; 2]) -> Self {
        let mut canvas = Self::new(size);
        canvas.outlined_text = true;
        canvas
    }

    pub(crate) fn over(&mut self, x: u32, y: u32, c: [f32; 3], a: f32) {
        let p = &mut self.px[(y * self.size[0] + x) as usize];
        for (k, v) in c.iter().enumerate() {
            p[k] = v * a + p[k] * (1.0 - a);
        }
        p[3] = a + p[3] * (1.0 - a);
    }

    /// An open frame. Graduations and crossed straightedges leave the space between
    /// labels transparent. Keep the intersections clear of the controls and glyphs.
    pub(crate) fn reading_plate(&mut self) {
        self.outlined_text = true;
        let [w, h] = self.size.map(|n| n as f32);
        for (x, dx) in [(8., 1.), (w - 8., -1.)] {
            for (y, dy) in [(8., 1.), (h - 8., -1.)] {
                let at = |a: f32, b: f32| [x + dx * a, y + dy * b];
                for k in [0., 8., 16.] {
                    self.stroke(&[at(k, -7.), at(k, 30.)], false, 1.65, GOLD, 0.89);
                    self.stroke(&[at(-7., k), at(61., k)], false, 1.65, GOLD, 0.89);
                }
                self.fill_disc(at(0., 0.), 3., CHALK, 1.);
                self.stroke(&[at(0., 0.), at(w * 0.5 - 8., 0.)], false, 1.5, GOLD, 0.92);
                self.stroke(&[at(0., 0.), at(0., h * 0.5 - 8.)], false, 1.5, GOLD, 0.92);
                // The ticks are close enough for their ink edges to run together.
                self.outlined_text = false;
                for i in 3..(h / 24.) as u32 {
                    let d = i as f32 * 12.;
                    self.stroke(&[at(0., d), at(if i % 5 == 0 { -7. } else { -4. }, d)], false, 1.5, GOLD, 0.82);
                }
                for i in 6..(w / 24.) as u32 {
                    let d = i as f32 * 12.;
                    self.stroke(&[at(d, 0.), at(d, if i % 5 == 0 { -7. } else { -4. })], false, 1.5, GOLD, 0.82);
                }
                self.outlined_text = true;
            }
        }
    }

    /// Paired right-angle stops share the hit rectangle, with a longer index on hover.
    pub(crate) fn guides(&mut self, r: [u32; 4], enabled: bool, glow: f32) {
        let [l, t, r, b] = r.map(|x| x as f32);
        let a = if enabled { 0.80 + glow.min(0.20) } else { 0.38 };
        for (x, d) in [(l + 4., 1.), (r - 4., -1.)] {
            let stop = x + d * (14. + glow * 28.).min((r - l) * 0.16);
            self.stroke(&[[stop, t + 4.], [x, t + 4.], [x, b - 4.], [stop, b - 4.]], false, 1.75, GOLD, a);
            self.fill_disc([x, (t + b) * 0.5], 2.45 + glow * 5., GOLD, a);
        }
    }

    pub(crate) fn fill(&mut self, r: [u32; 4], c: [f32; 3], a: f32) {
        for y in r[1]..r[3].min(self.size[1]) {
            for x in r[0]..r[2].min(self.size[0]) {
                self.over(x, y, c, a);
            }
        }
    }

    /// `text` centred in `r`, cut with an ellipsis if it doesn't fit.
    pub(crate) fn text_centred(&mut self, r: [u32; 4], text: &str, px: f32, c: [f32; 3]) {
        self.text_at(r, text, px, c, false);
    }

    /// `text` from the left of `r`, a gap in, cut with an ellipsis if it doesn't fit.
    pub(crate) fn text_left(&mut self, r: [u32; 4], text: &str, px: f32, c: [f32; 3]) {
        self.text_at(r, text, px, c, true);
    }

    fn text_at(&mut self, r: [u32; 4], text: &str, px: f32, c: [f32; 3], at_left: bool) {
        const READABLE_PX: f32 = 16.0;
        if text.is_empty() {
            return;
        }
        let width = r[2].saturating_sub(r[0]) as f32;
        let height = r[3].saturating_sub(r[1]) as f32;
        let padding = (width * 0.12).min(GAP_PX as f32);
        let max = width - 2.0 * padding;
        if max <= 0.0 || height <= 4.0 {
            return;
        }
        let preferred = font().as_scaled(PxScale::from(px));
        let max_height = px * (height - 4.0) / (preferred.ascent() - preferred.descent());
        let max_width = px * (max - 1.0).max(0.0) / text_width(text, px).max(1.0);
        let px = px.min(max_width.max(READABLE_PX)).min(max_height);
        let t = fit(text, px, max);
        let f = font().as_scaled(PxScale::from(px));
        #[cfg(debug_assertions)]
        let mut outside_box = false;
        let left = if at_left { r[0] as f32 + padding } else { r[0] as f32 + (width - text_width(&t, px)) / 2.0 };
        let base = r[1] as f32 + ((r[3] - r[1]) as f32 + f.ascent() + f.descent()) / 2.0;
        let mut pen = point(left, base);
        let mut prev = None;
        let mut cov = Vec::new();
        for ch in t.chars() {
            let id = f.glyph_id(ch);
            if let Some(p) = prev {
                pen.x += f.kern(p, id);
            }
            let g = id.with_scale_and_position(px, pen);
            pen.x += f.h_advance(id);
            prev = Some(id);
            if ch == LINK_MARK {
                let (x0, y0) = (pen.x - f.h_advance(id), pen.y - f.ascent() * 0.75);
                let (w, h) = (f.h_advance(id), f.ascent() * 0.75);
                for y in y0.floor() as i64..=(y0 + h).ceil() as i64 {
                    for x in x0.floor() as i64..=(x0 + w).ceil() as i64 {
                        cov.push((x, y, link_mark(x as f32 + 0.5 - x0, y as f32 + 0.5 - y0, w, h)));
                    }
                }
            } else if let Some(o) = f.outline_glyph(g) {
                let b = o.px_bounds();
                o.draw(|gx, gy, v| cov.push((b.min.x as i64 + gx as i64, b.min.y as i64 + gy as i64, v)));
            }
        }
        // Outline the whole run before drawing its foreground. A glyph must not dim
        // its neighbour when the pair is tightly kerned.
        let [right, bottom] = [r[2].min(self.size[0]), r[3].min(self.size[1])];
        let inside = |x: i64, y: i64| x >= r[0] as i64 && y >= r[1] as i64 && x < right as i64 && y < bottom as i64;
        let edge = [0.001, 0.002, 0.006];
        if self.outlined_text {
            let w = if px < 32. { 2 } else { 4 };
            let d = if w == 2 { 1 } else { 3 };
            for &(x, y, v) in &cov {
                if v <= 0.20 {
                    continue;
                }
                // Feather the lower-right edge. Only the ink casts a shadow.
                for (dx, dy, alpha) in [(2, w + 3, 0.083), (4, w + 2, 0.072), (w + 2, 2, 0.06)] {
                    if inside(x + dx, y + dy) {
                        self.over((x + dx) as u32, (y + dy) as u32, edge, alpha * v);
                    }
                }
                for (dx, dy) in [(-w, 0), (w, 0), (0, -w), (0, w), (-d, d), (d, d), (-d, -d), (d, -d)] {
                    let (a, b) = (x + dx, y + dy);
                    if inside(a, b) {
                        self.over(a as u32, b as u32, edge, v.min(0.99));
                    }
                }
            }
        }
        if self.outlined_text && px >= 32. {
            for &(x, y, v) in &cov {
                if v <= 0.20 {
                    continue;
                }
                for (a, b) in [(x - 1, y), (x + 1, y), (x, y - 1), (x, y + 1)] {
                    if inside(a, b) {
                        self.over(a as u32, b as u32, c, v.min(1.) * 0.79);
                    }
                }
            }
        }
        for (x, y, v) in cov {
            #[cfg(debug_assertions)]
            if !inside(x, y) && v > 0. {
                outside_box = true;
            }
            if inside(x, y) {
                self.over(x as u32, y as u32, c, v.clamp(0., 1.));
            }
        }
        #[cfg(debug_assertions)]
        TEXT_AUDIT.with(|a| {
            if let Some(audit) = a.borrow_mut().as_mut() {
                audit.push(RenderedText { text: text.to_string(), shown: t, pixels: px, outside_box });
            }
        });
    }

    // Work in the original coordinates. Even a small shift in a glyph baseline can
    // change its coverage. The guides cast a three-pixel shadow into the ten-pixel
    // gap. Keep that shadow and the antialiasing without touching the next row.
    fn patch(&mut self, image: &mut OverlayImage, r: [u32; 4], draw: impl FnOnce(&mut Self)) {
        let w = self.size[0] as usize;
        let start = (r[1] - 4) as usize * w;
        let end = (r[3] + 4) as usize * w;
        let background = self.px[start..end].to_vec();
        draw(self);
        let mut last = [f32::NAN; 4];
        let mut bytes = [0; 4];
        for (&p, out) in self.px[start..end].iter().zip(image.rgba[start * 4..end * 4].as_chunks_mut::<4>().0) {
            // Most of a highlighted row is solid gold at one opacity.
            if p != last {
                last = p;
                bytes = rgba8(p);
            }
            *out = bytes;
        }
        self.px[start..end].copy_from_slice(&background);
    }

    pub(crate) fn image(&self) -> OverlayImage {
        let mut rgba = Vec::with_capacity(self.px.len() * 4);
        for p in &self.px {
            rgba.extend_from_slice(&rgba8(*p));
        }
        OverlayImage { width: self.size[0], height: self.size[1], rgba }
    }
}

fn rgba8(p: [f32; 4]) -> [u8; 4] {
    let a = p[3];
    let un = |v: f32| if a > 0.0 { v / a } else { 0.0 };
    [srgb8(un(p[0])), srgb8(un(p[1])), srgb8(un(p[2])), (a * 255.0).round() as u8]
}

#[cfg(test)]
mod tests {
    use super::*;
    use pe_seams::Offset;

    /// The link mark is drawn, not the font's empty box: two rings, open inside, that meet in the middle, within its
    /// own width, and the text after it starts where the measured width says.
    #[test]
    fn the_link_mark_draws_two_joined_rings() {
        let (w, h) = (20.0, 24.0);
        let at = |x: f32, y: f32| link_mark(x, y, w, h);
        let row: Vec<f32> = (-1..21).map(|x| at(x as f32 + 0.5, h / 2.0)).collect();
        let edges = row.windows(2).filter(|p| p[0] < 0.5 && p[1] >= 0.5).count();
        assert_eq!(edges, 4, "each ring's two sides, crossing the middle row: {row:?}");
        assert!(row[0] == 0.0 && row[21] == 0.0, "within its box: {row:?}");
        let mut c = Canvas::new([200, 40]);
        c.text_left([0, 0, 200, 40], &LINK_MARK.to_string(), 26.0, [1.0; 3]);
        assert!(c.px.iter().any(|p| p[3] > 0.9), "drawn");
    }

    fn at(d: [f64; 3]) -> Pos {
        Pos::ORIGIN.checked_add(Offset(d)).unwrap()
    }

    fn spec() -> PanelSpec {
        PanelSpec {
            left: false,
            title: Some("Primordial Engine".into()),
            buttons: vec![
                Button::new(1, "Invite a friend"),
                Button::new(2, "Join"),
                Button { enabled: false, ..Button::new(3, "Quit") },
            ],
            lines: vec!["Your session".into()],
        }
    }

    #[test]
    fn a_long_text_is_cut_with_an_ellipsis_to_fit() {
        assert_eq!(fit("Join", 30.0, 400.0), "Join");
        let long = "pe1:0123456789abcdef/0123456789abcdef0123456789abcdef/1767225600/192.168.1.20:4433";
        let t = fit(long, 30.0, 400.0);
        assert!(t.ends_with('…') && text_width(&t, 30.0) <= 400.0 && t.chars().count() > 5, "{t}");
    }

    /// A toned line draws in its colour, the others in the panel's text colour (the lag readout, render.md 8.2); a
    /// change of tone alone makes a new image.
    #[test]
    fn a_toned_line_is_drawn_in_its_colour() {
        let spec = PanelSpec { lines: vec!["60 TPS".into(), "9 ms".into()], ..Default::default() };
        let l = layout(&spec);
        // The text's most saturated pixel in a line's row: its colour, against the dark veil.
        let ink = |img: &OverlayImage, row: [u32; 4]| {
            let w = img.width as usize;
            let mut best = [0u8; 4];
            for y in row[1] as usize..row[3] as usize {
                for x in row[0] as usize..row[2] as usize {
                    let p = &img.rgba[(y * w + x) * 4..(y * w + x) * 4 + 4];
                    if u16::from(p[0]) + u16::from(p[1]) > u16::from(best[0]) + u16::from(best[1]) {
                        best.copy_from_slice(p);
                    }
                }
            }
            best
        };
        let toned = render_toned(&spec, &[Tone::Bad], None, None);
        let (red, plain) = (ink(&toned, l.lines[0]), ink(&toned, l.lines[1]));
        // The lifted red (about #F98170 here): red well above green and blue.
        assert!(red[0] > 230 && red[1] < 160 && red[2] < 160 && red[0] > red[1] + 80, "the Bad line is red: {red:?}");
        assert!(plain[0] > 180 && plain[1] > 160, "the next line keeps the text colour: {plain:?}");
        let good = ink(&render_toned(&spec, &[Tone::Good], None, None), l.lines[0]);
        assert!(good[1] > 180 && good[0] < 140, "the Good line is green: {good:?}");
        assert_eq!(render(&spec, None, None).rgba, render_toned(&spec, &[], None, None).rgba);
        let mut p = MenuPanel::new(spec, WorldPose { pos: Pos::ORIGIN, rot: DQuat::IDENTITY }, 1.0);
        let first = p.overlay(None, None).image;
        p.tones = vec![Tone::Fair];
        assert!(!Arc::ptr_eq(&first, &p.overlay(None, None).image), "a new tone, a new image");
    }

    /// The lag readout's look (pe-app's crate::lag lines, written out here), all good and all bad, as PNGs for a
    /// legibility check over the scene's dark backdrop. Run by hand with PE_MENU_PREVIEW set to a folder. The PNGs
    /// blend straight alpha in sRGB values, not linear, so glyph edges come out a little darker than the GPU draws them
    /// (@ballpit-viz's Low 1).
    #[test]
    #[ignore = "writes files; run by hand with PE_MENU_PREVIEW set"]
    fn lag_readout_preview() {
        let Ok(dir) = std::env::var("PE_MENU_PREVIEW") else { return };
        let save = |name: &str, img: &OverlayImage| {
            let mut rgb = Vec::with_capacity(img.rgba.len());
            for px in img.rgba.chunks(4) {
                let a = px[3] as f32 / 255.0;
                let bg = [13.0, 23.0, 36.0];
                rgb.extend((0..3).map(|k| (px[k] as f32 * a + bg[k] * (1.0 - a)).round() as u8));
                rgb.push(255);
            }
            let f = std::fs::File::create(format!("{dir}/{name}.png")).unwrap();
            let mut e = png::Encoder::new(std::io::BufWriter::new(f), img.width, img.height);
            e.set_color(png::ColorType::Rgba);
            e.write_header().unwrap().write_image_data(&rgb).unwrap();
        };
        let panel = |lines: &[&str], tones: &[Tone]| {
            let spec = PanelSpec { lines: lines.iter().map(|l| l.to_string()).collect(), ..Default::default() };
            render_toned(&spec, tones, None, None)
        };
        let good = ["90 fps", "60 TPS", "4.1 MSPT", "24% sim busy", "2 ticks behind", "33 ms input delay"];
        save("lag-good", &panel(&good, &[Tone::Plain, Tone::Good, Tone::Good, Tone::Good, Tone::Good, Tone::Good]));
        let bad = [
            "45 fps",
            "45 TPS !",
            "26.0 MSPT !",
            "97% sim busy !",
            "41 ticks behind !",
            "230 ms input delay !",
            "12.5 s unconfirmed !",
        ];
        save("lag-bad", &panel(&bad, &[Tone::Plain, Tone::Bad, Tone::Bad, Tone::Bad, Tone::Bad, Tone::Bad, Tone::Bad]));
        let mixed = [
            "72 fps",
            "57 TPS",
            "12.3 MSPT",
            "71% sim busy",
            "8 ticks behind",
            "117 ms input delay",
            "3.4 s unconfirmed",
        ];
        save(
            "lag-fair",
            &panel(&mixed, &[Tone::Plain, Tone::Fair, Tone::Fair, Tone::Fair, Tone::Fair, Tone::Fair, Tone::Fair]),
        );
        save("lag-stalled", &panel(&["90 fps", "sim stalled 3 s !"], &[Tone::Plain, Tone::Bad]));
    }

    #[test]
    fn the_layout_stacks_title_buttons_and_lines() {
        let l = layout(&spec());
        assert_eq!(l.size[0], PANEL_PX);
        assert_eq!(l.buttons.len(), 3);
        let t = l.title.unwrap();
        assert!(t[3] <= l.buttons[0][1] && l.buttons[2][3] <= l.lines[0][1], "top to bottom");
        assert!(l.lines[0][3] + MARGIN_PX <= l.size[1]);
    }

    #[test]
    fn a_point_names_the_button_under_it_and_never_a_disabled_one() {
        let s = spec();
        let l = layout(&s);
        let centre = |r: [u32; 4]| {
            [(r[0] + r[2]) as f64 / 2.0 / l.size[0] as f64, (r[1] + r[3]) as f64 / 2.0 / l.size[1] as f64]
        };
        assert_eq!(button_at(&s, centre(l.buttons[0])), Some(1));
        assert_eq!(button_at(&s, centre(l.buttons[1])), Some(2));
        assert_eq!(button_at(&s, centre(l.buttons[2])), None, "disabled");
        assert_eq!(button_at(&s, centre(l.title.unwrap())), None, "the title is no button");
        assert_eq!(button_at(&s, [0.005, 0.5]), None, "the margin");
    }

    #[test]
    fn a_ray_hits_the_front_of_a_panel_where_it_points() {
        // A panel 1 m ahead (-Z), facing back toward the origin (+Z).
        let p = MenuPanel::new(spec(), WorldPose { pos: at([0.0, 1.5, -1.0]), rot: DQuat::IDENTITY }, 1.0);
        let eye = at([0.0, 1.5, 0.0]);
        let h = p.hit(eye, DVec3::new(0.0, 0.0, -1.0)).expect("straight ahead");
        assert!((h.distance - 1.0).abs() < 1e-9 && (h.uv[0] - 0.5).abs() < 1e-9 && (h.uv[1] - 0.5).abs() < 1e-9);
        // From behind: no hit. Pointing away: no hit. Past the edge: no hit.
        assert!(p.hit(at([0.0, 1.5, -2.0]), DVec3::new(0.0, 0.0, 1.0)).is_none());
        assert!(p.hit(eye, DVec3::new(0.0, 0.0, 1.0)).is_none());
        assert!(p.hit(eye, DVec3::new(1.0, 0.0, -1.0)).is_none());
        // Aim at the first button's centre.
        let l = layout(&p.spec);
        let s = p.size();
        let b = l.buttons[0];
        let y = s[1] * (0.5 - (b[1] + b[3]) as f64 / 2.0 / l.size[1] as f64);
        let (id, _) = p.aimed(eye, DVec3::new(0.0, y, -1.0)).expect("on a button");
        assert_eq!(id, 1);
        // A turned panel: rotated 90 degrees about Y, so its face looks along +X; hit from +X.
        let q = MenuPanel::new(
            spec(),
            WorldPose { pos: at([1.0, 1.5, 0.0]), rot: DQuat::from_rotation_y(std::f64::consts::FRAC_PI_2) },
            1.0,
        );
        assert!(q.hit(at([2.0, 1.5, 0.0]), DVec3::new(-1.0, 0.0, 0.0)).is_some());
        assert!(q.hit(at([0.0, 1.5, 0.0]), DVec3::new(1.0, 0.0, 0.0)).is_none(), "its back");
    }

    #[test]
    fn the_image_shows_hover_and_press_and_is_made_once_per_content_and_state() {
        let s = spec();
        let l = layout(&s);
        let px = |img: &OverlayImage, r: [u32; 4]| {
            let (x, y) = (r[0] + 4, r[1] + 4);
            let i = ((y * img.width + x) * 4) as usize;
            img.rgba[i]
        };
        let plain = render(&s, None, None);
        let hover = render(&s, Some(1), None);
        let press = render(&s, Some(1), Some(1));
        assert_eq!((plain.width, plain.height), (l.size[0], l.size[1]));
        assert!(px(&hover, l.buttons[0]) > px(&plain, l.buttons[0]), "hover lightens");
        assert_ne!(press.rgba, hover.rgba, "press shows");
        assert_eq!(px(&hover, l.buttons[1]), px(&plain, l.buttons[1]), "only the hovered button changes");
        let mut p = MenuPanel::new(s, WorldPose { pos: at([0.0, 1.5, -1.0]), rot: DQuat::IDENTITY }, 1.0);
        let a = p.overlay(None, None).image;
        assert!(Arc::ptr_eq(&a, &p.overlay(None, None).image), "unchanged: the same image");
        let h = p.overlay(Some(2), None).image;
        assert!(!Arc::ptr_eq(&a, &h), "hover: a new image");
        assert!(Arc::ptr_eq(&a, &p.overlay(None, None).image), "hover off again: the first image, not a new one");
        assert!(Arc::ptr_eq(&h, &p.overlay(Some(2), None).image), "and on again: the hover's");
        p.spec.lines = vec!["Joining…".into()];
        assert!(!Arc::ptr_eq(&a, &p.overlay(None, None).image), "new content: a new image");
        assert!(!Arc::ptr_eq(&h, &p.overlay(Some(2), None).image), "new content: the hover's image too");
    }

    #[cfg(debug_assertions)]
    #[test]
    fn a_cold_highlight_only_draws_the_affected_label() {
        let pose = WorldPose { pos: Pos::ORIGIN, rot: DQuat::IDENTITY };
        for mut p in [MenuPanel::new(spec(), pose, 1.), MenuPanel::dashboard(spec(), pose, 1.)] {
            p.overlay(None, None);
            for (hover, press) in [(Some(2), None), (Some(2), Some(2)), (None, Some(2))] {
                let (_, runs) = audit_rendered_text(|| p.overlay(hover, press));
                assert_eq!(runs.iter().map(|r| r.text.as_str()).collect::<Vec<_>>(), ["Join"]);
            }
            p.spec.buttons[1].label = "Enter".into();
            let (_, runs) = audit_rendered_text(|| p.overlay(None, None));
            assert_eq!(runs.iter().map(|r| r.text.as_str()).collect::<Vec<_>>(), ["Enter"]);
        }
    }

    #[test]
    fn panel_updates_match_every_byte_of_a_full_render() {
        let pose = WorldPose { pos: Pos::ORIGIN, rot: DQuat::IDENTITY };
        let check = |p: &mut MenuPanel, hover, press| {
            let expected = render_at_width(&p.spec, &p.tones, hover, press, p.width);
            let actual = p.overlay(hover, press).image;
            assert!(*actual == expected, "{} px, hover {hover:?}, press {press:?}", p.width);
        };
        for mut p in [MenuPanel::new(spec(), pose, 1.), MenuPanel::dashboard(spec(), pose, 1.)] {
            check(&mut p, Some(1), None);
            check(&mut p, None, None);
            check(&mut p, Some(2), Some(1));
            check(&mut p, Some(2), Some(2));
            check(&mut p, None, Some(2));
            check(&mut p, Some(3), Some(3));
            p.spec.buttons[0].label = "A long name ".repeat(12);
            p.spec.buttons[2].enabled = true;
            p.spec.title = Some("Changed".into());
            p.spec.left = true;
            p.tones.push(Tone::Bad);
            check(&mut p, Some(1), Some(3));
            check(&mut p, None, None);
            p.spec.lines[0].clear();
            p.spec.buttons[0].id = 2;
            check(&mut p, Some(2), None);
            p.spec.title = None;
            p.spec.lines.clear();
            check(&mut p, None, Some(3));
            check(&mut p, Some(2), None);
            check(&mut p, None, None);
        }
    }

    #[test]
    fn the_ray_runs_from_the_hand_to_the_hit_and_the_cursor_faces_the_eye() {
        let (from, to, eye) = (at([0.2, 1.2, -0.3]), at([0.0, 1.5, -1.0]), at([0.0, 1.6, 0.0]));
        let r = ray_overlay(from, to, eye, 0.004).expect("long enough");
        assert!((r.size[0] as f64 - offset_vec(to - from).length()).abs() < 1e-6);
        let x = r.pose.rot * DVec3::X;
        assert!((x - offset_vec(to - from).normalize()).length() < 1e-9, "its length runs along the ray");
        assert!(ray_overlay(from, from, eye, 0.004).is_none());
        let c = cursor_overlay(to, eye, 0.02);
        let z = c.pose.rot * DVec3::Z;
        assert!((z - offset_vec(eye - to).normalize()).length() < 1e-9, "the disc faces the eye");
    }
}
