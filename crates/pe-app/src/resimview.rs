//! The re-sim debug display (@ticket:primordial-engine/re-simulation-frame-budget-a-long-re-simulation-o; the user's
//! requirements of 2026-11-30; replica.md 4.4): under the frame-rate label and the lag readout ([`crate::fps`]), in the
//! window and on the wrist. Five parts, each switched on its own in Settings or with the console's
//! `resim <part> on|off`, all off by default:
//!
//! - **Summary:** the last second's rollbacks: how many, their depth in frames and their time (average, least, most),
//!   and the share re-stepped on the simulation thread against a thread of their own; and the predictor's costs.
//! - **Rollbacks:** two graphs, one column per rollback, newest at the right. Above, its depth in frames; below, its
//!   time. Pink ran on the simulation thread, violet on a thread of its own; white pips mark each point where the
//!   present moved on before it was done (the tick's budget spent), so the gaps between them show the time.
//! - **MSPT:** one column per tick, the tick's milliseconds per frame advanced, with a yellow line at the tick budget,
//!   1000 / the world's rate (8.3 ms at 120 Hz). Red columns are over it.
//! - **Rollback state:** one column per tick; each re-simulation under way is a dark pixel at how many frames behind the
//!   present it is (dark pink on the simulation thread, dark violet on its own), brighter with more awake bodies (a
//!   rough measure of its cost), so a re-simulation draws a line down to the floor. Each late change reported is a
//!   bright cyan pixel at how far behind the present it landed, drawn over them.
//! - **Player drift:** one column per tick; each player is a pixel at how far their newest stamp received is ahead of
//!   (above) or behind (below) mine, in frames, mine on the middle line. There is no agreed "now": these are this
//!   machine's view. The legend names each player's colour.
//!
//! The simulation thread feeds it each tick ([`ResimSink`]) from S2's `resim_report` (v1.32); the UI draws the images
//! at most every [`REDRAW_MS`], and only while a part is on.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use glam::DVec3;
use pe_render::menu::{MenuPanel, PanelSpec};
use pe_render::pose::WorldPose;
use pe_render::scene::{Overlay, OverlayImage};
use pe_seams::{HostTime, MemberKey, Resim, ResimReport, ResimRunning};

/// Columns kept and drawn: one per rollback, or one per tick.
pub const WIDTH: usize = 240;
/// Each graph's height, pixels.
pub const HEIGHT: usize = 60;
/// The UI redraws the graphs at most this often.
pub const REDRAW_MS: i64 = 100;

/// The display's parts, each with its own switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Summary,
    Rollbacks,
    Mspt,
    State,
    Drift,
}

impl Part {
    pub const ALL: [Part; 5] = [Part::Summary, Part::Rollbacks, Part::Mspt, Part::State, Part::Drift];

    /// The console's word for it.
    pub fn word(self) -> &'static str {
        match self {
            Part::Summary => "summary",
            Part::Rollbacks => "rollbacks",
            Part::Mspt => "mspt",
            Part::State => "state",
            Part::Drift => "drift",
        }
    }

    /// Its name on the Settings page and in what the console says.
    pub fn name(self) -> &'static str {
        match self {
            Part::Summary => "Re-sim figures",
            Part::Rollbacks => "Rollback graphs",
            Part::Mspt => "MSPT graph",
            Part::State => "Rollback state graph",
            Part::Drift => "Player drift graph",
        }
    }
}

/// The parts' switches, in [`Part::ALL`]'s order.
pub type Flags = [AtomicBool; 5];

/// The process's switches, all off at start: what Settings and the console change and the display reads. Tests use
/// their own ([`on_command_in`]), so a test switching a part never shows it in another's display (@neon-reviewer).
fn flags() -> &'static Flags {
    static FLAGS: Flags = [const { AtomicBool::new(false) }; 5];
    &FLAGS
}

/// Whether `part` is shown: off by default.
pub fn shown(part: Part) -> bool {
    flags()[part as usize].load(Ordering::Relaxed)
}

/// Whether any part is shown.
pub fn any_shown() -> bool {
    Part::ALL.iter().any(|p| shown(*p))
}

/// Switch `part`, saying so.
pub fn set_shown(part: Part, on: bool) -> String {
    set_in(flags(), part, on)
}

fn set_in(flags: &Flags, part: Part, on: bool) -> String {
    flags[part as usize].store(on, Ordering::Relaxed);
    format!("{} {}", part.name(), if on { "on" } else { "off" })
}

/// The console's `resim <part|all> on|off`: `None` if the line isn't it; otherwise what to say, or why it is refused.
pub fn on_command(line: &str) -> Option<Result<String, String>> {
    on_command_in(flags(), line)
}

/// [`on_command`] on the switches given.
pub fn on_command_in(flags: &Flags, line: &str) -> Option<Result<String, String>> {
    let mut w = line.split_whitespace();
    if w.next()? != "resim" {
        return None;
    }
    let usage = || {
        let parts: Vec<&str> = Part::ALL.iter().map(|p| p.word()).collect();
        Err(format!("`resim` takes one of {} or all, then on or off (all off by default)", parts.join(", ")))
    };
    let (Some(which), Some(state), None) = (w.next(), w.next(), w.next()) else { return Some(usage()) };
    let on = match state {
        "on" => true,
        "off" => false,
        _ => return Some(usage()),
    };
    if which == "all" {
        let said: Vec<String> = Part::ALL.iter().map(|p| set_in(flags, *p, on)).collect();
        return Some(Ok(said.join("; ")));
    }
    match Part::ALL.iter().find(|p| p.word() == which) {
        Some(p) => Some(Ok(set_in(flags, *p, on))),
        None => Some(usage()),
    }
}

/// One tick's column.
#[derive(Clone, Debug, Default, PartialEq)]
struct Tick {
    /// The tick's milliseconds per frame the shown world advanced (at least one).
    mspt: f64,
    running: Vec<ResimRunning>,
    /// Each late change's frames behind the present.
    late: Vec<u64>,
    /// Each player's drift from me, in frames, by index into [`Board::players`].
    drift: Vec<(usize, i64)>,
}

/// What the simulation thread gives each tick ([`ResimSink::tick`]).
#[derive(Clone, Debug, Default)]
pub struct ResimTick {
    pub now: HostTime,
    pub rate_hz: u32,
    /// This tick's work, and the shown world's frame at its end.
    pub tick_ns: u64,
    pub shown: u64,
    pub report: ResimReport,
    /// Each player's newest stamp received, and mine.
    pub newest: Vec<(MemberKey, u64)>,
    pub me: Option<MemberKey>,
}

/// The display's data: written by the simulation thread, read by the UI.
#[derive(Debug, Default)]
pub struct Board {
    /// The simulation that writes it ([`ResimSink`]), and a count of its writes.
    generation: u64,
    writes: u64,
    now: HostTime,
    rate_hz: u32,
    rollbacks: VecDeque<Resim>,
    /// The last second's, for the summary.
    recent: VecDeque<(HostTime, Resim)>,
    ticks: VecDeque<Tick>,
    /// Players in the order first seen; a player's colour is its index's.
    players: Vec<MemberKey>,
    me: Option<MemberKey>,
    restore_ns: Option<u64>,
    step_ns: Option<u64>,
    routing: pe_seams::ResimRouting,
    /// The last minute's swaps: when, and each one's time on the simulation thread.
    swaps: VecDeque<(HostTime, std::time::Duration)>,
}

fn push<T>(v: &mut VecDeque<T>, x: T) {
    if v.len() >= WIDTH {
        v.pop_front();
    }
    v.push_back(x);
}

impl Board {
    /// A tick, in which the shown world advanced `advanced` frames.
    fn tick(&mut self, t: ResimTick, advanced: u64) {
        self.writes += 1;
        (self.now, self.rate_hz, self.me) = (t.now, t.rate_hz, t.me);
        let r = t.report;
        (self.restore_ns, self.step_ns) = (r.restore_ns.or(self.restore_ns), r.step_ns.or(self.step_ns));
        self.routing = r.routing;
        self.swaps.extend(r.swaps.iter().map(|d| (t.now, *d)));
        while self.swaps.front().is_some_and(|(at, _)| t.now.secs_since(*at) > 60.0) {
            self.swaps.pop_front();
        }
        for e in r.ended {
            self.recent.push_back((t.now, e.clone()));
            push(&mut self.rollbacks, e);
        }
        while self.recent.front().is_some_and(|(at, _)| t.now.secs_since(*at) > 1.0) {
            self.recent.pop_front();
        }
        let mine = t.me.and_then(|me| t.newest.iter().find(|(k, _)| *k == me)).map(|(_, f)| *f);
        let mut drift = Vec::new();
        for (k, f) in &t.newest {
            let i = match self.players.iter().position(|p| p == k) {
                Some(i) => i,
                None => {
                    self.players.push(*k);
                    self.players.len() - 1
                }
            };
            if let Some(m) = mine {
                drift.push((i, *f as i64 - m as i64));
            }
        }
        let mspt = t.tick_ns as f64 / 1e6 / advanced.max(1) as f64;
        let late = r.late.iter().map(|l| l.behind).collect();
        push(&mut self.ticks, Tick { mspt, running: r.running, late, drift });
    }

    /// The summary's lines (the last second).
    pub fn summary(&self) -> Vec<String> {
        let n = self.recent.len();
        let mut lines = Vec::new();
        if n == 0 {
            lines.push("Rollbacks last second: none".into());
        } else {
            let thread = self.recent.iter().filter(|(_, r)| r.on_thread).count();
            let pct = |k: usize| (k as f64 * 100.0 / n as f64).round();
            lines.push(format!(
                "Rollbacks last second: {n} ({}% main thread, {}% second thread)",
                pct(n - thread),
                pct(thread)
            ));
            let frames: Vec<f64> = self.recent.iter().map(|(_, r)| r.frames as f64).collect();
            let ms: Vec<f64> = self.recent.iter().map(|(_, r)| r.took.as_secs_f64() * 1e3).collect();
            let (a, lo, hi) = spread(&frames);
            lines.push(format!("Depth, frames: avg {a:.1}, min {lo:.0}, max {hi:.0}"));
            let (a, lo, hi) = spread(&ms);
            lines.push(format!("Re-sim time, ms: avg {a:.1}, min {lo:.1}, max {hi:.1}"));
        }
        if let (Some(r), Some(s)) = (self.restore_ns, self.step_ns) {
            lines.push(format!("Predicted: {:.1} ms restore + {:.2} ms a frame", r as f64 / 1e6, s as f64 / 1e6));
        }
        if !self.swaps.is_empty() {
            let ms: Vec<f64> = self.swaps.iter().map(|(_, d)| d.as_secs_f64() * 1e3).collect();
            let (a, _, hi) = spread(&ms);
            lines.push(format!("Swaps last minute: {} (simulation thread avg {a:.1} ms, max {hi:.1} ms)", ms.len()));
        }
        let g = self.routing;
        let kept = g.kept_pose_over + g.kept_pose_within + g.kept_other_over + g.kept_other_within;
        if g.deferred + kept > 0 {
            lines.push(format!("Sent to the second thread: {}", g.deferred));
            lines.push(format!(
                "Kept inline under a hand preview: poses {} over budget, {} within; other {} over, {} within",
                g.kept_pose_over, g.kept_pose_within, g.kept_other_over, g.kept_other_within
            ));
        }
        lines
    }

    /// Each shown graph's legend lines, and its image, in the order drawn.
    /// `on` is each part's switch, in [`Part::ALL`]'s order.
    pub fn graphs(&self, on: [bool; 5]) -> Vec<(Vec<String>, OverlayImage)> {
        let shown = |p: Part| on[p as usize];
        let mut out = Vec::new();
        if shown(Part::Rollbacks) {
            let most = self.rollbacks.iter().map(|r| r.frames).max().unwrap_or(0).max(8);
            out.push((
                vec![
                    format!("Rollback depth, frames (top {most}): pink main thread, violet second thread"),
                    "White pips: the present moved on before it was done".into(),
                ],
                draw_rollbacks(&self.rollbacks, Measure::Frames),
            ));
            let most = self.rollbacks.iter().map(|r| r.took.as_secs_f64() * 1e3).fold(1.0, f64::max);
            out.push((
                vec![format!("Rollback time, ms (top {most:.1})")],
                draw_rollbacks(&self.rollbacks, Measure::Time),
            ));
        }
        if shown(Part::Mspt) {
            let budget = 1000.0 / f64::from(self.rate_hz.max(1));
            out.push((
                vec![format!("MSPT per tick; yellow line: the tick budget, {budget:.1} ms; red: over it")],
                draw_mspt(&self.ticks, self.rate_hz),
            ));
        }
        if shown(Part::State) {
            let most = state_top(&self.ticks);
            out.push((
                vec![
                    format!("Rollback state, frames behind the present (top {most})"),
                    "Dark pink main thread, dark violet second thread, brighter with more bodies; cyan: a late stamp"
                        .into(),
                ],
                draw_state(&self.ticks),
            ));
        }
        if shown(Part::Drift) {
            let most = drift_top(&self.ticks);
            let mut legend = vec![format!("Player drift from me, frames (top +{most}, bottom -{most})")];
            for (i, k) in self.players.iter().enumerate() {
                let who = if Some(*k) == self.me { "you".to_string() } else { short(k) };
                legend.push(format!("{}: {who}", PLAYER_COLOURS[i % PLAYER_COLOURS.len()].0));
            }
            out.push((legend, draw_drift(&self.ticks)));
        }
        out
    }

    /// A count of the simulation's writes: the UI redraws when it moved.
    pub fn writes(&self) -> u64 {
        self.writes
    }
}

fn short(k: &MemberKey) -> String {
    k.0[..3].iter().map(|b| format!("{b:02x}")).collect()
}

/// Average, least, most.
fn spread(v: &[f64]) -> (f64, f64, f64) {
    let n = v.len().max(1) as f64;
    let lo = v.iter().copied().fold(f64::INFINITY, f64::min);
    let hi = v.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    (v.iter().sum::<f64>() / n, lo, hi)
}

/// The display's board, shared by the simulation thread and the UI.
#[derive(Debug, Default)]
pub struct ResimBoard(Mutex<Board>);

impl ResimBoard {
    pub fn with<T>(&self, f: impl FnOnce(&Board) -> T) -> T {
        f(&self.0.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

/// The process's board ([`crate::sim::Sim::with_resim`]).
pub fn board() -> Arc<ResimBoard> {
    static BOARD: OnceLock<Arc<ResimBoard>> = OnceLock::new();
    BOARD.get_or_init(Arc::default).clone()
}

/// A simulation's end of the board: made at each session's start, it takes the board over and clears it.
#[derive(Debug)]
pub struct ResimSink {
    board: Arc<ResimBoard>,
    generation: u64,
    shown: Option<u64>,
}

impl ResimSink {
    pub fn new(board: Arc<ResimBoard>) -> ResimSink {
        let generation = {
            let mut b = board.0.lock().unwrap_or_else(|e| e.into_inner());
            let generation = b.generation + 1;
            *b = Board { generation, ..Board::default() };
            generation
        };
        ResimSink { board, generation, shown: None }
    }

    pub fn tick(&mut self, t: ResimTick) {
        let advanced = t.shown.saturating_sub(self.shown.unwrap_or(t.shown));
        self.shown = Some(t.shown);
        let mut b = self.board.0.lock().unwrap_or_else(|e| e.into_inner());
        if b.generation == self.generation {
            b.tick(t, advanced);
        }
    }
}

/// The session's end clears the board, as the lag readout's does, so no stale figures stay up until the next session
/// (@neon-reviewer's Low).
impl Drop for ResimSink {
    fn drop(&mut self) {
        let mut b = self.board.0.lock().unwrap_or_else(|e| e.into_inner());
        if b.generation == self.generation {
            *b = Board { generation: self.generation, ..Board::default() };
        }
    }
}

// ---- the UI's side ----

/// The gap between the stacked parts, as a share of the text panel's width.
const GAP: f64 = 0.02;

/// What the UI keeps between frames ([`crate::fps::FpsUi`]): the text panel (the summary and each graph's legend),
/// and the graphs' images, redrawn when the board moved and [`REDRAW_MS`] passed.
pub struct Display {
    board: Arc<ResimBoard>,
    text: Option<MenuPanel>,
    images: Vec<Arc<OverlayImage>>,
    lines: Vec<String>,
    drawn: Option<(u64, HostTime, [bool; 5])>,
}

impl Display {
    pub fn new(board: Arc<ResimBoard>) -> Display {
        Display { board, text: None, images: Vec::new(), lines: Vec::new(), drawn: None }
    }

    /// The overlays for this frame, stacked under the frame-rate label, whose pose, scale and height are given:
    /// nothing while every part is off.
    pub fn overlays(&mut self, now: HostTime, label: &WorldPose, scale: f64, label_height: f64) -> Vec<Overlay> {
        let on = Part::ALL.map(shown);
        if !on.iter().any(|x| *x) {
            (self.text, self.drawn) = (None, None);
            return Vec::new();
        }
        let writes = self.board.with(Board::writes);
        let due = self
            .drawn
            .is_none_or(|(w, at, was)| was != on || (w != writes && now.secs_since(at) * 1e3 >= REDRAW_MS as f64));
        if due {
            let (mut lines, graphs) = self.board.with(|b| {
                let lines = if on[Part::Summary as usize] { b.summary() } else { Vec::new() };
                (lines, b.graphs(on))
            });
            self.images.clear();
            for (legend, image) in graphs {
                lines.extend(legend);
                self.images.push(Arc::new(image));
            }
            self.lines = lines;
            self.drawn = Some((writes, now, on));
        }
        let down = |pose: &WorldPose, by: f64| pose.moved(pose.rot * DVec3::new(0.0, -by, 0.0));
        let spec = PanelSpec { lines: self.lines.clone(), ..Default::default() };
        let mut out = Vec::new();
        let p = self.text.get_or_insert_with(|| MenuPanel::new(spec.clone(), *label, scale));
        (p.spec, p.scale) = (spec, scale);
        let [w, h] = p.size();
        let mut y = label_height / 2.0 + GAP * w + h / 2.0;
        p.pose = down(label, y);
        out.push(p.overlay(None, None));
        y += h / 2.0;
        let gh = w * HEIGHT as f64 / WIDTH as f64;
        for image in &self.images {
            y += GAP * w + gh / 2.0;
            out.push(Overlay { image: image.clone(), pose: down(label, y), size: [w as f32, gh as f32] });
            y += gh / 2.0;
        }
        out
    }
}

// ---- drawing ----

type Rgb = [u8; 3];
const BACKGROUND: [u8; 4] = [12, 12, 16, 200];
const MAIN: Rgb = [235, 95, 160];
const THREAD: Rgb = [155, 105, 240];
const PIP: Rgb = [255, 255, 255];
const UNDER: Rgb = [90, 200, 110];
const OVER: Rgb = [235, 70, 60];
const LINE: Rgb = [240, 210, 60];
const DARK_MAIN: Rgb = [110, 25, 65];
const DARK_THREAD: Rgb = [65, 35, 120];
const LATE: Rgb = [90, 240, 255];
const MIDDLE: Rgb = [90, 90, 100];
/// The players' colours, each with its name for the legend, in the order players are first seen.
pub const PLAYER_COLOURS: [(&str, Rgb); 8] = [
    ("red", [255, 80, 80]),
    ("green", [90, 220, 90]),
    ("blue", [90, 140, 255]),
    ("yellow", [240, 220, 70]),
    ("cyan", [80, 220, 230]),
    ("magenta", [230, 90, 230]),
    ("orange", [255, 160, 60]),
    ("white", [240, 240, 240]),
];

struct Canvas(OverlayImage);

impl Canvas {
    fn new() -> Canvas {
        let rgba = BACKGROUND.repeat(WIDTH * HEIGHT);
        Canvas(OverlayImage { width: WIDTH as u32, height: HEIGHT as u32, rgba })
    }

    /// Column `x` from the left, `y` from the bottom.
    fn set(&mut self, x: usize, y: usize, c: Rgb) {
        if x < WIDTH && y < HEIGHT {
            let i = ((HEIGHT - 1 - y) * WIDTH + x) * 4;
            self.0.rgba[i..i + 4].copy_from_slice(&[c[0], c[1], c[2], 255]);
        }
    }

    fn bar(&mut self, x: usize, h: usize, c: Rgb) {
        for y in 0..h.min(HEIGHT) {
            self.set(x, y, c);
        }
    }
}

/// `v` of `top` as a pixel height, at least one for a value above zero.
fn px(v: f64, top: f64) -> usize {
    if v <= 0.0 {
        return 0;
    }
    ((v / top * HEIGHT as f64).round() as usize).clamp(1, HEIGHT)
}

/// The columns' first x: the newest at the right edge.
fn first_x(n: usize) -> usize {
    WIDTH - n.min(WIDTH)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Measure {
    Frames,
    Time,
}

fn draw_rollbacks(rollbacks: &VecDeque<Resim>, m: Measure) -> OverlayImage {
    let value = |frames: u64, took: std::time::Duration| match m {
        Measure::Frames => frames as f64,
        Measure::Time => took.as_secs_f64() * 1e3,
    };
    let top = match m {
        Measure::Frames => rollbacks.iter().map(|r| r.frames as f64).fold(8.0, f64::max),
        Measure::Time => rollbacks.iter().map(|r| r.took.as_secs_f64() * 1e3).fold(1.0, f64::max),
    };
    let mut c = Canvas::new();
    let x0 = first_x(rollbacks.len());
    for (i, r) in rollbacks.iter().enumerate() {
        let x = x0 + i;
        let colour = if r.on_thread { THREAD } else { MAIN };
        c.bar(x, px(value(r.frames, r.took), top), colour);
        for (frames, took) in &r.yields {
            let y = px(value(*frames, *took), top);
            c.set(x, y.saturating_sub(1), PIP);
        }
    }
    c.0
}

fn draw_mspt(ticks: &VecDeque<Tick>, rate_hz: u32) -> OverlayImage {
    let budget = 1000.0 / f64::from(rate_hz.max(1));
    let top = ticks.iter().map(|t| t.mspt).fold(budget * 1.5, f64::max);
    let mut c = Canvas::new();
    let x0 = first_x(ticks.len());
    for (i, t) in ticks.iter().enumerate() {
        c.bar(x0 + i, px(t.mspt, top), if t.mspt > budget { OVER } else { UNDER });
    }
    let line = px(budget, top).saturating_sub(1);
    for x in 0..WIDTH {
        c.set(x, line, LINE);
    }
    c.0
}

fn state_top(ticks: &VecDeque<Tick>) -> u64 {
    let running = ticks.iter().flat_map(|t| t.running.iter().map(|r| r.behind));
    let late = ticks.iter().flat_map(|t| t.late.iter().copied());
    running.chain(late).max().unwrap_or(0).max(8)
}

/// Dark at no bodies, its full colour at a thousand or more (on a log scale).
fn brightened(dark: Rgb, objects: u32) -> Rgb {
    let t = ((1.0 + f64::from(objects)).ln() / 1001f64.ln()).clamp(0.0, 1.0);
    let k = 1.0 + 1.3 * t;
    dark.map(|v| (f64::from(v) * k).min(255.0) as u8)
}

fn draw_state(ticks: &VecDeque<Tick>) -> OverlayImage {
    let top = state_top(ticks) as f64;
    let mut c = Canvas::new();
    let x0 = first_x(ticks.len());
    for (i, t) in ticks.iter().enumerate() {
        for r in &t.running {
            let dark = if r.on_thread { DARK_THREAD } else { DARK_MAIN };
            c.set(x0 + i, px(r.behind as f64, top).saturating_sub(1), brightened(dark, r.objects));
        }
        for behind in &t.late {
            c.set(x0 + i, px(*behind as f64, top).saturating_sub(1), LATE);
        }
    }
    c.0
}

fn drift_top(ticks: &VecDeque<Tick>) -> i64 {
    ticks.iter().flat_map(|t| t.drift.iter().map(|d| d.1.abs())).max().unwrap_or(0).max(8)
}

fn draw_drift(ticks: &VecDeque<Tick>) -> OverlayImage {
    let top = drift_top(ticks) as f64;
    let mid = HEIGHT / 2;
    let mut c = Canvas::new();
    for x in 0..WIDTH {
        c.set(x, mid, MIDDLE);
    }
    let x0 = first_x(ticks.len());
    for (i, t) in ticks.iter().enumerate() {
        for (p, d) in &t.drift {
            let off = (*d as f64 / top * (HEIGHT / 2) as f64).round() as i64;
            let y = (mid as i64 + off).clamp(0, HEIGHT as i64 - 1) as usize;
            c.set(x0 + i, y, PLAYER_COLOURS[p % PLAYER_COLOURS.len()].1);
        }
    }
    c.0
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use pe_seams::{Frame, LateChange};

    use super::*;

    fn at(ms: i64) -> HostTime {
        HostTime::from_millis(ms)
    }

    fn pixel(img: &OverlayImage, x: usize, y: usize) -> [u8; 4] {
        let i = ((HEIGHT - 1 - y) * WIDTH + x) * 4;
        img.rgba[i..i + 4].try_into().unwrap()
    }

    fn resim(frames: u64, ms: u64, on_thread: bool, yields: Vec<(u64, Duration)>) -> Resim {
        Resim {
            from: Frame(1),
            frames,
            on_thread,
            took: Duration::from_millis(ms),
            objects: 10,
            yields,
            finished: true,
        }
    }

    #[test]
    fn the_console_switches_each_part_and_all_and_refuses_anything_else() {
        // Its own switches: the process's stay off for every other test's display.
        let flags: Flags = [const { AtomicBool::new(false) }; 5];
        let shown_in = |p: Part| flags[p as usize].load(Ordering::Relaxed);
        assert_eq!(on_command_in(&flags, "lag on"), None);
        assert_eq!(on_command_in(&flags, "resim mspt on"), Some(Ok("MSPT graph on".into())));
        assert!(shown_in(Part::Mspt));
        assert!(on_command_in(&flags, "resim all off").unwrap().is_ok());
        assert!(!Part::ALL.iter().any(|p| shown_in(*p)));
        assert!(on_command_in(&flags, "resim mspt").unwrap().is_err());
        assert!(on_command_in(&flags, "resim nothing on").unwrap().is_err());
        assert!(!any_shown(), "the process's switches untouched");
    }

    /// The routing's totals (the budget's second part) show once any is nonzero: sent to the second thread, and kept
    /// inline under a hand preview by kind and budget (@fable-reviewer's condition on R2); and the last minute's swaps
    /// with their time on the simulation thread (R3's trigger).
    #[test]
    fn the_summary_shows_the_routing_s_totals_once_there_are_any() {
        let mut b = Board::default();
        b.tick(ResimTick { now: at(0), rate_hz: 60, ..ResimTick::default() }, 1);
        assert_eq!(b.summary(), ["Rollbacks last second: none"]);
        let routing = pe_seams::ResimRouting {
            deferred: 3,
            kept_pose_over: 5,
            kept_pose_within: 7,
            kept_other_over: 1,
            kept_other_within: 2,
            ..pe_seams::ResimRouting::default()
        };
        let swaps = vec![std::time::Duration::from_millis(6), std::time::Duration::from_millis(9)];
        let report = ResimReport { routing, swaps, ..ResimReport::default() };
        b.tick(ResimTick { now: at(0), rate_hz: 60, report, ..ResimTick::default() }, 1);
        assert_eq!(
            b.summary()[1..],
            [
                "Swaps last minute: 2 (simulation thread avg 7.5 ms, max 9.0 ms)".to_string(),
                "Sent to the second thread: 3".to_string(),
                "Kept inline under a hand preview: poses 5 over budget, 7 within; other 1 over, 2 within".to_string()
            ]
        );
    }

    #[test]
    fn the_summary_covers_the_last_second_and_the_share_by_thread() {
        let mut b = Board::default();
        let report = ResimReport {
            ended: vec![resim(2, 4, false, vec![]), resim(6, 8, false, vec![]), resim(40, 30, true, vec![])],
            restore_ns: Some(5_000_000),
            step_ns: Some(1_100_000),
            ..ResimReport::default()
        };
        b.tick(ResimTick { now: at(0), rate_hz: 60, report, ..ResimTick::default() }, 1);
        let lines = b.summary();
        assert_eq!(lines[0], "Rollbacks last second: 3 (67% main thread, 33% second thread)");
        assert_eq!(lines[1], "Depth, frames: avg 16.0, min 2, max 40");
        assert_eq!(lines[2], "Re-sim time, ms: avg 14.0, min 4.0, max 30.0");
        assert_eq!(lines[3], "Predicted: 5.0 ms restore + 1.10 ms a frame");
        // A second and a bit later, with nothing new: none.
        b.tick(ResimTick { now: at(1_100), rate_hz: 60, ..ResimTick::default() }, 1);
        assert_eq!(b.summary()[0], "Rollbacks last second: none");
    }

    #[test]
    fn a_rollback_is_one_column_coloured_by_its_thread_with_a_pip_at_each_yield() {
        let rollbacks: VecDeque<Resim> =
            [resim(8, 10, false, vec![(4, Duration::from_millis(5))]), resim(4, 5, true, vec![])].into();
        let img = draw_rollbacks(&rollbacks, Measure::Frames);
        let (main_x, thread_x) = (WIDTH - 2, WIDTH - 1);
        assert_eq!(pixel(&img, main_x, 0)[..3], MAIN);
        assert_eq!(pixel(&img, main_x, HEIGHT - 1)[..3], MAIN, "the deepest reaches the top");
        assert_eq!(pixel(&img, main_x, HEIGHT / 2 - 1)[..3], PIP, "half way, where the present moved on");
        assert_eq!(pixel(&img, thread_x, HEIGHT / 2 - 1)[..3], THREAD);
        assert_eq!(pixel(&img, thread_x, HEIGHT / 2)[..], BACKGROUND, "half the height");
        assert_eq!(pixel(&img, 0, 0)[..], BACKGROUND, "no older columns");
    }

    #[test]
    fn mspt_columns_are_red_over_the_budget_line() {
        let ticks: VecDeque<Tick> =
            [Tick { mspt: 4.0, ..Tick::default() }, Tick { mspt: 12.0, ..Tick::default() }].into();
        let img = draw_mspt(&ticks, 120);
        assert_eq!(pixel(&img, WIDTH - 2, 0)[..3], UNDER);
        assert_eq!(pixel(&img, WIDTH - 1, 0)[..3], OVER);
        // The top is 1.5 budgets (12.5 ms): the line at 8.3 ms, two thirds up.
        let line = px(1000.0 / 120.0, 12.5) - 1;
        assert_eq!(pixel(&img, 0, line)[..3], LINE);
    }

    #[test]
    fn the_state_graph_draws_each_running_re_sim_and_each_late_stamp_over_them() {
        let mut b = Board::default();
        let running = vec![
            ResimRunning { on_thread: false, behind: 8, objects: 0 },
            ResimRunning { on_thread: true, behind: 4, objects: 1000 },
        ];
        let report =
            ResimReport { running, late: vec![LateChange { frame: Frame(1), behind: 8 }], ..ResimReport::default() };
        b.tick(ResimTick { now: at(0), rate_hz: 60, report, ..ResimTick::default() }, 1);
        let img = draw_state(&b.ticks);
        let x = WIDTH - 1;
        assert_eq!(pixel(&img, x, HEIGHT - 1)[..3], LATE, "the late stamp over the inline one, both 8 behind");
        let bright = pixel(&img, x, HEIGHT / 2 - 1);
        assert_eq!(bright[..3], brightened(DARK_THREAD, 1000), "violet, at its brightest");
        assert!(bright[2] > DARK_THREAD[2]);
    }

    #[test]
    fn drift_puts_me_on_the_middle_line_and_the_others_above_or_below() {
        let mut b = Board::default();
        let (me, a, c) = (MemberKey([1; 32]), MemberKey([2; 32]), MemberKey([3; 32]));
        let newest = vec![(me, 100), (a, 108), (c, 92)];
        b.tick(ResimTick { now: at(0), rate_hz: 60, newest, me: Some(me), ..ResimTick::default() }, 1);
        let img = draw_drift(&b.ticks);
        let x = WIDTH - 1;
        assert_eq!(pixel(&img, x, HEIGHT / 2)[..3], PLAYER_COLOURS[0].1);
        assert_eq!(pixel(&img, x, HEIGHT - 1)[..3], PLAYER_COLOURS[1].1, "8 ahead: the top");
        assert_eq!(pixel(&img, x, 0)[..3], PLAYER_COLOURS[2].1, "8 behind: the bottom");
        let legend = b.graphs([false, false, false, false, true]).into_iter().last().unwrap().0;
        assert_eq!(legend[1..], ["red: you".to_string(), "green: 020202".into(), "blue: 030303".into()]);
    }
}
