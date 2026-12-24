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
use crate::menu::{Button, CHALK, Canvas, DASH_DIM as DIM, DASH_WIDTH, GOLD, METRES_PER_PX};
use crate::scene::OverlayImage;

/// The page's width in pixels.
pub const PAGE_PX: u32 = DASH_WIDTH * 560;
/// Maximum content rows in a scrolling window, excluding navigation and recovery.
pub const PAGE_ROWS: usize = 6;
const TEXT_PX: f32 = 26.0;
const SMALL_PX: f32 = 20.0;
const ROW_PX: u32 = 56;
const COLUMN: u32 = 44;
const LINE_PX: u32 = 30;
const MARGIN_PX: u32 = 14;
const GAP_PX: u32 = 8;
const BUTTON_W: u32 = 176;
const FIELD_BUTTON_W: u32 = 120;
const KEY_PX: u32 = 52;
const HOVER: f32 = 0.16;
const PRESSED: f32 = 0.38;
/// The most images kept for one spec (hover and press states).
pub const CACHED: usize = 12;

/// The keypad's keys, in rows of four (VR has no keyboard): digits, the address's dot and colon, the brackets of an
/// IPv6 address, backspace and paste.
pub const KEYS: [&str; 16] = ["1", "2", "3", ".", "4", "5", "6", ":", "7", "8", "9", "⌫", "[", "0", "]", "Paste"];
/// A keypad key's id is this plus its index in [`KEYS`].
pub const KEY_BASE: u32 = 0x1_0000;

/// Independent facts on a domain row. None means the source cannot say.
/// Read-only modifies the Joined diamond only for a confirmed join.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DomainMarks {
    pub saved: Option<bool>,
    pub joined: Option<bool>,
    pub read_only: Option<bool>,
    pub friend_open: Option<bool>,
}

/// One row: its text, a detail under it, and its buttons on the right.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Row {
    pub marks: Option<DomainMarks>,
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
    /// The box has the keyboard: drawn with its caret and a brighter outline.
    pub focused: bool,
    /// The character of the text that the caret stands before.
    pub caret: usize,
}

/// What the page shows, top to bottom.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ListSpec {
    /// Keep the navigation row still even on a short last page.
    pub paged: bool,
    /// Navigation stays in place above the list. The current tab is lit and cannot be pressed again.
    pub tabs: Vec<Button>,
    pub title: String,
    pub sections: Vec<Section>,
    pub field: Option<Field>,
    pub keypad: bool,
    /// Lines of text at the bottom (a press's result).
    pub lines: Vec<String>,
    /// A row button being held to confirm, and how far its hold has gone in percent: drawn as a gold fill from its
    /// left edge (the People page's "Take their world", @gnosarium-ux's desync-choice design 2).
    pub fill: Option<(u32, u8)>,
    /// A page to read and write on, with a field: drawn in the large sizes all the same, and always as high as with
    /// [`ROOMY_ROWS`] rows of the most lines, so that what is written doesn't change its scale.
    pub roomy: bool,
}

/// The rows a roomy page has room for, besides one for its own buttons above them.
pub const ROOMY_ROWS: usize = 3;

/// A rectangle in pixels (left, top, right, bottom).
type Rect = [u32; 4];

/// Buttons as (id, rectangle).
type Buttons = Vec<(u32, Rect)>;

/// Where a spec's parts go, in pixels.
#[derive(Clone, Debug, Default, PartialEq)]
struct Layout {
    size: [u32; 2],
    large: bool,
    title: Rect,
    tabs: Buttons,
    /// Per section: its heading, then per row its rectangle and its buttons.
    sections: Vec<(Rect, Vec<(Rect, Buttons)>)>,
    /// The address field: its heading, its text box and its buttons.
    field: Option<(Rect, Rect, Buttons)>,
    keys: Vec<(u32, [u32; 4])>,
    lines: Vec<([u32; 4], String)>,
}

/// A large row's height above its first detail line, and what each further detail line adds.
const NAME_PX: u32 = 64;
const DETAIL_PX: u32 = 52;
/// The size of a large page's details, and the size below which one goes on on another line instead of shrinking.
const LARGE_DETAIL: f32 = 44.;
const LEAST_DETAIL: f32 = 36.;

/// The most lines of a detail, and on a roomy page: there the longest message has room in the widest letters, too.
const MOST_LINES: usize = 3;
const ROOMY_LINES: usize = 7;

/// A detail in the lines it takes in `width` pixels on a large page: one, or up to `most`, broken between words. A word
/// that is longer than a line, such as an address, is broken where the line is full.
fn detail_lines(detail: &str, width: u32, most: usize) -> Vec<&str> {
    let room = width.saturating_sub(2 * GAP_PX + 1) as f32;
    let fits = |t: &str, px| crate::labels::text_width(t, px) <= room;
    let (mut lines, mut rest) = (Vec::new(), detail);
    while lines.len() + 1 < most && !fits(rest, LEAST_DETAIL) {
        let space = rest.match_indices(' ').map(|(i, _)| i).take_while(|i| fits(&rest[..*i], LARGE_DETAIL)).last();
        let word = rest[space.map_or(0, |i| i + 1)..].split(' ').next().unwrap_or_default();
        let (end, next) = match space {
            Some(i) if fits(word, LARGE_DETAIL) => (i, i + 1),
            // Accents take no width of their own, so they stay with their letter.
            _ => {
                let ends = rest.char_indices().map(|(i, _)| i).skip(1);
                let Some(i) = ends.take_while(|i| fits(&rest[..*i], LARGE_DETAIL)).last() else { break };
                (i, i)
            }
        };
        lines.push(&rest[..end]);
        rest = &rest[next..];
    }
    lines.push(rest);
    lines
}

fn layout(spec: &ListSpec) -> Layout {
    let w = PAGE_PX;
    let mut y = MARGIN_PX;
    let row = |y: &mut u32, h: u32| {
        let r = [MARGIN_PX, *y, w - MARGIN_PX, *y + h];
        *y += h + GAP_PX;
        r
    };
    let mut take = |h| row(&mut y, h);
    // Use the full reading area for short catalogues, and the compact layout for
    // dense utility lists. A long name still fits or ellipsizes within its own row.
    let large = spec.roomy
        || spec.field.is_none()
            && !spec.keypad
            && (spec.paged || spec.sections.iter().map(|s| s.rows.len().max(1)).sum::<usize>() <= PAGE_ROWS);
    let row_px = match (large, spec.paged, spec.tabs.is_empty()) {
        (false, _, _) => ROW_PX,
        (true, false, _) => 128,
        (true, true, true) => 86,
        (true, true, false) => 76,
    };
    let most = if spec.roomy { ROOMY_LINES } else { MOST_LINES };
    let title = take(if large { 88 } else { 52 });
    let mut tabs = Vec::new();
    if !spec.tabs.is_empty() {
        let [left, top, right, bottom] = take(84);
        let width = (right - left) / spec.tabs.len() as u32;
        for (i, tab) in spec.tabs.iter().enumerate() {
            let x = left + width * i as u32;
            tabs.push((tab.id, [x, top, x + width, bottom]));
        }
    }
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
    let heading_px = if large { 52 } else { LINE_PX };
    let mut sections = Vec::new();
    for s in &spec.sections {
        let head = take(if s.rows.iter().any(|r| r.marks.is_some()) {
            48
        } else if s.heading.is_empty() {
            0
        } else {
            heading_px
        });
        let rows = if s.rows.is_empty() {
            let r = take(if large { 64 } else { LINE_PX });
            vec![(r, Vec::new())]
        } else {
            s.rows
                .iter()
                .map(|row| {
                    let width = if large && row.buttons.len() <= 3 && row.marks.is_none() { 211 } else { BUTTON_W };
                    let mut h = row_px;
                    if large && !spec.paged && row.marks.is_none() {
                        let r = [MARGIN_PX, 0, w - MARGIN_PX, row_px];
                        let right = buttons(r, &row.buttons, width).first().map_or(r[2], |(_, b)| b[0]);
                        h += DETAIL_PX * (detail_lines(&row.detail, right - r[0], most).len() as u32 - 1);
                    }
                    let r = take(h);
                    if large && !spec.paged && s.rows.len() == 1 && row.marks.is_some() && !row.buttons.is_empty() {
                        // A selected domain has room for a full row of actions below its name.
                        let actions = take(90);
                        let width = ((actions[2] - actions[0]) / row.buttons.len() as u32).saturating_sub(GAP_PX);
                        return (r, buttons(actions, &row.buttons, width));
                    }
                    (r, buttons(r, &row.buttons, width))
                })
                .collect()
        };
        sections.push((head, rows));
    }
    if spec.paged {
        // A changing image height changes the whole panel's scale. Reserve the full scroll
        // window before placing the field and status, even when only one entry remains.
        // Find and Kin span up to three headings. Navigation and recovery have no title.
        let top = tabs.last().map_or(title[3], |(_, r)| r[3]) + GAP_PX;
        let headings = 3 * (heading_px + GAP_PX) + 2 * GAP_PX;
        let rows = (PAGE_ROWS as u32 + 2) * (row_px + GAP_PX);
        y = y.max(top + headings + rows);
    }
    if spec.roomy {
        y = y.max(title[3] + 2 * GAP_PX + row_px + ROOMY_ROWS as u32 * (row_px + 2 * DETAIL_PX + GAP_PX));
    }
    let mut take = |h| row(&mut y, h);
    let field = spec.field.as_ref().map(|f| {
        let head = take(if spec.roomy { 48 } else { LINE_PX });
        let r = take(if spec.roomy { 96 } else { ROW_PX });
        let bs = buttons(r, &f.buttons, if spec.roomy { BUTTON_W } else { FIELD_BUTTON_W });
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
    // Only the selected domain gets this extra room. Keep the dense discovery and
    // address pages steady. A status can wrap once, without making a remote name or
    // a long error message control the height of the whole reading surface.
    let selected = large && !spec.paged && spec.sections.iter().any(|s| s.rows.iter().any(|row| row.marks.is_some()));
    let mut lines = Vec::new();
    for line in &spec.lines {
        let mut rest = line.as_str();
        if selected || spec.roomy {
            let width = (PAGE_PX - 2 * (MARGIN_PX + GAP_PX) - 2) as f32;
            if crate::labels::text_width(rest, 44.) > width {
                let mut split = None;
                for (i, _) in rest.match_indices(' ') {
                    if crate::labels::text_width(&rest[..i], 44.) > width {
                        break;
                    }
                    split = Some(i);
                    if rest[i..].starts_with(" (") {
                        break;
                    }
                }
                if let Some(i) = split {
                    lines.push((take(62), rest[..i].to_owned()));
                    rest = &rest[i + 1..];
                }
            }
        }
        lines.push((take(if large { 62 } else { LINE_PX }), rest.to_owned()));
    }
    let h = (y - GAP_PX + MARGIN_PX).max(2 * MARGIN_PX);
    Layout {
        size: [
            w,
            h.max(if spec.paged {
                1024
            } else if large {
                780
            } else {
                0
            }),
        ],
        large,
        title,
        tabs,
        sections,
        field,
        keys,
        lines,
    }
}

fn button(c: &mut Canvas, r: [u32; 4], label: &str, enabled: bool, glow: f32, px: f32) {
    if enabled && glow > 0.0 {
        c.fill(r, GOLD, glow);
    }
    c.guides(r, enabled, glow);
    c.text_centred(r, label, px, if enabled { CHALK } else { DIM });
}

/// The same construction in the key and in each fixed column. The bar is
/// part of the joined mark, so a read-only join needs no fourth column.
#[derive(Clone, Copy)]
enum Mark {
    Saved,
    Joined,
    ReadOnly,
    Friend,
}

fn mark(c: &mut Canvas, x: f32, y: f32, glyph: Mark) {
    // The compact marks already have their own two-tone contour. A second
    // displaced shadow would extend beyond the 32 px space reserved for them.
    let outlined = std::mem::take(&mut c.outlined_text);
    let mut ink = |path: &[[f32; 2]], closed| {
        c.stroke(path, closed, 5., [0.01, 0.008, 0.005], 0.6);
        c.stroke(path, closed, 2.6, GOLD, 0.87);
    };
    match glyph {
        Mark::Saved => ink(&[[x - 9., y - 9.], [x + 9., y - 9.], [x + 9., y + 9.], [x - 9., y + 9.]], true),
        Mark::Joined | Mark::ReadOnly => {
            ink(&[[x - 12., y], [x, y - 12.], [x + 12., y], [x, y + 12.]], true);
            if matches!(glyph, Mark::ReadOnly) {
                ink(&[[x - 6., y], [x + 6., y]], false);
            }
        }
        Mark::Friend => ink(
            &[
                [x, y - 13.],
                [x + 4., y - 4.],
                [x + 13., y],
                [x + 4., y + 4.],
                [x, y + 13.],
                [x - 4., y + 4.],
                [x - 13., y],
                [x - 4., y - 4.],
            ],
            true,
        ),
    }
    c.outlined_text = outlined;
}

fn domain_icons(c: &mut Canvas, r: Rect, marks: DomainMarks) {
    let y = (r[1] + r[3]) as f32 * 0.5;
    let cells = [
        (marks.saved, Mark::Saved),
        (marks.joined, if marks.read_only == Some(true) { Mark::ReadOnly } else { Mark::Joined }),
        (marks.friend_open, Mark::Friend),
    ];
    for (col, (fact, glyph)) in cells.into_iter().enumerate() {
        let x = (r[0] + COLUMN * col as u32 + COLUMN / 2) as f32;
        match fact {
            Some(true) => mark(c, x, y, glyph),
            Some(false) => c.stroke(&[[x, y]], false, 3., GOLD, 0.46),
            None => {}
        }
    }
}

fn domain_key(rows: &[Row]) -> Vec<(Mark, &'static str)> {
    let mut key = Vec::new();
    let mut marks = rows.iter().filter_map(|r| r.marks);
    if marks.clone().any(|m| m.saved.is_some()) {
        key.push((Mark::Saved, "Saved locally"));
    }
    if marks.clone().any(|m| m.joined.is_some()) {
        key.push((Mark::Joined, "Joined"));
    }
    if marks.clone().any(|m| m.joined == Some(true) && m.read_only.is_some()) {
        key.push((Mark::ReadOnly, "Read-only"));
    }
    if marks.any(|m| m.friend_open.is_some()) {
        key.push((Mark::Friend, "Open by a friend"));
    }
    key
}

fn render(spec: &ListSpec, l: &Layout, hover: Option<u32>, pressed: Option<u32>) -> OverlayImage {
    let mut c = Canvas::new(l.size);
    c.reading_plate();
    let small = if l.large { LARGE_DETAIL } else { 23. };
    let text = if l.large && !spec.paged {
        56.
    } else if l.large {
        42.
    } else {
        27.
    };
    c.text_centred(l.title, &spec.title, if l.large { 64. } else { 38. }, GOLD);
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
    for (tab, (id, rect)) in spec.tabs.iter().zip(&l.tabs) {
        let [left, _, right, bottom] = *rect;
        let mid = (left + right) as f32 * 0.5;
        let y = bottom as f32 - 6.;
        let active = !tab.enabled;
        if !active {
            c.fill(*rect, GOLD, glow(*id));
        }
        c.text_centred([left, rect[1], right, bottom - 8], &tab.label, 41., if active { GOLD } else { CHALK });
        c.stroke(&[[left as f32 + 9., y], [right as f32 - 9., y]], false, 1.6, GOLD, if active { 1. } else { 0.38 });
        if active {
            c.guides(*rect, true, 0.26);
            c.fill_poly(&[[mid - 8., y], [mid, y - 5.], [mid + 8., y], [mid, y + 5.]], GOLD, 1.);
        }
    }
    let enabled_of = |bs: &[Button], id: u32| bs.iter().find(|b| b.id == id).is_some_and(|b| b.enabled);
    for (s, (head, rows)) in spec.sections.iter().zip(&l.sections) {
        let key = domain_key(&s.rows);
        if !key.is_empty() {
            let y = (head[1] + head[3]) as f32 * 0.5;
            let width = (head[2] - head[0]) / key.len() as u32;
            for (i, (glyph, label)) in key.into_iter().enumerate() {
                let x = head[0] + i as u32 * width;
                mark(&mut c, (x + COLUMN / 2) as f32, y, glyph);
                c.text_left([x + COLUMN - 4, head[1], x + width, head[3]], label, 40., GOLD);
            }
        } else {
            c.text_left(*head, &s.heading, small, GOLD);
        }
        if s.rows.is_empty() {
            if let Some((r, _)) = rows.first() {
                c.text_left(*r, &s.empty, small, CHALK);
            }
            continue;
        }
        for (row, (r, bs)) in s.rows.iter().zip(rows) {
            c.stroke(&[[32., r[3] as f32], [PAGE_PX as f32 - 32., r[3] as f32]], false, 1.45, GOLD, 0.55);
            let text_right = bs.first().filter(|(_, b)| b[1] < r[3]).map_or(r[2], |(_, b)| b[0]);
            let several = l.large && !spec.paged && row.marks.is_none();
            let half = if several { r[1] + NAME_PX } else { (r[1] + r[3]) / 2 };
            let colour = if row.dim { DIM } else { CHALK };
            let left = if let Some(marks) = row.marks {
                domain_icons(&mut c, *r, marks);
                r[0] + 3 * COLUMN + 8
            } else {
                r[0]
            };
            let bottom = if row.marks.is_some() && row.detail.is_empty() { r[3] } else { half };
            c.text_left([left, r[1], text_right, bottom], &row.text, text, colour);
            let most = if spec.roomy { ROOMY_LINES } else { MOST_LINES };
            let detail =
                if several { detail_lines(&row.detail, text_right - left, most) } else { vec![row.detail.as_str()] };
            let high = (r[3] - half) / detail.len() as u32;
            for (i, line) in (0..).zip(detail) {
                let top = half + i * high;
                c.text_left([left, top, text_right, top + high], line, small, if row.dim { DIM } else { GOLD });
            }
            for (b, (id, br)) in row.buttons.iter().zip(bs) {
                button(&mut c, *br, &b.label, b.enabled, glow(*id), small);
                if let Some((_, pct)) = spec.fill.filter(|(f, _)| f == id && b.enabled) {
                    let w = (br[2] - br[0]) * u32::from(pct.min(100)) / 100;
                    c.fill([br[0], br[1], br[0] + w, br[3]], GOLD, 0.45);
                    c.text_centred(*br, &b.label, small, CHALK);
                }
            }
        }
    }
    if let (Some(f), Some((head, field, bs))) = (&spec.field, &l.field) {
        c.text_left(*head, &f.label, if spec.roomy { 40. } else { SMALL_PX }, GOLD);

        let e = [field[0] as f32 + 0.5, field[1] as f32 + 0.5, field[2] as f32 - 0.5, field[3] as f32 - 0.5];
        c.outline(e, if f.focused { 2.0 } else { 1.2 }, GOLD, if f.focused { 1.0 } else { 0.6 });
        let (shown, colour) = match (f.focused, f.text.is_empty()) {
            (true, _) => {
                let before: String = f.text.chars().take(f.caret).collect();
                (format!("{before}|{}", &f.text[before.len()..]), CHALK)
            }
            (false, true) => (f.placeholder.clone(), DIM),
            (false, false) => (f.text.clone(), CHALK),
        };
        c.text_left(*field, &shown, if spec.roomy { 44. } else { TEXT_PX * 0.9 }, colour);
        for (b, (id, br)) in f.buttons.iter().zip(bs) {
            button(&mut c, *br, &b.label, enabled_of(&f.buttons, *id), glow(*id), small);
        }
    }
    for (id, r) in &l.keys {
        let label = KEYS[(id - KEY_BASE) as usize];
        button(&mut c, *r, label, true, glow(*id), TEXT_PX * 0.9);
    }
    for (r, t) in &l.lines {
        c.text_centred(*r, t, small, CHALK);
    }
    c.image()
}

fn inside(r: &[u32; 4], x: f64, y: f64) -> bool {
    x >= r[0] as f64 && x < r[2] as f64 && y >= r[1] as f64 && y < r[3] as f64
}

/// The button at a pixel, if an enabled one is there.
fn button_at(spec: &ListSpec, l: &Layout, x: f64, y: f64) -> Option<u32> {
    for (tab, (id, rect)) in spec.tabs.iter().zip(&l.tabs) {
        if tab.enabled && inside(rect, x, y) {
            return Some(*id);
        }
    }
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
    hits_suspended: bool,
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
        ListPage {
            spec,
            layout,
            cache: Vec::new(),
            generation: 0,
            shown: None,
            hits_suspended: false,
            job: None,
            scale,
        }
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

    /// Call before reusing button ids for different actions. Keep the displayed image and size,
    /// but ignore hits until a fresh image is shown. Even equal specs can name different targets.
    pub fn invalidate_hits(&mut self) {
        self.hits_suspended = true;
        self.cache.clear();
        self.generation += 1;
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
        self.hits_suspended = false;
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
        if self.hits_suspended {
            return None;
        }
        let (spec, l) = self.drawn();
        let (x, y) = (uv[0] * l.size[0] as f64, uv[1] * l.size[1] as f64);
        button_at(spec, l, x, y).map(PageHit::Button)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_selected_domain_has_a_separate_action_row_above_its_status() {
        let home = Row {
            marks: Some(DomainMarks { saved: Some(true), joined: Some(true), ..Default::default() }),
            text: "My Domain".into(),
            detail: "Here".into(),
            buttons: vec![Button::new(10, "New session"), Button::new(11, "Inventory")],
            ..Default::default()
        };
        let spec = ListSpec {
            title: "Domains".into(),
            sections: vec![Section { rows: vec![home], ..Default::default() }],
            lines: vec!["Who may join: LAN and VPN (join at this machine's address)".into()],
            ..Default::default()
        };
        let panel = ListPage::new(spec, 1.);
        let l = &panel.layout;
        let (name, actions) = &l.sections[0].1[0];
        assert_eq!(actions.len(), 2);
        for &(id, rect) in actions {
            assert!(
                rect[1] > name[3] && rect[3] < l.lines[0].0[1],
                "each action needs room between the name and status"
            );
            assert_eq!(panel.hit(centre(&panel, rect)), Some(PageHit::Button(id)));
        }
        assert_eq!(panel.hit(centre(&panel, *name)), None);
        #[cfg(debug_assertions)]
        {
            let (_, labels) = crate::menu::audit_rendered_text(|| render(&panel.spec, l, None, None));
            for label in labels {
                assert!(label.pixels >= 38. && !label.outside_box && label.text == label.shown, "{label:?}");
            }
        }
    }

    /// A detail too long for its line goes on below it at a readable size, and its row grows; a short one's row doesn't.
    #[test]
    fn a_long_detail_takes_more_lines() {
        let row = |detail: &str| Row {
            text: "Friends of others".into(),
            detail: detail.into(),
            buttons: vec![Button::new(1, "Admin"), Button::new(2, "Guest")],
            ..Default::default()
        };
        let long = "Of any other player here. Then anyone here can make anyone an admin.";
        let rows = vec![row("Of an admin here"), row(long), row("")];
        let spec = ListSpec { sections: vec![Section { rows, ..Default::default() }], ..Default::default() };
        let l = layout(&spec);
        let high: Vec<u32> = l.sections[0].1.iter().map(|(r, _)| r[3] - r[1]).collect();
        assert_eq!((high[0], high[2]), (128, 128));
        assert!(high[1] > 128, "{high:?}");
        #[cfg(debug_assertions)]
        {
            let (_, labels) = crate::menu::audit_rendered_text(|| render(&spec, &l, None, None));
            for label in &labels {
                assert!(label.pixels >= 36. && !label.outside_box && label.text == label.shown, "{label:?}");
            }
            let shown: Vec<_> = labels.iter().map(|l| l.shown.as_str()).collect();
            assert!(shown.join(" ").contains(long), "{shown:?}");
        }
    }

    /// The longest message shows whole on a roomy page, also without a space, in the widest letters, or as an address
    /// between words; accents stay with their letter.
    #[cfg(debug_assertions)]
    #[test]
    fn a_word_longer_than_a_line_is_broken_and_shows_whole() {
        let address = format!("Look at https://example.org/{} before you come", "bridge-over-the-canal/".repeat(5));
        let accents = "a\u{301}\u{302}".repeat(80);
        for text in ["a".repeat(160), "W".repeat(160), address, accents] {
            let rows = vec![Row { text: "Sam".into(), detail: text.clone(), ..Default::default() }];
            let sections = vec![Section { rows, ..Default::default() }];
            let spec = ListSpec { sections, roomy: true, ..Default::default() };
            let (_, labels) = crate::menu::audit_rendered_text(|| render(&spec, &layout(&spec), None, None));
            let shown: Vec<_> = labels.iter().map(|l| l.shown.as_str()).filter(|t| *t != "Sam").collect();
            assert!(labels.iter().all(|l| l.pixels >= 36. && !l.outside_box), "{labels:?}");
            assert_eq!(shown.concat().replace(' ', ""), text.replace(' ', ""));
            assert!(shown.len() > 1 && shown.len() <= ROOMY_LINES, "{shown:?}");
            assert!(shown.iter().all(|l| !l.starts_with(['\u{301}', '\u{302}'])), "{shown:?}");
        }
    }

    /// A roomy page's own line, such as the question before deleting, takes a second line instead of getting small.
    #[cfg(debug_assertions)]
    #[test]
    fn a_roomy_page_s_own_line_wraps_and_stays_large() {
        let line = "Press again: these messages go from this PC only. 4 that still wait won't be sent any more";
        let spec = ListSpec { lines: vec![line.into()], roomy: true, ..Default::default() };
        let (_, labels) = crate::menu::audit_rendered_text(|| render(&spec, &layout(&spec), None, None));
        let own: Vec<_> = labels.iter().filter(|l| !l.text.is_empty() && line.contains(&l.text)).collect();
        assert_eq!(own.iter().map(|l| l.shown.as_str()).collect::<Vec<_>>().join(" "), line);
        assert!(own.iter().all(|l| l.pixels >= 40. && !l.outside_box), "{own:?}");
    }

    fn spec() -> ListSpec {
        ListSpec {
            title: "Sessions".into(),
            paged: false,
            tabs: vec![],
            sections: vec![
                Section {
                    heading: "Favourites".into(),
                    rows: vec![Row {
                        text: "Sam's domain".into(),
                        detail: "1 of 2 players · 12 ms".into(),
                        marks: None,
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
            roomy: false,
        }
    }

    /// The uv at the centre of a pixel rectangle.
    fn centre(p: &ListPage, r: [u32; 4]) -> [f64; 2] {
        let s = p.size_px();
        [(r[0] + r[2]) as f64 / 2.0 / s[0] as f64, (r[1] + r[3]) as f64 / 2.0 / s[1] as f64]
    }

    #[test]
    fn the_last_page_keeps_navigation_targets_in_place() {
        let mut full = spec();
        full.paged = true;
        full.field = None;
        full.keypad = false;
        let row = full.sections[0].rows[0].clone();
        full.sections[0].rows = vec![row; 7];
        let mut last = full.clone();
        last.sections[0].rows.truncate(2);
        let (a, b) = (layout(&full), layout(&last));
        assert_eq!(a.size, b.size);
        assert_eq!(a.sections[0].1[0], b.sections[0].1[0]);
    }

    #[test]
    fn paging_across_sections_keeps_the_field_and_status_still() {
        let mut full = spec();
        full.paged = true;
        full.keypad = false;
        let row = full.sections[0].rows[0].clone();
        // Navigation, then a six-row window spanning three sections.
        full.sections.insert(0, Section { rows: vec![row.clone()], ..Default::default() });
        full.sections.push(Section { heading: "Recent".into(), ..Default::default() });
        for section in &mut full.sections[1..] {
            section.rows = vec![row.clone(); 2];
        }
        for compact in [true, false] {
            if !compact {
                full.field = None;
            }
            let mut last = full.clone();
            last.sections.truncate(2);
            last.sections[1].rows.truncate(1);
            let (a, b) = (layout(&full), layout(&last));
            assert_eq!(a.size, b.size);
            assert_eq!(a.sections[0], b.sections[0]);
            assert_eq!(a.field, b.field);
            assert_eq!(a.lines, b.lines);
        }
    }

    #[test]
    fn the_lit_tab_stays_put_and_only_its_neighbours_turn_the_page() {
        let tabs = vec![
            Button::new(6, "List"),
            Button { id: 7, label: "Find".into(), enabled: false },
            Button::new(8, "Access"),
        ];
        let p = ListPage::new(ListSpec { tabs, ..spec() }, 1.);
        for (id, r) in &p.layout.tabs {
            assert_eq!(p.hit(centre(&p, *r)), (*id != 7).then_some(PageHit::Button(*id)));
        }
        let r = p.layout.sections[0].1[0].1[0].1;
        assert_eq!(p.hit(centre(&p, r)), Some(PageHit::Button(1)));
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

    #[test]
    fn reused_ids_wait_for_a_fresh_image_even_when_the_label_does_not_change() {
        let mut p = ListPage::new(spec(), 1.0);
        let image = p.image(None, false);
        let at = centre(&p, p.layout.sections[0].1[0].1[0].1);
        let hover = Some(PageHit::Button(1));
        assert_eq!(p.hit(at), hover);
        let _ = p.image(hover, false); // an old hover job is now in flight
        p.invalidate_hits();
        p.set(spec());
        p.settle();
        assert!(Arc::ptr_eq(&image, &p.image(hover, false)), "discard the old job");
        assert!(Arc::ptr_eq(&image, &p.image(None, false)), "discard the old cache");
        assert_eq!(p.hit(at), None);
        p.settle();
        let _ = p.image(hover, false);
        assert_eq!(p.hit(at), hover);
    }

    #[test]
    fn unknown_domain_facts_leave_the_cells_empty() {
        let mut canvas = Canvas::new([COLUMN * 3, ROW_PX]);
        domain_icons(&mut canvas, [0, 0, COLUMN * 3, ROW_PX], DomainMarks::default());
        assert!(canvas.image().rgba.iter().all(|&v| v == 0), "unknown is not a negative");
        let marks = DomainMarks { saved: Some(false), joined: Some(true), ..Default::default() };
        domain_icons(&mut canvas, [0, 0, COLUMN * 3, ROW_PX], marks);
        let img = canvas.image();
        let alpha = |col: u32| img.rgba[(((ROW_PX / 2 * 3 + col) * COLUMN + COLUMN / 2) * 4 + 3) as usize];
        assert!(alpha(0) > 0, "known no has a dot");
        assert_eq!(alpha(2), 0, "unknown remains blank");
        let row = Row { marks: Some(marks), ..Default::default() };
        let key: Vec<_> = domain_key(&[row]).into_iter().map(|(_, name)| name).collect();
        assert_eq!(key, ["Saved locally", "Joined"]);
        let supplied = DomainMarks { read_only: Some(true), friend_open: Some(false), ..marks };
        let row = Row { marks: Some(supplied), ..Default::default() };
        let key: Vec<_> = domain_key(&[row]).into_iter().map(|(_, name)| name).collect();
        assert_eq!(key, ["Saved locally", "Joined", "Read-only", "Open by a friend"]);
    }

    #[test]
    fn domain_marks_have_fixed_separate_columns_and_no_button_targets() {
        let build = |marks| {
            let row = Row { marks: Some(marks), ..Default::default() };
            let section = Section { rows: vec![row.clone(), row], ..Default::default() };
            ListPage::new(ListSpec { sections: vec![section], ..Default::default() }, 1.0)
        };
        let mut p = build(DomainMarks::default());
        let empty = p.image(None, false);
        let column = |marks, col| {
            let mut p = build(marks);
            let img = p.image(None, false);
            let mut hits = [0; 2];
            for (i, (r, _)) in p.layout.sections[0].1.iter().enumerate() {
                assert_eq!(p.hit(centre(&p, *r)), None);
                for y in r[1]..r[3] {
                    for x in r[0]..r[2] {
                        let n = ((y * PAGE_PX + x) * 4) as usize;
                        if img.rgba[n..n + 4] != empty.rgba[n..n + 4] {
                            assert_eq!((x - r[0]) / COLUMN, col, "changed pixel at {x},{y}");
                            let centre = r[0] + col * COLUMN + COLUMN / 2;
                            assert!(x.abs_diff(centre) <= 16, "mark too wide at {x}");
                            assert!(y.abs_diff((r[1] + r[3]) / 2) <= 16, "mark too tall at {y}");
                            hits[i] += 1;
                        }
                    }
                }
            }
            assert!(hits[0] > 100 && hits[0] == hits[1], "column {col}: {hits:?}");
            hits[0]
        };
        let mut marks = DomainMarks { saved: Some(true), ..Default::default() };
        column(marks, 0);
        marks = DomainMarks { joined: Some(true), ..Default::default() };
        let joined = column(marks, 1);
        marks.read_only = Some(true);
        assert!(column(marks, 1) > joined, "a bar inside the diamond");
        column(DomainMarks { friend_open: Some(true), ..Default::default() }, 2);
    }

    /// A full page (6 + 6 rows, the field and the keypad), timed: run with --release -- --ignored --nocapture.
    #[test]
    #[ignore]
    fn a_full_page_s_render_time() {
        let row = |i: usize| Row {
            text: format!("Domain number {i} with a long label"),
            detail: "192.168.1.20:24642 · 1 of 2 players · 10-50 ms".into(),
            marks: None,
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
            // Inside the fill, clear of the right-angle stops.
            let y = r[1] + 8;
            img.rgba[((y * img.width + x) * 4) as usize]
        };
        let (left, right) = (r[0] + 10, r[2] - 10);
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
