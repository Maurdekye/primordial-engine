//! B: the local simulation runs at the moment the headset shows (app.md 3, render.md 7;
//! @item:primordial-engine/vr-run-the-local-simulation-at-the-moment-the-he; the user 2026-11-19).
//!
//! The XR thread records each drawn frame's predicted display time ([`DisplayLead::record`]): pe-xr has located the
//! hands for that moment and put them in the hand ring before the frame is drawn, so the newest one is the newest hand
//! sample's time. The simulation thread runs its shown present up to the last frame that ends at or before it, less
//! the `delay` setting ([`shown_target`]): stamps, hand samples and the replica's target move there, while agreement
//! stays on the group clock. Every hand the simulation reads then lies inside the ring, interpolated and never
//! extrapolated, so no pose of this member's is a forecast of ours, only the runtime's own
//! (@item:primordial-engine/remove-the-hand-pose-lookahead-and-avoid-solo-ro; the user 2026-11-27). The display draws
//! the moment the headset shows, which lies up to about a simulation period and a display period past the newest view:
//! the display layer extrapolates there and counts it (render.md 7).
//!
//! Without an XR session nothing is recorded and the shown present is the present.
//!
//! **Optional, on by default** (the user, 2026-12-21: "also enable the vr sim-ahead by defsult", after the 2026-12-09
//! trial with it off: "lets make it optional and turn it off for now, i want to see if the delay is a problem for
//! gameplay"; @ticket:primordial-engine/vr-simulate-ahead-shown-present-becomes-an-optio).
//! [`simulate_ahead`] is the switch: the dash's Settings page, the console's `ahead on|off` and `--simulate-ahead`
//! set it. Off, VR draws by render.md 7's Present rule: the sink records no lead, so the shown present is the present,
//! as on the desktop, and the world is drawn at the engine's present while the head and hands keep the runtime's
//! predicted display time. On, it is B as above. The VR sink reads the switch each drawn frame, so it takes effect at
//! once; a local setting, never in the session's consensus.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use pe_seams::HostTime;

/// The switch for B: whether VR simulates ahead to the moment the headset shows. On by default (the user, 2026-12-21;
/// off from 2026-12-09 as their trial).
pub fn simulate_ahead() -> &'static AtomicBool {
    static ON: AtomicBool = AtomicBool::new(true);
    &ON
}

/// Sets [`simulate_ahead`] and says what it is now, as the dash and the console show it.
pub fn set_simulate_ahead(on: bool) -> String {
    simulate_ahead().store(on, Ordering::Relaxed);
    if on {
        "Simulate ahead on: in VR the world runs to the moment the headset shows".into()
    } else {
        "Simulate ahead off: in VR the world is drawn at the present".into()
    }
}

/// The console's `ahead on|off`: `None` if the line isn't it; otherwise what to say, or why it is refused.
pub fn on_command(line: &str) -> Option<Result<String, String>> {
    let rest = line.trim().strip_prefix("ahead")?;
    if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
        return None;
    }
    Some(match rest.trim() {
        "on" => Ok(set_simulate_ahead(true)),
        "off" => Ok(set_simulate_ahead(false)),
        "" => Ok(format!("Simulate ahead is {}", if simulate_ahead().load(Ordering::Relaxed) { "on" } else { "off" })),
        other => Err(format!("ahead takes on or off, not {other:?}")),
    })
}

/// How long the display lead's window reaches back.
pub const WINDOW: Duration = Duration::from_secs(2);

/// The display lead the XR thread measures, for the simulation thread's shown present. Written about 144 times a
/// second, read once a simulation tick.
#[derive(Debug, Default)]
pub struct DisplayLead {
    samples: Mutex<VecDeque<(HostTime, i64)>>,
}

/// The host time the shown present may reach: the newest predicted display time less `delay`. A frame `f` is inside
/// it when its end, `f + 1`'s first nanosecond, is at or before it.
pub fn shown_target(newest: HostTime, delay: Duration) -> HostTime {
    HostTime(newest.0.saturating_sub(i64::try_from(delay.as_nanos()).unwrap_or(i64::MAX)))
}

impl DisplayLead {
    /// Forgets every lead, so the shown present falls back to the present at once rather than after [`WINDOW`]: the
    /// VR sink calls it when [`simulate_ahead`] goes off.
    pub fn clear(&self) {
        if let Ok(mut s) = self.samples.lock() {
            s.clear();
        }
    }

    /// One drawn frame's lead at `now`, in nanoseconds. Samples older than [`WINDOW`] go.
    pub fn record(&self, now: HostTime, lead_ns: i64) {
        let Ok(mut s) = self.samples.lock() else { return };
        s.push_back((now, lead_ns.max(0)));
        let oldest = now.0.saturating_sub(window_ns());
        while s.front().is_some_and(|&(t, _)| t.0 < oldest) {
            s.pop_front();
        }
    }

    /// The 95th percentile of the leads within [`WINDOW`] of `now`, in nanoseconds: `None` with none (no XR session
    /// drawing, or none for that long), so the shown present falls back to the present.
    pub fn p95(&self, now: HostTime) -> Option<i64> {
        let s = self.samples.lock().ok()?;
        let oldest = now.0.saturating_sub(window_ns());
        let mut leads: Vec<i64> = s.iter().filter(|&&(t, _)| t.0 >= oldest).map(|&(_, l)| l).collect();
        if leads.is_empty() {
            return None;
        }
        leads.sort_unstable();
        Some(leads[(leads.len() * 95 / 100).min(leads.len() - 1)])
    }

    /// The newest predicted display time recorded within [`WINDOW`] of `now` (the newest hand sample's time), never
    /// more than [`DisplayLead::p95`] plus [`SPIKE_SLACK_NS`] past `now`, nor [`MAX_LEAD_NS`] (the p95 is the largest
    /// sample while the window holds fewer than 20, so on a resume it alone can't catch a first outlier): `None` with
    /// none, so the shown present falls back to the present. The cap (@coordinator-opus's ruling on @engine-architect's
    /// L1) keeps one outlier, such as a display time 200 ms out after a stall or a resume, from moving the shown
    /// present, which never steps back and would hold that far ahead, own stamps with it, until the present caught up.
    /// Under the cap the hands read are still inside the ring (the newest sample is past it).
    pub fn newest(&self, now: HostTime) -> Option<HostTime> {
        let cap = now.0.saturating_add(self.p95(now)?.saturating_add(SPIKE_SLACK_NS).min(MAX_LEAD_NS));
        let s = self.samples.lock().ok()?;
        let oldest = now.0.saturating_sub(window_ns());
        s.iter()
            .filter(|&&(t, _)| t.0 >= oldest)
            .map(|&(t, l)| t.0.saturating_add(l))
            .max()
            .map(|t| HostTime(t.min(cap)))
    }
}

/// How far past the leads' 95th percentile [`DisplayLead::newest`] may reach: one display period at the slowest rate
/// a headset runs (72 Hz), since `now` can be up to a display period past the newest record.
pub const SPIKE_SLACK_NS: i64 = 1_000_000_000 / 72;

/// The furthest past `now` [`DisplayLead::newest`] ever reaches, whatever the leads: above any runtime's photon lead
/// [I: SteamVR and Oculus ~40-50 ms, WiVRn's streamed lead under 100 ms]. A lead past it only runs the shown present
/// less far ahead; the hands read stay inside the ring.
pub const MAX_LEAD_NS: i64 = 150_000_000;

fn window_ns() -> i64 {
    i64::try_from(WINDOW.as_nanos()).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: i64 = 1_000_000;

    #[test]
    fn the_lead_is_the_window_s_95th_percentile_and_none_without_samples() {
        let lead = DisplayLead::default();
        assert_eq!(lead.p95(HostTime(0)), None);
        // 100 frames at 46 ms and five late ones at 80 ms: the percentile stays at 46.
        for k in 0..100 {
            lead.record(HostTime(k * 7 * MS), 46 * MS);
        }
        for k in 100..105 {
            lead.record(HostTime(k * 7 * MS), 80 * MS);
        }
        assert_eq!(lead.p95(HostTime(105 * 7 * MS)), Some(46 * MS));
        // More than 5% late ones move it.
        for k in 105..120 {
            lead.record(HostTime(k * 7 * MS), 80 * MS);
        }
        assert_eq!(lead.p95(HostTime(120 * 7 * MS)), Some(80 * MS));
        // Two seconds with no frame drawn (the headset off): none, so the present again.
        assert_eq!(lead.p95(HostTime(120 * 7 * MS + 2_001 * MS)), None);
    }

    #[test]
    fn the_newest_display_time_is_the_latest_recorded_less_the_delay() {
        let lead = DisplayLead::default();
        assert_eq!(lead.newest(HostTime(0)), None, "no headset");
        lead.record(HostTime(100 * MS), 46 * MS);
        // A falling lead: the newest moment never goes back.
        lead.record(HostTime(107 * MS), 5 * MS);
        assert_eq!(lead.newest(HostTime(107 * MS)), Some(HostTime(146 * MS)));
        lead.record(HostTime(150 * MS), 5 * MS);
        assert_eq!(lead.newest(HostTime(150 * MS)), Some(HostTime(155 * MS)));
        assert_eq!(shown_target(HostTime(155 * MS), Duration::from_millis(20)), HostTime(135 * MS));
        assert_eq!(lead.newest(HostTime(150 * MS + 2_001 * MS)), None, "the headset off");
    }

    /// L1: one display time 200 ms out (after a stall or a resume) among a steady 46 ms lead moves the newest only
    /// to the 95th percentile plus a slow display period past now, not 200 ms.
    #[test]
    fn one_lead_outlier_does_not_move_the_newest_display_time() {
        let lead = DisplayLead::default();
        let period = 7 * MS;
        for k in 0..100 {
            lead.record(HostTime(k * period), 46 * MS);
        }
        let now = HostTime(100 * period);
        lead.record(now, 200 * MS);
        let newest = lead.newest(now).expect("recorded");
        assert_eq!(newest, HostTime(now.0 + 46 * MS + SPIKE_SLACK_NS), "capped, not 200 ms out");
        // A steady lead is never capped: the newest is the last record's display time.
        let steady = DisplayLead::default();
        for k in 0..100 {
            steady.record(HostTime(k * period), 46 * MS);
        }
        assert_eq!(steady.newest(HostTime(99 * period + 3 * MS)), Some(HostTime(99 * period + 46 * MS)));
        // A resume after the window emptied: the first display time is the whole window (its own p95), 200 ms out.
        let resumed = DisplayLead::default();
        resumed.record(HostTime(0), 200 * MS);
        assert_eq!(resumed.newest(HostTime(0)), Some(HostTime(MAX_LEAD_NS)), "the absolute bound holds");
    }

    /// Switching simulate-ahead off forgets the leads at once, so the shown present is the present on the next tick
    /// rather than after the window.
    #[test]
    fn clearing_forgets_every_lead() {
        let lead = DisplayLead::default();
        lead.record(HostTime(0), 40 * MS);
        assert!(lead.newest(HostTime(0)).is_some());
        lead.clear();
        assert_eq!(lead.newest(HostTime(0)), None, "the shown present falls back to the present");
        assert_eq!(lead.p95(HostTime(0)), None);
    }

    /// The console's `ahead`: only its own word, and only on or off (these lines never change the switch, which the
    /// menu's test owns).
    #[test]
    fn the_console_command_reads_only_its_own_word() {
        assert_eq!(on_command("aheadx on"), None);
        assert_eq!(on_command("lag on"), None);
        assert!(matches!(on_command("ahead sideways"), Some(Err(_))));
        assert!(matches!(on_command("ahead"), Some(Ok(s)) if s.starts_with("Simulate ahead is ")));
    }
}
