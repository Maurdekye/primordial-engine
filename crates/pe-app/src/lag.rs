//! The lag readout (v0.1.1, @ticket:primordial-engine/v0-1-1-lag-indicator-with-mspt-tps-ticks-behind-i; app.md 4.1):
//! how far behind this member's game is, under the frame-rate label ([`crate::fps`]), on the wrist in VR and at the
//! top of the window. Display only. Once a second the simulation thread samples:
//!
//! - **TPS**: frames the shown world advanced in the last second (the published view's frame, S5). A rollback's
//!   re-steps don't count, and a member that can't keep up shows fewer than the world's rate.
//! - **MSPT**: milliseconds per game tick, the user's term: the last second's simulation work, re-simulation included,
//!   over the frames the shown world advanced (at least one), so the loop's idle passes don't dilute it (@coordinator-
//!   opus's ruling on @engine-architect's M2).
//! - **Sim busy**: the share of the last second the simulation thread spent in its ticks (@coordinator-opus, after
//!   @xr-eng's read of the stress test, where MSPT rose from 0.8 to 26 ms while TPS stayed 60): how close it is to
//!   falling behind before TPS shows it.
//! - **Ticks behind**: the present + 1 less the shown frame, the same lag as the status line's "Behind by"
//!   ([`crate::slow`]), in ticks.
//! - **Input delay**: stamp-ahead's lead (app.md 3.2), in ms: how far ahead of the present this member's inputs are
//!   stamped, so how long after a move the shown world takes it.
//! - **Unconfirmed**: the present less the newest final cut's frame, in seconds: how long an action takes to be final.
//!   Before any cut is final, from the frame the session started or was joined at, so a session stuck from its start
//!   shows it too. Shown only past [`UNCONFIRMED_SHOWN_S`].
//!
//! Figures older than [`STALE_AFTER_S`] mean the simulation thread stopped ticking: the readout says "sim stalled
//! N s" in red instead (@engine-architect's M1). A session's figures are taken down when its simulation ends, so a
//! session change shows no stall. A bad value ends in " !", so it reads without the colour (@gnosarium-ux).
//!
//! Each value is coloured by how good it is ([`LagFigures::lines`]): green, yellow, red, the user's thresholds. TPS
//! and MSPT scale with the world's rate (@coordinator-opus); at 60 Hz they are the item's numbers. It is on by default; the Debug
//! views page's button (Settings) and the console's `lag on|off` switch it ([`shown`]), and off leaves the frame-rate label alone.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use pe_render::menu::Tone;
use pe_seams::HostTime;

/// How often the figures are renewed.
const PERIOD_S: f64 = 1.0;
/// Figures this old mean the simulation stopped ticking.
pub const STALE_AFTER_S: f64 = 2.0 * PERIOD_S;
/// Unconfirmed time is shown only past this, yellow up to [`UNCONFIRMED_RED_S`], red beyond.
pub const UNCONFIRMED_SHOWN_S: f64 = 2.0;
pub const UNCONFIRMED_RED_S: f64 = 10.0;
/// TPS: green from this fraction of the world's rate (58 of 60), red below [`TPS_RED`] (50 of 60).
const TPS_GREEN: f64 = 58.0 / 60.0;
const TPS_RED: f64 = 50.0 / 60.0;
/// MSPT: green under this fraction of a frame period (10 ms of 16.7), red past one period.
const MSPT_GREEN: f64 = 0.6;
/// Ticks behind: green up to this, yellow up to [`BEHIND_YELLOW`], red past it.
const BEHIND_GREEN: u64 = 6;
const BEHIND_YELLOW: u64 = 30;
/// Input delay, ms: green up to this, yellow up to [`DELAY_YELLOW_MS`], red past it.
const DELAY_GREEN_MS: f64 = 50.0;
const DELAY_YELLOW_MS: f64 = 150.0;
/// Sim busy, percent: green under this, yellow up to [`BUSY_YELLOW`], red past it.
const BUSY_GREEN: f64 = 60.0;
const BUSY_YELLOW: f64 = 85.0;

/// One second's figures.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LagFigures {
    /// When they were taken.
    pub at: HostTime,
    pub rate_hz: u32,
    pub tps: f64,
    pub mspt: f64,
    /// Percent of the second spent in ticks.
    pub busy_pct: f64,
    pub behind: u64,
    pub input_delay_ms: f64,
    pub unconfirmed_s: f64,
}

impl LagFigures {
    /// The readout's lines, each with its colour.
    pub fn lines(&self) -> Vec<(String, Tone)> {
        let rate = f64::from(self.rate_hz.max(1));
        let period_ms = 1000.0 / rate;
        let tps = if self.tps >= TPS_GREEN * rate - 1e-9 {
            Tone::Good
        } else if self.tps >= TPS_RED * rate - 1e-9 {
            Tone::Fair
        } else {
            Tone::Bad
        };
        // The edges are exact at 60 Hz (10 ms, 16.7 ms), whatever the float rounding of a period.
        let mspt = if self.mspt < MSPT_GREEN * period_ms - 1e-9 {
            Tone::Good
        } else if self.mspt <= period_ms + 1e-9 {
            Tone::Fair
        } else {
            Tone::Bad
        };
        let busy = if self.busy_pct < BUSY_GREEN {
            Tone::Good
        } else if self.busy_pct <= BUSY_YELLOW {
            Tone::Fair
        } else {
            Tone::Bad
        };
        let behind = match self.behind {
            b if b <= BEHIND_GREEN => Tone::Good,
            b if b <= BEHIND_YELLOW => Tone::Fair,
            _ => Tone::Bad,
        };
        let delay = if self.input_delay_ms <= DELAY_GREEN_MS {
            Tone::Good
        } else if self.input_delay_ms <= DELAY_YELLOW_MS {
            Tone::Fair
        } else {
            Tone::Bad
        };
        let line = |text: String, t: Tone| (if t == Tone::Bad { format!("{text} !") } else { text }, t);
        let mut l = vec![
            line(format!("{:.0} TPS", self.tps), tps),
            line(format!("{:.1} MSPT", self.mspt), mspt),
            line(format!("{:.0}% sim busy", self.busy_pct), busy),
            line(format!("{} {} behind", self.behind, if self.behind == 1 { "tick" } else { "ticks" }), behind),
            line(format!("{:.0} ms input delay", self.input_delay_ms), delay),
        ];
        if self.unconfirmed_s > UNCONFIRMED_SHOWN_S {
            let t = if self.unconfirmed_s <= UNCONFIRMED_RED_S { Tone::Fair } else { Tone::Bad };
            l.push(line(format!("{:.1} s unconfirmed", self.unconfirmed_s), t));
        }
        l
    }

    /// The readout's lines at `now`: [`LagFigures::lines`], or once the figures are older than [`STALE_AFTER_S`], one
    /// red line saying for how long the simulation hasn't ticked.
    pub fn lines_at(&self, now: HostTime) -> Vec<(String, Tone)> {
        let age = now.secs_since(self.at);
        if age > STALE_AFTER_S {
            // The figures came at the end of the last tick that wrote them, a second after the one before.
            vec![(format!("sim stalled {age:.0} s !"), Tone::Bad)]
        } else {
            self.lines()
        }
    }
}

/// The simulation thread's side: one call per tick, figures once a second.
#[derive(Clone, Debug, Default)]
pub struct LagSampler {
    /// When the current second began, and the shown frame then.
    since: Option<(HostTime, u64)>,
    tick_ns: u64,
    /// The present frame at the first tick: the session's start or join, unconfirmed's origin before any final cut.
    start: Option<u64>,
}

/// One tick's measures, at its end.
#[derive(Clone, Copy, Debug)]
pub struct TickMeasures {
    pub now: HostTime,
    pub rate_hz: u32,
    /// The present frame and the published view's.
    pub present: u64,
    pub shown: u64,
    /// This tick's work.
    pub tick_ns: u64,
    /// Stamp-ahead's lead, in frames.
    pub lead: u64,
    /// The newest final cut's frame, if any.
    pub final_frame: Option<u64>,
}

impl LagSampler {
    /// A tick ended: the figures to show, once a second (`None` otherwise, and in the first second).
    pub fn tick(&mut self, m: TickMeasures) -> Option<LagFigures> {
        let (since, shown_then) = *self.since.get_or_insert((m.now, m.shown));
        let start = *self.start.get_or_insert(m.present);
        self.tick_ns += m.tick_ns;
        let span = m.now.secs_since(since);
        if span < PERIOD_S {
            return None;
        }
        let rate = f64::from(m.rate_hz.max(1));
        let frames = m.shown.saturating_sub(shown_then);
        let f = LagFigures {
            at: m.now,
            rate_hz: m.rate_hz,
            tps: frames as f64 / span,
            mspt: self.tick_ns as f64 / frames.max(1) as f64 / 1e6,
            busy_pct: (self.tick_ns as f64 / 1e9 / span * 100.0).min(100.0),
            behind: (m.present + 1).saturating_sub(m.shown),
            input_delay_ms: m.lead as f64 * 1000.0 / rate,
            unconfirmed_s: m.present.saturating_sub(m.final_frame.unwrap_or(start)) as f64 / rate,
        };
        (self.since, self.tick_ns) = (Some((m.now, m.shown)), 0);
        Some(f)
    }
}

/// The figures, written by the simulation thread and read by the UI each frame, with the generation of the
/// simulation that wrote them ([`LagSink`]), and the frame signatures' rows under them ([`crate::desync::rows`]).
#[derive(Debug, Default)]
pub struct LagReadout(Mutex<(u64, Option<LagFigures>, Rows)>);

/// The readout's rows under the figures: each line and its tone.
pub type Rows = Vec<(String, Tone)>;

impl LagReadout {
    pub fn set(&self, f: Option<LagFigures>) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).1 = f;
    }

    pub fn get(&self) -> Option<LagFigures> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).1
    }

    /// The pairs' rows (M2 F2, C3): shown under the figures while they are.
    pub fn rows(&self) -> Rows {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).2.clone()
    }
}

/// A simulation's end of the readout: its sampler, and the readout it writes. Made at each session's start, it
/// takes the readout over; dropped with its simulation, it takes its figures down, unless a newer one took over.
#[derive(Debug)]
pub struct LagSink {
    readout: Arc<LagReadout>,
    generation: u64,
    sampler: LagSampler,
}

impl LagSink {
    pub fn new(readout: Arc<LagReadout>) -> LagSink {
        let generation = {
            let mut g = readout.0.lock().unwrap_or_else(|e| e.into_inner());
            *g = (g.0 + 1, None, Vec::new());
            g.0
        };
        LagSink { readout, generation, sampler: LagSampler::default() }
    }

    /// The pairs' rows ([`crate::desync`]), once a second.
    pub fn set_rows(&self, rows: Rows) {
        let mut g = self.readout.0.lock().unwrap_or_else(|e| e.into_inner());
        if g.0 == self.generation {
            g.2 = rows;
        }
    }

    /// A tick ended ([`LagSampler::tick`]): its figures go up once a second.
    pub fn tick(&mut self, m: TickMeasures) {
        if let Some(f) = self.sampler.tick(m) {
            let mut g = self.readout.0.lock().unwrap_or_else(|e| e.into_inner());
            if g.0 == self.generation {
                g.1 = Some(f);
            }
        }
    }
}

impl Drop for LagSink {
    fn drop(&mut self) {
        let mut g = self.readout.0.lock().unwrap_or_else(|e| e.into_inner());
        if g.0 == self.generation {
            g.1 = None;
            g.2.clear();
        }
    }
}

/// The process's readout: each session's simulation writes it ([`crate::sim::Sim::with_lag`]), the frame-rate label
/// shows it.
pub fn readout() -> Arc<LagReadout> {
    static READOUT: OnceLock<Arc<LagReadout>> = OnceLock::new();
    READOUT.get_or_init(Arc::default).clone()
}

/// Whether the readout is shown: on by default.
pub fn shown() -> &'static AtomicBool {
    static SHOWN: AtomicBool = AtomicBool::new(true);
    &SHOWN
}

/// Switch the readout, saying so.
pub fn set_shown(on: bool) -> String {
    set(shown(), on)
}

fn set(flag: &AtomicBool, on: bool) -> String {
    flag.store(on, Ordering::Relaxed);
    if on { "Lag readout on".into() } else { "Lag readout off".into() }
}

/// The console's `lag on|off`: `None` if the line isn't it; otherwise what to say, or why it is refused.
pub fn on_command(line: &str) -> Option<Result<String, String>> {
    command(line, shown())
}

fn command(line: &str, flag: &AtomicBool) -> Option<Result<String, String>> {
    let mut w = line.split_whitespace();
    if w.next()? != "lag" {
        return None;
    }
    Some(match (w.next(), w.next()) {
        (Some("on"), None) => Ok(set(flag, true)),
        (Some("off"), None) => Ok(set(flag, false)),
        _ => {
            Err("`lag` takes `on` (TPS, MSPT, ticks behind, input delay under the frame rate, the default) or `off`"
                .into())
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(ms: i64) -> HostTime {
        HostTime::from_millis(ms)
    }

    fn figures(tps: f64, mspt: f64, busy: f64, behind: u64, delay: f64, unconfirmed: f64) -> LagFigures {
        LagFigures {
            at: at(0),
            rate_hz: 60,
            tps,
            mspt,
            busy_pct: busy,
            behind,
            input_delay_ms: delay,
            unconfirmed_s: unconfirmed,
        }
    }

    fn tones(f: &LagFigures) -> Vec<Tone> {
        f.lines().into_iter().map(|l| l.1).collect()
    }

    fn texts(l: &[(String, Tone)]) -> Vec<&str> {
        l.iter().map(|x| x.0.as_str()).collect()
    }

    /// The user's thresholds at 60 Hz (the item's table), at and around each edge. Value first on every line, and a
    /// bad one ends in " !" (@gnosarium-ux's L3, L4).
    #[test]
    fn each_value_is_green_yellow_or_red_by_the_item_s_thresholds() {
        use Tone::*;
        assert_eq!(tones(&figures(60.0, 4.0, 24.0, 2, 33.0, 0.3)), vec![Good; 5]);
        assert_eq!(tones(&figures(58.0, 9.9, 59.9, 6, 50.0, 2.0)), vec![Good; 5], "the green edges");
        assert_eq!(tones(&figures(57.0, 10.0, 60.0, 7, 51.0, 2.1)), vec![Fair; 6]);
        assert_eq!(tones(&figures(50.0, 16.6, 85.0, 30, 150.0, 10.0)), vec![Fair; 6], "the yellow edges");
        assert_eq!(tones(&figures(49.0, 16.8, 85.1, 31, 151.0, 10.1)), vec![Bad; 6]);
        let l = figures(60.0, 4.04, 24.4, 1, 33.3, 3.44).lines();
        assert_eq!(
            texts(&l),
            ["60 TPS", "4.0 MSPT", "24% sim busy", "1 tick behind", "33 ms input delay", "3.4 s unconfirmed"]
        );
        let bad = figures(45.0, 26.0, 97.0, 41, 230.0, 12.5).lines();
        assert_eq!(
            texts(&bad),
            [
                "45 TPS !",
                "26.0 MSPT !",
                "97% sim busy !",
                "41 ticks behind !",
                "230 ms input delay !",
                "12.5 s unconfirmed !"
            ]
        );
    }

    /// TPS and MSPT scale with the world's rate (@coordinator-opus): at 30 Hz, 29 TPS and 19 ms are
    /// green, 26 TPS yellow, 34 ms red.
    #[test]
    fn tps_and_mspt_scale_with_the_world_s_rate() {
        let at30 = |tps, mspt| LagFigures { rate_hz: 30, ..figures(tps, mspt, 0.0, 0, 0.0, 0.0) };
        assert_eq!(tones(&at30(29.0, 19.0))[..2], [Tone::Good, Tone::Good]);
        assert_eq!(tones(&at30(26.0, 30.0))[..2], [Tone::Fair, Tone::Fair]);
        assert_eq!(tones(&at30(24.0, 34.0))[..2], [Tone::Bad, Tone::Bad]);
    }

    /// Figures older than STALE_AFTER_S: the simulation stopped ticking, and the readout says so in red
    /// (@engine-architect's M1).
    #[test]
    fn old_figures_say_the_simulation_stalled() {
        let f = LagFigures { at: at(10_000), ..figures(60.0, 4.0, 24.0, 2, 33.0, 0.3) };
        assert_eq!(f.lines_at(at(11_500)), f.lines(), "fresh: the figures");
        assert_eq!(f.lines_at(at(12_000)), f.lines(), "at the edge: still the figures");
        assert_eq!(f.lines_at(at(13_400)), vec![("sim stalled 3 s !".to_string(), Tone::Bad)]);
    }

    /// The sampler, over a scripted run at 60 Hz: the shown frame advances 55 frames in a second, ticks of 3 ms and
    /// 5 ms, 4 frames behind, a 2-frame lead, the final cut 3 s back. Nothing in the first second. MSPT is the
    /// second's work over the frames advanced (@coordinator-opus's ruling on @engine-architect's M2).
    #[test]
    fn the_sampler_gives_a_second_s_figures() {
        let mut s = LagSampler::default();
        let m = |now, shown, tick_ns| TickMeasures {
            now,
            rate_hz: 60,
            present: shown + 3,
            shown,
            tick_ns,
            lead: 2,
            final_frame: Some(shown + 3 - 180),
        };
        assert_eq!(s.tick(m(at(0), 1000, 3_000_000)), None);
        let mut last = None;
        for i in 1..=60u64 {
            let ns = if i % 2 == 0 { 5_000_000 } else { 3_000_000 };
            last = s.tick(m(at(i as i64 * 1000 / 60), 1000 + i * 55 / 60, ns));
            if i < 60 {
                assert_eq!(last, None, "tick {i}");
            }
        }
        let f = last.expect("a second's figures");
        assert_eq!(f.at, at(1000));
        assert!((f.tps - 55.0).abs() < 1e-9, "{f:?}");
        assert!((f.mspt - 243.0 / 55.0).abs() < 1e-9, "243 ms of work over 55 frames: {f:?}");
        assert!((f.busy_pct - 24.3).abs() < 1e-9, "243 ms of ticks in the second: {f:?}");
        assert_eq!(f.behind, 4);
        assert!((f.input_delay_ms - 33.333).abs() < 0.01 && (f.unconfirmed_s - 3.0).abs() < 1e-9, "{f:?}");
        // The next second starts afresh: a stalled view reads 0 TPS, and its work counts over one frame.
        for i in 61..=120 {
            last = s.tick(m(at(i * 1000 / 60), 1055, 1_000_000));
        }
        let f = last.expect("the next second's");
        assert_eq!(f.tps, 0.0);
        assert!((f.mspt - 60.0).abs() < 1e-9 && (f.busy_pct - 6.0).abs() < 1e-9, "{f:?}");
    }

    /// No cut final yet: unconfirmed counts from the session's first frame here (@engine-architect's L1), so a session
    /// stuck from its start shows it.
    #[test]
    fn before_any_final_cut_unconfirmed_counts_from_the_start() {
        let mut s = LagSampler::default();
        let m = |ms: i64, present: u64| TickMeasures {
            now: at(ms),
            rate_hz: 60,
            present,
            shown: present,
            tick_ns: 1_000_000,
            lead: 0,
            final_frame: None,
        };
        assert_eq!(s.tick(m(0, 500)), None);
        let f = s.tick(m(3000, 680)).expect("figures");
        assert!((f.unconfirmed_s - 3.0).abs() < 1e-9, "{f:?}");
        assert_eq!(f.lines().last().map(|l| l.0.clone()), Some("3.0 s unconfirmed".to_string()));
    }

    /// Each session's sink takes the readout over and takes its figures down at its end; an older session's end
    /// leaves a newer one's figures up.
    #[test]
    fn a_session_s_figures_come_down_with_it() {
        let readout = Arc::new(LagReadout::default());
        let m = |ms: i64| TickMeasures {
            now: at(ms),
            rate_hz: 60,
            present: 100,
            shown: 100,
            tick_ns: 1_000_000,
            lead: 0,
            final_frame: Some(100),
        };
        let mut old = LagSink::new(readout.clone());
        old.tick(m(0));
        old.tick(m(1000));
        assert!(readout.get().is_some());
        drop(old);
        assert_eq!(readout.get(), None, "the session ended");
        let mut a = LagSink::new(readout.clone());
        let mut b = LagSink::new(readout.clone());
        a.tick(m(0));
        a.tick(m(1000));
        assert_eq!(readout.get(), None, "the older sink no longer writes");
        b.tick(m(0));
        b.tick(m(1000));
        drop(a);
        assert!(readout.get().is_some(), "the older sink's end leaves the newer one's figures");
        drop(b);
        assert_eq!(readout.get(), None);
    }

    /// The console's `lag on|off` switches it (a flag of the test's own, so the process's isn't
    /// touched while other tests run).
    #[test]
    fn the_console_switches_it() {
        static FLAG: AtomicBool = AtomicBool::new(true);
        assert_eq!(command("lagging", &FLAG), None);
        assert_eq!(command("spawn box", &FLAG), None);
        assert!(command("lag maybe", &FLAG).is_some_and(|r| r.is_err()));
        assert!(command("lag on off", &FLAG).is_some_and(|r| r.is_err()));
        assert_eq!(command("lag off", &FLAG), Some(Ok("Lag readout off".into())));
        assert!(!FLAG.load(Ordering::Relaxed));
        assert_eq!(command(" lag  on ", &FLAG), Some(Ok("Lag readout on".into())));
        assert!(FLAG.load(Ordering::Relaxed));
    }
}
