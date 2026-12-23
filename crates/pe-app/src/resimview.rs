//! The re-sim debug display (@ticket:primordial-engine/re-simulation-frame-budget-a-long-re-simulation-o; the user's
//! requirements of 2026-11-30; replica.md 4.4): under the frame-rate label and the lag readout ([`crate::fps`]), in the
//! window and on the wrist. Five parts, each switched on its own on Settings' Debug views page or with the console's
//! `resim <part> on|off`, all off by default:
//!
//! - **Summary:** the last second's rollbacks: how many, their depth in frames and their time (average, least, most),
//!   and the share re-stepped on the simulation thread against a thread of their own; and the predictor's costs.
//! - **Rollbacks:** two graphs, one column per tick like the others (12-21 point 19), newest at the right: above, the
//!   depth in frames of the deepest rollback that ended in that tick; below, the time of the longest. A tick that ended
//!   none is empty. Pink ran on the simulation thread, violet on a thread of its own; white pips mark each point where
//!   the present moved on before it was done (the tick's budget spent), so the gaps between them show the time.
//! - **MSPT:** one column per tick, the tick's milliseconds per frame advanced, with a yellow line at the tick budget,
//!   1000 / the world's rate (8.3 ms at 120 Hz). Green is a tick within it, red one over it. A tick that re-stepped a
//!   rollback on the simulation thread, whether the rollback ended in it or goes on, is dark pink within the budget and
//!   bright pink over it (12-21 point 14), so what the time went on shows. A white line is the mean of up to a second's
//!   ticks before each column.
//! - **Rollback state:** one column per tick; each re-simulation under way is a dark pixel at how many frames behind the
//!   present it is (dark pink on the simulation thread, dark violet on its own), brighter with more awake bodies (a
//!   rough measure of its cost), so a re-simulation draws a line down to the floor. Each late change reported is a
//!   bright cyan pixel at how far behind the present it landed, drawn over them.
//! - **Player drift:** one column per tick; each player is a pixel at how far their newest stamp received is ahead of
//!   (above) or behind (below) mine, in frames, mine on the middle line. There is no agreed "now": these are this
//!   machine's view. The legend names each player's colour.
//!
//! Each graph sits in its own frame (pe-render's `graph_frame`; 12-21 points 17, 18 and 20): its caption directly above
//! it, wrapped rather than cut, its scale down the left side (0, half and the top, in its unit) with faint rules, and
//! ticks ago along the bottom, the oldest with the time the shown ticks span. The summary stays on its own above them.
//!
//! The simulation thread feeds it each tick ([`ResimSink`]) from S2's `resim_report` (v1.32); the UI draws the images
//! at most every [`REDRAW_MS`], and only while a part is on.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use glam::DVec3;
use pe_render::graph_frame::{Framed, GraphFrame, round_top, side_scale};
use pe_render::menu::{MenuPanel, PanelSpec};
use pe_render::pose::WorldPose;
use pe_render::scene::{Overlay, OverlayImage};
use pe_seams::{HostTime, MemberKey, Resim, ResimReport, ResimRunning};

/// Columns kept and drawn: one per tick, in every graph (12-21 point 19).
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

    /// Its name on the Debug views page and in what the console says.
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
    /// When it ran, by this machine's clock (the graphs' time span along the bottom).
    at: HostTime,
    /// The tick's milliseconds per frame the shown world advanced (at least one).
    mspt: f64,
    /// Of the rollbacks that ended in this tick, the deepest and the longest (the depth graph's column and the time
    /// graph's; 12-21 point 19).
    deepest: Option<Resim>,
    longest: Option<Resim>,
    /// This tick re-stepped a rollback on the simulation thread: one ended in it, or is still going after it (12-21
    /// point 14).
    restep: bool,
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
    /// The last second's, for the summary.
    recent: VecDeque<(HostTime, Resim)>,
    ticks: VecDeque<Tick>,
    /// The time the shown ticks span, once there are [`WIDTH`] of them, and when it was measured: at most once a second,
    /// so the frames' text isn't drawn again at every redraw while ticks slip.
    span: Option<(HostTime, f64)>,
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
        let (mut deepest, mut longest): (Option<Resim>, Option<Resim>) = (None, None);
        let mut restep = r.running.iter().any(|e| !e.on_thread);
        for e in r.ended {
            self.recent.push_back((t.now, e.clone()));
            restep |= !e.on_thread;
            if longest.as_ref().is_none_or(|l| e.took > l.took) {
                longest = Some(e.clone());
            }
            if deepest.as_ref().is_none_or(|d| e.frames > d.frames) {
                deepest = Some(e);
            }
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
        push(&mut self.ticks, Tick { at: t.now, mspt, deepest, longest, restep, running: r.running, late, drift });
        if self.ticks.len() == WIDTH && self.span.is_none_or(|(at, _)| t.now.secs_since(at) >= 1.0) {
            self.span = Some((t.now, t.now.secs_since(self.ticks[0].at).max(0.0)));
        }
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

    /// Each shown graph's frame (its caption and scales), and its image, in the order drawn.
    /// `on` is each part's switch, in [`Part::ALL`]'s order.
    pub fn graphs(&self, on: [bool; 5]) -> Vec<(GraphFrame, OverlayImage)> {
        let shown = |p: Part| on[p as usize];
        let along = self.along();
        let framed = |caption: Vec<String>, side: Vec<(f64, String)>| GraphFrame {
            caption,
            side,
            along: along.clone(),
            aspect: HEIGHT as f64 / WIDTH as f64,
        };
        let mut out = Vec::new();
        if shown(Part::Rollbacks) {
            out.push((
                framed(
                    vec![
                        "Rollback depth, frames: the deepest that ended in each tick.".into(),
                        "Pink: simulation thread. Violet: second thread. White pips: the present moved on before it was \
                         done."
                            .into(),
                    ],
                    side_scale(rollback_top(&self.ticks, Measure::Frames)),
                ),
                draw_rollbacks(&self.ticks, Measure::Frames),
            ));
            out.push((
                framed(
                    vec!["Rollback time, ms: the longest that ended in each tick.".into()],
                    side_scale(rollback_top(&self.ticks, Measure::Time)),
                ),
                draw_rollbacks(&self.ticks, Measure::Time),
            ));
        }
        if shown(Part::Mspt) {
            let budget = 1000.0 / f64::from(self.rate_hz.max(1));
            out.push((
                framed(
                    vec![
                        format!("MSPT, ms per frame. Yellow line: the budget, {budget:.1} ms. White: the last second's mean."),
                        "Green: within the budget. Red: over it. Pink: a tick that re-stepped a rollback on the \
                         simulation thread, bright when over."
                            .into(),
                    ],
                    side_scale(mspt_top(&self.ticks, self.rate_hz)),
                ),
                draw_mspt(&self.ticks, self.rate_hz),
            ));
        }
        if shown(Part::State) {
            out.push((
                framed(
                    vec![
                        "Rollback state: each one under way, by its frames behind the present.".into(),
                        "Dark pink: simulation thread. Dark violet: second thread. Brighter: more bodies. Cyan: a late \
                         stamp."
                            .into(),
                    ],
                    side_scale(state_top(&self.ticks)),
                ),
                draw_state(&self.ticks),
            ));
        }
        if shown(Part::Drift) {
            let top = drift_top(&self.ticks);
            // One item with no space inside a name, so a name never wraps apart from its colour.
            let names: Vec<String> = self
                .players
                .iter()
                .enumerate()
                .map(|(i, k)| {
                    let who = if Some(*k) == self.me { "you".to_string() } else { short(k) };
                    format!("{}={who}", PLAYER_COLOURS[i % PLAYER_COLOURS.len()].0)
                })
                .collect();
            let caption = vec!["Player drift, frames: ahead of me is up, behind down.".into(), names.join(" ")];
            let side = vec![(0.0, format!("-{top}")), (0.5, "0".into()), (1.0, format!("+{top}"))];
            out.push((framed(caption, side), draw_drift(&self.ticks)));
        }
        out
    }

    /// The labels along every graph's bottom: ticks ago, and once the graph is full, the time its oldest tick ran before
    /// its newest.
    fn along(&self) -> Vec<(f64, String)> {
        let oldest = match self.span {
            Some((_, s)) => format!("-{WIDTH} ({s:.1} s)"),
            None => format!("-{WIDTH}"),
        };
        vec![
            (0.0, oldest),
            (0.5, format!("-{} ticks", WIDTH / 2)),
            (0.75, format!("-{}", WIDTH / 4)),
            (1.0, "now".into()),
        ]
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

/// What the UI keeps between frames ([`crate::fps::FpsUi`]): the summary's text panel, and each graph with its frame
/// (its caption above it and its scales; 12-21 points 17, 18 and 20), redrawn when the board moved and [`REDRAW_MS`]
/// passed. A frame's image is made again only when its text changes.
pub struct Display {
    board: Arc<ResimBoard>,
    text: Option<MenuPanel>,
    images: Vec<Arc<OverlayImage>>,
    lines: Vec<String>,
    frames: Vec<(GraphFrame, Framed)>,
    drawn: Option<(u64, HostTime, [bool; 5])>,
}

impl Display {
    pub fn new(board: Arc<ResimBoard>) -> Display {
        Display { board, text: None, images: Vec::new(), lines: Vec::new(), frames: Vec::new(), drawn: None }
    }

    /// The overlays for this frame, stacked under the frame-rate label, whose pose, scale and height are given:
    /// nothing while every part is off. The summary first, then each graph in its frame, its caption directly above it.
    pub fn overlays(&mut self, now: HostTime, label: &WorldPose, scale: f64, label_height: f64) -> Vec<Overlay> {
        self.overlays_for(Part::ALL.map(shown), now, label, scale, label_height)
    }

    /// [`Display::overlays`] with the parts `on` given (tests leave the process's switches alone).
    fn overlays_for(
        &mut self,
        on: [bool; 5],
        now: HostTime,
        label: &WorldPose,
        scale: f64,
        label_height: f64,
    ) -> Vec<Overlay> {
        if !on.iter().any(|x| *x) {
            (self.text, self.drawn) = (None, None);
            self.frames.clear();
            return Vec::new();
        }
        let writes = self.board.with(Board::writes);
        let due = self
            .drawn
            .is_none_or(|(w, at, was)| was != on || (w != writes && now.secs_since(at) * 1e3 >= REDRAW_MS as f64));
        if due {
            let (lines, graphs) = self.board.with(|b| {
                let lines = if on[Part::Summary as usize] { b.summary() } else { Vec::new() };
                (lines, b.graphs(on))
            });
            self.images.clear();
            let mut frames = Vec::with_capacity(graphs.len());
            for (spec, image) in graphs {
                let kept = self.frames.iter().position(|(s, _)| *s == spec).map(|k| self.frames.swap_remove(k));
                frames.push(kept.unwrap_or_else(|| {
                    let f = pe_render::graph_frame::frame(&spec);
                    (spec, f)
                }));
                self.images.push(Arc::new(image));
            }
            self.frames = frames;
            self.lines = lines;
            self.drawn = Some((writes, now, on));
        }
        let down = |pose: &WorldPose, by: f64| pose.moved(pose.rot * DVec3::new(0.0, -by, 0.0));
        let mut out = Vec::new();
        let spec = PanelSpec { lines: self.lines.clone(), ..Default::default() };
        let p = self.text.get_or_insert_with(|| MenuPanel::new(spec.clone(), *label, scale));
        (p.spec, p.scale) = (spec, scale);
        let [w, h] = p.size();
        let mut y = label_height / 2.0;
        if !self.lines.is_empty() {
            y += GAP * w + h / 2.0;
            p.pose = down(label, y);
            out.push(p.overlay(None, None));
            y += h / 2.0;
        }
        for ((_, f), image) in self.frames.iter().zip(&self.images) {
            let fh = w * f64::from(f.image.height) / f64::from(f.image.width);
            y += GAP * w + fh / 2.0;
            let at = down(label, y);
            out.push(Overlay {
                radius: None,
                blur: 0.0,
                image: f.image.clone(),
                pose: at,
                size: [w as f32, fh as f32],
            });
            // The graph over its plot, a hair in front so it draws over the frame's rules.
            let [l, t, r, b] = f.plot;
            let (cx, cy) = (((l + r) / 2.0 - 0.5) * w, (0.5 - (t + b) / 2.0) * fh);
            let pose = at.moved(at.rot * DVec3::new(cx, cy, 0.0005 * scale));
            let size = [((r - l) * w) as f32, ((b - t) * fh) as f32];
            out.push(Overlay { radius: None, blur: 0.0, image: image.clone(), pose, size });
            y += fh / 2.0;
        }
        out
    }
}

// ---- drawing ----

type Rgb = [u8; 3];
const BACKGROUND: [u8; 4] = [12, 12, 16, 200];
const MAIN: Rgb = [235, 95, 160];
/// A tick within the budget that re-stepped a rollback on the simulation thread; one over it is [`MAIN`].
const RESTEP_WITHIN: Rgb = [150, 60, 105];
const THREAD: Rgb = [155, 105, 240];
const PIP: Rgb = [255, 255, 255];
const UNDER: Rgb = [90, 200, 110];
const OVER: Rgb = [235, 70, 60];
const LINE: Rgb = [240, 210, 60];
const MEAN: Rgb = [245, 245, 245];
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

/// A rollback's value in a graph's measure.
fn rollback_value(frames: u64, took: std::time::Duration, m: Measure) -> f64 {
    match m {
        Measure::Frames => frames as f64,
        Measure::Time => took.as_secs_f64() * 1e3,
    }
}

/// A tick's rollback in a graph's measure: its deepest, or its longest.
fn rollback_of(t: &Tick, m: Measure) -> Option<&Resim> {
    match m {
        Measure::Frames => t.deepest.as_ref(),
        Measure::Time => t.longest.as_ref(),
    }
}

/// The rollback graph's top: round, over the deepest (or longest) shown, at least 8 frames or 1 ms.
fn rollback_top(ticks: &VecDeque<Tick>, m: Measure) -> f64 {
    let floor = match m {
        Measure::Frames => 8.0,
        Measure::Time => 1.0,
    };
    round_top(
        ticks
            .iter()
            .filter_map(|t| rollback_of(t, m))
            .map(|r| rollback_value(r.frames, r.took, m))
            .fold(floor, f64::max),
    )
}

/// One column per tick (12-21 point 19): the deepest (or longest) rollback that ended in it, coloured by its thread, with a pip at
/// each point the present moved on before it was done; an empty column for a tick that ended none.
fn draw_rollbacks(ticks: &VecDeque<Tick>, m: Measure) -> OverlayImage {
    let top = rollback_top(ticks, m);
    let mut c = Canvas::new();
    let x0 = first_x(ticks.len());
    for (i, t) in ticks.iter().enumerate() {
        let Some(r) = rollback_of(t, m) else { continue };
        let x = x0 + i;
        let colour = if r.on_thread { THREAD } else { MAIN };
        c.bar(x, px(rollback_value(r.frames, r.took, m), top), colour);
        for (frames, took) in &r.yields {
            let y = px(rollback_value(*frames, *took, m), top);
            c.set(x, y.saturating_sub(1), PIP);
        }
    }
    c.0
}

/// The MSPT graph's top: round, over one and a half budgets and the tallest column.
fn mspt_top(ticks: &VecDeque<Tick>, rate_hz: u32) -> f64 {
    let budget = 1000.0 / f64::from(rate_hz.max(1));
    round_top(ticks.iter().map(|t| t.mspt).fold(budget * 1.5, f64::max))
}

/// One column per tick: green within the budget, red over it, or for a tick that re-stepped a rollback on the simulation
/// thread (12-21 point 14), dark pink within it and bright pink over it; the yellow budget line; and a white line at the
/// mean MSPT of the ticks in the second before each column (fewer at the start).
fn draw_mspt(ticks: &VecDeque<Tick>, rate_hz: u32) -> OverlayImage {
    let budget = 1000.0 / f64::from(rate_hz.max(1));
    let top = mspt_top(ticks, rate_hz);
    let mut c = Canvas::new();
    let x0 = first_x(ticks.len());
    for (i, t) in ticks.iter().enumerate() {
        let colour = match (t.restep, t.mspt > budget) {
            (true, true) => MAIN,
            (true, false) => RESTEP_WITHIN,
            (false, true) => OVER,
            (false, false) => UNDER,
        };
        c.bar(x0 + i, px(t.mspt, top), colour);
    }
    let line = px(budget, top).saturating_sub(1);
    for x in 0..WIDTH {
        c.set(x, line, LINE);
    }
    let (mut from, mut sum) = (0, 0.0);
    for (i, t) in ticks.iter().enumerate() {
        sum += t.mspt;
        while t.at.secs_since(ticks[from].at) > 1.0 {
            sum -= ticks[from].mspt;
            from += 1;
        }
        let mean = sum / (i + 1 - from) as f64;
        c.set(x0 + i, px(mean, top).saturating_sub(1), MEAN);
    }
    c.0
}

fn state_top(ticks: &VecDeque<Tick>) -> f64 {
    let running = ticks.iter().flat_map(|t| t.running.iter().map(|r| r.behind));
    let late = ticks.iter().flat_map(|t| t.late.iter().copied());
    round_top(running.chain(late).max().unwrap_or(0).max(8) as f64)
}

/// Dark at no bodies, its full colour at a thousand or more (on a log scale).
fn brightened(dark: Rgb, objects: u32) -> Rgb {
    let t = ((1.0 + f64::from(objects)).ln() / 1001f64.ln()).clamp(0.0, 1.0);
    let k = 1.0 + 1.3 * t;
    dark.map(|v| (f64::from(v) * k).min(255.0) as u8)
}

fn draw_state(ticks: &VecDeque<Tick>) -> OverlayImage {
    let top = state_top(ticks);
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

fn drift_top(ticks: &VecDeque<Tick>) -> f64 {
    round_top(ticks.iter().flat_map(|t| t.drift.iter().map(|d| d.1.abs())).max().unwrap_or(0).max(8) as f64)
}

fn draw_drift(ticks: &VecDeque<Tick>) -> OverlayImage {
    let top = drift_top(ticks);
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

    /// (12-21 point 19) One column per tick, as the other graphs: a tick's deepest finished rollback (its longest, in
    /// the time graph), coloured by its thread with a pip at each yield, and an empty column for a tick that finished none. Red before: one column per
    /// rollback, so a quiet tick took no column.
    #[test]
    fn a_rollback_is_its_tick_s_column_coloured_by_its_thread_with_a_pip_at_each_yield() {
        let mut b = Board::default();
        let ended = vec![resim(2, 20, true, vec![]), resim(8, 10, false, vec![(4, Duration::from_millis(5))])];
        b.tick(
            ResimTick {
                now: at(0),
                rate_hz: 60,
                report: ResimReport { ended, ..Default::default() },
                ..Default::default()
            },
            1,
        );
        b.tick(ResimTick { now: at(16), rate_hz: 60, ..Default::default() }, 1);
        let ended = vec![resim(4, 5, true, vec![])];
        b.tick(
            ResimTick {
                now: at(33),
                rate_hz: 60,
                report: ResimReport { ended, ..Default::default() },
                ..Default::default()
            },
            1,
        );
        let img = draw_rollbacks(&b.ticks, Measure::Frames);
        let (main_x, quiet_x, thread_x) = (WIDTH - 3, WIDTH - 2, WIDTH - 1);
        assert_eq!(pixel(&img, quiet_x, 0)[..], BACKGROUND, "the quiet tick has its own empty column");
        assert_eq!(pixel(&img, main_x, 0)[..3], MAIN);
        assert_eq!(pixel(&img, main_x, HEIGHT - 1)[..3], MAIN, "the deepest reaches the top");
        assert_eq!(pixel(&img, main_x, HEIGHT / 2 - 1)[..3], PIP, "half way, where the present moved on");
        assert_eq!(pixel(&img, thread_x, HEIGHT / 2 - 1)[..3], THREAD);
        assert_eq!(pixel(&img, thread_x, HEIGHT / 2)[..], BACKGROUND, "half the height");
        assert_eq!(pixel(&img, 0, 0)[..], BACKGROUND, "no older columns");
        let time = draw_rollbacks(&b.ticks, Measure::Time);
        assert_eq!(pixel(&time, main_x, HEIGHT - 1)[..3], THREAD, "the time graph's column is the longest, 20 ms");
    }

    /// Green within the budget, red over it; (12-21 point 14) a tick that re-stepped a rollback on the simulation thread
    /// is pink, bright over the budget; and a white line marks the mean of the second before.
    #[test]
    fn mspt_columns_show_the_budget_and_which_ticks_re_stepped() {
        let ticks: VecDeque<Tick> = [
            Tick { at: at(0), mspt: 4.0, ..Tick::default() },
            Tick { at: at(8), mspt: 12.0, ..Tick::default() },
            Tick { at: at(16), mspt: 12.0, restep: true, ..Tick::default() },
            Tick { at: at(24), mspt: 4.0, restep: true, ..Tick::default() },
            Tick { at: at(32), mspt: 4.0, ..Tick::default() },
        ]
        .into();
        let img = draw_mspt(&ticks, 120);
        assert_eq!(pixel(&img, WIDTH - 5, 0)[..3], UNDER);
        assert_eq!(pixel(&img, WIDTH - 4, 0)[..3], OVER);
        assert_eq!(pixel(&img, WIDTH - 3, 0)[..3], MAIN, "re-stepped, over the budget");
        assert_eq!(pixel(&img, WIDTH - 2, 0)[..3], RESTEP_WITHIN, "re-stepped, within it");
        // The top is 20 ms: the next round number over 1.5 budgets (12.5 ms).
        assert_eq!(pixel(&img, WIDTH - 1, px(7.2, 20.0) - 1)[..3], MEAN, "the mean of the five");
        assert_eq!(pixel(&img, 0, px(1000.0 / 120.0, 20.0) - 1)[..3], LINE);
    }

    /// (12-21 point 14) A rollback spread over several ticks marks every one of them, not only the one it ended in; one
    /// on a thread of its own marks none.
    #[test]
    fn every_tick_of_a_rollback_on_the_simulation_thread_is_marked() {
        let mut b = Board::default();
        let running = |on_thread| vec![ResimRunning { on_thread, behind: 8, objects: 0 }];
        for (k, report) in [
            ResimReport { running: running(false), ..Default::default() },
            ResimReport { ended: vec![resim(8, 10, false, vec![])], ..Default::default() },
            ResimReport { running: running(true), ..Default::default() },
            ResimReport { ended: vec![resim(8, 10, true, vec![])], ..Default::default() },
        ]
        .into_iter()
        .enumerate()
        {
            b.tick(ResimTick { now: at(k as i64 * 16), rate_hz: 60, report, ..Default::default() }, 1);
        }
        assert_eq!(b.ticks.iter().map(|t| t.restep).collect::<Vec<_>>(), [true, true, false, false]);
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
        let frame = b.graphs([false, false, false, false, true]).into_iter().last().unwrap().0;
        assert_eq!(frame.caption[1], "red=you green=020202 blue=030303");
        assert_eq!(frame.side.last().unwrap().1, "+8");
    }

    /// (12-21 points 17 and 20) Each graph comes with its own frame: its caption and its scales (a round top,
    /// and ticks ago along the bottom, the oldest with the time it spans once the graph is full); and the display draws each frame directly
    /// before its graph, the graph inside the frame. Red before: one text block of every caption above bare graphs.
    #[test]
    fn each_graph_has_its_caption_and_scales_and_sits_in_its_frame() {
        let mut b = Board::default();
        let tick = |b: &mut Board, k: i64| {
            b.tick(ResimTick { now: at(k * 25), rate_hz: 60, tick_ns: 4_000_000, ..Default::default() }, 1);
        };
        (0..61).for_each(|k| tick(&mut b, k));
        assert_eq!(b.along()[0].1, "-240", "no time while the graph isn't full");
        (61..240).for_each(|k| tick(&mut b, k));
        let graphs = b.graphs([false, true, true, true, true]);
        assert_eq!(graphs.len(), 5);
        for (f, _) in &graphs {
            assert!(!f.caption.is_empty() && f.side.len() == 3, "{f:?}");
            assert_eq!(f.along.first().unwrap().1, "-240 (6.0 s)");
            for pair in pe_render::graph_frame::along_spans(f).windows(2) {
                assert!(pair[0][1] + 6 <= pair[1][0], "the bottom's labels run into each other: {pair:?}");
            }
            assert_eq!(f.along.last().unwrap().1, "now");
        }
        assert_eq!(graphs[0].0.side[2].1, "8");
        assert_eq!(graphs[2].0.side[2].1, "40", "MSPT's top: round, over 1.5 budgets at 60 Hz (25 ms)");
        assert!(graphs[2].0.caption[0].starts_with("MSPT"));
        let mut d = Display::new(Arc::new(ResimBoard(Mutex::new(b))));
        let label = WorldPose { pos: pe_seams::Pos::ORIGIN, rot: glam::DQuat::IDENTITY };
        let o = d.overlays_for([false, false, true, true, false], at(10_000), &label, 1.0, 0.02);
        assert_eq!(o.len(), 4, "a frame then its graph, twice; no summary panel without the summary");
        for pair in o.chunks(2) {
            let (frame, graph) = (&pair[0], &pair[1]);
            assert!(graph.size[0] < frame.size[0] && graph.size[1] < frame.size[1], "inside its frame");
            let dy = (graph.pose.pos - frame.pose.pos).0[1];
            assert!(dy.abs() < f64::from(frame.size[1]) / 2.0, "within its frame's height: {dy}");
        }
        assert!((o[2].pose.pos - o[1].pose.pos).0[1] < 0.0, "the second frame below the first graph");
    }
}
