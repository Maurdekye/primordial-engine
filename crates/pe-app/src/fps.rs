//! The frame-rate counter (the 11-27 friend kit, @coordinator-opus): the frames drawn in the last
//! second, as "N fps", under the wrist button in VR and at the top of the window. It wraps the menu's [`Ui`] (or stands
//! alone without a menu), so it counts the frames the UI is asked for: every drawn frame, in the window and the
//! headset. The label's image changes at most once a second; pe-render writes it into the same texture.
//!
//! It also beats the stall watch's frame loop ([`crate::stall::FRAME`]): the UI's phase while it runs, pe-render's
//! between its calls. In the window, every [`TIMING_PERIOD_S`] it writes one line of the frame timing (v0.1.1, like
//! pe-xr's phase line in VR): the interval between frames and the UI's share, p50/p95/max.
//!
//! In the headset it also shows the status line's warnings ([`StatusLine::warnings`]: the home that didn't open, or isn't
//! being saved), as a small label of their own at the upper edge of the view while the menu is closed. The window has its
//! status line for them.
//!
//! Under the count, while it is on, the lag readout ([`crate::lag`]): TPS, MSPT, sim busy, ticks behind, input delay and, past
//! 2 s, the unconfirmed time, each in its traffic-light colour. Its figures also change once a second.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use glam::{DQuat, DVec3};
use pe_render::menu::{METRES_PER_PX, MenuPanel, PanelSpec, Tone, Ui, UiInput, UiOutput, lettering, wrist_place};
use pe_render::notices::StatusLine;
use pe_render::pose::WorldPose;
use pe_render::scene::{Overlay, OverlayImage};
use pe_seams::HostTime;
use std::time::Instant;

use crate::sessions_page::wrapped;
use crate::stall::{FRAME, frame_phase};

/// How often the count is renewed.
const PERIOD_S: f64 = 1.0;
/// The label's size against a main panel's, in the headset (about 12 cm wide, the wrist button's width).
const WRIST_SCALE: f64 = 0.35;
/// Below the wrist button, in its plane: half the button, half the label and a gap, in metres at a rig scale of 1.
const BELOW_WRIST: f64 = 0.028;
/// In the window: ahead of the camera, at the top of the view (a vertical field of 1 rad shows 0.27 m above the
/// centre at 0.5 m), and its size against a main panel's.
const WINDOW_AHEAD: f64 = 0.5;
const WINDOW_UP: f64 = 0.22;
const WINDOW_SCALE: f64 = 0.4;
/// A warning's lines in the headset are at most this long: a panel's row fits them.
const WARNING_CHARS: usize = 36;
/// A warning's size: its capitals are about 1 degree high. At the stuck label's size they hardly read in the engine's own
/// frame at a headset's 1440x1600.
const WARNING_SCALE: f64 = 0.38;

/// How often the window writes its frame-timing line, s.
pub const TIMING_PERIOD_S: f64 = 5.0;

/// The window's frame timing over each [`TIMING_PERIOD_S`]: each frame's interval from the one before and the
/// time pe-app's UI took, ms.
#[derive(Clone, Debug, Default)]
pub struct FrameTiming {
    since: Option<Instant>,
    last: Option<Instant>,
    intervals: Vec<f32>,
    ui: Vec<f32>,
}

impl FrameTiming {
    /// A frame that started at `start` and whose UI took `ui_ms`: the line to write when a period has passed.
    pub fn frame(&mut self, start: Instant, ui_ms: f32) -> Option<String> {
        let since = *self.since.get_or_insert(start);
        if let Some(last) = self.last.replace(start) {
            self.intervals.push(start.duration_since(last).as_secs_f32() * 1e3);
        }
        self.ui.push(ui_ms);
        if start.duration_since(since).as_secs_f64() < TIMING_PERIOD_S {
            return None;
        }
        let line = format!(
            "frames: {} in {:.1} s, interval ms {}, ui ms {}",
            self.intervals.len(),
            start.duration_since(since).as_secs_f64(),
            spread(&mut self.intervals),
            spread(&mut self.ui)
        );
        (self.since, self.intervals, self.ui) = (Some(start), Vec::new(), Vec::new());
        Some(line)
    }
}

/// "p50 a p95 b max c" of `v` (sorted in place), or "-" for none.
fn spread(v: &mut [f32]) -> String {
    if v.is_empty() {
        return "-".into();
    }
    v.sort_by(f32::total_cmp);
    let at = |q: f64| v[((v.len() - 1) as f64 * q).round() as usize];
    format!("p50 {:.2} p95 {:.2} max {:.2}", at(0.5), at(0.95), v[v.len() - 1])
}

/// Frames counted over each second.
#[derive(Clone, Debug, Default)]
pub struct FpsCounter {
    since: Option<HostTime>,
    frames: u32,
    shown: Option<u32>,
}

impl FpsCounter {
    /// A frame drawn at `now`: the count to show, renewed each second (`None` in the first second).
    pub fn frame(&mut self, now: HostTime) -> Option<u32> {
        let since = *self.since.get_or_insert(now);
        self.frames += 1;
        let span = now.secs_since(since);
        if span >= PERIOD_S {
            // The frames after `since` up to and including this one, over the time between.
            self.shown = Some(((self.frames - 1) as f64 / span).round() as u32);
            self.since = Some(now);
            self.frames = 1;
        }
        self.shown
    }
}

/// The menu with the counter's label and the lag readout under it.
pub struct FpsUi {
    inner: Option<Box<dyn Ui>>,
    counter: FpsCounter,
    label: Option<MenuPanel>,
    timing: FrameTiming,
    /// The readout's figures, and whether it is on.
    lag: Arc<crate::lag::LagReadout>,
    lag_shown: &'static AtomicBool,
    /// How long this machine's simulation loop has been stuck, if it is (the stall watch's [`crate::stall::SIM`]).
    sim_stuck: fn() -> Option<std::time::Duration>,
    /// Where the warnings are read, and their label in the headset.
    status: Arc<StatusLine>,
    warning: Option<(Vec<String>, Arc<OverlayImage>)>,
    /// The re-sim debug display under them (crate::resimview), while a part of it is on.
    resim: crate::resimview::Display,
}

impl Drop for FpsUi {
    /// The frame loop has ended (the window closed, or VR's try over): the stall watch stops watching it.
    fn drop(&mut self) {
        FRAME.off();
    }
}

impl FpsUi {
    /// With the process's lag readout ([`crate::lag::readout`], [`crate::lag::shown`]).
    pub fn new(inner: Option<Box<dyn Ui>>) -> FpsUi {
        FpsUi::with_lag(inner, crate::lag::readout(), crate::lag::shown())
    }

    pub fn with_lag(
        inner: Option<Box<dyn Ui>>,
        lag: Arc<crate::lag::LagReadout>,
        lag_shown: &'static AtomicBool,
    ) -> FpsUi {
        let sim_stuck = || crate::stall::SIM.stuck();
        let resim = crate::resimview::Display::new(crate::resimview::board());
        FpsUi {
            inner,
            counter: FpsCounter::default(),
            label: None,
            timing: FrameTiming::default(),
            lag,
            lag_shown,
            sim_stuck,
            status: Default::default(),
            warning: None,
            resim,
        }
    }

    /// The same, showing `status`'s warnings in the headset.
    pub fn with_status(mut self, status: Arc<StatusLine>) -> FpsUi {
        self.status = status;
        self
    }

    /// Where the label goes this frame: under the wrist button while the left wrist is tracked, at the top of the
    /// window, or nowhere (the headset with the wrist untracked). While this machine's simulation is `stuck`, the
    /// headset without a wrist gets it ahead of the head, as the window does, so a frozen player sees it without
    /// looking at their wrist (@fable-reviewer's M3, @coordinator-opus).
    fn place(input: &UiInput, stuck: bool) -> Option<(WorldPose, f64)> {
        if let Some(w) = input.wrist {
            let button = wrist_place(&w, input.scale);
            let pos = button.moved(button.rot * DVec3::new(0.0, -BELOW_WRIST * input.scale, 0.0)).pos;
            return Some((WorldPose { pos, rot: button.rot }, WRIST_SCALE * input.scale));
        }
        // The window draws no rays; the headset always does.
        if input.draw_rays && !stuck {
            return None;
        }
        Some(Self::ahead(input))
    }

    /// Ahead of the head, at the upper edge of the view.
    fn ahead(input: &UiInput) -> (WorldPose, f64) {
        let head = input.head;
        let pos = head.moved(head.rot * DVec3::new(0.0, WINDOW_UP, -WINDOW_AHEAD) * input.scale).pos;
        (WorldPose { pos, rot: head.rot }, WINDOW_SCALE * input.scale)
    }

    /// The warnings' label in the headset, or none: with no warning, in front of an open menu, or where the stuck
    /// simulation's label stands (@coordinator-opus).
    fn warn(&mut self, input: &UiInput, menu_open: bool, stuck: bool) -> Option<Overlay> {
        let room = input.draw_rays && !menu_open && !(stuck && input.wrist.is_none());
        let warnings = if room { self.status.warnings() } else { Vec::new() };
        let lines: Vec<String> =
            warnings.iter().flat_map(|w| w.split_inclusive(". ")).flat_map(|s| wrapped(s, WARNING_CHARS)).collect();
        if lines.is_empty() {
            self.warning = None;
            return None;
        }
        // It faces the eyes, in the dash's lettering with no panel behind it.
        let up = DQuat::from_rotation_x((WINDOW_UP / WINDOW_AHEAD).atan());
        let ahead = Self::ahead(input).0;
        let (pose, scale) = (ahead.with_rot(ahead.rot * up), WARNING_SCALE * input.scale);
        if self.warning.as_ref().is_none_or(|(was, _)| *was != lines) {
            let image = Arc::new(lettering(&lines));
            self.warning = Some((lines, image));
        }
        let image = self.warning.as_ref()?.1.clone();
        let size = [image.width, image.height].map(|v| (f64::from(v) * METRES_PER_PX * scale) as f32);
        Some(Overlay { radius: None, blur: 0.0, image, pose, size })
    }
}

impl Ui for FpsUi {
    fn frame(&mut self, input: &UiInput) -> UiOutput {
        let start = Instant::now();
        FRAME.enter(frame_phase::UI);
        let out = self.frame_ui(input);
        // The window only: VR has pe-xr's phase line.
        if !input.draw_rays {
            let ui_ms = start.elapsed().as_secs_f32() * 1e3;
            if let Some(line) = self.timing.frame(start, ui_ms) {
                crate::err!("{line}");
            }
        }
        FRAME.enter(frame_phase::DRAW);
        out
    }
}

impl FpsUi {
    fn frame_ui(&mut self, input: &UiInput) -> UiOutput {
        let mut out = self.inner.as_mut().map(|u| u.frame(input)).unwrap_or_default();
        let fps = self.counter.frame(input.now);
        let stuck = (self.sim_stuck)();
        match (fps, Self::place(input, stuck.is_some())) {
            (Some(n), Some((pose, scale))) => {
                let mut lines = vec![format!("{n} fps")];
                let mut tones = vec![Tone::Plain];
                if self.lag_shown.load(Ordering::Relaxed)
                    && let Some(f) = self.lag.get()
                {
                    let stale = input.now.secs_since(f.at) > crate::lag::STALE_AFTER_S;
                    // The pairs' rows (crate::desync) follow fresh figures only: a stalled simulation's are old too.
                    let rows = if stale { Vec::new() } else { self.lag.rows() };
                    for (text, tone) in f.lines_at(input.now).into_iter().chain(rows) {
                        lines.push(text);
                        tones.push(tone);
                    }
                }
                // This machine's simulation stuck while its frames still draw: the others hear nothing from it, and
                // its status line, which the simulation sets, can't say so (crate::responding).
                if let Some(d) = stuck {
                    lines.push(crate::responding::this_game_stuck(d.as_secs_f64()));
                    tones.push(Tone::Bad);
                }
                let spec = PanelSpec { lines, ..Default::default() };
                let p = self.label.get_or_insert_with(|| MenuPanel::new(spec.clone(), pose, scale));
                (p.spec, p.tones, p.pose, p.scale) = (spec, tones, pose, scale);
                out.overlays.push(p.overlay(None, None));
                let height = p.size()[1];
                out.overlays.extend(self.resim.overlays(input.now, &pose, scale, height));
            }
            _ => self.label = None,
        }
        out.overlays.extend(self.warn(input, out.menu_open, stuck.is_some()));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pe_seams::{Offset, Pos};

    fn ms(t: i64) -> HostTime {
        HostTime::from_millis(t)
    }

    /// The window's timing line: none before the period, then one with the intervals' and the UI's spread.
    #[test]
    fn the_window_writes_one_timing_line_each_period() {
        let mut t = FrameTiming::default();
        let t0 = Instant::now();
        let at = |ms: u64| t0 + std::time::Duration::from_millis(ms);
        // 60 Hz-ish frames, one 100 ms hitch, the UI 1 ms each.
        let mut lines = Vec::new();
        let mut ms = 0;
        while ms <= 5_050 {
            lines.extend(t.frame(at(ms), 1.0));
            ms += if ms == 992 { 100 } else { 16 };
        }
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].starts_with("frames: "), "{lines:?}");
        assert!(lines[0].contains("interval ms p50 16.00 p95 16.00 max 100.00"), "{lines:?}");
        assert!(lines[0].contains("ui ms p50 1.00 p95 1.00 max 1.00"), "{lines:?}");
        assert_eq!(t.frame(at(5_100), 1.0), None, "a new period starts");
    }

    #[test]
    fn the_count_is_the_frames_of_each_second() {
        let mut c = FpsCounter::default();
        // 90 Hz: nothing in the first second, then 90.
        let mut last = None;
        for i in 0..=180 {
            last = c.frame(HostTime(i * 1_000_000_000 / 90));
            if i < 90 {
                assert_eq!(last, None, "frame {i}");
            }
        }
        assert_eq!(last, Some(90));
        // 13 fps from then on: the next second's count says so.
        let start = 2_000;
        for i in 1..=14 {
            last = c.frame(ms(start + i * 1000 / 13));
        }
        assert_eq!(last, Some(13));
    }

    fn input(wrist: Option<WorldPose>, draw_rays: bool, now: HostTime) -> UiInput {
        UiInput {
            camera_parent: false,
            parent: WorldPose { pos: Pos::ORIGIN, rot: DQuat::IDENTITY },
            now,
            head: WorldPose { pos: Pos::ORIGIN.checked_add(Offset([0.0, 1.6, 0.0])).unwrap(), rot: DQuat::IDENTITY },
            scale: 1.0,
            aspect: 16.0 / 9.0,
            rays: Vec::new(),
            toggled: false,
            wrist,
            draw_rays,
            view: None,
            turns: 0,
            typed: Vec::new(),
            keyboard: !draw_rays,
        }
    }

    #[test]
    fn the_label_shows_in_the_window_and_on_the_wrist_and_keeps_its_image() {
        // A readout of its own: the process's is written by any session test running alongside.
        static OFF: AtomicBool = AtomicBool::new(false);
        let mut ui = FpsUi::with_lag(None, Arc::default(), &OFF);
        // Not stuck, of its own: the process's stall watch (`crate::stall::SIM`) is beaten by any session test running
        // alongside, and on a slow runner reads stuck (tier 2's macos-arm64 run 49902082178).
        ui.sim_stuck = || None;
        // The window, 60 Hz: a label after the first second, ahead of the camera and above the centre.
        let mut out = UiOutput::default();
        for i in 0..=61 {
            out = ui.frame(&input(None, false, HostTime(i * 1_000_000_000 / 60)));
        }
        assert_eq!(out.overlays.len(), 1);
        let o = &out.overlays[0];
        let d = o.pose.pos - Pos::ORIGIN;
        assert!((d.0[2] + WINDOW_AHEAD).abs() < 1e-9 && d.0[1] > 1.6, "{d:?}");
        // The same count next frame: the same image, so pe-render uploads nothing.
        let again = ui.frame(&input(None, false, HostTime(62 * 1_000_000_000 / 60)));
        assert!(std::sync::Arc::ptr_eq(&o.image, &again.overlays[0].image));
        // The headset with the wrist untracked: no label. Tracked: one, by the wrist.
        let at = HostTime(63 * 1_000_000_000 / 60);
        assert!(ui.frame(&input(None, true, at)).overlays.is_empty());
        let grip = WorldPose { pos: Pos::ORIGIN.checked_add(Offset([-0.2, 1.0, -0.3])).unwrap(), rot: DQuat::IDENTITY };
        let out = ui.frame(&input(Some(grip), true, HostTime(64 * 1_000_000_000 / 60)));
        assert_eq!(out.overlays.len(), 1);
        let gap = (out.overlays[0].pose.pos - wrist_place(&grip, 1.0).pos).0;
        let len = (gap[0] * gap[0] + gap[1] * gap[1] + gap[2] * gap[2]).sqrt();
        assert!((len - BELOW_WRIST).abs() < 1e-9, "just below the button: {gap:?}");
    }

    /// While this machine's simulation is stuck, the label says so, and in the headset with the wrist untracked it
    /// shows ahead of the head instead of nowhere (M3). Unstuck, the headset without a wrist shows nothing, as before.
    #[test]
    fn a_stuck_simulation_shows_on_the_label_ahead_of_the_head_in_the_headset() {
        static OFF: AtomicBool = AtomicBool::new(false);
        let mut ui = FpsUi::with_lag(None, Arc::default(), &OFF);
        ui.sim_stuck = || Some(std::time::Duration::from_millis(8_900));
        let mut out = UiOutput::default();
        for i in 0..=61 {
            out = ui.frame(&input(None, true, HostTime(i * 1_000_000_000 / 60)));
        }
        assert_eq!(out.overlays.len(), 1, "the headset, no wrist, stuck: a label");
        let d = out.overlays[0].pose.pos - Pos::ORIGIN;
        assert!((d.0[2] + WINDOW_AHEAD).abs() < 1e-9 && d.0[1] > 1.6, "ahead of the head: {d:?}");
        let lines = ui.label.as_ref().map(|p| p.spec.lines.clone()).unwrap();
        assert_eq!(lines.last().map(String::as_str), Some("This game isn't responding (8 s)"), "{lines:?}");
        ui.sim_stuck = || None;
        assert!(ui.frame(&input(None, true, HostTime(62 * 1_000_000_000 / 60))).overlays.is_empty(), "unstuck");
    }

    /// (@design-reviewer, @coordinator-opus) The headset has no status line, so its warnings get a label at the upper edge
    /// of the view, the wrist tracked or not; none while the menu is open, none in the window, which has the line, and none
    /// of the other lines. Red with the warnings left out.
    #[test]
    fn a_warning_shows_in_the_headset_but_never_in_front_of_the_open_menu() {
        struct Dash(Arc<AtomicBool>);
        impl Ui for Dash {
            fn frame(&mut self, _: &UiInput) -> UiOutput {
                UiOutput { menu_open: self.0.load(Ordering::Relaxed), ..Default::default() }
            }
        }
        static OFF: AtomicBool = AtomicBool::new(false);
        let (open, status) = (Arc::new(AtomicBool::new(false)), Arc::new(StatusLine::default()));
        let mut ui =
            FpsUi::with_lag(Some(Box::new(Dash(open.clone()))), Arc::default(), &OFF).with_status(status.clone());
        ui.sim_stuck = || None;
        let shown = |ui: &mut FpsUi, vr| {
            let out = ui.frame(&input(None, vr, HostTime(0)));
            (out.overlays.len(), ui.warning.as_ref().map(|(lines, _)| lines.join(" ")))
        };
        status.set(Some("Resyncing…".into()));
        assert_eq!(shown(&mut ui, true), (0, None));
        let text = "My Domain couldn't be opened. Open the menu to see why.";
        status.set_warning("home", Some(text));
        assert_eq!(shown(&mut ui, true), (1, Some(text.into())));
        let lines = ui.warning.as_ref().unwrap().0.clone();
        assert!(lines.iter().all(|l| l.chars().count() <= WARNING_CHARS), "{lines:?}");
        let p = ui.frame(&input(None, true, HostTime(0))).overlays.remove(0);
        assert!(Arc::ptr_eq(&p.image, &ui.warning.as_ref().unwrap().1), "drawn once");
        assert_eq!(p.image.rgba[3], 0, "no panel behind the text");
        let up = (p.pose.pos - input(None, true, HostTime(0)).head.pos).0[1];
        assert!((up - WINDOW_UP).abs() < 1e-6, "at the edge, not in the way: {up}");
        assert_eq!(lines.len(), 2, "each sentence on a line of its own");
        let front = p.pose.rot * DVec3::Z;
        let back = pe_render::pose::offset_vec(input(None, true, HostTime(0)).head.pos - p.pose.pos).normalize();
        assert!(front.dot(back) > 0.999, "it faces the eyes: {front:?}");
        assert_eq!(shown(&mut ui, false), (0, None), "the window's line says it");
        open.store(true, Ordering::Relaxed);
        assert_eq!(shown(&mut ui, true), (0, None));
        open.store(false, Ordering::Relaxed);
        assert_eq!(shown(&mut ui, true).0, 1);
        status.set_warning("home", None);
        assert_eq!(shown(&mut ui, true), (0, None));
    }

    /// The lag readout under the count (crate::lag): its lines while it is on and figures have come, coloured; off,
    /// only the count. The label's image stays the same while the figures do.
    #[test]
    fn the_lag_readout_shows_under_the_count_while_it_is_on() {
        static ON: AtomicBool = AtomicBool::new(true);
        let readout = Arc::new(crate::lag::LagReadout::default());
        let mut ui = FpsUi::with_lag(None, readout.clone(), &ON);
        // Not stuck, of its own, as above: a stuck simulation adds a line under the readout.
        ui.sim_stuck = || None;
        let frame = |ui: &mut FpsUi, i: i64| ui.frame(&input(None, false, HostTime(i * 1_000_000_000 / 60)));
        let mut out = UiOutput::default();
        for i in 0..=61 {
            out = frame(&mut ui, i);
        }
        let lines = |ui: &FpsUi| ui.label.as_ref().map(|p| (p.spec.lines.clone(), p.tones.clone())).unwrap();
        assert_eq!(lines(&ui).0, vec!["60 fps".to_string()], "no figures yet: the count alone");
        let f = crate::lag::LagFigures {
            at: HostTime(62 * 1_000_000_000 / 60),
            rate_hz: 60,
            tps: 45.0,
            mspt: 12.0,
            busy_pct: 90.0,
            behind: 3,
            input_delay_ms: 200.0,
            unconfirmed_s: 4.0,
        };
        readout.set(Some(f));
        let with = frame(&mut ui, 62);
        let (text, tones) = lines(&ui);
        assert_eq!(text.len(), 7, "{text:?}");
        assert_eq!(tones, vec![Tone::Plain, Tone::Bad, Tone::Fair, Tone::Bad, Tone::Good, Tone::Bad, Tone::Fair]);
        assert!(!Arc::ptr_eq(&out.overlays[0].image, &with.overlays[0].image), "the readout redraws the label");
        let same = frame(&mut ui, 63);
        assert!(Arc::ptr_eq(&with.overlays[0].image, &same.overlays[0].image), "same figures, same image");
        // No figures for 3 s: the simulation stalled, and the readout says so (@engine-architect's M1).
        frame(&mut ui, 62 + 3 * 60);
        let (text, tones) = lines(&ui);
        assert_eq!((&text[1..], &tones[1..]), (&["sim stalled 3 s !".to_string()][..], &[Tone::Bad][..]), "{text:?}");
        ON.store(false, Ordering::Relaxed);
        frame(&mut ui, 64 + 3 * 60);
        assert_eq!(lines(&ui).0.len(), 1, "off: the count alone");
    }
}
