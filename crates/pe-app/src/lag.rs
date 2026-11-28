//! The lag readout (v0.1.1, @ticket:primordial-engine/v0-1-1-lag-indicator-with-mspt-tps-ticks-behind-i; app.md 4.1):
//! how far behind this member's game is, under the frame-rate label ([`crate::fps`]), on the wrist in VR and at the
//! top of the window. Display only. Once a second the simulation thread samples:
//!
//! - **TPS**: frames the shown world advanced in the last second (the published view's frame, S5). A rollback's
//!   re-steps don't count, and a member that can't keep up shows fewer than the world's rate.
//! - **MSPT**: the mean simulation tick's work over the last second, re-simulation included.
//! - **Sim busy**: the share of the last second the simulation thread spent in its ticks (@coordinator-opus, after
//!   @xr-eng's read of the stress test, where MSPT rose from 0.8 to 26 ms while TPS stayed 60): how close it is to
//!   falling behind before TPS shows it.
//! - **Ticks behind**: the present + 1 less the shown frame, the same lag as the status line's "Behind by"
//!   ([`crate::slow`]), in ticks.
//! - **Input delay**: stamp-ahead's lead (app.md 3.2), in ms: how far ahead of the present this member's inputs are
//!   stamped, so how long after a move the shown world takes it.
//! - **Unconfirmed**: the present less the newest final cut's frame, in seconds: how long an action takes to be final.
//!   Shown only past [`UNCONFIRMED_SHOWN_S`].
//!
//! Each value is coloured by how good it is ([`LagFigures::lines`]): green, yellow, red, the user's thresholds. TPS
//! and MSPT scale with the world's rate (@coordinator-opus); at 60 Hz they are the item's numbers. It is on by default; the Settings page's button and the console's `lag on|off` switch it
//! ([`shown`]), and off leaves the frame-rate label alone.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use pe_render::menu::Tone;
use pe_seams::HostTime;

/// How often the figures are renewed.
const PERIOD_S: f64 = 1.0;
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
        let mut l = vec![
            (format!("{:.0} TPS", self.tps), tps),
            (format!("{:.1} MSPT", self.mspt), mspt),
            (format!("sim busy {:.0}%", self.busy_pct), busy),
            (format!("{} {} behind", self.behind, if self.behind == 1 { "tick" } else { "ticks" }), behind),
            (format!("input delay {:.0} ms", self.input_delay_ms), delay),
        ];
        if self.unconfirmed_s > UNCONFIRMED_SHOWN_S {
            let t = if self.unconfirmed_s <= UNCONFIRMED_RED_S { Tone::Fair } else { Tone::Bad };
            l.push((format!("unconfirmed {:.1} s", self.unconfirmed_s), t));
        }
        l
    }
}

/// The simulation thread's side: one call per tick, figures once a second.
#[derive(Clone, Debug, Default)]
pub struct LagSampler {
    /// When the current second began, and the shown frame then.
    since: Option<(HostTime, u64)>,
    ticks: u32,
    tick_ns: u64,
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
        self.ticks += 1;
        self.tick_ns += m.tick_ns;
        let span = m.now.secs_since(since);
        if span < PERIOD_S {
            return None;
        }
        let rate = f64::from(m.rate_hz.max(1));
        let f = LagFigures {
            rate_hz: m.rate_hz,
            tps: m.shown.saturating_sub(shown_then) as f64 / span,
            mspt: self.tick_ns as f64 / f64::from(self.ticks.max(1)) / 1e6,
            busy_pct: (self.tick_ns as f64 / 1e9 / span * 100.0).min(100.0),
            behind: (m.present + 1).saturating_sub(m.shown),
            input_delay_ms: m.lead as f64 * 1000.0 / rate,
            unconfirmed_s: m.final_frame.map_or(0.0, |f| m.present.saturating_sub(f) as f64 / rate),
        };
        (self.since, self.ticks, self.tick_ns) = (Some((m.now, m.shown)), 0, 0);
        Some(f)
    }
}

/// The figures, written by the simulation thread and read by the UI each frame.
#[derive(Debug, Default)]
pub struct LagReadout(Mutex<Option<LagFigures>>);

impl LagReadout {
    pub fn set(&self, f: Option<LagFigures>) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = f;
    }

    pub fn get(&self) -> Option<LagFigures> {
        *self.0.lock().unwrap_or_else(|e| e.into_inner())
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
        LagFigures { rate_hz: 60, tps, mspt, busy_pct: busy, behind, input_delay_ms: delay, unconfirmed_s: unconfirmed }
    }

    fn tones(f: &LagFigures) -> Vec<Tone> {
        f.lines().into_iter().map(|l| l.1).collect()
    }

    /// The user's thresholds at 60 Hz (the item's table), at and around each edge.
    #[test]
    fn each_value_is_green_yellow_or_red_by_the_item_s_thresholds() {
        use Tone::*;
        assert_eq!(tones(&figures(60.0, 4.0, 24.0, 2, 33.0, 0.3)), vec![Good; 5]);
        assert_eq!(tones(&figures(58.0, 9.9, 59.9, 6, 50.0, 2.0)), vec![Good; 5], "the green edges");
        assert_eq!(tones(&figures(57.0, 10.0, 60.0, 7, 51.0, 2.1)), vec![Fair; 6]);
        assert_eq!(tones(&figures(50.0, 16.6, 85.0, 30, 150.0, 10.0)), vec![Fair; 6], "the yellow edges");
        assert_eq!(tones(&figures(49.0, 16.8, 85.1, 31, 151.0, 10.1)), vec![Bad; 6]);
        let l = figures(60.0, 4.04, 24.4, 1, 33.3, 3.44).lines();
        let text: Vec<&str> = l.iter().map(|x| x.0.as_str()).collect();
        assert_eq!(
            text,
            ["60 TPS", "4.0 MSPT", "sim busy 24%", "1 tick behind", "input delay 33 ms", "unconfirmed 3.4 s"]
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

    /// The sampler, over a scripted run at 60 Hz: the shown frame advances 55 frames in a second, ticks of 3 ms and
    /// 5 ms, 4 frames behind, a 2-frame lead, the final cut 3 s back. Nothing in the first second.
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
            last =
                s.tick(m(at(i as i64 * 1000 / 60), 1000 + i * 55 / 60, if i % 2 == 0 { 5_000_000 } else { 3_000_000 }));
            if i < 60 {
                assert_eq!(last, None, "tick {i}");
            }
        }
        let f = last.expect("a second's figures");
        assert!((f.tps - 55.0).abs() < 1e-9, "{f:?}");
        assert!((f.mspt - 4.0).abs() < 0.05, "the mean of 61 ticks of 3 and 5 ms: {f:?}");
        assert!((f.busy_pct - 24.3).abs() < 0.05, "243 ms of ticks in the second: {f:?}");
        assert_eq!(f.behind, 4);
        assert!((f.input_delay_ms - 33.333).abs() < 0.01 && (f.unconfirmed_s - 3.0).abs() < 1e-9, "{f:?}");
        // The next second starts afresh: a stalled view reads 0 TPS.
        for i in 61..=120 {
            last = s.tick(m(at(i * 1000 / 60), 1055, 1_000_000));
        }
        let f = last.expect("the next second's");
        assert_eq!(f.tps, 0.0);
        assert!((f.mspt - 1.0).abs() < 1e-9);
        assert!((f.busy_pct - 6.0).abs() < 1e-9, "60 ticks of 1 ms");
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
