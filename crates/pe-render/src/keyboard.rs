//! The in-game keyboard for VR (the user, 2026-12-22: "pointing, like the keyboards in vrchat and resonite", and "style
//! of A but with the rectangular straight edge shape and draggability of B"): a flat, straight-edged board in the
//! menu's gold lines with nothing solid behind its keys, and a handle at each side.
//!
//! - **Typing:** each hand's ray presses with its trigger, both at once. A press gives [`Typed`] keys, as the window's
//!   keyboard does, so a text field takes either. A letter is typed at the press; holding it offers its accents above
//!   the key, and letting go over one puts it in the letter's place. Backspace and the caret keys repeat while held.
//! - **Moving:** a handle held by a ray carries the board with the ray, always level, and it stays where it is let go.
//! - **Drawing:** the board's lines and letters are one image for each set of letters, made ahead on a thread of its own
//!   ([`prepare`]); what a ray points at and the text are small ones over it. Nothing is drawn again while nothing changes.
//!
//! It knows no field and no menu: pe-app's menu says what text it shows ([`Keyboard::show`]) and takes its keys.

mod draw;
pub mod layout;

pub use draw::{make_ready, outline_overlay, prepare};

use glam::{DMat3, DQuat, DVec3};
use pe_seams::{HostTime, Pos};

use crate::menu::{Pulse, RayHit, Typed};
use crate::pose::{WorldPose, offset_vec};
use layout::{HEIGHT, Key, Language, Placed, WIDTH, alternatives, capital, place};

/// How long a key is held before it offers its accents, or repeats.
const HOLD_S: f64 = 0.45;
/// Between two repeats of a held Backspace or caret key.
const REPEAT_S: f64 = 0.07;
/// Two presses of Shift this close together keep it on.
const LOCK_S: f64 = 0.4;
/// How far a handle reaches out from the board's side, and up and down from its middle.
const HANDLE: [f64; 2] = [0.044, 0.07];
/// An accent's cell.
const CELL: f64 = 0.05;
/// How far the board leans back from upright.
const LEAN_DEG: f64 = 42.0;

/// What a ray meets.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Part {
    Key(Key),
    Handle,
    /// The board between its keys: the ray stops there and presses nothing.
    Board,
}

/// One pointer this frame, the hands' (0, 1) and the window's (2).
#[derive(Clone, Copy, Debug)]
pub struct Touch {
    pub pointer: usize,
    pub origin: Pos,
    pub dir: DVec3,
    pub pressed: bool,
    /// A press began on the keyboard this frame.
    pub click: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Shift {
    Off,
    Once,
    Locked,
}

/// A key held down.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Held {
    key: Key,
    since: HostTime,
    /// When it last typed.
    last: HostTime,
    /// It was typed as a capital, so it offers capitals.
    up: bool,
    /// How long the text was before it: a full field took no letter, so there is none an accent could replace.
    before: usize,
    /// It offers its accents, with the one pointed at.
    offers: Option<Option<usize>>,
    /// Something else was typed since, so an accent can't take its letter's place any more.
    late: bool,
}

/// A board held by a handle: how its middle and its face lie from the ray that holds it.
#[derive(Clone, Copy, Debug)]
struct Drag {
    pointer: usize,
    offset: DVec3,
    rot: DQuat,
}

/// The text the board shows: its field's name, the text and the caret, in characters from the start.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Shown {
    pub name: String,
    pub text: String,
    pub caret: usize,
}

pub struct Keyboard {
    pub pose: WorldPose,
    pub scale: f64,
    language: Language,
    symbols: bool,
    shift: Shift,
    shifted_at: Option<HostTime>,
    keys: Vec<Placed>,
    shown: Shown,
    /// Each pointer's key, and what it points at.
    held: [Option<Held>; 3],
    /// The pointers whose press began on the board: it is the board's until it is let go, over a key that holds nothing
    /// as well, so the ray never falls through to what is behind.
    kept: [bool; 3],
    over: [Option<Part>; 3],
    drag: Option<Drag>,
    felt: [Option<Pulse>; 2],
    clicked: bool,
    /// The board of these keys wasn't there to draw last time, so a press would type what nobody saw: it does nothing.
    unseen: bool,
    art: draw::Art,
}

/// A level frame that looks along `dir`: its -Z.
fn along(dir: DVec3) -> DQuat {
    facing(-dir)
}

/// The rotation whose +Z is `face`, with its X level.
fn facing(face: DVec3) -> DQuat {
    let z = face.try_normalize().unwrap_or(DVec3::Z);
    let x = DVec3::Y.cross(z).try_normalize().unwrap_or(DVec3::X);
    DQuat::from_mat3(&DMat3::from_cols(x, z.cross(x), z))
}

/// Where the board opens before the player ever moves it, from the menu's anchor: below the globe, leaned back.
pub fn below(anchor: &WorldPose, scale: f64) -> WorldPose {
    let rot = (anchor.rot * DQuat::from_rotation_x(-LEAN_DEG.to_radians())).normalize();
    anchor.moved(anchor.rot * DVec3::new(0.0, -0.13, 0.16) * scale).with_rot(rot)
}

impl Keyboard {
    pub fn new(pose: WorldPose, scale: f64, language: Language) -> Keyboard {
        Keyboard {
            pose,
            scale,
            language,
            symbols: false,
            shift: Shift::Off,
            shifted_at: None,
            keys: place(language, false),
            shown: Shown::default(),
            held: [None; 3],
            kept: [false; 3],
            over: [None; 3],
            drag: None,
            felt: [None; 2],
            clicked: false,
            unseen: false,
            art: draw::Art::default(),
        }
    }

    pub fn language(&self) -> Language {
        self.language
    }

    /// The text it shows from now on.
    pub fn show(&mut self, shown: Shown) {
        self.shown = shown;
    }

    /// A handle holds it.
    pub fn dragged(&self) -> bool {
        self.drag.is_some()
    }

    /// What each hand feels of the last [`Keyboard::step`]: a key it came to, a key it pressed, the board picked up or let
    /// go. A key that repeats while held is felt once.
    pub fn felt(&self) -> [Option<Pulse>; 2] {
        self.felt
    }

    /// Whether a key was pressed in the last [`Keyboard::step`], for its click.
    pub fn clicked(&self) -> bool {
        self.clicked
    }

    /// Whether `pointer` is the keyboard's until it lets go: its press began on the board.
    pub fn holds(&self, pointer: usize) -> bool {
        self.kept.get(pointer).copied().unwrap_or(false)
    }

    /// Where `dir` from `origin` meets the board's plane from the front, in metres from its middle at scale 1, and how
    /// far along the ray.
    fn on_plane(&self, origin: Pos, dir: DVec3) -> Option<([f64; 2], f64)> {
        let inv = self.pose.rot.inverse();
        let (o, d) = (inv * offset_vec(origin - self.pose.pos), inv * dir);
        if o.z <= 0.0 || d.z >= -1e-9 {
            return None;
        }
        let t = -o.z / d.z;
        let p = (o + d * t) / self.scale;
        Some(([p.x, p.y], t))
    }

    /// The world point of a place on the board.
    pub fn point(&self, at: [f64; 2]) -> Pos {
        self.pose.moved(self.pose.rot * DVec3::new(at[0], at[1], 0.0) * self.scale).pos
    }

    /// The middle of `key`, if the board shows it.
    pub fn key_point(&self, key: Key) -> Option<Pos> {
        self.keys.iter().find(|p| p.key == key).map(|p| self.point(p.centre()))
    }

    pub fn handle_point(&self, right: bool) -> Pos {
        let x = WIDTH / 2.0 + HANDLE[0] / 2.0;
        self.point([if right { x } else { -x }, 0.0])
    }

    /// What a ray meets, if anything.
    pub fn hit(&self, origin: Pos, dir: DVec3) -> Option<(Part, RayHit)> {
        let (at, distance) = self.on_plane(origin, dir)?;
        let hit = RayHit { distance, uv: [at[0] / WIDTH + 0.5, 0.5 - at[1] / HEIGHT], point: self.point(at) };
        let part = if at[0].abs() <= WIDTH / 2.0 && at[1].abs() <= HEIGHT / 2.0 {
            self.keys.iter().find(|p| p.holds(at)).map_or(Part::Board, |p| Part::Key(p.key))
        } else if at[0].abs() <= WIDTH / 2.0 + HANDLE[0] && at[1].abs() <= HANDLE[1] {
            Part::Handle
        } else {
            return None;
        };
        Some((part, hit))
    }

    /// Where a ray the keyboard holds ends, on the board's plane or past its edge.
    pub fn held_point(&self, origin: Pos, dir: DVec3) -> Option<Pos> {
        self.on_plane(origin, dir).map(|(at, _)| self.point(at))
    }

    /// The accents of the key at `key`: the first cell's left edge and their row's bottom, on the board.
    fn cells(&self, key: Key, up: bool) -> Option<(Vec<char>, [f64; 2])> {
        let Key::Char(c) = key else { return None };
        let set: Vec<char> = alternatives(c).chars().map(|a| if up { capital(a) } else { a }).collect();
        let at = self.keys.iter().find(|p| p.key == key)?;
        let wide = set.len() as f64 * CELL;
        let left = (at.centre()[0] - wide / 2.0).clamp(-WIDTH / 2.0, (WIDTH / 2.0 - wide).max(-WIDTH / 2.0));
        (!set.is_empty()).then_some((set, [left, at.rect[3] + 0.004]))
    }

    fn typed(&mut self, key: Key, now: HostTime) -> Vec<Typed> {
        match key {
            Key::Char(c) => {
                let typed = if self.shift == Shift::Off { c } else { capital(c) };
                if self.shift == Shift::Once && c.is_alphabetic() {
                    self.shift = Shift::Off;
                }
                vec![Typed::Char(typed)]
            }
            Key::Space => vec![Typed::Char(' ')],
            Key::Backspace => vec![Typed::Backspace],
            Key::Paste => vec![Typed::Paste],
            Key::Enter => vec![Typed::Enter],
            Key::Left => vec![Typed::Left],
            Key::Right => vec![Typed::Right],
            Key::Clear => vec![Typed::Clear],
            Key::Text => Vec::new(),
            Key::Shift => {
                let twice = self.shifted_at.is_some_and(|at| now.secs_since(at) <= LOCK_S);
                self.shift = match self.shift {
                    Shift::Off => Shift::Once,
                    Shift::Once if twice => Shift::Locked,
                    _ => Shift::Off,
                };
                self.shifted_at = Some(now);
                Vec::new()
            }
            Key::Symbols => {
                self.symbols = !self.symbols;
                Vec::new()
            }
            Key::Language => {
                self.language = self.language.next();
                self.symbols = false;
                Vec::new()
            }
        }
    }

    /// Lays the keys out again. A key held on the old ones is let go, so it never types from the new ones.
    fn relay(&mut self) {
        self.shift = Shift::Off;
        self.keys = place(self.language, self.symbols);
        self.held = [None; 3];
    }

    /// One frame of the pointers: what they typed, in order. A pointer that isn't in `touches` (a hand no longer tracked)
    /// has let go.
    pub fn step(&mut self, now: HostTime, touches: &[Touch]) -> Vec<Typed> {
        let mut out = Vec::new();
        let shows = (self.language, self.symbols);
        let was = std::mem::take(&mut self.over);
        let carried = self.drag.map(|d| d.pointer);
        for pointer in 0..3 {
            let before = out.len();
            let t = touches.iter().find(|t| t.pointer == pointer);
            let t = t.map(|t| Touch { click: t.click && !self.unseen, ..*t });
            let t = t.as_ref();
            self.kept[pointer] =
                t.is_some_and(|t| t.pressed && (self.kept[pointer] || self.hit(t.origin, t.dir).is_some()));
            self.point_at(now, pointer, t, &mut out);
            if out.len() > before {
                for (_, h) in self.held.iter_mut().enumerate().filter(|(p, _)| *p != pointer) {
                    if let Some(h) = h {
                        (h.late, h.offers) = (true, None);
                    }
                }
            }
        }
        // Only now, so both hands' presses of one frame are on the letters their player saw.
        if shows != (self.language, self.symbols) {
            self.relay();
        }
        let carries = self.drag.map(|d| d.pointer);
        let key = |p: usize| matches!(self.over[p], Some(Part::Key(_)));
        let unseen = self.unseen;
        let pressed = |p: usize| !unseen && key(p) && touches.iter().any(|t| t.pointer == p && t.click);
        self.clicked = (0..3).any(pressed);
        self.felt = [0, 1].map(|p| {
            if pressed(p) || (carried == Some(p)) != (carries == Some(p)) {
                Some(Pulse::Press)
            } else {
                (key(p) && self.over[p] != was[p]).then_some(Pulse::Tick)
            }
        });
        out
    }

    fn point_at(&mut self, now: HostTime, pointer: usize, t: Option<&Touch>, out: &mut Vec<Typed>) {
        if self.drag.is_some_and(|d| d.pointer == pointer) {
            match t.filter(|t| t.pressed) {
                Some(t) => self.carry(t),
                None => self.drag = None,
            }
            if self.drag.is_some() {
                self.over[pointer] = Some(Part::Handle);
                return;
            }
        }
        let Some(t) = t else {
            self.held[pointer] = None;
            return;
        };
        if let Some(h) = self.held[pointer] {
            self.hold(now, t, h, out);
            return;
        }
        let hit = self.hit(t.origin, t.dir);
        self.over[pointer] = hit.map(|h| h.0);
        match hit.filter(|_| t.click) {
            Some((Part::Handle, _)) if self.drag.is_none() => {
                let q = along(t.dir).inverse();
                self.drag =
                    Some(Drag { pointer, offset: q * offset_vec(self.pose.pos - t.origin), rot: q * self.pose.rot });
            }
            Some((Part::Key(Key::Text), h)) => out.push(Typed::Caret(self.caret_at(h.uv))),
            Some((Part::Key(key), _)) => {
                let (up, before) = (self.shift != Shift::Off, self.shown.text.chars().count());
                out.extend(self.typed(key, now));
                // A click can begin and end within one frame: it types, and holds nothing.
                if t.pressed && !matches!(key, Key::Symbols | Key::Language) {
                    self.held[pointer] =
                        Some(Held { key, since: now, last: now, up, before, offers: None, late: false });
                }
            }
            _ => {}
        }
    }

    /// A pointer that holds a key: its repeats, its accents, and its letting go.
    fn hold(&mut self, now: HostTime, t: &Touch, mut h: Held, out: &mut Vec<Typed>) {
        let at = self.on_plane(t.origin, t.dir).map(|p| p.0);
        self.over[t.pointer] = Some(Part::Key(h.key));
        if let Some(choice) = &mut h.offers {
            let cells = self.cells(h.key, h.up);
            *choice = at.zip(cells.as_ref()).and_then(|(at, (set, from))| {
                let i = ((at[0] - from[0]) / CELL).floor();
                // Generous above and a little below, since the ray moves up from the key.
                let within = (-0.004..=CELL * 1.6).contains(&(at[1] - from[1]));
                (within && i >= 0.0 && (i as usize) < set.len()).then_some(i as usize)
            });
            if !t.pressed {
                if let (Some(i), Some((set, _))) = (*choice, cells) {
                    out.extend([Typed::Backspace, Typed::Char(set[i])]);
                }
                self.held[t.pointer] = None;
                return;
            }
        } else if !t.pressed {
            self.held[t.pointer] = None;
            return;
        } else if now.secs_since(h.since) >= HOLD_S {
            match h.key {
                Key::Backspace | Key::Left | Key::Right if now.secs_since(h.last) >= REPEAT_S => {
                    out.extend(self.typed(h.key, now));
                    h.last = now;
                }
                Key::Char(_)
                    if !h.late && self.shown.text.chars().count() > h.before && self.cells(h.key, h.up).is_some() =>
                {
                    h.offers = Some(None);
                }
                _ => {}
            }
        }
        self.held[t.pointer] = Some(h);
    }

    /// The board follows the ray that holds its handle, level and with its face turned as the ray turns.
    fn carry(&mut self, t: &Touch) {
        let Some(d) = self.drag else { return };
        let q = along(t.dir);
        let pos = WorldPose { pos: t.origin, rot: q }.moved(q * d.offset).pos;
        self.pose = WorldPose { pos, rot: facing(q * d.rot * DVec3::Z) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EYE: [f64; 3] = [0.0, 1.6, 0.0];

    fn at(p: [f64; 3]) -> Pos {
        Pos::ORIGIN.checked_add(pe_seams::Offset(p)).unwrap()
    }

    fn board() -> Keyboard {
        Keyboard::new(
            WorldPose { pos: at([0.0, 1.0, -0.6]), rot: facing(DVec3::new(0.0, 0.6, 0.6)) },
            1.0,
            Language::English,
        )
    }

    fn touch(pointer: usize, to: Pos, pressed: bool, click: bool) -> Touch {
        let from = at([if pointer == 0 { -0.2 } else { 0.2 }, 1.3, -0.1]);
        Touch { pointer, origin: from, dir: offset_vec(to - from).normalize(), pressed, click }
    }

    fn ms(t: i64) -> HostTime {
        HostTime::from_millis(t)
    }

    /// Press `key` with `pointer` and let go, at `t` ms.
    fn tap(k: &mut Keyboard, pointer: usize, key: Key, t: i64) -> Vec<Typed> {
        let to = k.key_point(key).unwrap_or_else(|| panic!("{key:?} isn't on the board"));
        let mut out = k.step(ms(t), &[touch(pointer, to, true, true)]);
        out.extend(k.step(ms(t + 20), &[touch(pointer, to, false, false)]));
        out
    }

    fn text(keys: &[Typed]) -> String {
        keys.iter().map(|k| if let Typed::Char(c) = k { *c } else { '·' }).collect()
    }

    /// Both hands type, in the same frame too, each at its own press and only once however long it holds.
    #[test]
    fn both_hands_type_at_once_and_a_held_letter_types_once() {
        let mut k = board();
        let (a, l) = (k.key_point(Key::Char('a')).unwrap(), k.key_point(Key::Char('l')).unwrap());
        let both = |click| [touch(0, a, true, click), touch(1, l, true, click)];
        assert_eq!(text(&k.step(ms(0), &both(true))), "al");
        assert!(k.holds(0) && k.holds(1));
        assert!(k.step(ms(100), &both(false)).is_empty());
        // The right hand slides over to another key and types nothing there; the left one is lost, and lets go.
        assert!(k.step(ms(200), &[touch(1, a, true, false)]).is_empty());
        assert!(!k.holds(0));
        // A click that began and ended within a frame types too.
        assert_eq!(text(&k.step(ms(300), &[touch(0, a, false, true)])), "a");
    }

    /// Shift is for one letter, or until pressed again after two quick presses; the symbols and the languages change
    /// what the board shows.
    #[test]
    fn shift_symbols_and_languages() {
        let mut k = board();
        tap(&mut k, 0, Key::Shift, 0);
        assert_eq!(text(&tap(&mut k, 1, Key::Char('e'), 1_000)), "E");
        assert_eq!(text(&tap(&mut k, 1, Key::Char('e'), 2_000)), "e");
        tap(&mut k, 0, Key::Shift, 3_000);
        tap(&mut k, 0, Key::Shift, 3_200);
        for t in [4_000, 5_000] {
            assert_eq!(text(&tap(&mut k, 1, Key::Char('e'), t)), "E", "it stays on");
        }
        tap(&mut k, 0, Key::Shift, 6_000);
        assert_eq!(text(&tap(&mut k, 1, Key::Char('e'), 7_000)), "e");
        tap(&mut k, 0, Key::Symbols, 8_000);
        assert_eq!(text(&tap(&mut k, 1, Key::Char(':'), 9_000)), ":");
        assert!(k.key_point(Key::Char('e')).is_none());
        tap(&mut k, 0, Key::Symbols, 10_000);
        for _ in 0..4 {
            tap(&mut k, 0, Key::Language, 11_000);
        }
        assert_eq!((k.language(), text(&tap(&mut k, 1, Key::Char('ж'), 12_000))), (Language::Russian, "ж".into()));
    }

    /// Holding a letter offers its accents; letting go over one puts it in the letter's place, elsewhere the letter
    /// stays. A letter typed by the other hand meanwhile ends the offer, so it can't take that one's place.
    #[test]
    fn a_held_letter_offers_its_accents() {
        let mut k = board();
        let e = k.key_point(Key::Char('e')).unwrap();
        let says = |k: &mut Keyboard, text: &str| k.show(Shown { text: text.into(), ..Default::default() });
        let open = |k: &mut Keyboard, t: i64| {
            says(k, "");
            assert_eq!(text(&k.step(ms(t), &[touch(1, e, true, true)])), "e");
            says(k, "e");
            assert!(k.step(ms(t + 500), &[touch(1, e, true, false)]).is_empty());
        };
        let accent = |k: &Keyboard, i: usize| {
            let (set, from) = k.cells(Key::Char('e'), false).unwrap();
            (set[i], k.point([from[0] + (i as f64 + 0.5) * CELL, from[1] + CELL / 2.0]))
        };
        open(&mut k, 0);
        let (c, there) = accent(&k, 2);
        assert!(k.step(ms(600), &[touch(1, there, true, false)]).is_empty());
        assert_eq!(k.step(ms(700), &[touch(1, there, false, false)]), [Typed::Backspace, Typed::Char(c)]);
        assert_eq!(c, 'ê');
        open(&mut k, 1_000);
        assert!(k.step(ms(1_700), &[touch(1, e, false, false)]).is_empty(), "the letter stays");
        open(&mut k, 2_000);
        let l = k.key_point(Key::Char('l')).unwrap();
        assert_eq!(text(&k.step(ms(2_600), &[touch(0, l, true, true), touch(1, there, true, false)])), "l");
        assert!(k.step(ms(2_700), &[touch(1, there, false, false)]).is_empty());
        // A full field took no letter: an accent would replace the one before it.
        says(&mut k, "full");
        assert_eq!(text(&k.step(ms(3_000), &[touch(1, e, true, true)])), "e");
        assert!(k.step(ms(3_600), &[touch(1, there, true, false)]).is_empty());
        assert!(k.step(ms(3_700), &[touch(1, there, false, false)]).is_empty());
    }

    /// The board keeps every press that began on it until it is let go, also one on a key that holds nothing, wherever
    /// the ray goes. When a hand changes the letters, what the other presses in that frame is on the old ones.
    #[test]
    fn a_press_stays_the_board_s_and_both_hands_press_what_they_saw() {
        let mut k = board();
        let (symbols, a) = (k.key_point(Key::Symbols).unwrap(), k.key_point(Key::Char('a')).unwrap());
        for pointer in [0, 1] {
            let mut k = board();
            let out = k.step(ms(0), &[touch(pointer, symbols, true, true), touch(1 - pointer, a, true, true)]);
            assert_eq!(text(&out), "a");
            assert!(k.key_point(Key::Char('a')).is_none() && k.holds(0) && k.holds(1));
            assert!(k.step(ms(2_000), &[touch(1 - pointer, a, true, false)]).is_empty(), "nothing from the new ones");
        }
        assert!(k.step(ms(0), &[touch(1, symbols, true, true)]).is_empty() && k.holds(1));
        k.step(ms(20), &[touch(1, at([3.0, 1.0, -0.6]), true, false)]);
        assert!(k.holds(1), "off the board, still held");
        k.step(ms(40), &[touch(1, a, false, false)]);
        assert!(!k.holds(1));
    }

    #[test]
    fn a_held_backspace_repeats() {
        let mut k = board();
        let b = k.key_point(Key::Backspace).unwrap();
        let mut n = k.step(ms(0), &[touch(1, b, true, true)]).len();
        for t in 1..=100 {
            n += k.step(ms(t * 10), &[touch(1, b, true, false)]).len();
        }
        assert!((8..=10).contains(&n), "one at once, then from 0.45 s: {n}");
    }

    /// A handle carries the board with the ray, level, and it stays where it is let go.
    #[test]
    fn a_handle_carries_the_board_and_it_stays_level() {
        let mut k = board();
        let was = k.pose;
        let to = k.handle_point(true);
        assert_eq!(k.hit(at(EYE), offset_vec(to - at(EYE)).normalize()).map(|h| h.0), Some(Part::Handle));
        let mut t = touch(1, to, true, true);
        assert!(k.step(ms(0), &[t]).is_empty() && k.dragged());
        assert!(offset_vec(k.pose.pos - was.pos).length() < 1e-9, "taking hold moves nothing");
        (t.click, t.origin) = (false, at([0.5, 1.5, 0.2]));
        t.dir = DVec3::new(0.7, -0.2, -0.6).normalize();
        k.step(ms(10), &[t]);
        assert!(offset_vec(k.pose.pos - was.pos).length() > 0.2);
        assert!((k.pose.rot * DVec3::X).y.abs() < 1e-9, "level");
        let held = k.pose;
        t.pressed = false;
        k.step(ms(20), &[t]);
        assert!(!k.dragged());
        k.step(ms(30), &[touch(1, was.pos, true, false)]);
        assert_eq!(k.pose, held);
    }

    /// Each hand feels a key it comes to, a key it presses and the board's handle, each once and in its own hand.
    #[test]
    fn a_hand_feels_each_key_and_the_handle_once() {
        let mut k = board();
        let (a, s) = (k.key_point(Key::Char('a')).unwrap(), k.key_point(Key::Char('s')).unwrap());
        let mut t = 0;
        let mut feel = |k: &mut Keyboard, touches: &[Touch]| {
            t += 20;
            k.step(ms(t), touches);
            k.felt()
        };
        assert_eq!(feel(&mut k, &[touch(1, a, false, false)]), [None, Some(Pulse::Tick)], "it comes to a key");
        assert_eq!(feel(&mut k, &[touch(1, a, false, false)]), [None, None], "and stays there");
        assert_eq!(feel(&mut k, &[touch(1, a, true, true)]), [None, Some(Pulse::Press)]);
        assert!(k.clicked());
        assert_eq!(feel(&mut k, &[touch(1, a, true, false)]), [None, None], "held");
        assert!(!k.clicked());
        assert_eq!(
            feel(&mut k, &[touch(0, s, true, true), touch(1, a, false, false)]),
            [Some(Pulse::Press), None],
            "the other hand"
        );
        assert_eq!(feel(&mut k, &[]), [None, None], "away from the board");
        let handle = k.handle_point(true);
        assert_eq!(feel(&mut k, &[touch(1, handle, false, false)]), [None, None], "a handle isn't a key");
        assert_eq!(feel(&mut k, &[touch(1, handle, true, true)]), [None, Some(Pulse::Press)], "picked up");
        assert!(!k.clicked(), "a handle makes no sound");
        assert_eq!(feel(&mut k, &[touch(1, handle, true, false)]), [None, None], "carried");
        assert_eq!(feel(&mut k, &[touch(1, handle, false, false)]), [None, Some(Pulse::Press)], "let go");
    }

    /// A press on the text puts the caret at the nearest gap, in a text too long to show whole as well, and the caret is
    /// always in view.
    #[test]
    fn a_press_on_the_text_moves_the_caret() {
        let mut k = board();
        let long = "192.168.1.20:24642 and quite a lot more text after it";
        for (text, caret) in [("lantern", 7), (long, long.len()), ("", 0)] {
            k.show(Shown { name: "Find".into(), text: text.into(), caret });
            let [l, b, r, t] = layout::TEXT;
            let press = |k: &mut Keyboard, x: f64| {
                let to = k.point([x, (b + t) / 2.0]);
                let out = k.step(ms(0), &[touch(1, to, false, true)]);
                let [Typed::Caret(at)] = out[..] else { panic!("{out:?}") };
                at
            };
            assert_eq!(press(&mut k, r - 0.001), caret, "{text:?}: past its end");
            let first = press(&mut k, l + 0.001);
            assert_eq!(first == 0, text != long, "{text:?}: a long one shows its end");
        }
    }

    /// Nothing is drawn again while nothing changes, and a ray over a key adds one image.
    #[test]
    fn the_images_are_kept() {
        let mut k = board();
        make_ready(Language::English);
        let still = k.overlays();
        assert_eq!(still.len(), 2, "the board and its text");
        assert!(k.overlays().iter().zip(&still).all(|(a, b)| std::sync::Arc::ptr_eq(&a.image, &b.image)));
        k.step(ms(0), &[touch(0, k.key_point(Key::Enter).unwrap(), false, false)]);
        let over = k.overlays();
        assert_eq!(over.len(), 3);
        assert!(std::sync::Arc::ptr_eq(&over[0].image, &still[0].image));
    }

    /// A held letter's accents come one a frame, the one pointed at first, and pointing at another makes only what changed.
    #[test]
    fn a_frame_makes_one_accent() {
        let mut k = board();
        make_ready(Language::English);
        let e = k.key_point(Key::Char('e')).unwrap();
        k.overlays();
        k.step(ms(0), &[touch(1, e, true, true)]);
        k.show(Shown { text: "e".into(), ..Default::default() });
        k.step(ms(500), &[touch(1, e, true, false)]);
        let (set, from) = k.cells(Key::Char('e'), false).unwrap();
        let start = k.overlays().len() - 1;
        for n in 2..=set.len() {
            assert_eq!(k.overlays().len(), start + n, "one more");
        }
        let all = k.overlays();
        assert_eq!(all.len(), start + set.len(), "that was the last");
        let there = k.point([from[0] + 2.5 * CELL, from[1] + CELL / 2.0]);
        k.step(ms(600), &[touch(1, there, true, false)]);
        let now = k.overlays();
        let known = |o: &crate::scene::Overlay| all.iter().any(|a| std::sync::Arc::ptr_eq(&a.image, &o.image));
        assert_eq!(now.iter().filter(|o| !known(o)).count(), 1, "only the chosen one");
    }

    /// The drawing thread never makes a board: it shows nothing until the first is there, then has the capitals and the
    /// symbols at once, and while another language's are made it goes on showing the last one.
    #[test]
    fn the_boards_are_made_on_another_thread() {
        let mut k = Keyboard::new(board().pose, 1.0, Language::Greek);
        assert!(k.overlays().is_empty(), "nothing to show yet");
        assert!(tap(&mut k, 0, Key::Space, 0).is_empty(), "a press types nothing that nobody saw");
        let made = |k: &mut Keyboard| {
            for _ in 0..3_000 {
                if let Some(o) = k.overlays().first() {
                    return o.image.clone();
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            panic!("no board after 30 s");
        };
        let small = made(&mut k);
        make_ready(Language::Greek);
        assert_eq!(text(&tap(&mut k, 0, Key::Space, 1_000)), " ");
        tap(&mut k, 0, Key::Shift, 2_000);
        assert!(!std::sync::Arc::ptr_eq(&made(&mut k), &small), "the capitals, at once");
        k.language = Language::French;
        k.relay();
        assert!(!k.overlays().is_empty(), "the last one stays");
    }
}
