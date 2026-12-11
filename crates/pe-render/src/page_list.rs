//! A Gnomon page of lists (M2 F2, @browser-eng): sections of rows, each row a line of text with a detail and its own
//! buttons, then a text field with its buttons and an optional keypad. The Sessions page (pe-app's `sessions_page`)
//! is one: this session, Favourites, LAN, and Add address. It draws through [`crate::gnomon::PageView`], in the
//! Gnomon's gold-line look (menu.rs's [`Canvas`] and colours), and never edits gnomon.rs.
//!
//! - **Ids:** every button has its caller's id ([`Button::id`]); the keypad's keys come back as
//!   [`KEY_BASE`] + the key's index in [`KEYS`].
//! - **The image** is made once per spec, hover and press, and kept ([`CACHED`] at most); [`ListPage::set`] with an
//!   equal spec keeps the cache, so a page whose content doesn't change uploads nothing.

use std::sync::Arc;

use crate::gnomon::{PageHit, PageView};
use crate::menu::{Button, CHALK, Canvas, DASH_WIDTH, GOLD, INK, METRES_PER_PX, VEIL};
use crate::scene::OverlayImage;

/// The page's width in pixels.
pub const PAGE_PX: u32 = DASH_WIDTH * 560;
const TEXT_PX: f32 = 26.0;
const SMALL_PX: f32 = 20.0;
const ROW_PX: u32 = 56;
const HEAD_PX: u32 = 34;
const LINE_PX: u32 = 30;
const MARGIN_PX: u32 = 14;
const GAP_PX: u32 = 8;
const BUTTON_W: u32 = 176;
const FIELD_BUTTON_W: u32 = 120;
const KEY_PX: u32 = 52;
const DIM: [f32; 3] = [0.20, 0.19, 0.17];
const HOVER: f32 = 0.16;
const PRESSED: f32 = 0.38;
/// The most images kept for one spec (hover and press states).
pub const CACHED: usize = 12;

/// The keypad's keys, in rows of four (VR has no keyboard): digits, the address's dot and colon, the brackets of an
/// IPv6 address, backspace and paste.
pub const KEYS: [&str; 16] = ["1", "2", "3", ".", "4", "5", "6", ":", "7", "8", "9", "⌫", "[", "0", "]", "Paste"];
/// A keypad key's id is this plus its index in [`KEYS`].
pub const KEY_BASE: u32 = 0x1_0000;

/// One row: its text, a detail under it, and its buttons on the right.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Row {
    pub text: String,
    pub detail: String,
    /// Greyed (a domain that can't be joined now, or doesn't answer).
    pub dim: bool,
    pub buttons: Vec<Button>,
}

/// A section: its heading, its rows, and what it says when it has none.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Section {
    pub heading: String,
    pub rows: Vec<Row>,
    pub empty: String,
}

/// A one-line text field (the address being typed) with its buttons.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Field {
    pub label: String,
    pub text: String,
    pub placeholder: String,
    pub buttons: Vec<Button>,
    /// The text box's own id: a press on the box comes back as this button (the window's keyboard types into it).
    /// `None`: the box is no button.
    pub id: Option<u32>,
    /// The box has the keyboard: drawn with a caret after the text and a brighter outline.
    pub focused: bool,
}

/// What the page shows, top to bottom.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ListSpec {
    pub title: String,
    pub sections: Vec<Section>,
    pub field: Option<Field>,
    pub keypad: bool,
    /// Lines of text at the bottom (a press's result).
    pub lines: Vec<String>,
    /// A row button being held to confirm, and how far its hold has gone in percent: drawn as a gold fill from its
    /// left edge (the People page's "Take their world", @gnosarium-ux's desync-choice design 2).
    pub fill: Option<(u32, u8)>,
}

/// A rectangle in pixels (left, top, right, bottom).
type Rect = [u32; 4];

/// Buttons as (id, rectangle).
type Buttons = Vec<(u32, Rect)>;

/// Where a spec's parts go, in pixels.
#[derive(Clone, Debug, Default, PartialEq)]
struct Layout {
    size: [u32; 2],
    title: Rect,
    /// Per section: its heading, then per row its rectangle and its buttons.
    sections: Vec<(Rect, Vec<(Rect, Buttons)>)>,
    /// The address field: its heading, its text box and its buttons.
    field: Option<(Rect, Rect, Buttons)>,
    keys: Vec<(u32, [u32; 4])>,
    lines: Vec<[u32; 4]>,
}

fn layout(spec: &ListSpec) -> Layout {
    let w = PAGE_PX;
    let mut y = MARGIN_PX;
    let mut take = |h: u32| {
        let r = [MARGIN_PX, y, w - MARGIN_PX, y + h];
        y += h + GAP_PX;
        r
    };
    let title = take(HEAD_PX);
    // Buttons from the right edge of `r` leftward, in order.
    let buttons = |r: [u32; 4], bs: &[Button], width| -> Vec<(u32, [u32; 4])> {
        let mut right = r[2] - GAP_PX / 2;
        let mut out: Vec<(u32, [u32; 4])> = bs
            .iter()
            .rev()
            .map(|b| {
                let left = right.saturating_sub(width);
                let rect = [left, r[1] + 6, right, r[3] - 6];
                right = left.saturating_sub(GAP_PX / 2);
                (b.id, rect)
            })
            .collect();
        out.reverse();
        out
    };
    let mut sections = Vec::new();
    for s in &spec.sections {
        let head = take(LINE_PX);
        let rows = if s.rows.is_empty() {
            let r = take(LINE_PX);
            vec![(r, Vec::new())]
        } else {
            s.rows
                .iter()
                .map(|row| {
                    let r = take(ROW_PX);
                    (r, buttons(r, &row.buttons, BUTTON_W))
                })
                .collect()
        };
        sections.push((head, rows));
    }
    let field = spec.field.as_ref().map(|f| {
        let head = take(LINE_PX);
        let r = take(ROW_PX);
        let bs = buttons(r, &f.buttons, FIELD_BUTTON_W);
        let box_right = bs.first().map_or(r[2], |(_, b)| b[0].saturating_sub(GAP_PX));
        ([r[0], head[1], r[2], head[3]], [r[0], r[1] + 4, box_right, r[3] - 4], bs)
    });
    let keys = if spec.keypad {
        let cols = 4u32;
        let mut out = Vec::new();
        let kw = (w - 2 * MARGIN_PX - (cols - 1) * GAP_PX) / cols;
        for (row, chunk) in KEYS.chunks(cols as usize).enumerate() {
            let r = take(KEY_PX);
            for (col, _) in chunk.iter().enumerate() {
                let i = row as u32 * cols + col as u32;
                let left = MARGIN_PX + col as u32 * (kw + GAP_PX);
                out.push((KEY_BASE + i, [left, r[1], left + kw, r[3]]));
            }
        }
        out
    } else {
        Vec::new()
    };
    let lines = spec.lines.iter().map(|_| take(LINE_PX)).collect();
    let h = (y - GAP_PX + MARGIN_PX).max(2 * MARGIN_PX);
    Layout { size: [w, h], title, sections, field, keys, lines }
}

fn button(c: &mut Canvas, r: [u32; 4], label: &str, enabled: bool, glow: f32, px: f32) {
    c.fill(r, INK, 0.9);
    if enabled && glow > 0.0 {
        c.fill(r, GOLD, glow);
    }
    let edge = [r[0] as f32 + 0.5, r[1] as f32 + 0.5, r[2] as f32 - 0.5, r[3] as f32 - 0.5];
    c.outline(edge, 1.2, GOLD, if enabled { 0.45 } else { 0.15 });
    c.text_centred(r, label, px, if enabled { CHALK } else { DIM });
}

fn render(spec: &ListSpec, l: &Layout, hover: Option<u32>, pressed: Option<u32>) -> OverlayImage {
    let mut c = Canvas::new(l.size);
    let (w, h) = (l.size[0] as f32, l.size[1] as f32);
    c.fill([0, 0, l.size[0], l.size[1]], VEIL.0, VEIL.1);
    c.outline([1.5, 1.5, w - 1.5, h - 1.5], 1.6, GOLD, 0.85);
    c.text_centred(l.title, &spec.title, TEXT_PX * 1.1, GOLD);
    let rule = l.title[3] as f32 + GAP_PX as f32 / 2.0;
    c.stroke(&[[l.title[0] as f32, rule], [l.title[2] as f32, rule]], false, 1.2, GOLD, 0.6);
    let glow = |id: u32| {
        if pressed == Some(id) {
            PRESSED
        } else if hover == Some(id) {
            HOVER
        } else {
            0.0
        }
    };
    let enabled_of = |bs: &[Button], id: u32| bs.iter().find(|b| b.id == id).is_some_and(|b| b.enabled);
    for (s, (head, rows)) in spec.sections.iter().zip(&l.sections) {
        c.text_left(*head, &s.heading, SMALL_PX, GOLD);
        if s.rows.is_empty() {
            if let Some((r, _)) = rows.first() {
                c.text_left(*r, &s.empty, SMALL_PX, DIM);
            }
            continue;
        }
        for (row, (r, bs)) in s.rows.iter().zip(rows) {
            c.outline([r[0] as f32 + 0.5, r[1] as f32 + 0.5, r[2] as f32 - 0.5, r[3] as f32 - 0.5], 1.0, GOLD, 0.2);
            let text_right = bs.first().map_or(r[2], |(_, b)| b[0]);
            let half = (r[1] + r[3]) / 2;
            let colour = if row.dim { DIM } else { CHALK };
            c.text_left([r[0], r[1], text_right, half], &row.text, TEXT_PX * 0.85, colour);
            c.text_left([r[0], half, text_right, r[3]], &row.detail, SMALL_PX * 0.85, if row.dim { DIM } else { GOLD });
            for (b, (id, br)) in row.buttons.iter().zip(bs) {
                button(&mut c, *br, &b.label, b.enabled, glow(*id), SMALL_PX);
                if let Some((_, pct)) = spec.fill.filter(|(f, _)| f == id && b.enabled) {
                    let w = (br[2] - br[0]) * u32::from(pct.min(100)) / 100;
                    c.fill([br[0], br[1], br[0] + w, br[3]], GOLD, 0.45);
                    c.text_centred(*br, &b.label, SMALL_PX, CHALK);
                }
            }
        }
    }
    if let (Some(f), Some((head, field, bs))) = (&spec.field, &l.field) {
        c.text_left(*head, &f.label, SMALL_PX, GOLD);
        c.fill(*field, INK, 0.95);
        let e = [field[0] as f32 + 0.5, field[1] as f32 + 0.5, field[2] as f32 - 0.5, field[3] as f32 - 0.5];
        c.outline(e, if f.focused { 2.0 } else { 1.2 }, GOLD, if f.focused { 1.0 } else { 0.6 });
        let (shown, colour) = match (f.focused, f.text.is_empty()) {
            (true, _) => (format!("{}|", f.text), CHALK),
            (false, true) => (f.placeholder.clone(), DIM),
            (false, false) => (f.text.clone(), CHALK),
        };
        c.text_left(*field, &shown, TEXT_PX * 0.9, colour);
        for (b, (id, br)) in f.buttons.iter().zip(bs) {
            button(&mut c, *br, &b.label, enabled_of(&f.buttons, *id), glow(*id), SMALL_PX);
        }
    }
    for (id, r) in &l.keys {
        let label = KEYS[(id - KEY_BASE) as usize];
        button(&mut c, *r, label, true, glow(*id), TEXT_PX * 0.9);
    }
    for (t, r) in spec.lines.iter().zip(&l.lines) {
        c.text_centred(*r, t, SMALL_PX, CHALK);
    }
    c.image()
}

fn inside(r: &[u32; 4], x: f64, y: f64) -> bool {
    x >= r[0] as f64 && x < r[2] as f64 && y >= r[1] as f64 && y < r[3] as f64
}

/// The button at a pixel, if an enabled one is there.
fn button_at(spec: &ListSpec, l: &Layout, x: f64, y: f64) -> Option<u32> {
    for (s, (_, rows)) in spec.sections.iter().zip(&l.sections) {
        for (row, (_, bs)) in s.rows.iter().zip(rows) {
            for (b, (id, r)) in row.buttons.iter().zip(bs) {
                if b.enabled && inside(r, x, y) {
                    return Some(*id);
                }
            }
        }
    }
    if let (Some(f), Some((_, field, bs))) = (&spec.field, &l.field) {
        for (b, (id, r)) in f.buttons.iter().zip(bs) {
            if b.enabled && inside(r, x, y) {
                return Some(*id);
            }
        }
        if let Some(id) = f.id.filter(|_| inside(field, x, y)) {
            return Some(id);
        }
    }
    l.keys.iter().find(|(_, r)| inside(r, x, y)).map(|(id, _)| *id)
}

/// The page (module doc).
///
/// **Off the frame thread** (@shader-reviewer's M1 on f4ac4171): an image the cache doesn't hold is drawn on a thread
/// of its own, and until it is ready the page keeps showing the image it showed, with that image's own layout for
/// hits and size, so what is hit is always what is drawn. Only the very first image is drawn on the caller's thread.
pub struct ListPage {
    spec: ListSpec,
    layout: Layout,
    /// The latest spec's images, per (hover, press).
    cache: Vec<(Option<u32>, Option<u32>, Arc<OverlayImage>)>,
    /// Bumped by every change of spec: an image drawn for an older one is dropped.
    generation: u64,
    /// What the Gnomon shows now: its generation, spec, layout and image.
    shown: Option<Shown>,
    job: Option<Job>,
    scale: f64,
}

struct Shown {
    generation: u64,
    spec: ListSpec,
    layout: Layout,
    image: Arc<OverlayImage>,
}

struct Job {
    generation: u64,
    hover: Option<u32>,
    pressed: Option<u32>,
    rx: std::sync::mpsc::Receiver<OverlayImage>,
}

impl ListPage {
    /// A page showing `spec`, at a rig scale of `scale`.
    pub fn new(spec: ListSpec, scale: f64) -> ListPage {
        let layout = layout(&spec);
        ListPage { spec, layout, cache: Vec::new(), generation: 0, shown: None, job: None, scale }
    }

    /// Show `spec` from now on; the cached images stay if it is the same.
    pub fn set(&mut self, spec: ListSpec) {
        if spec != self.spec {
            self.layout = layout(&spec);
            self.spec = spec;
            self.cache.clear();
            self.generation += 1;
        }
    }

    pub fn spec(&self) -> &ListSpec {
        &self.spec
    }

    /// The latest spec's image size in pixels.
    pub fn size_px(&self) -> [u32; 2] {
        self.layout.size
    }

    /// Whether the image shown is the latest spec's.
    pub fn current(&self) -> bool {
        self.shown.as_ref().is_some_and(|s| s.generation == self.generation)
    }

    /// Wait for the image being drawn, if any (tests, and a caller that must not show a stale page).
    pub fn settle(&mut self) {
        if let Some(j) = self.job.take()
            && let Ok(img) = j.rx.recv()
        {
            self.take(j.generation, j.hover, j.pressed, img);
        }
    }

    fn take(&mut self, generation: u64, hover: Option<u32>, pressed: Option<u32>, img: OverlayImage) {
        if generation != self.generation {
            return;
        }
        if self.cache.len() >= CACHED {
            self.cache.remove(0);
        }
        self.cache.push((hover, pressed, Arc::new(img)));
    }

    fn poll(&mut self) {
        let Some(j) = &self.job else { return };
        match j.rx.try_recv() {
            Ok(img) => {
                let (g, h, p) = (j.generation, j.hover, j.pressed);
                self.job = None;
                self.take(g, h, p, img);
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
            Err(std::sync::mpsc::TryRecvError::Disconnected) => self.job = None,
        }
    }

    fn show(&mut self, image: Arc<OverlayImage>) -> Arc<OverlayImage> {
        match &mut self.shown {
            Some(s) if s.generation == self.generation => s.image = image.clone(),
            _ => {
                self.shown = Some(Shown {
                    generation: self.generation,
                    spec: self.spec.clone(),
                    layout: self.layout.clone(),
                    image: image.clone(),
                })
            }
        }
        image
    }

    /// The spec and layout that hits and size are judged by: the shown image's.
    fn drawn(&self) -> (&ListSpec, &Layout) {
        match &self.shown {
            Some(s) => (&s.spec, &s.layout),
            None => (&self.spec, &self.layout),
        }
    }
}

impl PageView for ListPage {
    fn size_m(&self) -> [f64; 2] {
        let s = METRES_PER_PX * self.scale;
        let l = self.drawn().1;
        [l.size[0] as f64 * s, l.size[1] as f64 * s]
    }

    fn image(&mut self, hover: Option<PageHit>, pressed: bool) -> Arc<OverlayImage> {
        let hover = match hover {
            Some(PageHit::Button(id)) => Some(id),
            _ => None,
        };
        let pressed = hover.filter(|_| pressed);
        self.poll();
        if let Some(img) = self.cache.iter().find(|(h, p, _)| *h == hover && *p == pressed).map(|c| c.2.clone()) {
            return self.show(img);
        }
        let Some(shown) = self.shown.as_ref().map(|s| s.image.clone()) else {
            // The first image: nothing to show meanwhile.
            let img = Arc::new(render(&self.spec, &self.layout, hover, pressed));
            self.cache.push((hover, pressed, img.clone()));
            return self.show(img);
        };
        if self.job.is_none() {
            let (spec, layout, (tx, rx)) = (self.spec.clone(), self.layout.clone(), std::sync::mpsc::channel());
            let spawned = std::thread::Builder::new().name("pe-page".into()).spawn(move || {
                let _ = tx.send(render(&spec, &layout, hover, pressed));
            });
            if spawned.is_ok() {
                self.job = Some(Job { generation: self.generation, hover, pressed, rx });
            }
        }
        shown
    }

    fn hit(&self, uv: [f64; 2]) -> Option<PageHit> {
        let (spec, l) = self.drawn();
        let (x, y) = (uv[0] * l.size[0] as f64, uv[1] * l.size[1] as f64);
        button_at(spec, l, x, y).map(PageHit::Button)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> ListSpec {
        ListSpec {
            title: "Sessions".into(),
            sections: vec![
                Section {
                    heading: "Favourites".into(),
                    rows: vec![Row {
                        text: "Sam's domain".into(),
                        detail: "1 of 2 players · 12 ms".into(),
                        dim: false,
                        buttons: vec![Button::new(1, "Join"), Button { id: 2, label: "Forget".into(), enabled: false }],
                    }],
                    empty: "No favourites yet".into(),
                },
                Section { heading: "LAN".into(), rows: vec![], empty: "Looking…".into() },
            ],
            field: Some(Field {
                label: "Add address".into(),
                text: "192.168.".into(),
                placeholder: "192.168.1.20".into(),
                buttons: vec![Button::new(3, "Join"), Button::new(4, "Save")],
                ..Default::default()
            }),
            keypad: true,
            lines: vec!["Joining…".into()],
            fill: None,
        }
    }

    /// The uv at the centre of a pixel rectangle.
    fn centre(p: &ListPage, r: [u32; 4]) -> [f64; 2] {
        let s = p.size_px();
        [(r[0] + r[2]) as f64 / 2.0 / s[0] as f64, (r[1] + r[3]) as f64 / 2.0 / s[1] as f64]
    }

    #[test]
    fn each_button_and_key_is_hit_where_it_is_drawn_and_a_disabled_one_never() {
        let p = ListPage::new(spec(), 1.0);
        let row_buttons = &p.layout.sections[0].1[0].1;
        assert_eq!(p.hit(centre(&p, row_buttons[0].1)), Some(PageHit::Button(1)));
        assert_eq!(p.hit(centre(&p, row_buttons[1].1)), None, "disabled");
        let (_, field, bs) = p.layout.field.clone().unwrap();
        assert_eq!(p.hit(centre(&p, bs[0].1)), Some(PageHit::Button(3)));
        assert_eq!(p.hit(centre(&p, bs[1].1)), Some(PageHit::Button(4)));
        assert_eq!(p.hit(centre(&p, field)), None, "a text box with no id is no button");
        let mut typed = spec();
        typed.field.as_mut().unwrap().id = Some(5);
        let q = ListPage::new(typed, 1.0);
        assert_eq!(
            q.hit(centre(&q, field)),
            Some(PageHit::Button(5)),
            "a press on a box with an id takes the keyboard"
        );
        for (i, (id, r)) in p.layout.keys.iter().enumerate() {
            assert_eq!((*id, p.hit(centre(&p, *r))), (KEY_BASE + i as u32, Some(PageHit::Button(KEY_BASE + i as u32))));
        }
        assert_eq!(p.layout.keys.len(), KEYS.len());
        assert_eq!(p.hit([0.001, 0.001]), None);
    }

    /// The image for a state once it is drawn (the page draws off the caller's thread).
    fn settled(p: &mut ListPage, hover: Option<PageHit>) -> Arc<OverlayImage> {
        let _ = p.image(hover, false);
        p.settle();
        p.image(hover, false)
    }

    #[test]
    fn the_image_is_cached_per_state_and_kept_across_an_equal_spec() {
        let mut p = ListPage::new(spec(), 1.0);
        let a = p.image(None, false);
        assert!(p.current(), "the first image is drawn at once");
        assert!(Arc::ptr_eq(&a, &p.image(None, false)), "cached");
        let hovered = settled(&mut p, Some(PageHit::Button(1)));
        assert!(!Arc::ptr_eq(&a, &hovered));
        assert_eq!((a.width, a.height), (p.size_px()[0], p.size_px()[1]));
        p.set(spec());
        assert!(Arc::ptr_eq(&a, &p.image(None, false)), "an equal spec keeps the cache");
        let mut other = spec();
        other.field.as_mut().unwrap().text.push('1');
        p.set(other);
        let stale = p.image(None, false);
        assert!(!p.current() && Arc::ptr_eq(&stale, &a), "a changed spec keeps showing the old image meanwhile");
        let fresh = settled(&mut p, None);
        assert!(p.current() && !Arc::ptr_eq(&a, &fresh), "then the new one");
    }

    /// While a new spec draws, hits and size are the shown image's, so what is hit is what is drawn.
    #[test]
    fn hits_follow_the_image_shown_until_the_new_one_is_ready() {
        let mut p = ListPage::new(spec(), 1.0);
        let _ = p.image(None, false);
        let at = centre(&p, p.layout.sections[0].1[0].1[0].1);
        let size = p.size_m();
        let mut shorter = spec();
        shorter.sections[0].rows.clear();
        shorter.keypad = false;
        p.set(shorter);
        let _ = p.image(None, false);
        assert_eq!((p.hit(at), p.size_m()), (Some(PageHit::Button(1)), size), "still the old page's");
        p.settle();
        let _ = p.image(None, false);
        assert!(p.current());
        assert_ne!(p.size_m(), size, "the new page's size");
    }

    /// A full page (6 + 6 rows, the field and the keypad), timed: run with --release -- --ignored --nocapture.
    #[test]
    #[ignore]
    fn a_full_page_s_render_time() {
        let row = |i: usize| Row {
            text: format!("Domain number {i} with a long label"),
            detail: "192.168.1.20:24642 · 1 of 2 players · 10-50 ms".into(),
            dim: false,
            buttons: vec![Button::new(i as u32 * 2, "Join"), Button::new(i as u32 * 2 + 1, "Forget")],
        };
        let mut s = spec();
        s.sections[0].rows = (0..6).map(row).collect();
        s.sections[1].rows = (6..12).map(row).collect();
        let l = layout(&s);
        let t = std::time::Instant::now();
        for _ in 0..5 {
            let _ = render(&s, &l, None, None);
        }
        println!("page_list: a full page {}x{} px renders in {:?} each", l.size[0], l.size[1], t.elapsed() / 5);
    }

    /// A held button fills with gold from its left edge as far as its hold has gone; the rest of it stays dark.
    #[test]
    fn a_held_button_fills_from_its_left_edge() {
        let mut held = spec();
        held.fill = Some((1, 50));
        let p = ListPage::new(held, 1.0);
        let q = ListPage::new(spec(), 1.0);
        let r = p.layout.sections[0].1[0].1[0].1;
        let px = |page: &ListPage, x: u32| {
            let img = render(&page.spec, &page.layout, None, None);
            let y = r[1] + 3;
            img.rgba[((y * img.width + x) * 4) as usize]
        };
        let (left, right) = (r[0] + 3, r[2] - 3);
        assert!(px(&p, left) > px(&q, left) + 40, "the held half is gold");
        assert!(px(&p, right).abs_diff(px(&q, right)) < 8, "the rest is as before");
    }

    #[test]
    fn the_page_is_sized_by_its_rows_and_scale() {
        let mut short = spec();
        short.keypad = false;
        let (a, b) = (ListPage::new(spec(), 1.0), ListPage::new(short, 2.0));
        assert!(a.size_px()[1] > b.size_px()[1], "the keypad adds rows");
        assert_eq!(b.size_m()[0], PAGE_PX as f64 * METRES_PER_PX * 2.0);
    }
}
