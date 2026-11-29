//! The voice tier, per link (transport.md 3.7; the low-bitrate tier, @coordinator-opus 11-28: "per link, never one
//! encoder lowered for everyone").
//!
//! The app sends two encodings of the same voice: [`VoiceTier::Normal`] (about 24 kbit/s, one 20 ms frame per
//! packet) and [`VoiceTier::Low`] (about 12 kbit/s, three frames per packet). Each link takes only its own tier's
//! packets. The sender picks the tier from what it already sees: how much of the link's voice its queue drops (full,
//! or stale because the buffer gate or the voice guard held it). Nothing here changes what Protocol, Action, Pose or
//! Repair get: the tier only lowers what voice asks for.
//!
//! - **Down:** a 1 s window ([`T_TIER_WINDOW`]) in Normal with at least [`N_TIER_MIN`] packets offered and more than
//!   a fifth of them dropped moves the link to Low.
//! - **Up, by probing:** a link in Low that has carried voice (at least [`N_TIER_MIN`] packets offered per window)
//!   with nothing dropped for the probe wait moves to Normal for a trial. A trial that drops within
//!   [`T_PROBE_TRIAL`], or sees the voice guard close (3.7: the link's queue reached `D_voice_guard`), goes back to
//!   Low at once and waits [`T_PROBE_AFTER_FAIL`] before the next (coordinator ruling, 11-29: a thin link pays its
//!   probe's spike once, not through a ramp). A window counts toward the wait only if the link's queueing delay
//!   stayed under [`D_PROBE`], and windows without voice count neither way, so a quiet link never probes. The wait is
//!   back at [`T_PROBE_FIRST`] after [`T_STABLE`] in Normal, and after a drop to Low that wasn't a probe's.
//! - **The switch up loses nothing:** after a move to Normal the link still takes Low packets for [`T_LOW_GRACE`],
//!   one Low packet's span, so the frames of the Low packet that was being filled at the switch still go (the
//!   receiver drops the frames it then hears twice). A move down needs none: the first Low packet repeats the
//!   frames since the switch.
//! - **Start:** each link starts in [`TIER_START`] (Low), so a thin link never pays for the Normal tier's first
//!   trip; a healthy link is in Normal after the first probe wait of talking.

use std::time::Duration;

use pe_seams::HostTime;

/// Which encoding of the voice a link carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VoiceTier {
    /// The normal encoding: about 24 kbit/s, 20 ms packets.
    Normal,
    /// The low-bitrate tier: about 12 kbit/s, 60 ms packets.
    Low,
}

/// The tier every link starts in.
pub const TIER_START: VoiceTier = VoiceTier::Low;
/// The window over which a link's voice drops are judged.
pub const T_TIER_WINDOW: Duration = Duration::from_secs(1);
/// Packets offered in a window before it says anything (Normal offers 50 a second, Low about 17).
pub const N_TIER_MIN: u64 = 10;
/// The first wait, in Low with voice flowing and nothing dropped, before a probe up.
pub const T_PROBE_FIRST: Duration = Duration::from_secs(5);
/// A window in Low counts toward a probe only if the link's queueing delay (`srtt - base_rtt`) stayed under this
/// all through it: a link whose delay rises under the low tier's ~12 kbit/s has no room for twice that.
pub const D_PROBE: Duration = Duration::from_millis(15);
/// The wait after a failed probe (coordinator ruling, 11-29), and after each one that follows.
pub const T_PROBE_AFTER_FAIL: Duration = Duration::from_secs(80);
/// A probe that drops voice within this long has failed.
pub const T_PROBE_TRIAL: Duration = Duration::from_secs(2);
/// After a move to Normal, Low packets still go this long: one Low packet's 60 ms.
pub const T_LOW_GRACE: Duration = Duration::from_millis(60);
/// Time in Normal after which the probe wait is back at `T_PROBE_FIRST`.
pub const T_STABLE: Duration = Duration::from_secs(60);

/// One link's tier choice.
#[derive(Clone, Debug)]
pub struct TierChoice {
    tier: VoiceTier,
    /// When the link entered its tier.
    since: HostTime,
    /// The current probe wait.
    wait: Duration,
    /// Talking time in Low with nothing dropped, toward the wait.
    clean: Duration,
    window_start: HostTime,
    offered: u64,
    /// The link's dropped-voice count at the window's start.
    dropped_base: u64,
    /// The most queueing delay seen in the window.
    delay_max: Duration,
    /// Low packets still go until then (`T_LOW_GRACE`).
    low_until: HostTime,
    /// Tier changes so far.
    pub switches: u64,
    /// Probes that failed.
    pub failed_probes: u64,
}

impl TierChoice {
    /// A new link's choice; `dropped` is its dropped-voice count now.
    pub fn new(now: HostTime, dropped: u64) -> Self {
        Self {
            tier: TIER_START,
            since: now,
            wait: T_PROBE_FIRST,
            clean: Duration::ZERO,
            window_start: now,
            offered: 0,
            dropped_base: dropped,
            delay_max: Duration::ZERO,
            low_until: HostTime(i64::MIN),
            switches: 0,
            failed_probes: 0,
        }
    }

    pub fn tier(&self) -> VoiceTier {
        self.tier
    }

    /// Whether the link takes a packet of `tier` at `now`.
    pub fn takes(&self, tier: VoiceTier, now: HostTime) -> bool {
        tier == self.tier || (tier == VoiceTier::Low && now < self.low_until)
    }

    /// One packet the link takes was queued.
    pub fn on_offered(&mut self) {
        self.offered += 1;
    }

    /// Judges the window once it is over. `dropped` is the link's dropped-voice count (full and stale), and
    /// `guard_open` whether the voice guard lets voice out now. Returns the new tier when it changes.
    pub fn update(&mut self, now: HostTime, dropped: u64, guard_open: bool, delay: Duration) -> Option<VoiceTier> {
        self.delay_max = self.delay_max.max(delay);
        if self.tier == VoiceTier::Normal && self.switches > 0 && now < self.since.plus(T_PROBE_TRIAL) && !guard_open {
            // A probe whose own voice built a queue: back at once, before a whole window of it.
            self.failed_probes += 1;
            self.wait = T_PROBE_AFTER_FAIL;
            self.window_start = now;
            self.offered = 0;
            self.dropped_base = dropped;
            self.delay_max = Duration::ZERO;
            return Some(self.enter(now, VoiceTier::Low));
        }
        if now < self.window_start.plus(T_TIER_WINDOW) {
            return None;
        }
        let (offered, lost) = (self.offered, dropped.saturating_sub(self.dropped_base));
        // A window longer than two (no wake-up for a while, or the first one) counts as two.
        let span = Duration::from_nanos(u64::try_from(now.0.saturating_sub(self.window_start.0)).unwrap_or(0))
            .min(2 * T_TIER_WINDOW);
        let roomy = self.delay_max < D_PROBE;
        self.window_start = now;
        self.offered = 0;
        self.dropped_base = dropped;
        self.delay_max = Duration::ZERO;
        let talking = offered >= N_TIER_MIN;
        match self.tier {
            VoiceTier::Normal => {
                if now >= self.since.plus(T_STABLE) {
                    self.wait = T_PROBE_FIRST;
                }
                if talking && 5 * lost > offered {
                    if now < self.since.plus(T_PROBE_TRIAL + T_TIER_WINDOW) && self.switches > 0 {
                        self.failed_probes += 1;
                        self.wait = T_PROBE_AFTER_FAIL;
                    } else {
                        self.wait = T_PROBE_FIRST;
                    }
                    return Some(self.enter(now, VoiceTier::Low));
                }
            }
            VoiceTier::Low => {
                if lost > 0 || (talking && !roomy) {
                    self.clean = Duration::ZERO;
                } else if talking {
                    self.clean += span;
                    if self.clean >= self.wait {
                        return Some(self.enter(now, VoiceTier::Normal));
                    }
                }
            }
        }
        None
    }

    fn enter(&mut self, now: HostTime, tier: VoiceTier) -> VoiceTier {
        if (self.tier, tier) == (VoiceTier::Low, VoiceTier::Normal) {
            self.low_until = now.plus(T_LOW_GRACE);
        }
        self.tier = tier;
        self.since = now;
        self.clean = Duration::ZERO;
        self.switches += 1;
        tier
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(secs: u64) -> HostTime {
        HostTime(secs as i64 * 1_000_000_000)
    }

    /// Runs one window per second: `offered` packets and `lost` of them dropped. Returns the tier after it.
    fn window(t: &mut TierChoice, at: u64, dropped: &mut u64, offered: u64, lost: u64) -> VoiceTier {
        for _ in 0..offered {
            t.on_offered();
        }
        *dropped += lost;
        t.update(s(at), *dropped, true, Duration::ZERO);
        t.tier()
    }

    #[test]
    fn a_healthy_link_probes_up_after_five_seconds_of_talking_and_stays() {
        let (mut t, mut d) = (TierChoice::new(s(0), 0), 0);
        for at in 1..5 {
            assert_eq!(window(&mut t, at, &mut d, 17, 0), VoiceTier::Low, "{at} s");
        }
        assert_eq!(window(&mut t, 5, &mut d, 17, 0), VoiceTier::Normal);
        for at in 6..100 {
            assert_eq!(window(&mut t, at, &mut d, 50, 0), VoiceTier::Normal, "{at} s");
        }
        assert_eq!((t.switches, t.failed_probes), (1, 0));
    }

    #[test]
    fn low_packets_still_go_just_after_a_move_up() {
        let (mut t, mut d) = (TierChoice::new(s(0), 0), 0);
        assert!(t.takes(VoiceTier::Low, s(0)) && !t.takes(VoiceTier::Normal, s(0)));
        for at in 1..=5 {
            window(&mut t, at, &mut d, 17, 0);
        }
        let after = |ms: i64| HostTime(s(5).0 + ms * 1_000_000);
        assert!(t.takes(VoiceTier::Normal, after(0)) && t.takes(VoiceTier::Low, after(59)));
        assert!(!t.takes(VoiceTier::Low, after(60)));
        assert_eq!(window(&mut t, 6, &mut d, 50, 20), VoiceTier::Low);
        assert!(!t.takes(VoiceTier::Normal, s(6)), "no grace the other way");
    }

    #[test]
    fn a_probe_that_closes_the_voice_guard_fails_at_once() {
        let (mut t, mut d) = (TierChoice::new(s(0), 0), 0);
        for at in 1..=5 {
            window(&mut t, at, &mut d, 17, 0);
        }
        assert_eq!(t.tier(), VoiceTier::Normal);
        let soon = HostTime(s(5).0 + 300_000_000);
        assert_eq!(t.update(soon, d, true, Duration::ZERO), None, "an open guard says nothing mid-window");
        assert_eq!(t.update(soon, d, false, Duration::ZERO), Some(VoiceTier::Low));
        assert_eq!((t.failed_probes, t.wait), (1, T_PROBE_AFTER_FAIL));
        // Out of the trial, a closed guard alone doesn't move the link: its drops do.
        let (mut t, mut d) = (TierChoice::new(s(0), 0), 0);
        for at in 1..=5 {
            window(&mut t, at, &mut d, 17, 0);
        }
        assert_eq!(t.update(s(8), d, false, Duration::ZERO), None);
        assert_eq!(t.tier(), VoiceTier::Normal);
    }

    #[test]
    fn a_quiet_link_never_probes() {
        let (mut t, mut d) = (TierChoice::new(s(0), 0), 0);
        for at in 1..60 {
            assert_eq!(window(&mut t, at, &mut d, 2, 0), VoiceTier::Low);
        }
    }

    #[test]
    fn a_thin_link_probes_once_then_every_80_s_and_a_drop_in_low_restarts_the_wait() {
        let (mut t, mut d) = (TierChoice::new(s(0), 0), 0);
        let mut at = 0;
        let mut probes = Vec::new();
        while at < 400 {
            at += 1;
            let tier = t.tier();
            let next = if tier == VoiceTier::Normal {
                window(&mut t, at, &mut d, 50, 30)
            } else {
                window(&mut t, at, &mut d, 17, 0)
            };
            if tier == VoiceTier::Low && next == VoiceTier::Normal {
                probes.push(at);
            }
        }
        // A probe after 5 s of clean talking, then one each 80 s, each failing in its first window.
        let gaps: Vec<u64> = probes.windows(2).map(|w| w[1] - w[0]).collect();
        assert_eq!(probes[0], 5);
        assert_eq!(gaps[..4], [81, 81, 81, 81]);
        assert_eq!(t.failed_probes, probes.len() as u64 - u64::from(t.tier() == VoiceTier::Normal));
        // A drop while in Low starts the clean time over.
        let (mut t, mut d) = (TierChoice::new(s(0), 0), 0);
        for at in 1..=4 {
            window(&mut t, at, &mut d, 17, 0);
        }
        window(&mut t, 5, &mut d, 17, 1);
        for at in 6..=9 {
            assert_eq!(window(&mut t, at, &mut d, 17, 0), VoiceTier::Low);
        }
        assert_eq!(window(&mut t, 10, &mut d, 17, 0), VoiceTier::Normal);
    }

    #[test]
    fn a_link_that_thins_out_in_normal_drops_to_low_and_waits_the_first_wait() {
        let (mut t, mut d) = (TierChoice::new(s(0), 0), 0);
        for at in 1..=5 {
            window(&mut t, at, &mut d, 17, 0);
        }
        for at in 6..=200 {
            window(&mut t, at, &mut d, 50, 0);
        }
        assert_eq!(window(&mut t, 201, &mut d, 50, 11), VoiceTier::Low, "more than a fifth dropped");
        assert_eq!(t.failed_probes, 0, "not a probe: it had been in Normal for minutes");
        for at in 202..=205 {
            assert_eq!(window(&mut t, at, &mut d, 17, 0), VoiceTier::Low);
        }
        assert_eq!(window(&mut t, 206, &mut d, 17, 0), VoiceTier::Normal);
    }

    #[test]
    fn a_fifth_dropped_is_not_enough() {
        let (mut t, mut d) = (TierChoice::new(s(0), 0), 0);
        for at in 1..=5 {
            window(&mut t, at, &mut d, 17, 0);
        }
        for at in 6..=30 {
            assert_eq!(window(&mut t, at, &mut d, 50, 10), VoiceTier::Normal);
        }
    }
}
