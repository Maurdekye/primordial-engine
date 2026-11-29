//! The frame-rate counter (the 11-27 friend kit, @coordinator-opus): the frames drawn in the last
//! second, as "N fps", under the wrist button in VR and at the top of the window. It wraps the menu's [`Ui`] (or stands
//! alone without a menu), so it counts the frames the UI is asked for: every drawn frame, in the window and the
//! headset. The label's image changes at most once a second; pe-render writes it into the same texture.
//!
//! Under the count, while it is on, the lag readout ([`crate::lag`]): TPS, MSPT, sim busy, ticks behind, input delay and, past
//! 2 s, the unconfirmed time, each in its traffic-light colour. Its figures also change once a second.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use glam::DVec3;
use pe_render::menu::{MenuPanel, PanelSpec, Tone, Ui, UiInput, UiOutput, wrist_place};
use pe_render::pose::WorldPose;
use pe_seams::HostTime;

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
    /// The readout's figures, and whether it is on.
    lag: Arc<crate::lag::LagReadout>,
    lag_shown: &'static AtomicBool,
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
        FpsUi { inner, counter: FpsCounter::default(), label: None, lag, lag_shown }
    }

    /// Where the label goes this frame: under the wrist button while the left wrist is tracked, at the top of the
    /// window, or nowhere (the headset with the wrist untracked).
    fn place(input: &UiInput) -> Option<(WorldPose, f64)> {
        if let Some(w) = input.wrist {
            let button = wrist_place(&w, input.scale);
            let pos = button.moved(button.rot * DVec3::new(0.0, -BELOW_WRIST * input.scale, 0.0)).pos;
            return Some((WorldPose { pos, rot: button.rot }, WRIST_SCALE * input.scale));
        }
        // The window draws no rays; the headset always does.
        if input.draw_rays {
            return None;
        }
        let head = input.head;
        let pos = head.moved(head.rot * DVec3::new(0.0, WINDOW_UP, -WINDOW_AHEAD) * input.scale).pos;
        Some((WorldPose { pos, rot: head.rot }, WINDOW_SCALE * input.scale))
    }
}

impl Ui for FpsUi {
    fn frame(&mut self, input: &UiInput) -> UiOutput {
        let mut out = self.inner.as_mut().map(|u| u.frame(input)).unwrap_or_default();
        let fps = self.counter.frame(input.now);
        match (fps, Self::place(input)) {
            (Some(n), Some((pose, scale))) => {
                let mut lines = vec![format!("{n} fps")];
                let mut tones = vec![Tone::Plain];
                if self.lag_shown.load(Ordering::Relaxed)
                    && let Some(f) = self.lag.get()
                {
                    for (text, tone) in f.lines_at(input.now) {
                        lines.push(text);
                        tones.push(tone);
                    }
                }
                let spec = PanelSpec { lines, ..Default::default() };
                let p = self.label.get_or_insert_with(|| MenuPanel::new(spec.clone(), pose, scale));
                (p.spec, p.tones, p.pose, p.scale) = (spec, tones, pose, scale);
                out.overlays.push(p.overlay(None, None));
            }
            _ => self.label = None,
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::DQuat;
    use pe_seams::{Offset, Pos};

    fn ms(t: i64) -> HostTime {
        HostTime::from_millis(t)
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
            now,
            head: WorldPose { pos: Pos::ORIGIN.checked_add(Offset([0.0, 1.6, 0.0])).unwrap(), rot: DQuat::IDENTITY },
            scale: 1.0,
            rays: Vec::new(),
            toggled: false,
            wrist,
            draw_rays,
            view: None,
            turns: 0,
        }
    }

    #[test]
    fn the_label_shows_in_the_window_and_on_the_wrist_and_keeps_its_image() {
        // A readout of its own: the process's is written by any session test running alongside.
        static OFF: AtomicBool = AtomicBool::new(false);
        let mut ui = FpsUi::with_lag(None, Arc::default(), &OFF);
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

    /// The lag readout under the count (crate::lag): its lines while it is on and figures have come, coloured; off,
    /// only the count. The label's image stays the same while the figures do.
    #[test]
    fn the_lag_readout_shows_under_the_count_while_it_is_on() {
        static ON: AtomicBool = AtomicBool::new(true);
        let readout = Arc::new(crate::lag::LagReadout::default());
        let mut ui = FpsUi::with_lag(None, readout.clone(), &ON);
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
