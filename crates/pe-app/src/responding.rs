//! "Player 1a2b isn't responding" (app.md 4, "A member that isn't responding"; after the 2026-11-28 live test, where a
//! member's game stopped sending while its link stayed up for 156 s and nobody was told).
//!
//! - **The rule.** Each machine, for each other member whose link is up, reads pe-agree's [`NotHeard`] (S3 v1.20):
//!   the frames since it last heard that member acting, which is new content the member signed. Past the bound (5 s,
//!   or twice the current view's timeout if longer, until head announcements count), the member isn't responding
//!   here. It judges only by what it has heard, on its own clock: no machine decides for the session, and two
//!   machines may disagree when only one of their links is bad.
//! - **What players see:** the status line's part about others, after this machine's own state (`Behind by`, P5's
//!   line), joined by " · ". After [`LONG_S`] it says what's true, at any player count: play goes on, and changes
//!   reach them when they're back (since M2 F6 a silent member holds up neither play nor a join). It never says to
//!   start another session or to remove them. The console and the in-world notices say when it starts and when it ends.
//! - **Nobody is removed.** The silence tally is off ([`crate::genesis`]), as the user ruled (Q2 b).
//! - **The silent side** can't send anything, and its status line, which its simulation sets, can't change while that
//!   simulation is stuck. Its frame loop says so instead ([`this_game_stuck`], in [`crate::fps`]), and the simulation
//!   says how long it was stuck when it resumes ([`was_stuck`]).

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use pe_seams::{AgreeEvent, MemberKey, NotHeard, PairState, PairView};

use crate::leave::{capitalized, player};

/// Seconds not responding after which the line says that play goes on.
pub const LONG_S: f64 = 30.0;

/// What [`Responding::observe`] reads.
pub struct Reading<'a> {
    pub not_heard: &'a NotHeard,
    /// The world's rate: frames to seconds.
    pub rate_hz: u32,
    /// Whether a member's link is up. A member whose link dropped or closed has the link's own lines (leave.rs).
    pub linked: &'a dyn Fn(MemberKey) -> bool,
    /// The bound for a member admitted and not yet heard acting ([`NotHeard::joining`]): pe-app's `T_join` in frames,
    /// since a joiner signs nothing until it has started, fetched the cut's state and simulated to the present
    /// (@fable-reviewer's M1).
    pub join_grace_frames: u64,
    /// Admitted joiners not yet in step with this machine ([`Joining`]): shown as joining, never as not responding.
    pub catching_up: &'a BTreeSet<MemberKey>,
    /// The player has been told that they and somebody here can't find each other again (net.rs): then nobody is promised that
    /// changes reach them.
    pub apart: bool,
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
            .filter(|(k, f)| *f >= bound(k) && (r.linked)(*k) && !r.catching_up.contains(k))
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
        let joining: Vec<MemberKey> = r.catching_up.iter().copied().collect();
        said.status = compose(joining_status(&joining), status(&quiet, r.apart).as_deref());
        said.quiet = quiet.iter().map(|(k, s)| (*k, *s as u32)).collect();
        said
    }
}

/// Admitted joiners still catching up, as this machine sees them (M2 F5's public "joined" signal, coordinator ruling
/// of 2026-12-09): from the joiner's `Admit` (`AgreeEvent::Joined`) until a frame signature from the joiner has been
/// compared with this machine's (in step, or out of step: either way it has signed, and the desync display takes over;
/// @fable-reviewer). Meanwhile other players see "Joining: catching up" (the user's 11-20 wording), not "isn't
/// responding", for at most [`JOINING_SHOWN_FOR`]: past it a joiner nobody kicked is judged like any member again.
#[derive(Clone, Debug, Default)]
pub struct Joining {
    /// Each joiner, when its `Joined` was first seen here, and the frame it was let in at.
    keys: BTreeMap<MemberKey, (Instant, pe_seams::Frame)>,
    /// Those of them who haven't signed anything since, as far as this machine knows, by the frame each was let in at.
    unsigned: BTreeMap<MemberKey, pe_seams::Frame>,
}

/// How long a joiner is shown as joining at most: the join's own bound, `T_join`, plus the backup admins' margin
/// before they kick a joiner with no signature (one signature interval plus a link's delay, ruled at least about 2 s;
/// 5 s here [I]). TODO(F6 D): use F5's backup-kick deadline (T_join plus its margin) once @api-eng adds that
/// constant, so the display stops exempting a joiner when the admins would remove it (@engine-architect).
/// Not shorter than a join may take: whoever is left with a world that lacks something lets go of it only for somebody who is
/// joining (`Sim::nobody_else`).
pub const JOINING_SHOWN_FOR: Duration = Duration::from_secs(crate::join::T_JOIN.as_secs() + 5);

impl Joining {
    /// Admissions and removals among agreement's `events`, first seen at `now`. This machine's own admission isn't a
    /// joiner here (@fable-reviewer's change 1).
    pub fn events(&mut self, events: &[AgreeEvent], me: Option<MemberKey>, now: Instant) {
        for e in events {
            match *e {
                AgreeEvent::Joined { member, at, undone: false, .. } if Some(member) != me => {
                    self.keys.entry(member).or_insert((now, at)).1 = at;
                    self.unsigned.insert(member, at);
                }
                // (M3 A8, 1i) Its new game takes the world as a joiner's does.
                AgreeEvent::Returned { member, at, undone: false, .. } if Some(member) != me => {
                    self.keys.insert(member, (now, at));
                    self.unsigned.insert(member, at);
                }
                AgreeEvent::Joined { member, undone: true, .. }
                | AgreeEvent::Returned { member, undone: true, .. }
                | AgreeEvent::Left { member, undone: false, .. }
                | AgreeEvent::Kicked { member, undone: false, .. } => {
                    self.keys.remove(&member);
                    self.unsigned.remove(&member);
                }
                _ => {}
            }
        }
    }

    /// Pair states as this machine (`me`) sees them: a joiner whose signature was compared with `me`'s has joined. Not one its
    /// game before signed: that pair can stand for minutes after a player has left and was let in again (@engine-architect).
    pub fn pairs(&mut self, me: Option<MemberKey>, pairs: &[PairView]) {
        let Some(me) = me else { return };
        for p in pairs {
            if let PairState::InStep { at: f } | PairState::Desynced { since: f, .. } = p.state {
                let other = if p.a == me {
                    p.b
                } else if p.b == me {
                    p.a
                } else {
                    continue;
                };
                if self.keys.get(&other).is_some_and(|(_, let_in)| f >= *let_in) {
                    self.keys.remove(&other);
                }
            }
        }
    }

    /// (Regions, step 2) `newest`: the newest frame each has signed, as far as this machine knows. Only whoever has a whole world
    /// signs, so whoever did since they were let in has one. Not only where it was compared with `me`'s: a player to whom the rest
    /// still comes signs nothing, and would take nobody who came after them for whole.
    pub fn signed(&mut self, newest: impl Fn(MemberKey) -> Option<pe_seams::Frame>) {
        self.unsigned.retain(|k, let_in| newest(*k).is_none_or(|f| f < *let_in));
    }

    /// (Regions; case 26) `newest`: the newest frame each has stated of what is around them. In a domain with a range nobody signs whole frames, and nobody compares any, but
    /// whoever starts there has all of the domain by then: whoever has stated a frame since they were let in has joined.
    pub fn stated(&mut self, newest: impl Fn(MemberKey) -> Option<pe_seams::Frame>) {
        self.keys.retain(|k, (_, let_in)| newest(*k).is_none_or(|f| f < *let_in));
        self.unsigned.retain(|k, let_in| newest(*k).is_none_or(|f| f < *let_in));
    }

    /// (Regions, step 2) Those who haven't signed anything since they were let in, however long that is: part of the world may still
    /// be on its way to them ([`crate::entering`]).
    pub fn unsigned(&self) -> BTreeSet<MemberKey> {
        self.unsigned.keys().copied().collect()
    }

    /// The joiners still shown as joining at `now`.
    pub fn keys(&self, now: Instant) -> BTreeSet<MemberKey> {
        let recent = self.keys.iter().filter(|(_, (since, _))| now.duration_since(*since) < JOINING_SHOWN_FOR);
        recent.map(|(k, _)| *k).collect()
    }
}

/// The status line's part about `quiet` (each member and seconds not heard), or `None` when it is empty.
pub fn status(quiet: &[(MemberKey, f64)], apart: bool) -> Option<String> {
    let longest = quiet.iter().map(|(_, s)| *s).fold(None, |m: Option<f64>, s| Some(m.map_or(s, |m| m.max(s))))?;
    let keys: Vec<MemberKey> = quiet.iter().map(|(k, _)| *k).collect();
    let who = names(&keys);
    let verb = if keys.len() == 1 { "isn't" } else { "aren't" };
    let line = format!("{} {verb} responding ({} s)", capitalized(who), whole(longest));
    if longest < LONG_S || apart {
        return Some(line);
    }
    let them = if keys.len() == 1 { "they're" } else { "each is" };
    Some(format!("{line} — you can keep playing; your changes reach them when {them} back"))
}

/// The status line's part about joiners still catching up ([`Joining`]), or `None` when there are none.
pub fn joining_status(keys: &[MemberKey]) -> Option<String> {
    if keys.is_empty() {
        return None;
    }
    // The user's label kept whole after the names (@engine-architect).
    Some(format!("{} \u{2014} Joining: catching up", capitalized(names(keys))))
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
pub(crate) fn names(keys: &[MemberKey]) -> String {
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

    fn read(r: &mut Responding, nh: &NotHeard, linked: &dyn Fn(MemberKey) -> bool) -> Said {
        read_joining(r, nh, linked, &BTreeSet::new())
    }

    fn read_joining(
        r: &mut Responding,
        nh: &NotHeard,
        linked: &dyn Fn(MemberKey) -> bool,
        catching_up: &BTreeSet<MemberKey>,
    ) -> Said {
        let reading =
            Reading { not_heard: nh, rate_hz: 60, linked, join_grace_frames: 1_800, catching_up, apart: false };
        r.observe(&reading)
    }

    #[test]
    fn a_joiner_catching_up_is_shown_as_joining_never_as_not_responding() {
        // M2 F5's joined signal: from its Admit until it is in step here, whatever its silence.
        let mut r = Responding::default();
        let up = |_: MemberKey| true;
        let joining = BTreeSet::from([A]);
        let nh = NotHeard { members: vec![(A, 9_000), (B, 400)], bound_frames: 300, joining: vec![A] };
        let s = read_joining(&mut r, &nh, &up, &joining);
        assert_eq!(
            s.status.as_deref(),
            Some("Player 1a1a1a1a \u{2014} Joining: catching up · Player 3c3c3c3c isn't responding (6 s)")
        );
        assert_eq!(s.notices, vec!["Player 3c3c3c3c isn't responding.".to_string()], "nothing about A");
        assert_eq!(s.quiet, vec![(B, 6)], "pe-api's quiet list leaves the joiner out");
        // In step: from now on A is a member like any other, judged by the usual bound.
        let s = read(&mut r, &NotHeard { members: vec![(A, 10)], bound_frames: 300, joining: vec![] }, &up);
        assert_eq!(s.status, None);
    }

    /// (Regions, step 2) Who has a whole world is told by what they signed since they were let in, with nothing of this machine's
    /// to compare it with, and however long it takes. Red with only the pairs of this machine asked.
    #[test]
    fn whoever_signed_since_they_were_let_in_has_a_whole_world() {
        const C: MemberKey = MemberKey([0x5e; 32]);
        let t = Instant::now();
        let joined = |m| AgreeEvent::Joined { member: m, at: pe_seams::Frame(30), undone: false, by: C, full: false };
        let mut j = Joining::default();
        j.events(&[joined(A), joined(B)], Some(A), t);
        // One their game before signed says nothing.
        j.signed(|_| Some(pe_seams::Frame(29)));
        assert_eq!(j.unsigned(), BTreeSet::from([B]));
        j.signed(|_| Some(pe_seams::Frame(30)));
        assert!(j.unsigned().is_empty());
        assert_eq!(j.keys(t), BTreeSet::from([B]), "still shown as joining until it is compared here");
    }

    /// (@provenance-eng, @harness-eng: case 26) In a domain with a range somebody had been in for 90 s, and the others were still told that they were loading, and couldn't stay
    /// if they left. Red with whole frames alone asked.
    #[test]
    fn whoever_stated_a_frame_since_they_were_let_in_has_joined() {
        const C: MemberKey = MemberKey([0x5e; 32]);
        let t = Instant::now();
        let joined = |m| AgreeEvent::Joined { member: m, at: pe_seams::Frame(30), undone: false, by: C, full: false };
        let mut j = Joining::default();
        j.events(&[joined(A), joined(B)], Some(A), t);
        // Nothing yet, or only of their game before.
        for before in [None, Some(pe_seams::Frame(29))] {
            j.stated(|_| before);
            assert_eq!((j.unsigned(), j.keys(t)), (BTreeSet::from([B]), BTreeSet::from([B])));
        }
        j.stated(|k| (k == B).then_some(pe_seams::Frame(30)));
        assert!(j.unsigned().is_empty() && j.keys(t).is_empty());
    }

    #[test]
    fn a_joiner_catches_up_once_a_signature_from_it_is_compared_with_this_machine_s() {
        const C: MemberKey = MemberKey([0x5e; 32]);
        const D: MemberKey = MemberKey([0x7f; 32]);
        let t = Instant::now();
        let joined = |m, undone| AgreeEvent::Joined { member: m, at: pe_seams::Frame(30), undone, by: B, full: false };
        let pair = |a, b, state| PairView { a, b, state };
        let in_step = PairState::InStep { at: pe_seams::Frame(60) };
        let mut j = Joining::default();
        // This machine's own admission isn't a joiner here (@fable-reviewer's change 1).
        j.events(&[joined(A, false), joined(B, false), joined(C, false), joined(D, false)], Some(A), t);
        assert_eq!(j.keys(t), BTreeSet::from([B, C, D]));
        // B in step with C, a third party: B is still catching up here. C unknown with this machine: still joining.
        j.pairs(Some(A), &[pair(B, C, in_step), pair(A, C, PairState::Unknown)]);
        assert_eq!(j.keys(t), BTreeSet::from([B, C, D]));
        j.pairs(Some(A), &[pair(A, B, in_step)]);
        assert_eq!(j.keys(t), BTreeSet::from([C, D]), "B is in step with this machine: joined");
        // D's first compared signature is out of step: it has signed, so it has joined; the desync display takes over.
        let roots = [pe_seams::Hash([1; 32]), pe_seams::Hash([2; 32])];
        let desynced = PairState::Desynced { since: pe_seams::Frame(60), roots, last_in_step: None };
        j.pairs(Some(A), &[pair(A, D, desynced)]);
        assert_eq!(j.keys(t), BTreeSet::from([C]));
        // An admission that lost its effect, or a kick, ends C's join too.
        let mut k = j.clone();
        k.events(&[joined(C, true)], Some(A), t);
        assert!(k.keys(t).is_empty());
        j.events(
            &[AgreeEvent::Kicked {
                member: C,
                at: pe_seams::Frame(40),
                undone: false,
                reason: pe_seams::RemoveReason::Admin,
            }],
            Some(A),
            t,
        );
        assert!(j.keys(t).is_empty());
    }

    /// B leaves and is let in again at 600. What its game before signed is still held, in step or not: B is joining all the
    /// same, until a signature of the new game is compared.
    #[test]
    fn a_pair_from_before_a_player_was_let_in_again_doesn_t_end_their_joining() {
        let t = Instant::now();
        let at = pe_seams::Frame;
        let roots = [pe_seams::Hash([1; 32]), pe_seams::Hash([2; 32])];
        let desynced = |since| PairState::Desynced { since: at(since), roots, last_in_step: None };
        let joined = AgreeEvent::Joined { member: B, at: at(600), undone: false, by: A, full: false };
        let returned = AgreeEvent::Returned { member: B, at: at(600), by: A, undone: false };
        for let_in in [joined, returned] {
            for (old, new) in
                [(PairState::InStep { at: at(480) }, desynced(720)), (desynced(480), PairState::InStep { at: at(600) })]
            {
                let mut j = Joining::default();
                j.events(std::slice::from_ref(&let_in), Some(A), t);
                j.pairs(Some(A), &[PairView { a: A, b: B, state: old }]);
                assert_eq!(j.keys(t), BTreeSet::from([B]), "{old:?}");
                j.pairs(Some(A), &[PairView { a: A, b: B, state: new }]);
                assert!(j.keys(t).is_empty(), "{new:?}");
            }
        }
    }

    #[test]
    fn a_joiner_nobody_kicked_is_shown_as_joining_for_its_join_s_bound_and_then_judged_as_usual() {
        // @fable-reviewer's change 3: with no admin to kick a stuck join, the exemption ends at T_join plus the margin.
        let t = Instant::now();
        let mut j = Joining::default();
        j.events(
            &[AgreeEvent::Joined { member: B, at: pe_seams::Frame(30), undone: false, by: A, full: false }],
            Some(A),
            t,
        );
        assert_eq!(j.keys(t + JOINING_SHOWN_FOR - Duration::from_millis(1)), BTreeSet::from([B]));
        let past = j.keys(t + JOINING_SHOWN_FOR);
        assert!(past.is_empty());
        let mut r = Responding::default();
        let up = |_: MemberKey| true;
        let nh = NotHeard { members: vec![(B, 2_100)], bound_frames: 300, joining: vec![B] };
        let line = read_joining(&mut r, &nh, &up, &past).status.expect("judged as usual: past T_join");
        assert!(line.starts_with("Player 3c3c3c3c isn't responding (35 s)"), "{line}");
    }

    #[test]
    fn a_joiner_gets_its_join_time_before_it_is_shown() {
        // M1: admitted, not yet heard acting, so 20 s of silence is its import, not a fault; past T_join it is shown.
        let mut r = Responding::default();
        let up = |_: MemberKey| true;
        let joining = |f: u64| NotHeard { members: vec![(A, f)], bound_frames: 300, joining: vec![A] };
        assert_eq!(read(&mut r, &joining(1_200), &up), Said::default(), "20 s into its join");
        let s = read(&mut r, &joining(1_800), &up);
        let line = s.status.expect("shown past T_join");
        assert!(line.starts_with("Player 1a1a1a1a isn't responding (30 s) — you can keep playing"), "{line}");
    }

    #[test]
    fn a_member_shown_stays_shown_while_the_bound_rises_over_its_silence() {
        // L1: shown at a bound of 300; the bound then doubles while its silence is 400 frames: still not responding.
        let mut r = Responding::default();
        let up = |_: MemberKey| true;
        read(&mut r, &heard(&[(A, 320)], 300), &up);
        let s = read(&mut r, &heard(&[(A, 400)], 612), &up);
        assert!(s.notices.is_empty() && s.status.is_some(), "{s:?}");
        let s = read(&mut r, &heard(&[(A, 10)], 612), &up);
        assert_eq!(s.notices, vec!["Player 1a1a1a1a is responding again, after 6 s.".to_string()]);
    }

    #[test]
    fn seconds_are_floored_everywhere() {
        // L2: 29.9 s reads 29, never "30 s" half a second before the advice.
        assert_eq!(status(&[(A, 29.9)], false).as_deref(), Some("Player 1a1a1a1a isn't responding (29 s)"));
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
        assert_eq!(read(&mut r, &heard(&[(A, 200)], 300), &up), Said::default(), "under the bound");
        let s = read(&mut r, &heard(&[(A, 300)], 300), &up);
        assert_eq!(s.status.as_deref(), Some("Player 1a1a1a1a isn't responding (5 s)"));
        assert_eq!(s.notices, vec!["Player 1a1a1a1a isn't responding.".to_string()]);
        assert_eq!(s.quiet, vec![(A, 5)]);
        let s = read(&mut r, &heard(&[(A, 720)], 300), &up);
        assert_eq!(s.status.as_deref(), Some("Player 1a1a1a1a isn't responding (12 s)"));
        assert!(s.notices.is_empty(), "told once");
        let s = read(&mut r, &heard(&[(A, 3)], 300), &up);
        assert_eq!((s.status, s.notices), (None, vec!["Player 1a1a1a1a is responding again, after 12 s.".to_string()]));
        assert!(s.quiet.is_empty());
    }

    #[test]
    fn a_member_whose_link_is_down_has_the_link_s_lines_instead() {
        let mut r = Responding::default();
        let down = |_: MemberKey| false;
        assert_eq!(read(&mut r, &heard(&[(A, 900)], 300), &down), Said::default());
        let up = |_: MemberKey| true;
        read(&mut r, &heard(&[(A, 900)], 300), &up);
        let s = read(&mut r, &heard(&[(A, 960)], 300), &down);
        assert_eq!(s, Said::default(), "the link dropped: no 'responding again', the link's own line says it");
    }

    #[test]
    fn after_30_s_the_line_says_play_goes_on() {
        assert_eq!(
            status(&[(A, 45.0)], false).as_deref(),
            Some(
                "Player 1a1a1a1a isn't responding (45 s) — you can keep playing; your changes reach them when they're \
                 back"
            )
        );
        assert_eq!(
            status(&[(A, 12.0), (B, 31.0)], false).as_deref(),
            Some(
                "Player 1a1a1a1a and player 3c3c3c3c aren't responding (31 s) — you can keep playing; your changes \
                 reach them when each is back"
            )
        );
        assert_eq!(status(&[], false), None);
        // Told that the two can't find each other again: no promise.
        assert_eq!(status(&[(A, 45.0)], true).as_deref(), Some("Player 1a1a1a1a isn't responding (45 s)"));
    }

    #[test]
    fn the_silent_side_s_lines() {
        assert_eq!(this_game_stuck(8.9), "This game isn't responding (8 s)");
        assert_eq!(was_stuck(14.0), "This game was stuck for 14 s; catching up.");
    }
}
