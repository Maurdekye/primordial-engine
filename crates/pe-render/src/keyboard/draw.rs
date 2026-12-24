//! The keyboard's look: the menu's gold lines and letters on nothing (the user: no background, geometric).

use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use glam::DVec3;

use super::layout::{HEIGHT, Key, Language, STRIP, TEXT, WIDTH, capital, place};
use super::{CELL, HANDLE, Keyboard, Part, Shift, Shown};
use crate::labels::text_width;
use crate::menu::{CHALK, Canvas, GAP_PX, GOLD, INK};
use crate::pose::WorldPose;
use crate::scene::{Overlay, OverlayImage};

/// Pixels a metre at scale 1: about 22 a degree at arm's length.
const PX: f64 = 2200.0;
/// Room round the board for its handles and the lines that run on past its corners.
const ROUND: [f64; 2] = [HANDLE[0] + 0.012, 0.02];
const LETTER_PX: f32 = 54.0;
const WORD_PX: f32 = 31.0;
const SHOWN_PX: f32 = 50.0;
const NAME_PX: f32 = 30.0;

/// The images made so far, each kept while it may show again.
#[derive(Default)]
pub(super) struct Art {
    /// The board last shown, which stays while the next one is made.
    board: Option<Arc<OverlayImage>>,
    faces: Vec<(Face, Arc<OverlayImage>)>,
    line: Option<(Shown, Arc<OverlayImage>)>,
    offers: Vec<((char, bool), Arc<OverlayImage>)>,
}

/// A key's face: its label, its size in pixels, and whether it is pressed.
type Face = (String, [u32; 2], bool);

/// A board: its language, whether it shows the symbols, and whether the letters are capitals.
type Look = (Language, bool, bool);

/// The boards made so far. One takes 37 to 48 ms (release, 2026-12-23), several headset frames, so a thread of their own
/// makes them: a language's three together, before they are asked for ([`prepare`]).
struct Boards {
    ready: Vec<(Look, Arc<OverlayImage>)>,
    making: Vec<Language>,
}

static BOARDS: Mutex<Boards> = Mutex::new(Boards { ready: Vec::new(), making: Vec::new() });

/// Two languages' boards are kept, about 5 MB each. The tests share the store, so there it holds every language's.
const MOST_BOARDS: usize = if cfg!(test) { 18 } else { 6 };

fn boards() -> MutexGuard<'static, Boards> {
    BOARDS.lock().unwrap_or_else(|e| e.into_inner())
}

fn looks(language: Language) -> [Look; 3] {
    [(language, false, false), (language, false, true), (language, true, false)]
}

impl Boards {
    fn get(&self, look: Look) -> Option<Arc<OverlayImage>> {
        self.ready.iter().find(|(l, _)| *l == look).map(|(_, i)| i.clone())
    }
}

/// A language whose boards a thread makes. It ends with the thread, also by a panic, so the next [`prepare`] tries again.
struct Making(Language);

impl Drop for Making {
    fn drop(&mut self) {
        boards().making.retain(|l| *l != self.0);
    }
}

/// Makes `language`'s boards on a thread of their own, unless they are there or being made. The menu asks when it opens
/// in VR, so they are ready when a text field is pressed.
pub fn prepare(language: Language) {
    let mut b = boards();
    if b.making.contains(&language) || looks(language).iter().all(|l| b.get(*l).is_some()) {
        return;
    }
    b.making.push(language);
    drop(b);
    let making = Making(language);
    let make = move || {
        let _making = making;
        make_ready(language);
    };
    if std::thread::Builder::new().name("pe-keyboard".into()).spawn(make).is_err() {
        make_ready(language);
    }
}

/// Makes `language`'s boards that aren't there yet, on this thread.
pub fn make_ready(language: Language) {
    for look in looks(language) {
        if boards().get(look).is_some() {
            continue;
        }
        let image = Arc::new(board(look));
        let mut b = boards();
        // Another thread may have made it meanwhile.
        if b.get(look).is_some() {
            continue;
        }
        if b.ready.len() >= MOST_BOARDS
            && let Some(old) = b.ready.iter().position(|(l, _)| l.0 != language)
        {
            b.ready.remove(old);
        }
        b.ready.push((look, image));
    }
}

fn px(m: f64) -> f32 {
    (m * PX) as f32
}

/// How much of a long text shows: from which character, and where each one starts, in pixels from the text's left. The
/// caret is always in view.
fn window(s: &Shown) -> (usize, Vec<f32>) {
    let room = px(TEXT[2] - TEXT[0]) - 2.0 * GAP_PX as f32 - 2.0;
    let chars: Vec<char> = s.text.chars().collect();
    let caret = s.caret.min(chars.len());
    let width = |from: usize, to: usize| text_width(&chars[from..to].iter().collect::<String>(), SHOWN_PX);
    let mut from = 0;
    while from < caret && width(from, caret) > room {
        from += 1;
    }
    let mut starts = Vec::new();
    for to in from..=chars.len() {
        let w = width(from, to);
        if w > room {
            break;
        }
        starts.push(w);
    }
    (from, starts)
}

fn label(key: Key, symbols: bool, up: bool, language: Language) -> String {
    match key {
        Key::Char(c) => (if up { capital(c) } else { c }).to_string(),
        Key::Shift => "⇧".into(),
        Key::Backspace => "⌫".into(),
        Key::Symbols => if symbols { "abc" } else { "?123" }.into(),
        Key::Language => language.code().into(),
        Key::Paste => "Paste".into(),
        Key::Enter => "Enter".into(),
        Key::Left => "←".into(),
        Key::Right => "→".into(),
        Key::Clear => "Clear".into(),
        Key::Space | Key::Text => String::new(),
    }
}

fn size_of(label: &str) -> f32 {
    if label.chars().count() == 1 { LETTER_PX } else { WORD_PX }
}

/// Four right angles at a rectangle's corners.
fn corners(c: &mut Canvas, r: [f32; 4], a: f32) {
    let l = 15.0;
    for (x, dx) in [(r[0], l), (r[2], -l)] {
        for (y, dy) in [(r[1], l), (r[3], -l)] {
            c.stroke(&[[x + dx, y], [x, y], [x, y + dy]], false, 2.4, GOLD, a);
        }
    }
}

fn board((language, symbols, up): Look) -> OverlayImage {
    let half = [WIDTH / 2.0 + ROUND[0], HEIGHT / 2.0 + ROUND[1]];
    let mut c = Canvas::new([(2.0 * half[0] * PX) as u32, (2.0 * half[1] * PX) as u32]);
    c.outlined_text = true;
    let at = |x: f64, y: f64| [px(x + half[0]), px(half[1] - y)];
    let (w, h) = (WIDTH / 2.0, HEIGHT / 2.0);
    let mut line = |pts: &[[f64; 2]], width: f32, a: f32| {
        let pts: Vec<[f32; 2]> = pts.iter().map(|p| at(p[0], p[1])).collect();
        c.stroke(&pts, false, width, GOLD, a);
    };
    line(&[[-w, h], [w, h], [w, -h], [-w, -h], [-w, h]], 3.4, 1.0);
    line(&[[-w, h - STRIP], [w, h - STRIP]], 1.8, 0.75);
    for i in -31..=31 {
        let x = f64::from(i) * 0.01;
        line(&[[x, h + 0.005], [x, h + if i % 5 == 0 { 0.013 } else { 0.009 }]], 1.6, 0.75);
    }
    for sx in [-1.0, 1.0] {
        for sy in [-1.0, 1.0] {
            // The edges run on past the corners, as the menu's panels' do.
            line(&[[sx * (w - 0.03), sy * (h + 0.005)], [sx * (w + 0.03), sy * (h + 0.005)]], 1.6, 0.75);
            line(&[[sx * (w + 0.005), sy * (h - 0.03)], [sx * (w + 0.005), sy * (h + 0.016)]], 1.6, 0.75);
        }
        let (x, y) = (w + HANDLE[0] * 0.75, HANDLE[1] * 0.72);
        line(&[[sx * (w + 0.005), HANDLE[1]], [sx * x, y], [sx * x, -y], [sx * (w + 0.005), -HANDLE[1]]], 2.6, 0.95);
        line(&[[sx * x, y * 0.86], [sx * x, -y * 0.86]], 13.0, 1.0);
    }
    for sx in [-1.0, 1.0] {
        for sy in [-1.0, 1.0] {
            c.fill_disc(at(sx * w, sy * h), 6.0, CHALK, 1.0);
        }
    }
    for p in &place(language, symbols) {
        let [l, b, r, t] = p.rect;
        let ([x0, y0], [x1, y1]) = (at(l, t), at(r, b));
        if p.key == Key::Text {
            continue;
        }
        corners(&mut c, [x0, y0, x1, y1], 0.85);
        if p.key == Key::Space {
            let y = (y0 + y1) / 2.0 + 14.0;
            c.stroke(&[[x0 + 34.0, y], [x1 - 34.0, y]], false, 3.0, GOLD, 0.9);
        }
        let label = label(p.key, symbols, up, language);
        c.text_centred([x0 as u32, y0 as u32, x1 as u32, y1 as u32], &label, size_of(&label), CHALK);
    }
    c.image()
}

/// A key pointed at, or pressed.
fn face(label: &str, size: [u32; 2], pressed: bool) -> OverlayImage {
    let mut c = Canvas::new(size);
    c.outlined_text = !pressed;
    c.fill([0, 0, size[0], size[1]], GOLD, if pressed { 0.92 } else { 0.30 });
    c.outline([1.5, 1.5, size[0] as f32 - 1.5, size[1] as f32 - 1.5], 3.0, CHALK, 1.0);
    c.text_centred([0, 0, size[0], size[1]], label, size_of(label), if pressed { INK } else { CHALK });
    c.image()
}

fn line(s: &Shown) -> OverlayImage {
    let (w, h) = (px(TEXT[2] + WIDTH / 2.0) as u32, px(STRIP) as u32);
    let mut c = Canvas::new([w, h]);
    c.outlined_text = true;
    let text_at = px(TEXT[0] + WIDTH / 2.0);
    c.text_left([14, 0, text_at as u32 - 6, h], &s.name, NAME_PX, GOLD);
    let (from, starts) = window(s);
    let seen: String = s.text.chars().skip(from).take(starts.len().saturating_sub(1)).collect();
    // `text_left` starts a gap in, and so does the caret.
    let left = text_at.round();
    c.text_left([left as u32, 0, w, h], &seen, SHOWN_PX, CHALK);
    let caret = left + GAP_PX as f32 + starts[s.caret.saturating_sub(from).min(starts.len() - 1)];
    c.stroke(&[[caret + 1.0, h as f32 * 0.2], [caret + 1.0, h as f32 * 0.8]], false, 4.0, CHALK, 1.0);
    c.image()
}

fn offer(ch: char, on: bool) -> OverlayImage {
    let cell = px(CELL) as u32;
    let mut c = Canvas::new([cell, cell]);
    c.outlined_text = !on;
    // The one place with something behind it: the keys above show through otherwise.
    c.fill([0, 0, cell, cell], if on { GOLD } else { INK }, 1.0);
    c.outline([1.5, 1.5, cell as f32 - 1.5, cell as f32 - 1.5], 2.4, GOLD, 1.0);
    c.text_centred([0, 0, cell, cell], &ch.to_string(), LETTER_PX, if on { INK } else { CHALK });
    c.image()
}

/// `made`'s image for `key`, made if it isn't there; the oldest goes past `most`.
fn kept<K: PartialEq>(
    made: &mut Vec<(K, Arc<OverlayImage>)>,
    key: K,
    most: usize,
    make: impl FnOnce() -> OverlayImage,
) -> Arc<OverlayImage> {
    if let Some((_, i)) = made.iter().find(|(k, _)| *k == key) {
        return i.clone();
    }
    let image = Arc::new(make());
    if made.len() >= most {
        made.remove(0);
    }
    made.push((key, image.clone()));
    image
}

/// What other players see of a keyboard that stands at `pose`: a faint empty rectangle, with no key, letter or text.
pub fn outline_overlay(pose: WorldPose, scale: f64) -> Overlay {
    static IMAGE: OnceLock<Arc<OverlayImage>> = OnceLock::new();
    let image = IMAGE.get_or_init(|| {
        let [w, h] = [WIDTH, HEIGHT].map(|m| (m * 800.0) as f32);
        let mut c = Canvas::new([w as u32, h as u32]);
        c.stroke(&[[3.0, 3.0], [w - 3.0, 3.0], [w - 3.0, h - 3.0], [3.0, h - 3.0]], true, 2.0, GOLD, 0.45);
        Arc::new(c.image())
    });
    Overlay { image: image.clone(), pose, size: [WIDTH, HEIGHT].map(|m| (m * scale) as f32), radius: None, blur: 0.0 }
}

impl Keyboard {
    /// The character a press at `uv` on the board puts the caret before.
    pub(super) fn caret_at(&self, uv: [f64; 2]) -> usize {
        let x = px((uv[0] - 0.5) * WIDTH - TEXT[0]) - GAP_PX as f32;
        let (from, starts) = window(&self.shown);
        let near = (0..starts.len()).min_by(|a, b| (starts[*a] - x).abs().total_cmp(&(starts[*b] - x).abs()));
        from + near.unwrap_or(0)
    }

    /// What to draw now, back to front: nothing until its first board is made.
    pub fn overlays(&mut self) -> Vec<Overlay> {
        let up = self.shift != Shift::Off;
        // The symbols have no capitals.
        let made = boards().get((self.language, self.symbols, up && !self.symbols));
        self.unseen = made.is_none();
        if self.unseen {
            prepare(self.language);
        }
        let Some(board) = made.or_else(|| self.art.board.clone()) else { return Vec::new() };
        self.art.board = Some(board.clone());
        let mut out = Vec::new();
        let mut art = std::mem::take(&mut self.art);
        let (pose, scale) = (self.pose, self.scale);
        let mut push = |image: Arc<OverlayImage>, at: [f64; 2], lift: f64| {
            let size = [image.width, image.height].map(|n| (f64::from(n) / PX * scale) as f32);
            let pose = pose.moved(pose.rot * DVec3::new(at[0], at[1], lift) * scale);
            out.push(Overlay { image, pose, size, radius: None, blur: 0.0 });
        };
        push(board, [0.0; 2], 0.0);
        if art.line.as_ref().is_none_or(|(s, _)| *s != self.shown) {
            art.line = Some((self.shown.clone(), Arc::new(line(&self.shown))));
        }
        if let Some((_, image)) = &art.line {
            push(image.clone(), [(TEXT[2] - WIDTH / 2.0) / 2.0, (HEIGHT - STRIP) / 2.0], 0.0005);
        }
        for p in &self.keys {
            let held = self.held.iter().flatten().any(|h| h.key == p.key);
            let over = self.over.contains(&Some(Part::Key(p.key)));
            let on = p.key == Key::Shift && up;
            if p.key == Key::Text || !(held || over || on) {
                continue;
            }
            let label = label(p.key, self.symbols, up, self.language);
            let size = [p.rect[2] - p.rect[0], p.rect[3] - p.rect[1]].map(|m| px(m) as u32);
            let pressed = held || (on && self.shift == Shift::Locked);
            let image = kept(&mut art.faces, (label.clone(), size, pressed), 64, || face(&label, size, pressed));
            push(image, p.centre(), 0.001);
        }
        if self.over.contains(&Some(Part::Handle)) {
            for sx in [-1.0, 1.0] {
                let size = [px(0.006) as u32, px(HANDLE[1] * 1.3) as u32];
                let image = kept(&mut art.faces, (String::new(), size, true), 64, || face("", size, true));
                push(image, [sx * (WIDTH / 2.0 + HANDLE[0] * 0.75), 0.0], 0.001);
            }
        }
        for h in self.held.iter().flatten() {
            let (Some(chosen), Some((set, from))) = (h.offers, self.cells(h.key, h.up)) else { continue };
            // Six at once would take about 5 ms, so a frame makes one, the chosen first: the row is there within 0.1 s.
            let missing = |art: &Art, i: usize| !art.offers.iter().any(|(k, _)| *k == (set[i], chosen == Some(i)));
            if let Some(i) = chosen.into_iter().chain(0..set.len()).find(|&i| i < set.len() && missing(&art, i)) {
                let on = chosen == Some(i);
                kept(&mut art.offers, (set[i], on), 64, || offer(set[i], on));
            }
            for (i, ch) in set.iter().enumerate() {
                let is = |on: bool| art.offers.iter().find(|(k, _)| *k == (*ch, on)).map(|(_, image)| image.clone());
                let on = chosen == Some(i);
                if let Some(image) = is(on).or_else(|| is(!on)) {
                    push(image, [from[0] + (i as f64 + 0.5) * CELL, from[1] + CELL / 2.0], 0.003);
                }
            }
        }
        self.art = art;
        out
    }
}
