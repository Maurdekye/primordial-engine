//! "Player 1a2b isn't responding" (app.md 4, "A member that isn't responding"; after the 2026-11-28 live test, where a
//! member's game stopped sending while its link stayed up for 156 s and nobody was told).
//!
//! - **The rule.** Each machine, for each other member whose link is up, reads pe-agree's [`NotHeard`] (S3 v1.20):
//!   the frames since it last heard that member acting, which is new content the member signed. Past the bound (5 s,
//!   or twice the current view's timeout if longer, until head announcements count), the member isn't responding
//!   here. It judges only by what it has heard, on its own clock: no machine decides for the session, and two
//!   machines may disagree when only one of their links is bad.
//! - **What players see:** the status line's part about others, after this machine's own state (`Behind by`, P5's
//!   line), joined by " · ". After [`LONG_S`] it says what's true: at n = 2 play goes on and changes reach them when
//!   they're back; at n >= 3 nobody can join until they are back (v0.1.3's join guard), and a new session carries on
//!   without them. The console and the in-world notices say when it starts and when it ends.
//! - **Nobody is removed.** The silence tally is off ([`crate::genesis`]), as the user ruled (Q2 b).
//! - **The silent side** can't send anything, and its status line, which its simulation sets, can't change while that
//!   simulation is stuck. Its frame loop says so instead ([`this_game_stuck`], in [`crate::fps`]), and the simulation
//!   says how long it was stuck when it resumes ([`was_stuck`]).

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use pe_seams::{MemberKey, NotHeard};

use crate::leave::{capitalized, player};

/// Seconds not responding after which the line says what the player can do.
pub const LONG_S: f64 = 30.0;

/// What [`Responding::observe`] reads.
pub struct Reading<'a> {
    pub not_heard: &'a NotHeard,
    /// The world's rate: frames to seconds.
    pub rate_hz: u32,
    /// Whether a member's link is up. A member whose link dropped or closed has the link's own lines (leave.rs).
    pub linked: &'a dyn Fn(MemberKey) -> bool,
    /// The members of the session, this machine included.
    pub members: usize,
    /// Whether this machine started the session: its menu's button is New session, else Leave this domain.
    pub started: bool,
    /// The bound for a member admitted and not yet heard acting ([`NotHeard::joining`]): pe-app's `T_join` in frames,
    /// since a joiner signs nothing until it has started, fetched the cut's state and simulated to the present
    /// (@fable-reviewer's M1).
    pub join_grace_frames: u64,
}

/// What [`Responding::observe`] says.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Said {
    /// The status line's part about others, or `None`.
    pub status: Option<String>,
    /// Lines for the console and the in-world notices.
    pub notices: Vec<String>,
    /// Who isn't responding, with whole seconds since (pe-api's session facts, S6 v1.16).
    pub quiet: Vec<(MemberKey, u32)>,
}

/// The members this machine shows as not responding: each with the longest silence shown, seconds, and the bound
/// it was shown at, frames.
#[derive(Clone, Debug, Default)]
pub struct Responding {
    shown: BTreeMap<MemberKey, (f64, u64)>,
}

impl Responding {
    /// Who isn't responding now, and what changed since the last reading.
    pub fn observe(&mut self, r: &Reading) -> Said {
        let rate = f64::from(r.rate_hz.max(1));
        let bound = |k: &MemberKey| {
            let b = if r.not_heard.joining.contains(k) {
                r.not_heard.bound_frames.max(r.join_grace_frames)
            } else {
                r.not_heard.bound_frames
            };
            // A member shown stays shown until its silence falls under the bound it was shown at, too, so a bound
            // that rose meanwhile (a view timeout backing off) can't take it down while it is still silent (L1).
            self.shown.get(k).map_or(b, |(_, at)| b.min(*at))
        };
        let quiet: Vec<(MemberKey, f64, u64)> = (r.not_heard.members.iter())
            .filter(|(k, f)| *f >= bound(k) && (r.linked)(*k))
            .map(|(k, f)| (*k, *f as f64 / rate, bound(k)))
            .collect();
        let mut said = Said::default();
        for (k, s, b) in &quiet {
            match self.shown.get_mut(k) {
                Some((longest, _)) => *longest = longest.max(*s),
                None => {
                    said.notices.push(not_responding(*k));
                    self.shown.insert(*k, (*s, *b));
                }
            }
        }
        let quiet: Vec<(MemberKey, f64)> = quiet.into_iter().map(|(k, s, _)| (k, s)).collect();
        let ended: Vec<(MemberKey, f64)> = (self.shown.iter())
            .filter(|(k, _)| !quiet.iter().any(|(q, _)| q == *k))
            .map(|(k, (s, _))| (*k, *s))
            .collect();
        for (k, s) in ended {
            self.shown.remove(&k);
            // Heard again on its link. One whose link went down or closed is the link's lines' (leave.rs).
            if (r.linked)(k) && r.not_heard.members.iter().any(|(m, _)| *m == k) {
                said.notices.push(responding_again(k, s));
            }
        }
        said.status = status(&quiet, r.members, r.started);
        said.quiet = quiet.iter().map(|(k, s)| (*k, *s as u32)).collect();
        said
    }
}

/// The status line's part about `quiet` (each member and seconds not heard), or `None` when it is empty.
pub fn status(quiet: &[(MemberKey, f64)], members: usize, started: bool) -> Option<String> {
    let longest = quiet.iter().map(|(_, s)| *s).fold(None, |m: Option<f64>, s| Some(m.map_or(s, |m| m.max(s))))?;
    let keys: Vec<MemberKey> = quiet.iter().map(|(k, _)| *k).collect();
    let who = names(&keys);
    let verb = if keys.len() == 1 { "isn't" } else { "aren't" };
    let line = format!("{} {verb} responding ({} s)", capitalized(who.clone()), whole(longest));
    if longest < LONG_S {
        return Some(line);
    }
    let them = if keys.len() == 1 { who } else { "they".to_string() };
    Some(if members <= 2 {
        let press = if started { "New session" } else { crate::menu::LEAVE_DOMAIN };
        format!(
            "{line} — you can keep playing; your changes reach them when they're back, or press {press} and they can \
             join you by address"
        )
    } else {
        let are = if keys.len() == 1 { "is" } else { "are" };
        format!("{line} — nobody can join until {them} {are} back; start a new session to carry on without them")
    })
}

/// Whole seconds, floored, as every line here and pe-api say them (@fable-reviewer's L2).
fn whole(secs: f64) -> u64 {
    secs.max(0.0).floor() as u64
}

/// The status line: this machine's own state first, then the others' part, joined by " · " (app.md 4).
pub fn compose(own: Option<String>, others: Option<&str>) -> Option<String> {
    match (own, others) {
        (Some(own), Some(others)) => Some(format!("{own} · {others}")),
        (own, others) => own.or_else(|| others.map(str::to_string)),
    }
}

/// How long the simulation loop was stuck, if `STUCK_AFTER` or more: a tick that ends that long after its planned
/// wait ended (`wait_ended`; `None` after a wait planned past the threshold, which is on purpose).
pub fn stuck_for(wait_ended: Option<Instant>, tick_ended: Instant) -> Option<Duration> {
    let gap = tick_ended.saturating_duration_since(wait_ended?);
    (gap >= crate::stall::STUCK_AFTER).then_some(gap)
}

/// "player 1a2b, player 3c4d and player 5e6f".
fn names(keys: &[MemberKey]) -> String {
    let n: Vec<String> = keys.iter().map(|&k| player(k)).collect();
    match n.len() {
        0 => String::new(),
        1 => n[0].clone(),
        _ => format!("{} and {}", n[..n.len() - 1].join(", "), n[n.len() - 1]),
    }
}

/// The console and the notices, when `m` starts not responding here.
pub fn not_responding(m: MemberKey) -> String {
    format!("{} isn't responding.", capitalized(player(m)))
}

/// The console and the notices, when `m` is heard again after `secs` not responding.
pub fn responding_again(m: MemberKey, secs: f64) -> String {
    format!("{} is responding again, after {} s.", capitalized(player(m)), whole(secs))
}

/// The frame loop's line while this machine's simulation is stuck for `secs`.
pub fn this_game_stuck(secs: f64) -> String {
    format!("This game isn't responding ({} s)", whole(secs))
}

/// The console and the notices, when this machine's simulation resumes after `secs` stuck.
pub fn was_stuck(secs: f64) -> String {
    format!("This game was stuck for {} s; catching up.", whole(secs))
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: MemberKey = MemberKey([0x1a; 32]);
    const B: MemberKey = MemberKey([0x3c; 32]);

    fn heard(members: &[(MemberKey, u64)], bound: u64) -> NotHeard {
        NotHeard { members: members.to_vec(), bound_frames: bound, joining: Vec::new() }
    }

    fn read(r: &mut Responding, nh: &NotHeard, linked: &dyn Fn(MemberKey) -> bool, members: usize) -> Said {
        r.observe(&Reading { not_heard: nh, rate_hz: 60, linked, members, started: true, join_grace_frames: 1_800 })
    }

    #[test]
    fn a_joiner_gets_its_join_time_before_it_is_shown() {
        // M1: admitted, not yet heard acting, so 20 s of silence is its import, not a fault; past T_join it is shown.
        let mut r = Responding::default();
        let up = |_: MemberKey| true;
        let joining = |f: u64| NotHeard { members: vec![(A, f)], bound_frames: 300, joining: vec![A] };
        assert_eq!(read(&mut r, &joining(1_200), &up, 3), Said::default(), "20 s into its join");
        let s = read(&mut r, &joining(1_800), &up, 3);
        let line = s.status.expect("shown past T_join");
        assert!(line.starts_with("Player 1a1a1a1a isn't responding (30 s) — nobody can join"), "{line}");
    }

    #[test]
    fn a_member_shown_stays_shown_while_the_bound_rises_over_its_silence() {
        // L1: shown at a bound of 300; the bound then doubles while its silence is 400 frames: still not responding.
        let mut r = Responding::default();
        let up = |_: MemberKey| true;
        read(&mut r, &heard(&[(A, 320)], 300), &up, 3);
        let s = read(&mut r, &heard(&[(A, 400)], 612), &up, 3);
        assert!(s.notices.is_empty() && s.status.is_some(), "{s:?}");
        let s = read(&mut r, &heard(&[(A, 10)], 612), &up, 3);
        assert_eq!(s.notices, vec!["Player 1a1a1a1a is responding again, after 6 s.".to_string()]);
    }

    #[test]
    fn seconds_are_floored_everywhere() {
        // L2: 29.9 s reads 29, never "30 s" half a second before the advice.
        assert_eq!(status(&[(A, 29.9)], 2, true).as_deref(), Some("Player 1a1a1a1a isn't responding (29 s)"));
        assert_eq!(responding_again(A, 12.9), "Player 1a1a1a1a is responding again, after 12 s.");
    }

    #[test]
    fn the_status_line_puts_this_machine_s_own_state_first() {
        let others = "Player 1a1a1a1a isn't responding (12 s)";
        assert_eq!(
            compose(Some("Behind by 3.2 s".into()), Some(others)).as_deref(),
            Some("Behind by 3.2 s · Player 1a1a1a1a isn't responding (12 s)")
        );
        assert_eq!(compose(None, Some(others)).as_deref(), Some(others));
        assert_eq!(compose(Some("Behind by 3.2 s".into()), None).as_deref(), Some("Behind by 3.2 s"));
        assert_eq!(compose(None, None), None);
    }

    #[test]
    fn the_simulation_was_stuck_when_a_tick_ends_two_seconds_or_more_after_its_wait() {
        let t = Instant::now();
        assert_eq!(stuck_for(Some(t), t + Duration::from_millis(16)), None, "a normal tick");
        assert_eq!(stuck_for(Some(t), t + Duration::from_millis(1_999)), None, "under the threshold");
        assert_eq!(stuck_for(Some(t), t + Duration::from_secs(14)), Some(Duration::from_secs(14)));
        assert_eq!(stuck_for(None, t + Duration::from_secs(14)), None, "after a wait planned past it, on purpose");
        assert_eq!(stuck_for(Some(t + Duration::from_secs(1)), t), None, "woken before the wait's end");
    }

    #[test]
    fn a_member_past_the_bound_isnt_responding_and_is_told_once_and_again_when_heard() {
        let mut r = Responding::default();
        let up = |_: MemberKey| true;
        assert_eq!(read(&mut r, &heard(&[(A, 200)], 300), &up, 2), Said::default(), "under the bound");
        let s = read(&mut r, &heard(&[(A, 300)], 300), &up, 2);
        assert_eq!(s.status.as_deref(), Some("Player 1a1a1a1a isn't responding (5 s)"));
        assert_eq!(s.notices, vec!["Player 1a1a1a1a isn't responding.".to_string()]);
        assert_eq!(s.quiet, vec![(A, 5)]);
        let s = read(&mut r, &heard(&[(A, 720)], 300), &up, 2);
        assert_eq!(s.status.as_deref(), Some("Player 1a1a1a1a isn't responding (12 s)"));
        assert!(s.notices.is_empty(), "told once");
        let s = read(&mut r, &heard(&[(A, 3)], 300), &up, 2);
        assert_eq!((s.status, s.notices), (None, vec!["Player 1a1a1a1a is responding again, after 12 s.".to_string()]));
        assert!(s.quiet.is_empty());
    }

    #[test]
    fn a_member_whose_link_is_down_has_the_link_s_lines_instead() {
        let mut r = Responding::default();
        let down = |_: MemberKey| false;
        assert_eq!(read(&mut r, &heard(&[(A, 900)], 300), &down, 2), Said::default());
        let up = |_: MemberKey| true;
        read(&mut r, &heard(&[(A, 900)], 300), &up, 2);
        let s = read(&mut r, &heard(&[(A, 960)], 300), &down, 2);
        assert_eq!(s, Said::default(), "the link dropped: no 'responding again', the link's own line says it");
    }

    #[test]
    fn after_30_s_the_line_says_what_the_player_can_do() {
        assert_eq!(
            status(&[(A, 45.0)], 2, true).as_deref(),
            Some(
                "Player 1a1a1a1a isn't responding (45 s) — you can keep playing; your changes reach them when \
                 they're back, or press New session and they can join you by address"
            )
        );
        assert!(status(&[(A, 45.0)], 2, false).unwrap().contains(crate::menu::LEAVE_DOMAIN));
        assert_eq!(
            status(&[(A, 45.0)], 3, true).as_deref(),
            Some(
                "Player 1a1a1a1a isn't responding (45 s) — nobody can join until player 1a1a1a1a is back; start a new \
                 session to carry on without them"
            )
        );
        assert_eq!(
            status(&[(A, 12.0), (B, 31.0)], 4, true).as_deref(),
            Some(
                "Player 1a1a1a1a and player 3c3c3c3c aren't responding (31 s) — nobody can join until they are back; \
                 start a new session to carry on without them"
            )
        );
        assert_eq!(status(&[], 3, true), None);
    }

    #[test]
    fn the_silent_side_s_lines() {
        assert_eq!(this_game_stuck(8.9), "This game isn't responding (8 s)");
        assert_eq!(was_stuck(14.0), "This game was stuck for 14 s; catching up.");
    }
}
