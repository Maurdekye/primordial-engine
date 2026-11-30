//! My Domain's page (@domain-eng; app.md 4.1a, C11): a top-down map of the home's floor, one icon per top-level
//! object at its x, z, up the page ahead (-z), and the page's buttons below it.
//!
//! The map knows nothing of worlds: pe-app gives it icons (a glyph, a short name, a position across the map) and
//! buttons, and maps its hits back to objects and actions. A hit on an icon is `PageHit::Button(ICON_BASE + i)`, a
//! hit on the map elsewhere is `PageHit::Point(uv)` with `uv` across the map itself (0..1 from its left and top), and
//! a hit on a button is that button's id.
//!
//! The image is drawn only when the content, the hover or the press changes; the backdrop and grid are drawn once.

use std::sync::Arc;

use crate::gnomon::{PageHit, PageView};
use crate::menu::{Button, CHALK, Canvas, DASH_WIDTH, GOLD, INK, METRES_PER_PX, PANEL_PX, VEIL};
use crate::scene::OverlayImage;

/// An icon's hit is `PageHit::Button(ICON_BASE + its index)`; button ids must stay below it.
pub const ICON_BASE: u32 = 1 << 20;

const MARGIN: u32 = 16;
const HEADER: u32 = 40;
const PAGE_WIDTH: u32 = DASH_WIDTH * PANEL_PX;
const BODY_WIDTH: u32 = PAGE_WIDTH - 2 * MARGIN;
const MAP: u32 = PANEL_PX - 2 * MARGIN;
const ROW: u32 = 64;
const GAP: u32 = 10;
const PER_ROW: usize = 2;
/// Grid lines across the map (one a metre on the 8 m home).
const GRID: u32 = 8;
const ICON_R: f32 = 11.0;
/// How near an icon's centre a point must be to hit it, in pixels.
const PICK_R: f32 = 20.0;
/// The grid a spot's ring snaps to while the ray moves over the map, in pixels.
const SNAP_PX: u32 = 8;
const NAME_PX: f32 = 17.0;
const CATALOG_COLUMNS: usize = 4;
const CATALOG_ROW: u32 = 68;
const HEADER_PX: f32 = 26.0;
const LABEL_PX: f32 = 28.0;
const DIM: [f32; 3] = [0.20, 0.19, 0.17];

/// An icon's shape: what the object is, at a glance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MapGlyph {
    Box,
    Sphere,
    Capsule,
    Folder,
    Other,
}

/// One icon: `uv` across the map (0..1 from its left and top).
#[derive(Clone, Debug, PartialEq)]
pub struct MapIcon {
    pub glyph: MapGlyph,
    pub name: String,
    pub uv: [f32; 2],
}

/// What the page shows.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MapContent {
    /// One line above the map ("My Domain · you're here").
    pub header: String,
    /// The last act's result (a Take out or Keep, or why it couldn't), shown in place of the header while set.
    pub note: Option<String>,
    pub icons: Vec<MapIcon>,
    /// Lay out read-only catalogue icons in order, independent of their map positions.
    pub catalogue: bool,
    pub selected: Option<usize>,
    pub buttons: Vec<Button>,
}

/// The page.
pub struct MapPage {
    content: MapContent,
    base: Canvas,
    last: Option<(Option<PageHit>, bool, Arc<OverlayImage>)>,
}

fn rows(n: usize) -> u32 {
    n.div_ceil(PER_ROW) as u32
}

fn height(buttons: usize, body: u32) -> u32 {
    let b = rows(buttons);
    MARGIN + HEADER + body + if b > 0 { GAP + b * ROW + (b - 1) * GAP } else { 0 } + MARGIN
}

fn body_rect(width: u32, height: u32) -> [u32; 4] {
    let left = (PAGE_WIDTH - width) / 2;
    [left, MARGIN + HEADER, left + width, MARGIN + HEADER + height]
}

fn button_rect(i: usize, body: u32) -> [u32; 4] {
    let w = (BODY_WIDTH - GAP * (PER_ROW as u32 - 1)) / PER_ROW as u32;
    let (r, c) = ((i / PER_ROW) as u32, (i % PER_ROW) as u32);
    let x = MARGIN + c * (w + GAP);
    let y = MARGIN + HEADER + body + GAP + r * (ROW + GAP);
    [x, y, x + w, y + ROW]
}

fn icon_px(uv: [f32; 2]) -> [f32; 2] {
    let m = body_rect(MAP, MAP);
    [m[0] as f32 + uv[0].clamp(0.0, 1.0) * MAP as f32, m[1] as f32 + uv[1].clamp(0.0, 1.0) * MAP as f32]
}

fn backdrop(content: &MapContent) -> Canvas {
    let body = body_height(content);
    let mut c = Canvas::new([PAGE_WIDTH, height(content.buttons.len(), body)]);
    c.fill([0, 0, c.size[0], c.size[1]], VEIL.0, VEIL.1);
    let rect = body_rect(body_width(content), body);
    let m = rect.map(|v| v as f32);
    c.fill(rect, INK, 0.6);
    if content.catalogue {
        c.outline(m, 2.0, GOLD, 0.9);
        return c;
    }
    for k in 1..GRID {
        let t = k as f32 / GRID as f32;
        let x = m[0] + t * MAP as f32;
        let y = m[1] + t * MAP as f32;
        c.stroke(&[[x, m[1]], [x, m[3]]], false, 1.0, CHALK, 0.12);
        c.stroke(&[[m[0], y], [m[2], y]], false, 1.0, CHALK, 0.12);
    }
    c.outline(m, 2.0, GOLD, 0.9);
    // "Ahead" is up the page: a small mark at the top edge's middle.
    let mid = (m[0] + m[2]) / 2.0;
    c.fill_poly(&[[mid - 7.0, m[1] + 2.0], [mid + 7.0, m[1] + 2.0], [mid, m[1] + 12.0]], GOLD, 0.7);
    c
}

fn body_width(content: &MapContent) -> u32 {
    if content.catalogue { BODY_WIDTH } else { MAP }
}

fn body_height(content: &MapContent) -> u32 {
    if content.catalogue { content.icons.len().div_ceil(CATALOG_COLUMNS).max(1) as u32 * CATALOG_ROW } else { MAP }
}

fn catalogue_icon_px(i: usize) -> [f32; 2] {
    let width = BODY_WIDTH as f32 / CATALOG_COLUMNS as f32;
    [
        MARGIN as f32 + (0.5 + (i % CATALOG_COLUMNS) as f32) * width,
        (MARGIN + HEADER + 24 + (i / CATALOG_COLUMNS) as u32 * CATALOG_ROW) as f32,
    ]
}

fn icon_label_rect(at: [f32; 2]) -> [u32; 4] {
    let y = (at[1] + ICON_R + 3.0) as u32;
    let half = (BODY_WIDTH / CATALOG_COLUMNS as u32 / 2 - 10) as i64;
    let x = (at[0] as i64).clamp(half, i64::from(PAGE_WIDTH) - half);
    [(x - half) as u32, y, (x + half) as u32, y + 24]
}

fn circle(at: [f32; 2], r: f32) -> Vec<[f32; 2]> {
    (0..24)
        .map(|k| {
            let a = k as f32 / 24.0 * std::f32::consts::TAU;
            [at[0] + r * a.cos(), at[1] + r * a.sin()]
        })
        .collect()
}

fn glyph(c: &mut Canvas, g: MapGlyph, at: [f32; 2], col: [f32; 3]) {
    let r = ICON_R;
    c.fill_disc(at, r + 3.0, INK, 0.85);
    match g {
        MapGlyph::Box => c.outline([at[0] - r * 0.8, at[1] - r * 0.8, at[0] + r * 0.8, at[1] + r * 0.8], 2.0, col, 1.0),
        MapGlyph::Sphere => c.stroke(&circle(at, r * 0.85), true, 2.0, col, 1.0),
        MapGlyph::Capsule => {
            let (w, h) = (r * 0.45, r * 0.9);
            let mut pts = Vec::new();
            for k in 0..=8 {
                let a = std::f32::consts::PI * k as f32 / 8.0;
                pts.push([at[0] + w * a.cos(), at[1] - h + w - w * a.sin()]);
            }
            for k in 0..=8 {
                let a = std::f32::consts::PI * k as f32 / 8.0;
                pts.push([at[0] - w * a.cos(), at[1] + h - w + w * a.sin()]);
            }
            c.stroke(&pts, true, 2.0, col, 1.0);
        }
        MapGlyph::Folder => {
            let (x0, x1, y0, y1) = (at[0] - r * 0.9, at[0] + r * 0.9, at[1] - r * 0.6, at[1] + r * 0.7);
            c.stroke(
                &[[x0, y1], [x0, y0 - 3.0], [x0 + r * 0.7, y0 - 3.0], [x0 + r * 0.9, y0], [x1, y0], [x1, y1]],
                true,
                2.0,
                col,
                1.0,
            );
        }
        MapGlyph::Other => {
            let d = r * 0.8;
            c.stroke(
                &[[at[0], at[1] - d], [at[0] + d, at[1]], [at[0], at[1] + d], [at[0] - d, at[1]]],
                true,
                2.0,
                col,
                1.0,
            );
        }
    }
}

impl MapPage {
    pub fn new(content: MapContent) -> MapPage {
        MapPage { base: backdrop(&content), content, last: None }
    }

    /// Show `content`; nothing is redrawn if it is what the page already shows.
    pub fn set(&mut self, content: MapContent) {
        if content == self.content {
            return;
        }
        if content.buttons.len() != self.content.buttons.len()
            || content.catalogue != self.content.catalogue
            || body_height(&content) != body_height(&self.content)
        {
            self.base = backdrop(&content);
        }
        self.content = content;
        self.last = None;
    }

    pub fn content(&self) -> &MapContent {
        &self.content
    }

    fn icon_position(&self, i: usize, icon: &MapIcon) -> [f32; 2] {
        if self.content.catalogue { catalogue_icon_px(i) } else { icon_px(icon.uv) }
    }

    /// The hover as drawn, so a ray that moves a little doesn't redraw the page each frame (@gnosarium-ux's M2): a
    /// point on the map draws nothing with no selection, and otherwise its ring snaps to a grid [`SNAP_PX`] apart.
    fn drawn(&self, hover: Option<PageHit>) -> Option<PageHit> {
        match hover {
            Some(PageHit::Point(_)) if self.content.selected.is_none() => None,
            Some(PageHit::Point(uv)) => {
                let step = f64::from(SNAP_PX) / f64::from(MAP);
                Some(PageHit::Point(uv.map(|v| ((v / step).floor() + 0.5) * step)))
            }
            h => h,
        }
    }

    fn draw(&self, hover: Option<PageHit>, pressed: bool) -> OverlayImage {
        let mut c = Canvas { size: self.base.size, px: self.base.px.clone() };
        let w = c.size[0];
        let (line, ink) = match &self.content.note {
            Some(n) => (n, GOLD),
            None => (&self.content.header, CHALK),
        };
        c.text_centred([MARGIN, MARGIN, w - MARGIN, MARGIN + HEADER], line, HEADER_PX, ink);
        for (i, icon) in self.content.icons.iter().enumerate() {
            let at = self.icon_position(i, icon);
            let hit = hover == Some(PageHit::Button(ICON_BASE + i as u32));
            let chosen = self.content.selected == Some(i);
            if chosen || hit {
                let a = if chosen && hit && pressed {
                    1.0
                } else if chosen {
                    0.95
                } else {
                    0.5
                };
                c.stroke(&circle(at, ICON_R + 6.0), true, 2.5, GOLD, a);
            }
            glyph(&mut c, icon.glyph, at, if chosen { GOLD } else { CHALK });
            if self.content.catalogue {
                c.text_centred(icon_label_rect(at), &icon.name, NAME_PX, CHALK);
            }
        }
        if !self.content.catalogue {
            let pointed = match hover {
                Some(PageHit::Button(id)) if id >= ICON_BASE => Some((id - ICON_BASE) as usize),
                _ => self.content.selected,
            };
            if let Some(icon) = pointed.and_then(|i| self.content.icons.get(i)) {
                // Give the pointed object a dedicated line instead of stacking names on the floor.
                c.text_centred(
                    [MARGIN, MARGIN + HEADER, (PAGE_WIDTH - MAP) / 2 - MARGIN, MARGIN + HEADER + 32],
                    &icon.name,
                    NAME_PX,
                    CHALK,
                );
            }
        }
        if let Some(PageHit::Point(uv)) = hover {
            let at = icon_px([uv[0] as f32, uv[1] as f32]);
            if self.content.selected.is_some() {
                c.stroke(&circle(at, ICON_R), true, 1.5, GOLD, if pressed { 0.9 } else { 0.5 });
            }
        }
        for (i, b) in self.content.buttons.iter().enumerate() {
            let r = button_rect(i, body_height(&self.content));
            c.fill(r, INK, 0.9);
            let lit = b.enabled && hover == Some(PageHit::Button(b.id));
            if lit {
                c.fill(r, GOLD, if pressed { 0.38 } else { 0.16 });
            }
            c.outline(r.map(|v| v as f32), 1.5, if b.enabled { GOLD } else { DIM }, 0.9);
            c.text_centred(r, &b.label, LABEL_PX, if b.enabled { CHALK } else { DIM });
        }
        c.image()
    }
}

impl PageView for MapPage {
    fn size_m(&self) -> [f64; 2] {
        [f64::from(self.base.size[0]) * METRES_PER_PX, f64::from(self.base.size[1]) * METRES_PER_PX]
    }

    fn image(&mut self, hover: Option<PageHit>, pressed: bool) -> Arc<OverlayImage> {
        let hover = self.drawn(hover);
        if let Some((h, p, img)) = &self.last
            && *h == hover
            && *p == pressed
        {
            return img.clone();
        }
        let img = Arc::new(self.draw(hover, pressed));
        self.last = Some((hover, pressed, img.clone()));
        img
    }

    fn hit(&self, uv: [f64; 2]) -> Option<PageHit> {
        let px = [uv[0] * f64::from(self.base.size[0]), uv[1] * f64::from(self.base.size[1])];
        let body = body_height(&self.content);
        let m = body_rect(body_width(&self.content), body).map(f64::from);
        if px[0] >= m[0] && px[0] < m[2] && px[1] >= m[1] && px[1] < m[3] {
            let near = self
                .content
                .icons
                .iter()
                .enumerate()
                .map(|(i, icon)| {
                    let at = self.icon_position(i, icon);
                    (i, (f64::from(at[0]) - px[0]).hypot(f64::from(at[1]) - px[1]))
                })
                .filter(|&(_, d)| d <= f64::from(PICK_R))
                .min_by(|a, b| a.1.total_cmp(&b.1));
            if let Some((i, _)) = near {
                return Some(PageHit::Button(ICON_BASE + i as u32));
            }
            if self.content.catalogue {
                return None;
            }
            return Some(PageHit::Point([(px[0] - m[0]) / f64::from(MAP), (px[1] - m[1]) / f64::from(MAP)]));
        }
        self.content.buttons.iter().enumerate().find_map(|(i, b)| {
            let r = button_rect(i, body).map(f64::from);
            (b.enabled && px[0] >= r[0] && px[0] < r[2] && px[1] >= r[1] && px[1] < r[3])
                .then_some(PageHit::Button(b.id))
        })
    }
}

/// A page the caller keeps a hold of after handing it to the Gnomon ([`crate::gnomon::Gnomon::set_custom`]), so it
/// can change what it shows each frame: `SharedPage(page.clone())` goes to the Gnomon, the caller keeps `page`.
pub struct SharedPage<T>(pub Arc<std::sync::Mutex<T>>);

impl<T: PageView> PageView for SharedPage<T> {
    fn size_m(&self) -> [f64; 2] {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).size_m()
    }

    fn image(&mut self, hover: Option<PageHit>, pressed: bool) -> Arc<OverlayImage> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).image(hover, pressed)
    }

    fn hit(&self, uv: [f64; 2]) -> Option<PageHit> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).hit(uv)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page() -> MapPage {
        MapPage::new(MapContent {
            header: "My Domain".into(),
            note: None,
            icons: vec![
                MapIcon { glyph: MapGlyph::Box, name: "Box".into(), uv: [0.25, 0.5] },
                MapIcon { glyph: MapGlyph::Folder, name: "Crate".into(), uv: [0.75, 0.25] },
            ],
            catalogue: false,
            selected: Some(0),
            buttons: vec![
                Button::new(1, "Enter"),
                Button::new(2, "Take out"),
                Button { enabled: false, ..Button::new(3, "Keep in My Domain") },
            ],
        })
    }

    /// The page uv of a point `uv` across the map.
    fn on_map(p: &MapPage, uv: [f32; 2]) -> [f64; 2] {
        let at = icon_px(uv);
        [f64::from(at[0]) / f64::from(p.base.size[0]), f64::from(at[1]) / f64::from(p.base.size[1])]
    }

    #[test]
    fn catalogue_icons_and_labels_have_separate_space_and_hits() {
        let mut p = page();
        let mut content = p.content().clone();
        content.catalogue = true;
        let duplicate = content.icons[0].clone();
        content.icons.resize(17, duplicate);
        p.set(content);
        let to_uv =
            |at: [f32; 2]| [f64::from(at[0]) / f64::from(p.base.size[0]), f64::from(at[1]) / f64::from(p.base.size[1])];
        for (i, icon) in p.content().icons.iter().enumerate() {
            let at = p.icon_position(i, icon);
            let a = icon_label_rect(at);
            assert_eq!(p.hit(to_uv(at)), Some(PageHit::Button(ICON_BASE + i as u32)));
            assert!(a[0] >= MARGIN && a[2] <= PAGE_WIDTH - MARGIN);
            assert!(a[3] <= body_rect(BODY_WIDTH, body_height(p.content()))[3]);
            for (j, other) in p.content().icons.iter().enumerate().take(i) {
                let prev = p.icon_position(j, other);
                assert!((at[0] - prev[0]).hypot(at[1] - prev[1]) > 2.0 * PICK_R);
                let b = icon_label_rect(prev);
                assert!(a[0] >= b[2] || a[1] >= b[3] || b[0] >= a[2] || b[1] >= a[3]);
            }
        }
        assert_eq!(p.hit(to_uv([(MARGIN + 3) as f32, (MARGIN + HEADER + 3) as f32])), None);
    }

    #[test]
    fn a_point_names_the_icon_near_it_or_the_spot_on_the_map() {
        let p = page();
        assert_eq!(p.hit(on_map(&p, [0.25, 0.5])), Some(PageHit::Button(ICON_BASE)));
        assert_eq!(p.hit(on_map(&p, [0.76, 0.26])), Some(PageHit::Button(ICON_BASE + 1)), "near enough");
        let Some(PageHit::Point(uv)) = p.hit(on_map(&p, [0.5, 0.9])) else { panic!("an empty spot") };
        assert!((uv[0] - 0.5).abs() < 1e-3 && (uv[1] - 0.9).abs() < 1e-3, "{uv:?}");
    }

    #[test]
    fn a_point_names_an_enabled_button_and_nothing_in_the_margin() {
        let p = page();
        let h = f64::from(p.base.size[1]);
        let centre =
            |r: [u32; 4]| [f64::from(r[0] + r[2]) / 2.0 / f64::from(PAGE_WIDTH), f64::from(r[1] + r[3]) / 2.0 / h];
        assert_eq!(p.hit(centre(button_rect(0, MAP))), Some(PageHit::Button(1)));
        assert_eq!(p.hit(centre(button_rect(1, MAP))), Some(PageHit::Button(2)));
        assert_eq!(p.hit(centre(button_rect(2, MAP))), None, "disabled");
        assert_eq!(p.hit([0.005, 0.5]), None);
        assert_eq!(p.base.size[1], height(3, MAP));
        let s = p.size_m();
        assert!(
            (s[0] - f64::from(PAGE_WIDTH) * METRES_PER_PX).abs() < 1e-12
                && (s[1] - f64::from(height(3, MAP)) * METRES_PER_PX).abs() < 1e-12
        );
    }

    #[test]
    fn the_image_is_drawn_again_only_when_something_changed() {
        let mut p = page();
        let a = p.image(None, false);
        assert!(Arc::ptr_eq(&a, &p.image(None, false)));
        let b = p.image(Some(PageHit::Button(1)), false);
        assert!(!Arc::ptr_eq(&a, &b));
        assert!(Arc::ptr_eq(&b, &p.image(Some(PageHit::Button(1)), false)));
        let same = p.content().clone();
        p.set(same);
        assert!(Arc::ptr_eq(&b, &p.image(Some(PageHit::Button(1)), false)), "the same content");
        let mut moved = p.content().clone();
        moved.icons[0].uv = [0.3, 0.5];
        p.set(moved);
        assert!(!Arc::ptr_eq(&b, &p.image(Some(PageHit::Button(1)), false)));
        assert_eq!((b.width, b.height), (PAGE_WIDTH, height(3, MAP)));
    }

    /// Pointing at the map doesn't redraw the page for every small move of the ray (@gnosarium-ux's M2): with no
    /// selection a point draws nothing, and with one, two points a pixel apart give the same image.
    #[test]
    fn a_ray_moving_over_the_map_reuses_the_drawn_image() {
        let mut p = page();
        let at = |p: &MapPage, x: f32| match p.hit(on_map(p, [x, 0.9])) {
            Some(h @ PageHit::Point(_)) => h,
            h => panic!("an empty spot, got {h:?}"),
        };
        let px = 1.0 / MAP as f32;
        let (a, b) = (at(&p, 0.5 + 2.0 * px), at(&p, 0.5 + 3.0 * px));
        let first = p.image(Some(a), false);
        assert!(Arc::ptr_eq(&first, &p.image(Some(b), false)), "a pixel apart, the same ring");
        assert!(!Arc::ptr_eq(&first, &p.image(Some(at(&p, 0.6)), false)), "further away, a new ring");
        let mut c = p.content().clone();
        c.selected = None;
        p.set(c);
        let none = p.image(None, false);
        assert!(Arc::ptr_eq(&none, &p.image(Some(a), false)), "with nothing selected, a point draws nothing");
    }

    /// A note replaces the header while set (@gnosarium-ux's L1).
    #[test]
    fn a_note_shows_in_place_of_the_header() {
        let mut p = page();
        let plain = p.image(None, false);
        let mut c = p.content().clone();
        c.note = Some("Took out Box".into());
        p.set(c);
        assert_ne!(plain.rgba, p.image(None, false).rgba);
    }
}
