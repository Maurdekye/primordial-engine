//! The armillary dash. One local clock poses both the drawing and its ray targets.
//! Remote players see two anonymous hoops at the same anchor.
mod art;
mod cylinder;
mod guides;
mod motion;
mod rails;
mod symbol;
pub use art::{outline_overlays, prepare_instrument};
use pe_seams::HostTime;
use std::sync::Arc;
pub use symbol::Symbol;

use glam::{DQuat, DVec3};
use pe_seams::Pos;

use crate::menu::{CHALK, Canvas, GOLD, INK, MenuPanel, PanelSpec, RayHit, Tone, hit_quad};
use crate::pose::{WorldPose, offset_vec};
use crate::scene::{Overlay, OverlayImage};

// ---- drawing: lines and shapes on the menus' canvas -----------------------------------------------------------------

/// The distance from `p` to the segment `a`-`b`.
fn seg_dist(p: [f32; 2], a: [f32; 2], b: [f32; 2]) -> f32 {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let l2 = dx * dx + dy * dy;
    let t = if l2 > 0.0 { (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / l2).clamp(0.0, 1.0) } else { 0.0 };
    let (x, y) = (a[0] + t * dx - p[0], a[1] + t * dy - p[1]);
    (x * x + y * y).sqrt()
}

impl Canvas {
    /// A polyline `w` pixels wide, anti-aliased. Each pixel is drawn once, with the most any segment covers it, so
    /// the joints aren't doubled.
    pub(crate) fn stroke(&mut self, pts: &[[f32; 2]], closed: bool, w: f32, c: [f32; 3], a: f32) {
        let Some(&first) = pts.first() else { return };
        // Store the distance to the nearest stroke once. Its ink edge and
        // displaced shadow use that same coverage, including at the joins.
        let instrument = self.outlined_text;
        let half = w * 0.5 + if instrument { 0.38 } else { 0. };
        let pad = half + if instrument { 3. } else { 1. };
        let (mut lo, mut hi) = (first, first);
        for p in pts {
            lo = [lo[0].min(p[0]), lo[1].min(p[1])];
            hi = [hi[0].max(p[0]), hi[1].max(p[1])];
        }
        let clampx = |v: f32| v.clamp(0.0, self.size[0] as f32) as u32;
        let clampy = |v: f32| v.clamp(0.0, self.size[1] as f32) as u32;
        let (bx0, by0, bx1, by1) = (
            clampx((lo[0] - pad).floor()),
            clampy((lo[1] - pad).floor()),
            clampx((hi[0] + pad).ceil()),
            clampy((hi[1] + pad).ceil()),
        );
        if bx1 <= bx0 || by1 <= by0 {
            return;
        }
        let bw = (bx1 - bx0) as usize;
        let mut mask = vec![0f32; bw * (by1 - by0) as usize];
        let n = pts.len();
        let segs: Vec<([f32; 2], [f32; 2])> = if n == 1 {
            vec![(first, first)]
        } else {
            (0..if closed { n } else { n - 1 }).map(|i| (pts[i], pts[(i + 1) % n])).collect()
        };
        for (sa, sb) in segs {
            let x0 = clampx(sa[0].min(sb[0]) - pad).max(bx0);
            let x1 = clampx((sa[0].max(sb[0]) + pad).ceil()).min(bx1);
            let y0 = clampy(sa[1].min(sb[1]) - pad).max(by0);
            let y1 = clampy((sa[1].max(sb[1]) + pad).ceil()).min(by1);
            for y in y0..y1 {
                for x in x0..x1 {
                    let d = seg_dist([x as f32 + 0.5, y as f32 + 0.5], sa, sb);
                    let cov = (pad - d).max(0.);
                    let m = &mut mask[(y - by0) as usize * bw + (x - bx0) as usize];
                    *m = m.max(cov);
                }
            }
        }
        let offset = |k: usize| (bx0 + (k % bw) as u32, by0 + (k / bw) as u32);
        const EDGE: [f32; 3] = [0.001, 0.002, 0.006];
        if instrument {
            for (k, &m) in mask.iter().enumerate() {
                if m <= 0. {
                    continue;
                }
                let (x, y) = offset(k);
                if x + 1 < self.size[0] && y + 3 < self.size[1] {
                    self.over(x + 1, y + 3, EDGE, a * 0.17 * (m / 3.).min(1.));
                }
            }
        }
        for (k, m) in mask.into_iter().enumerate() {
            if m <= 0. {
                continue;
            }
            let (x, y) = offset(k);
            if instrument {
                self.over(x, y, EDGE, a * 0.81 * (m - 0.75).clamp(0., 1.));
            }
            self.over(x, y, c, a * (m - (pad - half) + 0.5).clamp(0., 1.));
        }
    }

    /// A rectangle's edge: left, top, right, bottom.
    pub(crate) fn outline(&mut self, r: [f32; 4], w: f32, c: [f32; 3], a: f32) {
        self.stroke(&[[r[0], r[1]], [r[2], r[1]], [r[2], r[3]], [r[0], r[3]]], true, w, c, a);
    }

    /// A filled polygon, its edge anti-aliased by 2x2 samples a pixel.
    pub(crate) fn fill_poly(&mut self, pts: &[[f32; 2]], c: [f32; 3], a: f32) {
        let Some(&first) = pts.first() else { return };
        let (mut lo, mut hi) = (first, first);
        for p in pts {
            lo = [lo[0].min(p[0]), lo[1].min(p[1])];
            hi = [hi[0].max(p[0]), hi[1].max(p[1])];
        }
        let inside = |x: f32, y: f32| {
            let mut odd = false;
            for i in 0..pts.len() {
                let (p, q) = (pts[i], pts[(i + 1) % pts.len()]);
                if (p[1] > y) != (q[1] > y) && x < p[0] + (y - p[1]) / (q[1] - p[1]) * (q[0] - p[0]) {
                    odd = !odd;
                }
            }
            odd
        };
        let x0 = lo[0].floor().max(0.0) as u32;
        let y0 = lo[1].floor().max(0.0) as u32;
        let x1 = (hi[0].ceil().max(0.0) as u32).min(self.size[0]);
        let y1 = (hi[1].ceil().max(0.0) as u32).min(self.size[1]);
        for y in y0..y1 {
            for x in x0..x1 {
                let n = [(0.25, 0.25), (0.75, 0.25), (0.25, 0.75), (0.75, 0.75)]
                    .iter()
                    .filter(|(dx, dy)| inside(x as f32 + dx, y as f32 + dy))
                    .count();
                if n > 0 {
                    self.over(x, y, c, a * n as f32 / 4.0);
                }
            }
        }
    }

    /// A filled disc, its edge anti-aliased by its exact distance.
    pub(crate) fn fill_disc(&mut self, at: [f32; 2], r: f32, c: [f32; 3], a: f32) {
        let x0 = (at[0] - r - 1.0).floor().max(0.0) as u32;
        let y0 = (at[1] - r - 1.0).floor().max(0.0) as u32;
        let x1 = ((at[0] + r + 1.0).ceil().max(0.0) as u32).min(self.size[0]);
        let y1 = ((at[1] + r + 1.0).ceil().max(0.0) as u32).min(self.size[1]);
        for y in y0..y1 {
            for x in x0..x1 {
                let (dx, dy) = (x as f32 + 0.5 - at[0], y as f32 + 0.5 - at[1]);
                let cov = (r + 0.5 - (dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.over(x, y, c, a * cov);
                }
            }
        }
    }

    /// `text` centred on `at`, at most `max_w` wide.
    fn label(&mut self, at: [f32; 2], text: &str, px: f32, max_w: f32, c: [f32; 3]) {
        let r = [
            (at[0] - max_w / 2.0).max(0.0) as u32,
            (at[1] - px).max(0.0) as u32,
            ((at[0] + max_w / 2.0) as u32).min(self.size[0]),
            ((at[1] + px) as u32).min(self.size[1]),
        ];
        if r[2] > r[0] + 24 && r[3] > r[1] {
            self.text_centred(r, text, px, c);
        }
    }
}

/// Points on an ellipse's arc around `c` (`r` its two radii), from `a0` to `a1` degrees, in `n` steps. Angles run
/// clockwise on the image from +x: 90 is straight down.
fn arc(c: [f32; 2], r: [f32; 2], a0: f32, a1: f32, n: usize) -> Vec<[f32; 2]> {
    (0..=n)
        .map(|i| {
            let t = (a0 + (a1 - a0) * i as f32 / n as f32).to_radians();
            [c[0] + r[0] * t.cos(), c[1] + r[1] * t.sin()]
        })
        .collect()
}

/// A quadratic Bézier from `a` through control `b` to `c`.
fn quad(a: [f32; 2], b: [f32; 2], c: [f32; 2], n: usize) -> Vec<[f32; 2]> {
    (0..=n)
        .map(|i| {
            let t = i as f32 / n as f32;
            let u = 1.0 - t;
            [u * u * a[0] + 2.0 * u * t * b[0] + t * t * c[0], u * u * a[1] + 2.0 * u * t * b[1] + t * t * c[1]]
        })
        .collect()
}

// ---- the dial --------------------------------------------------------------------------------------------------------

/// A node's small drawing, after the mock-ups' glyphs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Glyph {
    Sessions,
    People,
    Inventory,
    Settings,
    Exit,
    Mic,
    MicOff,
    Close,
    CatchUp,
}

/// Where a node sits on the dial.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Place {
    /// A moving station on the indexing band.
    Orbit,
    /// A conditional action on the fixed frame.
    Aux,
    /// Fixed controls on either side of the grip.
    Left,
    Right,
}

/// One node on the dial: its caller's id, label and glyph.
#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    pub id: u32,
    pub label: String,
    pub glyph: Glyph,
    pub place: Place,
}

/// What the dial shows: its nodes, and which one's page is open.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DialSpec {
    pub nodes: Vec<Node>,
    pub selected: Option<u32>,
    /// A node drawn in the notice red with a broken ring round it: something there needs the player (People while a
    /// desync stands, @gnosarium-ux's desync-choice design 2).
    pub alert: Option<u32>,
    /// A node with a small dot: something there waits for the player's answer, and it may wait.
    pub waits: Option<u32>,
}

fn glyph(c: &mut Canvas, g: Glyph, at: [f32; 2], k: f32, col: [f32; 3]) {
    let p = |x: f32, y: f32| [at[0] + x * k, at[1] + y * k];
    let w = 2.0;
    let mut s = |pts: Vec<[f32; 2]>, closed: bool| c.stroke(&pts, closed, w, col, 0.95);
    let ring = |cx: f32, cy: f32, r: f32| arc(p(cx, cy), [r * k, r * k], 0.0, 360.0, 40);
    match g {
        Glyph::Sessions => {
            s(ring(0.0, 0.0, 6.0), true);
            let rot = (-20f32).to_radians();
            let e: Vec<[f32; 2]> = (0..=48)
                .map(|i| {
                    let t = (i as f32 / 48.0) * std::f32::consts::TAU;
                    let (x, y) = (11.5 * t.cos(), 3.6 * t.sin());
                    p(x * rot.cos() - y * rot.sin(), x * rot.sin() + y * rot.cos())
                })
                .collect();
            s(e, true);
        }
        Glyph::People => {
            s(ring(-4.5, -3.5, 3.4), true);
            s(ring(4.5, -3.5, 3.4), true);
            s(quad(p(-10.0, 8.0), p(-4.5, -1.0), p(1.0, 8.0), 16), false);
            s(quad(p(-1.0, 8.0), p(4.5, -1.0), p(10.0, 8.0), 16), false);
        }
        Glyph::Inventory => {
            s(vec![p(-7.5, -3.5), p(7.5, -3.5), p(7.5, 8.0), p(-7.5, 8.0)], true);
            s(quad(p(-4.0, -3.5), p(0.0, -11.0), p(4.0, -3.5), 16), false);
        }
        Glyph::Settings => {
            // Three straight rules with sliding diamond cursors.
            for (x, y) in [(-4., -7.), (4., 0.), (-4., 7.)] {
                s(vec![p(-10., y), p(x - 2.6, y)], false);
                s(vec![p(x + 2.6, y), p(10., y)], false);
                s(vec![p(x - 2.6, y), p(x, y - 2.6), p(x + 2.6, y), p(x, y + 2.6)], true);
            }
        }
        Glyph::Exit => {
            s(arc(p(0.0, 0.0), [7.5 * k, 7.5 * k], -48.0, 228.0, 40), false);
            s(vec![p(0.0, -9.5), p(0.0, -1.0)], false);
        }
        Glyph::Mic | Glyph::MicOff => {
            let mut body = arc(p(0.0, -6.0), [3.0 * k, 3.0 * k], 180.0, 360.0, 12);
            body.extend(arc(p(0.0, -1.0), [3.0 * k, 3.0 * k], 0.0, 180.0, 12));
            s(body, true);
            s(quad(p(-6.5, 0.0), p(0.0, 9.0), p(6.5, 0.0), 16), false);
            s(vec![p(0.0, 4.5), p(0.0, 9.0)], false);
            if g == Glyph::MicOff {
                s(vec![p(-8.0, -9.0), p(8.0, 9.0)], false);
            }
        }
        Glyph::CatchUp => {
            for x in [-7., 1.] {
                s(vec![p(x, -6.), p(x + 6., 0.), p(x, 6.)], false);
            }
        }
        Glyph::Close => {
            s(vec![p(-6.0, -6.0), p(6.0, 6.0)], false);
            s(vec![p(-6.0, 6.0), p(6.0, -6.0)], false);
        }
    }
}

/// How the grip shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Grip {
    Plain,
    Hover,
    Held,
}

fn grip_image(g: Grip) -> Arc<OverlayImage> {
    static IMG: std::sync::OnceLock<[Arc<OverlayImage>; 3]> = std::sync::OnceLock::new();
    let imgs = IMG.get_or_init(|| {
        [0.0, 0.35, 0.7].map(|glow| {
            let mut c = Canvas::new([48, 48]);
            let d = [[24.0, 3.0], [45.0, 24.0], [24.0, 45.0], [3.0, 24.0]];
            c.fill_poly(&d, INK, 0.92);
            if glow > 0.0 {
                c.fill_poly(&d, GOLD, glow);
            }
            c.stroke(&d, true, 2.2, GOLD, 0.95);
            c.fill_disc([24.0, 24.0], 4.0, GOLD, 0.9);
            Arc::new(c.image())
        })
    });
    imgs[match g {
        Grip::Plain => 0,
        Grip::Hover => 1,
        Grip::Held => 2,
    }]
    .clone()
}

// ---- the arrangement in the world ------------------------------------------------------------------------------------

/// Where the parts sit, in metres at a rig scale of 1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Arrangement {
    /// The anchor ahead of the head along its level forward, and below it.
    pub ahead: f64,
    pub down: f64,
    /// The dial's plane, tipped back from upright by this many degrees (90 would lie flat).
    pub tilt_deg: f64,
    /// Height of the grip above the anchor.
    pub height: f64,
}

impl Arrangement {
    /// In VR: the dial at about waist height, with room for the wide page in both eyes.
    pub const VR: Arrangement = Arrangement { ahead: VR_RADIUS + GLOBE_Z, down: 0.395, tilt_deg: 34.38, height: 0.62 };
    /// In a 1-radian window keep the reading surface clear of the help strip and fps counter.
    pub const WINDOW: Arrangement = Arrangement { ahead: 1.32, down: 0.26, tilt_deg: 34.38, height: 0.56 };
}

/// The grip's width, and the gap from the gnomon's tip down to the page's top, at scale 1.
const GRIP_M: f64 = 0.045;
const PAGE_GAP: f64 = 0.04;
/// The opening radius through the globe centre, independent of the player's physical lean.
const VR_RADIUS: f64 = 0.856;
const GLOBE_Z: f64 = -0.056;
/// How much of the world behind the two pages is out of focus: all of it. At three quarters, the edges of steps and
/// walls still ran through the lettering.
const PAGE_BLUR: f32 = 1.0;
// Keep the outside right edge in both eyes and the inside clear of the armillary.
const PAGE_WIDTH: f64 = 0.578;
const PAGE_X: f64 = 0.548;

/// The part of the dash a ray meets.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Part {
    /// The gnomon's tip: grab it to move the dash.
    Grip,
    /// The page, and its button there if any.
    Page(Option<u32>),
    /// Left directory or right detail scroll handle.
    Scroll(usize),
    /// A custom page's point that is no button ([`PageHit::Point`]).
    PageAt([f64; 2]),
    /// The dial, and its node there if any.
    Dial(Option<u32>),
}

/// What a page's point is: a button, or a point of its own (a map's spot), as uv across the page.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PageHit {
    Button(u32),
    Point([f64; 2]),
}

/// A page that draws itself, in place of the plain [`MenuPanel`] page: My Domain's map (@domain-eng), the
/// server browser's rows and keypad (@browser-eng). Each lives in its own file; the Gnomon places it on the gnomon,
/// hit-tests its quad and asks it what is under a point.
///
/// Its image should be cached per state, with any static layer drawn once: it is made on the frame thread.
pub trait PageView: Send {
    /// Its width and height in metres at a rig scale of 1.
    fn size_m(&self) -> [f64; 2];
    /// Its image with `hover` shown, and pressed while `pressed`.
    fn image(&mut self, hover: Option<PageHit>, pressed: bool) -> Arc<OverlayImage>;
    /// What is at `uv` (0..1 across from the left, 0..1 down from the top), if anything.
    fn hit(&self, uv: [f64; 2]) -> Option<PageHit>;
}

/// The point of a quad (`size_m`) where its image's pixel `px` (of `size_px`) is, in the quad's own plane.
fn px_local(px: [f32; 2], size_px: [u32; 2], size_m: [f64; 2]) -> DVec3 {
    DVec3::new(
        (px[0] as f64 / size_px[0] as f64 - 0.5) * size_m[0],
        (0.5 - px[1] as f64 / size_px[1] as f64) * size_m[1],
        0.0,
    )
}

/// The dash in the world.
pub struct Gnomon {
    /// The dial's centre, on its diameter; upright, its +Z toward the player.
    pub anchor: WorldPose,
    pub scale: f64,
    pub arrangement: Arrangement,
    pub dial: DialSpec,
    /// The open section's page; its pose follows the anchor ([`Gnomon::set_page`], [`Gnomon::set_anchor`]).
    pub page: MenuPanel,
    /// A page that draws itself, shown instead of `page` while set ([`Gnomon::set_custom`]).
    custom: Option<Box<dyn PageView>>,
    /// The page's quad, whichever page it is.
    page_pose: WorldPose,
    directory: Option<MenuPanel>,
    /// An illustration local to this viewer, never part of a ray target or remote outline.
    pub symbol: Option<Symbol>,
    scroll: [Option<f64>; 2],
    clock: motion::Clock,
    closing: Option<(HostTime, motion::Pose)>,
    motion: motion::Pose,
    cache: Vec<(art::Face, Arc<OverlayImage>)>,
}

impl Gnomon {
    pub fn new(dial: DialSpec, page: PanelSpec, anchor: WorldPose, scale: f64, arrangement: Arrangement) -> Gnomon {
        let clock = motion::Clock::new(art::selected(&dial));
        let mut g = Gnomon {
            anchor,
            scale,
            arrangement,
            dial,
            page: MenuPanel::dashboard(page, anchor, scale),
            custom: None,
            motion: clock.sample(HostTime(0)),
            clock,
            closing: None,
            page_pose: anchor,
            directory: None,
            symbol: None,
            scroll: [None; 2],
            cache: Vec::new(),
        };
        g.place_page();
        g
    }

    /// The anchor `rel` from the head in its level frame (x right, y up, -z ahead; metres at scale 1), turned to face
    /// the head.
    pub fn anchor_at(head: &WorldPose, rel: DVec3, scale: f64) -> WorldPose {
        let yaw = level_yaw(head.rot * DVec3::NEG_Z).unwrap_or(DQuat::IDENTITY);
        let pos = head.moved(yaw * rel * scale).pos;
        WorldPose { pos, rot: level_yaw(offset_vec(pos - head.pos)).unwrap_or(yaw) }
    }

    /// The default `rel` of an arrangement.
    pub fn default_rel(a: &Arrangement) -> DVec3 {
        DVec3::new(0.0, -a.down, -a.ahead)
    }

    /// `anchor`'s `rel` from `head` ([`Gnomon::anchor_at`]'s inverse).
    pub fn rel_of(head: &WorldPose, anchor: &WorldPose, scale: f64) -> DVec3 {
        let rot = level_yaw(head.rot * DVec3::NEG_Z).unwrap_or(DQuat::IDENTITY);
        rot.inverse() * offset_vec(anchor.pos - head.pos) / scale
    }

    pub fn set_anchor(&mut self, anchor: WorldPose, scale: f64) {
        (self.anchor, self.scale) = (anchor, scale);
        self.place_page();
    }

    pub fn set_page(&mut self, spec: PanelSpec) {
        if self.page.spec != spec {
            self.page.spec = spec;
            self.place_page();
        }
    }

    /// Show `view` as the page instead of the plain panel; `None` goes back to the panel.
    pub fn set_custom(&mut self, view: Option<Box<dyn PageView>>) {
        self.custom = view;
        self.place_page();
    }

    /// Whether a custom page is showing.
    pub fn has_custom(&self) -> bool {
        self.custom.is_some()
    }

    fn page_size(&self) -> [f64; 2] {
        match &self.custom {
            Some(v) => {
                // A custom page taller than the room between the tip and the foot is shrunk to fit, so it never
                // covers the dial (which would take the dial's clicks: the page is hit first).
                let s = v.size_m().map(|m| m * self.scale);
                let room = self.page_room();
                let fit = (room / s[1]).min(PAGE_WIDTH * self.scale / s[0]).min(1.);
                s.map(|m| m * fit * self.motion.growth())
            }
            None => self.page.size(),
        }
    }

    /// The tallest page that fits under the tip with a gap above the foot, in metres.
    fn page_room(&self) -> f64 {
        (self.arrangement.height - 2.0 * PAGE_GAP) * self.scale
    }

    /// Move the dash so the gnomon's tip is at `tip`, turned to face `head`.
    pub fn move_tip_to(&mut self, tip: Pos, head: &WorldPose) {
        let up = DVec3::Y * self.arrangement.height * self.scale;
        let pos = WorldPose { pos: tip, rot: DQuat::IDENTITY }.moved(-up).pos;
        let rot = level_yaw(offset_vec(pos - head.pos)).unwrap_or(self.anchor.rot);
        self.set_anchor(WorldPose { pos, rot }, self.scale);
    }

    /// The grip centre.
    pub fn tip(&self) -> Pos {
        self.anchor.moved(self.anchor.rot * DVec3::Y * self.arrangement.height * self.scale).pos
    }

    fn grip_pose(&self) -> WorldPose {
        WorldPose { pos: self.tip(), rot: self.anchor.rot }
    }

    fn grip_size(&self) -> [f64; 2] {
        [GRIP_M * self.scale * self.motion.growth(); 2]
    }

    fn place_page(&mut self) {
        // The plain page is shrunk to fit the same room as a custom one (12-21 point 3: Settings ran down over the
        // dial, which then lost its clicks to the page).
        self.page.scale = self.scale;
        if self.custom.is_none() {
            let [w, h] = self.page.size();
            self.page.scale *= self.motion.growth() * (self.page_room() / h).min(PAGE_WIDTH * self.scale / w).min(1.);
        }
        let h = self.page_size()[1];
        let up = (self.arrangement.height - PAGE_GAP) * self.scale - h / 2.;
        self.page_pose = self.on_arc(PAGE_X, up);
        self.page.pose = self.page_pose;
        self.place_directory();
    }

    /// Advance before picking. Re-sampling after a press applies feedback at the same timestamp.
    pub fn advance(&mut self, now: HostTime, strike: bool) {
        self.motion = self.clock.advance(now, art::selected(&self.dial), strike);
        self.place_page();
    }
    /// After a close, continue only the drawing, with no hits or new presses.
    pub fn withdraw(&mut self, now: HostTime) -> Vec<Overlay> {
        let (start, pose) = *self.closing.get_or_insert((now, self.motion));
        let Some(pose) = pose.withdrawing(now.secs_since(start)) else { return Vec::new() };
        self.motion = pose;
        self.place_page();
        self.overlays((None, None), (None, false), Grip::Plain)
    }
    /// Where a page button's centre is in the world.
    pub fn button_point(&self, id: u32) -> Option<Pos> {
        let right = self.custom.is_none().then_some(&self.page);
        right.into_iter().chain(self.directory.as_ref()).find_map(|panel| {
            let index = panel.spec.buttons.iter().position(|b| b.id == id)?;
            let layout = panel.layout();
            let r = layout.buttons[index];
            let c = [(r[0] + r[2]) as f32 / 2.0, (r[1] + r[3]) as f32 / 2.0];
            Some(self.on_panel(panel.pose, px_local(c, layout.size, panel.size())))
        })
    }

    /// The part of the dash a ray meets first, and where.
    pub fn hit(&self, origin: Pos, dir: DVec3) -> Option<(Part, RayHit)> {
        let grip = hit_quad(&self.grip_pose(), self.grip_size(), origin, dir)
            .filter(|h| (h.uv[0] - 0.5).abs() + (h.uv[1] - 0.5).abs() <= 0.5)
            .map(|h| (Part::Grip, h));
        let page = self.panel_hit(self.page_pose, self.page_size(), origin, dir).map(|h| {
            let part = match &self.custom {
                Some(v) => match v.hit(h.uv) {
                    Some(PageHit::Button(b)) => Part::Page(Some(b)),
                    Some(PageHit::Point(p)) => Part::PageAt(p),
                    None => Part::Page(None),
                },
                None => Part::Page(self.page.button_at(h.uv)),
            };
            (part, h)
        });
        let left = self.directory.as_ref().and_then(|p| {
            self.panel_hit(p.pose, p.size(), origin, dir).map(|h| (Part::Page(p.drawn_button_at(h.uv)), h))
        });
        let dial = self.station_hit(origin, dir);
        // What is drawn on top wins, so a click goes to what the player sees (@shader-reviewer's Low on fd9cdd11):
        // the grip, then the page, then the dial.
        grip.or_else(|| self.rail_hit(origin, dir)).or(left).or(page).or(dial)
    }

    /// Draw the instrument, then the page, then the grip.
    pub fn overlays(
        &mut self,
        dial: (Option<u32>, Option<u32>),
        page: (Option<PageHit>, bool),
        grip: Grip,
    ) -> Vec<Overlay> {
        let mut out = self.mechanism(dial);
        let f = |s: [f64; 2]| s.map(|x| x as f32);
        let hover = match page.0 {
            Some(PageHit::Button(id)) => Some(id),
            _ => None,
        };
        let mut right = match self.custom.as_mut() {
            Some(v) => {
                // Completing an asynchronous list render can change its height.
                // Place the quad from exactly the layout that was just shown.
                let image = v.image(page.0, page.1);
                self.place_page();
                Overlay { radius: None, blur: 0.0, image, pose: self.page_pose, size: f(self.page_size()) }
            }
            None => {
                let b = match page.0 {
                    Some(PageHit::Button(b)) => Some(b),
                    _ => None,
                };
                self.page.overlay(b, b.filter(|_| page.1))
            }
        };
        right.radius = Some(self.arc_radius() as f32);
        right.blur = PAGE_BLUR;
        if let Some(p) = &mut self.directory {
            let mut left = p.overlay(hover, hover.filter(|_| page.1));
            left.radius = right.radius;
            left.blur = PAGE_BLUR;
            // The mechanism ends with one face per node in pick order.
            // Slip the compass behind them without changing their relative order.
            let faces = self.dial.nodes.len();
            let first_face = out.len() - faces;
            self.guides(&mut out, [&left, &right]);
            out[first_face..].rotate_left(faces);
            out.push(left);
        }
        self.draw_rails(&mut out);
        out.push(right);
        out.push(Overlay {
            radius: None,
            blur: 0.0,
            image: grip_image(grip),
            pose: self.grip_pose(),
            size: f(self.grip_size()),
        });
        out
    }
}

/// The upright turn whose -Z points along `dir`'s level part.
fn level_yaw(dir: DVec3) -> Option<DQuat> {
    let level = DVec3::new(dir.x, 0.0, dir.z).try_normalize()?;
    Some(DQuat::from_rotation_arc(DVec3::NEG_Z, level))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::menu::Button;
    use pe_seams::Offset;

    fn at(d: [f64; 3]) -> Pos {
        Pos::ORIGIN.checked_add(Offset(d)).unwrap()
    }

    fn dial() -> DialSpec {
        let n = |id, label: &str, glyph, place| Node { id, label: label.into(), glyph, place };
        DialSpec {
            nodes: vec![
                n(2, "Configuration", Glyph::Settings, Place::Orbit),
                n(3, "Domains", Glyph::Sessions, Place::Orbit),
                n(5, "Kin", Glyph::People, Place::Orbit),
                n(8, "Catch up", Glyph::CatchUp, Place::Aux),
                n(6, "Mic", Glyph::MicOff, Place::Left),
                n(7, "Close", Glyph::Close, Place::Right),
            ],
            selected: Some(3),
            alert: None,
            waits: None,
        }
    }

    fn page() -> PanelSpec {
        PanelSpec {
            left: false,
            title: Some("Sessions".into()),
            buttons: vec![Button::new(10, "Invite a friend")],
            lines: vec![],
        }
    }

    fn head() -> WorldPose {
        WorldPose { pos: at([0.0, 1.6, 0.0]), rot: DQuat::IDENTITY }
    }

    fn gnomon() -> Gnomon {
        let a = Arrangement::VR;
        Gnomon::new(dial(), page(), Gnomon::anchor_at(&head(), Gnomon::default_rel(&a), 1.0), 1.0, a)
    }

    #[test]
    fn an_open_gold_rule_has_a_dark_edge_and_a_faint_shadow_but_no_backing() {
        let mut c = Canvas::new([32, 32]);
        c.outlined_text = true;
        c.stroke(&[[0., 12.5], [32., 12.5]], false, 2., GOLD, 1.);
        let at = |y: usize| c.px[y * 32 + 16];
        assert!(at(12)[0] > 0.8);
        assert!(at(10)[3] > 0.4 && at(10)[0] < 0.05);
        assert!(at(17)[3] > 0. && at(17)[3] < 0.3);
        assert_eq!(at(24)[3], 0.);
    }

    #[test]
    fn the_frame_leaves_the_marks_and_the_selected_name_clear() {
        let mut g = gnomon();
        let mut dir = page();
        dir.title = None;
        dir.buttons[0].enabled = false;
        g.set_directory(dir, [None; 2]);
        let out = g.overlays((None, None), (None, false), Grip::Plain);
        let compass = out.iter().position(|o| o.radius.is_some()).unwrap();
        let first_face = out.iter().position(|o| g.cache.iter().any(|(_, im)| Arc::ptr_eq(im, &o.image))).unwrap();
        assert!(compass < first_face, "the compass cuts through the station symbols");

        let img = &out.iter().find(|o| o.blur > 0.).unwrap().image;
        let (w, h) = (img.width as usize, img.height as usize);
        let pixels = img.rgba.as_chunks::<4>().0;
        // The first tick on the top rule is at x=80. Only the rule casts a shadow.
        assert!(pixels[4 * w + 79][3] > 100);
        assert_eq!(pixels[4 * w + 81][3], 0);
        assert!(pixels[6 * w + 86][3] > 50);
        // The disabled label sits alone in the centre. Its ink is lighter
        // than the old dark grey, but clearly below the chalk of an action.
        let peak = pixels
            .chunks_exact(w)
            .skip(h / 3)
            .take(h / 3)
            .flat_map(|row| &row[w / 3..2 * w / 3])
            .map(|p| p[1])
            .max()
            .unwrap();
        assert!((160..=200).contains(&peak), "selected text green channel: {peak}");
    }

    /// The world is out of focus behind the two pages, and behind nothing else of the menu.
    #[test]
    fn only_the_two_pages_blur_the_world() {
        let mut g = gnomon();
        g.set_directory(page(), [Some(0.4), Some(0.2)]);
        let out = g.overlays((None, None), (None, false), Grip::Plain);
        let blurred: Vec<_> = out.iter().filter(|o| o.blur > 0.0).map(|o| (o.pose, o.blur)).collect();
        assert_eq!(blurred, [(g.directory.as_ref().unwrap().pose, 1.0), (g.page_pose, 1.0)]);
        assert!(out.len() > 4, "{}", out.len());
    }

    #[test]
    fn a_reordered_directory_waits_for_the_new_image_before_picking() {
        let mut g = gnomon();
        let row = |id| PanelSpec { buttons: vec![Button::new(id, "Player")], ..Default::default() };
        g.set_directory(row(21), [None; 2]);
        let paint = |g: &mut Gnomon| {
            g.overlays((None, None), (None, false), Grip::Plain);
        };
        paint(&mut g);
        let ray = offset_vec(g.directory.as_ref().unwrap().pose.pos - head().pos).normalize();
        let hit = |g: &Gnomon| g.hit(head().pos, ray).map(|h| h.0);
        assert_eq!(hit(&g), Some(Part::Page(Some(21))));
        g.set_directory(row(22), [None; 2]);
        assert_eq!(hit(&g), Some(Part::Page(None)), "do not press an unseen name");
        paint(&mut g);
        assert_eq!(hit(&g), Some(Part::Page(Some(22))));
    }

    #[test]
    fn the_dial_is_a_spatial_instrument_with_three_level_stations() {
        let mut g = gnomon();
        let at = |g: &Gnomon, id| offset_vec(g.node_point(id).unwrap() - g.anchor.pos);
        assert!(at(&g, 3).z > 0.03 && at(&g, 5).z > 0.01 && at(&g, 5).z < at(&g, 3).z);
        assert!(at(&g, 5).y > at(&g, 3).y && at(&g, 5).x > at(&g, 3).x);
        let fixed = [6, 7, 8].map(|id| at(&g, id));
        g.advance(HostTime(0), false);
        g.dial.selected = Some(2);
        g.advance(HostTime::from_millis(2000), true);
        for ms in (2000..=3000).step_by(20) {
            g.advance(HostTime::from_millis(ms), false);
            assert_eq!(fixed, [6, 7, 8].map(|id| at(&g, id)));
            for n in &g.dial.nodes {
                let ray = offset_vec(g.node_point(n.id).unwrap() - head().pos).normalize();
                assert_eq!(g.hit(head().pos, ray).map(|h| h.0), Some(Part::Dial(Some(n.id))), "{} at {ms}", n.label);
            }
        }
        assert!(at(&g, 2).z > 0.01);
        // The lowered front station now straddles the ray to the foot. The globe above it is inert.
        let aim = |p| g.hit(head().pos, offset_vec(p - head().pos).normalize()).map(|h| h.0);
        assert_eq!(aim(g.anchor.pos), Some(Part::Dial(Some(3))));
        assert_eq!(aim(g.anchor.moved(DVec3::Y * 0.31).pos), None);
    }

    #[test]
    fn the_reading_surface_does_not_move_on_a_press_and_has_no_backing() {
        let mut g = gnomon();
        g.advance(HostTime(0), false);
        g.advance(HostTime::from_millis(2000), true);
        let place = g.page_pose;
        g.dial.selected = Some(2);
        g.advance(HostTime::from_millis(2100), true);
        g.advance(HostTime::from_millis(3240), false);
        assert_eq!(g.page_pose.pos, place.pos);
        assert_eq!(g.page_pose.rot, place.rot);
        let out = g.overlays((None, None), (None, false), Grip::Plain);
        let image = &out[out.len() - 2].image;
        let clear = image.rgba.as_chunks::<4>().0.iter().filter(|p| p[3] == 0).count();
        assert!(clear > image.rgba.len() / 8, "more than half the page looks into the world");
        for n in g.dial.nodes.iter().filter(|n| n.place == Place::Orbit) {
            let p = g.node_point(n.id).unwrap();
            let x = (p - g.anchor.pos).0[0];
            let expected = match n.glyph {
                Glyph::Settings => -1.,
                Glyph::Sessions => 0.,
                Glyph::People => 1.,
                _ => unreachable!(),
            };
            assert!((x - 0.167 * (67.5_f64.to_radians() * expected).sin()).abs() < 1e-6, "{x}");
        }
        assert!((g.page_pose.pos - g.anchor.pos).0[0] > 0.);
    }

    #[test]
    fn both_panels_and_rails_share_the_fixed_cylinder_through_the_globe() {
        for a in [Arrangement::VR, Arrangement::WINDOW] {
            for scale in [0.5, 1., 1.75] {
                let mut g =
                    Gnomon::new(dial(), page(), Gnomon::anchor_at(&head(), Gnomon::default_rel(&a), scale), scale, a);
                g.set_directory(page(), [Some(0.2), Some(0.7)]);
                g.advance(HostTime(0), false);
                g.advance(HostTime::from_millis(2400), false);
                let radius = (a.ahead + 0.056) * scale;
                let check = |p: Pos| {
                    let v = offset_vec(p - head().pos);
                    assert!((v.x.hypot(v.z) - radius).abs() < 1e-6, "off cylinder {v:?}");
                };
                for p in [g.page.pose, g.directory.as_ref().unwrap().pose] {
                    check(p.pos);
                    let toward = offset_vec(head().pos - p.pos);
                    assert!((p.rot * DVec3::Z).dot(toward) > 0.99999 * radius);
                }
                for side in 0..2 {
                    for t in [0., 0.33, 1.] {
                        let pt = g.rail_point(side, t);
                        check(pt);
                        let dir = offset_vec(pt - head().pos).normalize();
                        assert_eq!(g.hit(head().pos, dir).unwrap().0, Part::Scroll(side));
                        assert!((g.rail_fraction(side, head().pos, dir).unwrap() - t).abs() < 1e-6);
                    }
                }
            }
        }
    }

    #[test]
    fn both_eyes_find_the_globe_and_inner_edges_then_read_each_page_and_rail() {
        use crate::camera::{Camera, DepthRange, Fov};
        for a in [Arrangement::VR, Arrangement::WINDOW] {
            let vr = a == Arrangement::VR;
            let mut g = Gnomon::new(dial(), page(), Gnomon::anchor_at(&head(), Gnomon::default_rel(&a), 1.), 1., a);
            g.advance(HostTime(0), false);
            g.advance(HostTime::from_millis(2400), false);
            let fov =
                if vr { Fov { left: -0.8, right: 0.7, up: 0.75, down: -0.8 } } else { Fov::symmetric(1., 16. / 9.) };
            for dx in [-0.032, 0.032] {
                let visible = |yaw: DQuat, pt: WorldPose| {
                    let eye = head().with_rot(yaw).moved(yaw * DVec3::X * if vr { dx } else { 0. });
                    let cam = Camera::placed(eye, fov, DepthRange::VR);
                    let clip = cam.projection() * cam.model(&pt, [1.; 3]) * glam::Vec4::W;
                    assert!(clip.x.abs() < clip.w && clip.y.abs() < clip.w, "{pt:?} {clip:?}");
                };
                for sign in [-1., 1.] {
                    let face = if vr { g.on_arc(sign * PAGE_X, 0.).rot } else { DQuat::IDENTITY };
                    for y in [PAGE_GAP, a.height - PAGE_GAP] {
                        visible(DQuat::IDENTITY, g.on_arc(sign * 0.21, y));
                        visible(DQuat::IDENTITY, g.on_arc(sign * (PAGE_X - PAGE_WIDTH / 2.), y));
                        for edge in [PAGE_X - PAGE_WIDTH / 2., PAGE_X + PAGE_WIDTH / 2., rails::OUTER] {
                            visible(face, g.on_arc(sign * edge, y));
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn curved_hits_track_the_printed_point_even_when_leaning() {
        let mut g = gnomon();
        g.set_directory(page(), [Some(0.4), Some(0.2)]);
        let eye = head().moved(DVec3::new(-0.14, 0.03, -0.16)).pos;
        for pose in [g.page.pose, g.directory.as_ref().unwrap().pose] {
            let [w, h] = g.page.size();
            for u in [0.001, 0.16, 0.5, 0.9, 0.999] {
                let p = g.on_panel(pose, DVec3::new((u - 0.5) * w, 0.23 * h, 0.));
                let d = offset_vec(p - eye).normalize();
                let hit = g.panel_hit(pose, [w, h], eye, d).unwrap();
                assert!((hit.uv[0] - u).abs() < 1e-7 && (hit.uv[1] - 0.27).abs() < 1e-7);
                assert!((p - hit.point).length() < 1e-7);
            }
        }
        let to = g.on_arc(0., g.arrangement.height / 2.).pos;
        let dir = offset_vec(to - eye).normalize();
        assert!((g.rail_fraction(1, eye, dir).unwrap() - 0.5).abs() < 1e-6);
    }

    #[test]
    fn the_page_stands_upright_under_the_grip() {
        let g = gnomon();
        let top = (g.page.pose.pos - g.anchor.pos).0[1] + g.page.size()[1] / 2.;
        assert!((top - (g.arrangement.height - PAGE_GAP)).abs() < 1e-9);
        assert!((g.page.pose.rot * DVec3::Y).abs_diff_eq(g.anchor.rot * DVec3::Y, 1e-9));
    }

    #[test]
    fn a_ray_names_the_part_it_meets() {
        let g = gnomon();
        let eye = head().pos;
        let toward = |p: Pos| offset_vec(p - eye).normalize();
        assert_eq!(g.hit(eye, toward(g.tip())).map(|h| h.0), Some(Part::Grip));
        // The 72 px heading puts the page centre in the gap above the first button.
        assert_eq!(g.hit(eye, toward(g.page.pose.pos)).map(|h| h.0), Some(Part::Page(None)));
        assert_eq!(g.hit(eye, toward(g.button_point(10).unwrap())).map(|h| h.0), Some(Part::Page(Some(10))));
        for n in &g.dial.nodes {
            let p = g.node_point(n.id).unwrap();
            assert_eq!(g.hit(eye, toward(p)).map(|h| h.0), Some(Part::Dial(Some(n.id))), "{}", n.label);
        }
        assert!(g.hit(eye, DVec3::Z).is_none(), "behind");
    }

    #[test]
    fn moving_the_tip_moves_everything_and_keeps_the_dash_facing_the_head() {
        let mut g = gnomon();
        let to = at([0.4, 1.5, -0.4]);
        g.move_tip_to(to, &head());
        assert!((g.tip() - to).length() < 1e-9);
        let face = g.anchor.rot * DVec3::Z;
        let back = offset_vec(head().pos - g.anchor.pos);
        let back = DVec3::new(back.x, 0.0, back.z).normalize();
        assert!((face - back).length() < 1e-9, "{face:?} {back:?}");
        // The anchor round-trips through rel.
        let rel = Gnomon::rel_of(&head(), &g.anchor, 1.0);
        assert!((Gnomon::anchor_at(&head(), rel, 1.0).pos - g.anchor.pos).length() < 1e-9);
    }

    #[test]
    fn the_dial_image_shows_hover_press_and_selection_and_is_cached() {
        let mut g = gnomon();
        // Sample the fill between the slider glyph and the inner ring.
        let at_node = |img: &OverlayImage| img.rgba[((58 * img.width + img.width / 2 + 26) * 4) as usize];
        let mut draw = |hover, press, grip| g.overlays((hover, press), (None, false), grip);
        let a = draw(None, None, Grip::Plain);
        let b = draw(None, None, Grip::Hover);
        assert!(a.len() <= 28);
        assert!(a.iter().zip(&b).take(a.len() - 1).all(|(a, b)| Arc::ptr_eq(&a.image, &b.image)));
        assert!(!Arc::ptr_eq(&a.last().unwrap().image, &b.last().unwrap().image));
        let hover = draw(Some(2), None, Grip::Plain);
        let press = draw(Some(2), Some(2), Grip::Plain);
        let idx = a.iter().zip(&hover).position(|(a, b)| !Arc::ptr_eq(&a.image, &b.image)).unwrap();
        assert!(at_node(&hover[idx].image) > at_node(&a[idx].image));
        assert!(at_node(&press[idx].image) > at_node(&hover[idx].image));
        g.dial.selected = Some(2);
        let c = g.overlays((None, None), (None, false), Grip::Plain);
        assert!(at_node(&c[idx].image) > at_node(&a[idx].image));
        // Something that waits is a dot beside it, and nothing else changes.
        g.dial.selected = None;
        g.dial.waits = Some(2);
        let waits = g.overlays((None, None), (None, false), Grip::Plain);
        let dot = |i: &OverlayImage| i.rgba[((20 * i.width + i.width / 2 + 30) * 4 + 3) as usize];
        assert!(dot(&waits[idx].image) > 200 && dot(&a[idx].image) < 100);
        g.dial.selected = Some(2);
        g.dial.waits = None;
        g.dial.alert = Some(2);
        let alert = g.overlays((None, None), (None, false), Grip::Plain);
        let img = &alert[idx].image;
        // The alert leaves a gap on the right. Hover has a continuous outer guide.
        let centre = img.width / 2;
        let alpha = ((50 * img.width + centre + 44) * 4 + 3) as usize;
        assert!(hover[idx].image.rgba[alpha] > img.rgba[alpha]);
        for y in [84, 94] {
            let i = ((y * img.width + centre) * 4) as usize;
            assert!(img.rgba[i] > img.rgba[i + 1] && img.rgba[i + 3] > 0, "alert ring {y}");
        }
    }

    #[test]
    fn the_window_arrangement_fits_a_one_radian_view() {
        let a = Arrangement::WINDOW;
        let g = Gnomon::new(dial(), page(), Gnomon::anchor_at(&head(), Gnomon::default_rel(&a), 1.0), 1.0, a);
        // In tan of the angle from the view's centre: the help strip covers below -0.38, the fps counter above 0.42.
        let (below, above) = (-0.36, 0.42);
        let eye = head().pos;
        let mut pts: Vec<Pos> = g
            .dial
            .nodes
            .iter()
            .flat_map(|n| {
                let p = g.node_point(n.id).unwrap();
                [
                    WorldPose { pos: p, rot: DQuat::IDENTITY }.moved(DVec3::Y * 0.03).pos,
                    WorldPose { pos: p, rot: DQuat::IDENTITY }.moved(-DVec3::Y * 0.056).pos,
                ]
            })
            .collect();
        pts.push(g.grip_pose().moved(DVec3::Y * GRIP_M / 2.0).pos);
        for p in pts {
            let v = offset_vec(p - eye);
            let t = v.y / -v.z;
            assert!(t > below && t < above, "{v:?} ({t}) is outside the clear band");
        }
    }

    /// A page that draws itself: a fixed image, a button in its top half, points in its bottom half.
    struct Fake(Arc<OverlayImage>);

    impl PageView for Fake {
        fn size_m(&self) -> [f64; 2] {
            [0.3, 0.2]
        }
        fn image(&mut self, _: Option<PageHit>, _: bool) -> Arc<OverlayImage> {
            self.0.clone()
        }
        fn hit(&self, uv: [f64; 2]) -> Option<PageHit> {
            Some(if uv[1] < 0.5 { PageHit::Button(9) } else { PageHit::Point(uv) })
        }
    }

    #[test]
    fn a_custom_page_stands_on_the_gnomon_and_names_its_buttons_and_points() {
        let mut g = gnomon();
        let img = Arc::new(OverlayImage { width: 1, height: 1, rgba: vec![0; 4] });
        g.set_custom(Some(Box::new(Fake(img.clone()))));
        let o = g.overlays((None, None), (None, false), Grip::Plain);
        assert!(
            Arc::ptr_eq(&o[o.len() - 2].image, &img) && o[o.len() - 2].size == [0.3, 0.2],
            "its image, at its size"
        );
        let top = (o[o.len() - 2].pose.pos - Pos::ORIGIN).0[1] + 0.1;
        assert!((top - (1.825 - PAGE_GAP)).abs() < 1e-6, "its top under the tip");
        let eye = head().pos;
        let at = |dy: f64| offset_vec(o[o.len() - 2].pose.moved(DVec3::new(0.0, dy, 0.0)).pos - eye).normalize();
        assert_eq!(g.hit(eye, at(0.05)).map(|h| h.0), Some(Part::Page(Some(9))));
        assert!(matches!(g.hit(eye, at(-0.05)).map(|h| h.0), Some(Part::PageAt(p)) if p[1] > 0.5));
        g.set_custom(None);
        assert!(!g.has_custom());
        let ray = offset_vec(g.button_point(10).unwrap() - eye).normalize();
        assert_eq!(g.hit(eye, ray).map(|h| h.0), Some(Part::Page(Some(10))));
    }

    #[test]
    fn a_custom_page_too_tall_for_the_gnomon_is_shrunk_to_stay_above_the_foot() {
        let a = Arrangement::WINDOW;
        let mut g = Gnomon::new(dial(), page(), Gnomon::anchor_at(&head(), Gnomon::default_rel(&a), 1.0), 1.0, a);
        let img = Arc::new(OverlayImage { width: 1, height: 1, rgba: vec![0; 4] });
        struct Tall(Arc<OverlayImage>);
        impl PageView for Tall {
            fn size_m(&self) -> [f64; 2] {
                [0.36, 0.50]
            }
            fn image(&mut self, _: Option<PageHit>, _: bool) -> Arc<OverlayImage> {
                self.0.clone()
            }
            fn hit(&self, _: [f64; 2]) -> Option<PageHit> {
                Some(PageHit::Button(9))
            }
        }
        g.set_custom(Some(Box::new(Tall(img))));
        let o = g.overlays((None, None), (None, false), Grip::Plain);
        let room = a.height - 2.0 * PAGE_GAP;
        assert!((f64::from(o[o.len() - 2].size[1]) - room).abs() < 1e-6, "{:?}", o[o.len() - 2].size);
        assert!(
            (f64::from(o[o.len() - 2].size[0]) / f64::from(o[o.len() - 2].size[1]) - 0.36 / 0.50).abs() < 1e-6,
            "its shape kept"
        );
        let foot = g.anchor.pos;
        let bottom = (o[o.len() - 2].pose.pos - foot).0[1] - f64::from(o[o.len() - 2].size[1]) / 2.0;
        assert!(bottom >= PAGE_GAP - 1e-6, "its bottom stays above the foot: {bottom}");
        // A dial node is the dial's again.
        let eye = head().pos;
        for n in &g.dial.nodes {
            let at = g.node_point(n.id).unwrap();
            let hit = g.hit(eye, offset_vec(at - eye).normalize()).map(|h| h.0);
            assert!(matches!(hit, Some(Part::Dial(_))), "{:?}: {hit:?}", n.place);
        }
    }

    /// (12-21 point 3) A plain page too tall for the gnomon (Settings with every debug switch) is shrunk like a custom
    /// one: it stays above the foot, keeps its shape, its buttons are still hit where they are drawn, and every dial
    /// node is the dial's. Red before: the page hung over the dial.
    #[test]
    fn a_plain_page_too_tall_for_the_gnomon_is_shrunk_to_stay_above_the_foot() {
        for a in [Arrangement::VR, Arrangement::WINDOW] {
            let mut g = Gnomon::new(dial(), page(), Gnomon::anchor_at(&head(), Gnomon::default_rel(&a), 1.0), 1.0, a);
            let tall = PanelSpec {
                buttons: (0..14).map(|i| Button::new(100 + i, format!("Switch {i}"))).collect(),
                lines: vec!["a line".into(); 3],
                ..page()
            };
            let natural = MenuPanel::dashboard(tall.clone(), g.page.pose, 1.0).size();
            g.set_page(tall);
            let overlays = g.overlays((None, None), (None, false), Grip::Plain);
            let page = &overlays[overlays.len() - 2];
            let room = a.height - 2.0 * PAGE_GAP;
            assert!(natural[1] > room, "the test page is too tall: {natural:?}");
            assert!((f64::from(page.size[1]) - room).abs() < 1e-6, "{:?}", page.size);
            let shape = f64::from(page.size[0]) / f64::from(page.size[1]);
            assert!((shape - natural[0] / natural[1]).abs() < 1e-6, "its shape kept");
            let bottom = (page.pose.pos - g.anchor.pos).0[1] - f64::from(page.size[1]) / 2.0;
            assert!(bottom >= PAGE_GAP - 1e-6, "its bottom stays above the foot: {bottom}");
            let eye = head().pos;
            for n in &g.dial.nodes {
                let at = g.node_point(n.id).unwrap();
                let hit = g.hit(eye, offset_vec(at - eye).normalize()).map(|h| h.0);
                assert!(matches!(hit, Some(Part::Dial(_))), "{:?}: {hit:?}", n.place);
            }
            let at = g.button_point(113).expect("the last switch");
            let hit = g.hit(eye, offset_vec(at - eye).normalize()).map(|h| h.0);
            assert_eq!(hit, Some(Part::Page(Some(113))), "the last switch is hit where it is drawn");
        }
    }

    #[test]
    fn the_outline_others_see_sits_where_the_owners_dash_is_and_shows_no_sections() {
        let mut g = gnomon();
        let own = g.overlays((None, None), (None, false), Grip::Plain);
        let out = outline_overlays(&g.anchor, g.scale, &g.arrangement);
        for (o, m) in out.iter().zip([&own[1], &own[8]]) {
            assert!((o.pose.pos - m.pose.pos).length() < 1e-9);
            assert!(o.image.rgba.as_chunks::<4>().0.iter().any(|p| p[3] > 0));
            // Everything except the rim must be clear.
            for (i, p) in o.image.rgba.as_chunks::<4>().0.iter().enumerate().filter(|(_, p)| p[3] > 0) {
                let x = (i % 512) as f32 - 256.;
                let y = (i / 512) as f32 - 256.;
                assert!(x.hypot(y) > 246., "ink inside outline {p:?}");
            }
        }
        g.dial.selected = Some(2);
        g.dial.alert = Some(5);
        g.advance(HostTime(0), true);
        let again = outline_overlays(&g.anchor, g.scale, &g.arrangement);
        assert!(again.iter().zip(&out).all(|(a, b)| Arc::ptr_eq(&a.image, &b.image)));
    }

    /// Writes the dash's images, over the mock-ups' dark background, to `$PE_GNOMON_PREVIEW/*.png` for a look by eye.
    #[test]
    #[ignore = "writes files; run by hand with PE_GNOMON_PREVIEW set"]
    fn preview() {
        let Ok(dir) = std::env::var("PE_GNOMON_PREVIEW") else { return };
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
        let mut g = gnomon();
        for (i, o) in g.overlays((Some(2), None), (None, false), Grip::Plain).iter().enumerate() {
            save(&format!("layer-{i}"), &o.image);
        }
        save("grip", &grip_image(Grip::Hover));
        let page = PanelSpec {
            left: false,
            title: Some("Sessions".into()),
            buttons: vec![
                Button::new(1, "Invite a friend"),
                Button::new(2, "Join a session"),
                Button::new(3, "New session"),
            ],
            lines: vec!["Your session. Invite valid for 52 min".into()],
        };
        save("page", &crate::menu::render(&page, Some(2), None));
    }
}
