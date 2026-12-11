//! The graceful quit (app.md 4; agreement.md 8;
//! @item:primordial-engine/pe-app-m1-leave-a-graceful-quit-submits-leave-ke). [`crate::sim::Sim`] submits this
//! member's `Leave` and then nothing local, and keeps ticking, so the leaver still votes E's suffix
//! (@design-reviewer's (b)). The quit waits until every remaining member has told it
//! that E is final (S3's `leave_settled`), until no other member is connected, or until a bound passes. Quitting at
//! E's local finality instead stranded the other member in 3 of 9 pe-agree runs (agreement.md 8).
//!
//! The rulings (@coordinator-opus, with @fable-reviewer's refinements):
//! - **The bound adapts to the link:** [`VIEWS`] smoothed view times, clamped to [`MIN_WAIT`]..=[`MAX_WAIT`], and
//!   overridable locally. pe-app measures the view time itself, as the smoothed interval between S3's proposals
//!   ([`ViewTime`]), which tracks pe-agree's own (core.rs's `view_time_ns`, not exposed by S3). A second quit request
//!   ends the wait at once: Ctrl-C on the console ends the process, wherever the quit is.
//! - **"leaving…" on the console only**, in both modes, for M1.
//! - **The messages are in player words**, and say what happens to the world. M1 keeps no world past a quit (saves are
//!   M5), so a stranded member loses nothing a normal quit doesn't. The remaining member is told at once when the
//!   link drops with the leaver's signed `Leave` in hand, and a silent drop says the other may come back.

use std::collections::BTreeSet;
use std::time::Duration;

use pe_seams::{Frame, HostTime, MemberKey};

/// How many smoothed view times the quit waits for E's confirmations, at most (before the clamp).
pub const VIEWS: u32 = 8;
/// The shortest wait: pe-agree's leavers quit 355-558 ms after their `Leave` on simulated links (agreement.md 8), and
/// each remaining member repeats its confirmation once a second.
pub const MIN_WAIT: Duration = Duration::from_secs(5);
/// The longest wait, however slow the views.
pub const MAX_WAIT: Duration = Duration::from_secs(15);
/// How far around the present a remaining member looks for a member's signed `Leave` when that member's link drops:
/// past stamp-ahead's largest lead (its clamp, `LeadConfig::MAX_LEAD`) plus a second's margin, and as far below the
/// final frame (@design-reviewer's Low 3).
pub const SCAN: Duration = Duration::from_secs(crate::stamp::LeadConfig::MAX_LEAD.as_secs() + 1);

/// Where this member is in its graceful quit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Leaving {
    #[default]
    Staying,
    /// Asked to leave: step 2 submits the `Leave` at its next tick.
    Asked,
    /// The `Leave` went out stamped `stamp`: the chain's last entry, so nothing local follows it.
    Left { stamp: Frame },
    /// (@engine-architect's ruling 2026-12-10) Asked before this joiner's import: no `Leave` can be signed yet, so
    /// `JoinCancelled` went to `inviter`, the member it dialled, which ends the join (and kicks it, once admitted).
    JoinCancelled { inviter: MemberKey },
}

/// What the quit's wait sees.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LeaveStatus {
    /// Not asked to leave, or the `Leave` not submitted yet.
    Pending,
    /// The `Leave` is out, and not every remaining member has confirmed E yet.
    Waiting,
    /// Every remaining member has told this one that E is final there (S3's `leave_settled`): quitting strands no one.
    Settled,
    /// No other member is connected, and none confirmed the leave, so there is no one to wait for.
    Alone,
    /// The join was cancelled before the import (`Leaving::JoinCancelled`), and the inviter's refusal closed the
    /// link: it took the cancel.
    Cancelled,
    /// The cancel is out, and the inviter's link is still up.
    Cancelling,
}

impl LeaveStatus {
    /// Where the wait stands once the `Leave` went out (app.md 4): `settled` is S3's `leave_settled`, `others` the
    /// other members of the epoch, `confirmed` those that closed their link with code 9 after this `Leave` (M2 F6 A),
    /// and `down` those whose link is down.
    ///
    /// A member that confirmed closed its link to do so, so it is down too: it doesn't make the rest alone. While one
    /// has confirmed, an unconfirmed member whose link is down is waited for, up to the bound: a close of its link read
    /// as a drop is dialled again, and its refusal of the redial (code 9, once it took the `Leave`) confirms it. Tier 2
    /// run 48383156674 (linux-x64 debug, loaded): at n = 3, B's code 9 came through, A's close came through as one to
    /// dial again, and the quit ended Alone after 1.1 s.
    pub(crate) fn once_left(
        settled: bool,
        others: &[MemberKey],
        confirmed: &[MemberKey],
        down: &BTreeSet<MemberKey>,
    ) -> LeaveStatus {
        if settled || (!others.is_empty() && others.iter().all(|m| confirmed.contains(m))) {
            return LeaveStatus::Settled;
        }
        let none_confirmed = !others.iter().any(|m| confirmed.contains(m));
        if none_confirmed && others.iter().all(|m| down.contains(m)) {
            LeaveStatus::Alone
        } else {
            LeaveStatus::Waiting
        }
    }

    pub(crate) fn code(self) -> u8 {
        match self {
            LeaveStatus::Pending => 0,
            LeaveStatus::Waiting => 1,
            LeaveStatus::Settled => 2,
            LeaveStatus::Alone => 3,
            LeaveStatus::Cancelled => 4,
            LeaveStatus::Cancelling => 5,
        }
    }

    pub(crate) fn from_code(c: u8) -> LeaveStatus {
        match c {
            1 => LeaveStatus::Waiting,
            2 => LeaveStatus::Settled,
            3 => LeaveStatus::Alone,
            4 => LeaveStatus::Cancelled,
            5 => LeaveStatus::Cancelling,
            _ => LeaveStatus::Pending,
        }
    }
}

/// A smoothed view time, measured as the interval between successive proposals S3 reports (`AgreeEvent::Proposed`,
/// made or received), weighted 1/8 as pe-agree weights its own. A proposal opens each view, so the interval is a
/// view's whole time, the cut cadence included.
#[derive(Clone, Copy, Debug, Default)]
pub struct ViewTime {
    last: Option<HostTime>,
    ns: Option<i64>,
}

impl ViewTime {
    /// A proposal reported at host time `at`. Two in one tick give no interval.
    pub fn proposed(&mut self, at: HostTime) {
        if let Some(last) = self.last {
            let took = at.0.saturating_sub(last.0);
            if took > 0 {
                self.ns = Some(self.ns.map_or(took, |ns| (ns.saturating_mul(7).saturating_add(took)) / 8));
            }
        }
        self.last = Some(self.last.map_or(at, |l| l.max(at)));
    }

    /// The smoothed view time, once two proposals have been seen.
    pub fn get(&self) -> Option<Duration> {
        self.ns.map(|ns| Duration::from_nanos(u64::try_from(ns).unwrap_or(0)))
    }
}

/// The quit's bound for a smoothed view time `view`: [`VIEWS`] of it, clamped to [`MIN_WAIT`]..=[`MAX_WAIT`];
/// [`MIN_WAIT`] before any view was measured.
pub fn bound(view: Option<Duration>) -> Duration {
    view.map_or(MIN_WAIT, |v| v.saturating_mul(VIEWS).clamp(MIN_WAIT, MAX_WAIT))
}

/// A member as the console names it: "player" and the first four bytes of its key, as pe-app's start-up line does.
pub fn player(m: MemberKey) -> String {
    let hex: String = m.0[..4].iter().map(|b| format!("{b:02x}")).collect();
    format!("player {hex}")
}

pub(crate) fn capitalized(s: String) -> String {
    let mut c = s.chars();
    c.next().map_or(String::new(), |f| f.to_uppercase().chain(c).collect())
}

/// Whether confirmation goes on at `n` members while `out` of them can't be heard for good (their links lost, or
/// dropped with their `Leave` in hand): the rest still make the quorum (pe-seams's [`quorum`](pe_seams::agree::quorum):
/// 2 of 2 or 3, 3 of 4, 4 of 5 or 6, 5 of 7). So never at n = 2, and at 3 to 5 players with one out, at 6 or 7 with up
/// to two. Nobody is removed for silence (the user, 11-29), so the members out still count in `n`. Each machine
/// judges it from its own links; a member whose link merely dropped may still come back, so it isn't out.
pub fn goes_on(n: usize, out: usize) -> bool {
    n.saturating_sub(out) >= pe_seams::agree::quorum(n)
}

/// What the rest of a session can do while some members can't be heard (sim-rules 1.10, @engine-architect).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Rest {
    /// They still make the quorum: they play on, and confirm.
    On,
    /// They would without the members out, but not while these members' links are dropped or quiet: `need` of them
    /// must be back first (each has 2 min to come back, [`dropped`]).
    Waiting { need: usize, dropped: Vec<MemberKey> },
    /// Nothing more becomes final ([`goes_on`] fails): always at n = 2.
    Ends,
}

/// [`Rest`] at `n` members, `out` of them unheard for good (lost or stranded) and `dropped` unheard for now (a link
/// that dropped or went quiet and may still come back, [`dropped`]): only the members out decide whether it ends,
/// but the rest don't play on while too many are dropped too (@engine-architect's refinement).
pub fn rest(n: usize, out: usize, dropped: &[MemberKey]) -> Rest {
    if !goes_on(n, out) {
        return Rest::Ends;
    }
    let heard = n.saturating_sub(out + dropped.len());
    match pe_seams::agree::quorum(n).checked_sub(heard) {
        Some(need) if need > 0 => Rest::Waiting { need, dropped: dropped.to_vec() },
        _ => Rest::On,
    }
}

/// Who must be back for [`Rest::Waiting`]: "player a is", "player a and player b are" or "1 of player a and player b
/// is".
fn back_first(need: usize, dropped: &[MemberKey]) -> String {
    let who = players(dropped);
    match (need < dropped.len(), need == 1) {
        (false, true) => format!("{who} is"),
        (false, false) => format!("{who} are"),
        (true, one) => format!("{need} of {who} {}", if one { "is" } else { "are" }),
    }
}

/// The remaining member, when `m`'s link drops while `m` is still in its epoch and its signed `Leave` is in hand, and
/// the rest can't confirm the `Leave` without it ([`Rest::Ends`]: always at n = 2). Where they can, [`left`] says so
/// instead.
pub fn stranded(m: MemberKey) -> String {
    capitalized(format!(
        "{} left before the session could confirm it. You can keep playing, but changes from now on won't be shared, \
         and this world ends when you quit.",
        player(m)
    ))
}

/// How long a dropped member's link may stay dark and still come back (transport.md 6.5): `T_idle` on the same
/// connection, then pe-net's redial for `T_redial`.
pub fn rejoin_window() -> Duration {
    pe_net::core::T_IDLE_M1 + pe_net::core::RedialParams::default().window
}

/// [`rejoin_window`] as the console and the menu say it: whole minutes from 2 min, else seconds.
pub fn window_text() -> String {
    let s = rejoin_window().as_secs();
    if s >= 120 { format!("{} min", s / 60) } else { format!("{s} s") }
}

/// The remaining member, when `m`'s link goes quiet (pe-net's `LinkDegraded`, nothing heard for `T_degraded`) or
/// closes (`T_idle`) while `m` is in its epoch with no `Leave` in hand: the link resumes on the same connection within
/// `T_idle`, or on a redialled one within `T_redial` (transport.md 6.5; @coordinator-opus).
pub fn dropped(m: MemberKey) -> String {
    format!("{}'s connection dropped. If they're back within {}, play goes on.", capitalized(player(m)), window_text())
}

/// The member's link is back after [`dropped`].
pub fn back(m: MemberKey) -> String {
    format!("{}'s connection is back.", capitalized(player(m)))
}

/// The remaining member, when pe-net lost `m`'s link for good (`Lost`: a close, or a redial that ran out) with no
/// `Leave` from it in hand. `m` stays a member (nobody is removed for silence). It is back if its redial still reaches
/// this machine (`Sim::link_up`), but a member whose process restarted can't rechain yet (agreement.md 8), and while it
/// is away it holds every `Admit` (join.rs's join guard, which waits only while it is silent), so nobody new can join.
/// `rest` ([`rest`]): where the rest still make the
/// quorum they play on (3 to 5 players with one out, 6 or 7 with up to two), once enough dropped members are back if
/// some are. Otherwise, as always at n = 2, nothing more becomes final: either member starts a session of its own and
/// the other joins it by address, since no member is the session's host (the user, 11-30). `started` names this
/// machine's button: New session where it started the session, Leave this domain where it joined.
pub fn gone(m: MemberKey, started: bool, rest: &Rest) -> String {
    let who = capitalized(player(m));
    let play_on = match rest {
        Rest::On => "The rest of you play on".to_string(),
        Rest::Waiting { need, dropped } => format!("The rest of you play on once {} back", back_first(*need, dropped)),
        Rest::Ends => {
            let press = if started { "New session" } else { crate::menu::LEAVE_DOMAIN };
            return format!(
                "{who}'s connection closed, and this session can't go on: press {press}, and they can join you by \
                 address."
            );
        }
    };
    format!("{who}'s connection closed. {play_on}, but nobody new can join while {} is away.", player(m))
}

/// What the menu shows about a member's link (app.md 4.1): the last of [`dropped`] or [`gone`], until the link is back.
/// The panel's lines are its own short ones: a panel row cuts text past about 35 characters (pe-render's menu, 480 px
/// at 30 px text; @xr-eng's Medium), so the console's long lines would lose their instruction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkNote {
    pub lines: Vec<String>,
    /// A link closed for good: the note stays up (a dropped link's note doesn't replace it, another closed one does).
    pub gone: bool,
    /// The session can't go on ([`goes_on`]): New session comes first on the menu, and the status lines go.
    pub ends: bool,
}

/// The most characters a menu note line may have: a panel row is 480 px less its margins, about 430 px of 30 px text.
pub const NOTE_LINE_MAX: usize = 34;

impl LinkNote {
    /// [`dropped`]'s note.
    pub fn dropped(m: MemberKey) -> LinkNote {
        LinkNote {
            lines: vec![
                format!("{}'s link dropped", capitalized(player(m))),
                format!("Back within {}: play goes on", window_text()),
            ],
            gone: false,
            ends: false,
        }
    }

    /// [`gone`]'s note.
    pub fn gone(m: MemberKey, started: bool, rest: &Rest) -> LinkNote {
        let closed = format!("{}'s link closed", capitalized(player(m)));
        let no_joins = "Nobody new can join now".to_string();
        let lines = match rest {
            Rest::On => Some(vec![closed.clone(), "The rest of you play on".to_string(), no_joins]),
            Rest::Waiting { need, dropped } => {
                let wait = match (dropped.as_slice(), need) {
                    ([one], _) => format!("Waiting for {}", player(*one)),
                    (_, 1) => "Waiting for 1 dropped player".to_string(),
                    (_, n) => format!("Waiting for {n} dropped players"),
                };
                Some(vec![closed.clone(), wait, "Then the rest of you play on".to_string(), no_joins])
            }
            Rest::Ends => None,
        };
        if let Some(lines) = lines {
            return LinkNote { lines, gone: true, ends: false };
        }
        let press = if started { "press New session," } else { "press Leave this domain," };
        let lines = vec![
            closed,
            "This session can't go on:".to_string(),
            press.to_string(),
            "and they can join you by address".to_string(),
        ];
        LinkNote { lines, gone: true, ends: true }
    }
}

/// The simulation thread sets it, the menu reads it.
pub type LinkNotes = std::sync::Arc<std::sync::Mutex<Option<LinkNote>>>;

/// The remaining member, when `m`'s link drops after its leave was confirmed.
pub fn left(m: MemberKey) -> String {
    capitalized(format!("{} left the session.", player(m)))
}

/// The members named for the console: "player 1a2b3c4d and player …", or "the other players" for none.
fn players(others: &[MemberKey]) -> String {
    let names: Vec<String> = others.iter().map(|&m| player(m)).collect();
    if names.is_empty() { "the other players".to_string() } else { names.join(" and ") }
}

/// The leaver, when its bound passed before every remaining member in `others` confirmed its leave. `rest` is the
/// leaver's own view, with itself out ([`rest`]): at 3 players or more the others confirm it without the leaver and go
/// on, once enough dropped members are back if some are; at 2 the one left can't.
pub fn left_unconfirmed(others: &[MemberKey], rest: &Rest) -> String {
    let who = players(others);
    match rest {
        Rest::On => {
            return format!(
                "Left before {who} confirmed it. {} go on and confirm it without you.",
                capitalized(who.clone())
            );
        }
        Rest::Waiting { need, dropped } => {
            return format!(
                "Left before {who} confirmed it. {} go on and confirm it without you once {} back.",
                capitalized(who.clone()),
                back_first(*need, dropped)
            );
        }
        Rest::Ends => {}
    }
    format!(
        "Left before {who} confirmed it. {} can keep playing, but their changes won't be shared from now on.",
        capitalized(who.clone())
    )
}

/// The leaver, when its bound passed before agreement ever took its `Leave` (@design-reviewer's Low 1): the others
/// see only a dropped connection, and may wait for this member to come back.
pub fn leave_not_sent(others: &[MemberKey]) -> String {
    let who = players(others);
    format!("Couldn't send your leave, so {who} will see your connection drop and may wait for you to come back.")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// Tier 2 run 48383156674: at n = 3, B confirmed with code 9 and A's close came through as one to dial again, so
    /// both were down, and the quit read Alone after 1.1 s. A member that confirmed doesn't make the rest alone: the
    /// leaver waits for A, whose refusal of the redial confirms it.
    #[test]
    fn a_member_that_confirmed_by_closing_does_not_make_the_rest_alone() {
        let (a, b) = (MemberKey([1; 32]), MemberKey([2; 32]));
        let down = |ms: &[MemberKey]| ms.iter().copied().collect::<BTreeSet<_>>();
        let once = |others: &[MemberKey], confirmed: &[MemberKey], d: &[MemberKey]| {
            LeaveStatus::once_left(false, others, confirmed, &down(d))
        };
        assert_eq!(once(&[a, b], &[b], &[a, b]), LeaveStatus::Waiting, "B confirmed, A's link dialled again");
        assert_eq!(once(&[a, b], &[a, b], &[a, b]), LeaveStatus::Settled, "both confirmed by closing");
        assert_eq!(once(&[a, b], &[], &[a, b]), LeaveStatus::Alone, "both links down, neither confirmed");
        assert_eq!(once(&[a, b], &[], &[a]), LeaveStatus::Waiting, "B's link is up");
        assert_eq!(once(&[a, b], &[b], &[b]), LeaveStatus::Waiting, "B confirmed, A's link is up");
        assert_eq!(once(&[a], &[], &[a]), LeaveStatus::Alone, "n = 2, the other's link down");
        assert_eq!(once(&[], &[], &[]), LeaveStatus::Alone, "no other member");
        assert_eq!(
            LeaveStatus::once_left(true, &[a, b], &[], &down(&[a, b])),
            LeaveStatus::Settled,
            "S3's leave_settled"
        );
    }

    #[test]
    fn the_bound_is_eight_view_times_between_5_and_15_s() {
        assert_eq!(bound(None), MIN_WAIT, "before any view");
        assert_eq!(bound(Some(ms(300))), MIN_WAIT, "a LAN's views: 2.4 s, so the floor");
        assert_eq!(bound(Some(ms(1_000))), ms(8_000));
        assert_eq!(bound(Some(ms(2_600))), MAX_WAIT, "a 1.2 s link's views: 20.8 s, so the cap");
    }

    #[test]
    fn the_view_time_is_the_smoothed_interval_between_proposals() {
        let mut v = ViewTime::default();
        v.proposed(HostTime(0));
        assert_eq!(v.get(), None, "one proposal gives no interval");
        v.proposed(HostTime(800_000_000));
        assert_eq!(v.get(), Some(ms(800)));
        v.proposed(HostTime(800_000_000));
        assert_eq!(v.get(), Some(ms(800)), "two in one tick give no interval");
        v.proposed(HostTime(1_600_000_000 + 800_000_000));
        assert_eq!(v.get(), Some(ms((7 * 800 + 1_600) / 8)), "weighted 1/8");
    }

    /// Whether the rest go on (sim-rules 1.10, @engine-architect): never at n = 2; at 3 to 5 with one player out, at
    /// 6 or 7 with up to two; nobody is removed, so the quorum is of all n.
    #[test]
    fn the_rest_go_on_while_they_still_make_the_quorum() {
        let on = |n: usize| (0..=3).filter(|&out| goes_on(n, out)).max();
        assert_eq!(on(2), Some(0), "at 2 players, one out ends confirmation");
        for n in 3..=5 {
            assert_eq!(on(n), Some(1), "{n} players");
        }
        for n in 6..=7 {
            assert_eq!(on(n), Some(2), "{n} players");
        }
        // Lost and dropped apart (@engine-architect): only the members out (lost or stranded) end it; members whose
        // link dropped or went quiet make the rest wait for them instead of promising play.
        let (d, q) = (MemberKey([0xd0; 32]), MemberKey([0x90; 32]));
        assert_eq!(rest(2, 1, &[]), Rest::Ends);
        assert_eq!(rest(3, 1, &[]), Rest::On, "3 players, one lost");
        assert_eq!(rest(3, 2, &[]), Rest::Ends, "3 players, two lost");
        assert_eq!(rest(3, 1, &[d]), Rest::Waiting { need: 1, dropped: vec![d] }, "one lost, one dropped");
        assert_eq!(rest(3, 1, &[q]), Rest::Waiting { need: 1, dropped: vec![q] }, "one lost, one quiet");
        assert_eq!(rest(3, 2, &[d]), Rest::Ends, "two lost end it whatever else drops");
        assert_eq!(rest(4, 1, &[]), Rest::On);
        assert_eq!(rest(5, 1, &[d, q]), Rest::Waiting { need: 2, dropped: vec![d, q] }, "both must be back");
        assert_eq!(rest(6, 1, &[d]), Rest::On, "6 players carry one lost and one dropped");
        assert_eq!(rest(6, 1, &[d, q]), Rest::Waiting { need: 1, dropped: vec![d, q] }, "one of them back is enough");
        assert_eq!(rest(7, 2, &[]), Rest::On);
        assert_eq!(rest(7, 3, &[]), Rest::Ends);
    }

    #[test]
    fn the_messages_name_the_player() {
        let m = MemberKey([0xab; 32]);
        assert!(stranded(m).starts_with("Player abababab left before the session could confirm it."));
        assert_eq!(dropped(m), "Player abababab's connection dropped. If they're back within 2 min, play goes on.");
        assert_eq!(window_text(), "2 min", "T_idle 30 s and T_redial 90 s: 120 s");
        assert_eq!(back(m), "Player abababab's connection is back.");
        let (a, b) = (MemberKey([0x0a; 32]), MemberKey([0x0b; 32]));
        let waiting = Rest::Waiting { need: 1, dropped: vec![b] };
        let waiting2 = Rest::Waiting { need: 1, dropped: vec![a, b] };
        assert!(
            gone(m, true, &Rest::Ends).ends_with("can't go on: press New session, and they can join you by address.")
        );
        assert!(
            gone(m, false, &Rest::Ends)
                .ends_with("can't go on: press Leave this domain, and they can join you by address.")
        );
        assert_eq!(
            gone(m, true, &Rest::On),
            "Player abababab's connection closed. The rest of you play on, but nobody new can join while player \
             abababab is away."
        );
        assert_eq!(gone(m, true, &Rest::On), gone(m, false, &Rest::On), "no button to press: the rest play on");
        assert!(gone(m, true, &waiting).contains("The rest of you play on once player 0b0b0b0b is back, but nobody"));
        assert!(gone(m, true, &waiting2).contains("play on once 1 of player 0a0a0a0a and player 0b0b0b0b is back,"));
        // No member is the session's host, and invites are gone (the user, 11-30; join by address only).
        for rest in [Rest::Ends, Rest::On, waiting.clone()] {
            for line in [gone(m, true, &rest), gone(m, false, &rest)] {
                assert!(!line.contains("invite") && !line.contains("host"), "{line}");
            }
        }
        // Every menu note line fits a panel row (@xr-eng's Medium). Only the note of a session that can't go on puts
        // New session first; a closed link's note stays up all the same.
        let mut notes = vec![LinkNote::dropped(m)];
        for rest in [Rest::Ends, Rest::On, waiting.clone(), waiting2.clone()] {
            notes.extend([LinkNote::gone(m, true, &rest), LinkNote::gone(m, false, &rest)]);
            assert_eq!(LinkNote::gone(m, true, &rest).ends, rest == Rest::Ends, "{rest:?}");
            assert!(LinkNote::gone(m, true, &rest).gone);
        }
        for n in &notes {
            assert!(n.lines.iter().all(|l| l.chars().count() <= NOTE_LINE_MAX), "{:?}", n.lines);
        }
        assert_eq!(LinkNote::gone(m, true, &waiting).lines[1], "Waiting for player 0b0b0b0b");
        assert_eq!(LinkNote::gone(m, true, &waiting2).lines[1], "Waiting for 1 dropped player");
        assert_eq!(left(m), "Player abababab left the session.");
        let alone = left_unconfirmed(&[m], &Rest::Ends);
        assert!(alone.starts_with("Left before player abababab confirmed it. Player abababab can"));
        assert_eq!(
            left_unconfirmed(&[a, b], &Rest::On),
            "Left before player 0a0a0a0a and player 0b0b0b0b confirmed it. Player 0a0a0a0a and player 0b0b0b0b go on \
             and confirm it without you."
        );
        assert!(left_unconfirmed(&[a, b], &waiting).ends_with("confirm it without you once player 0b0b0b0b is back."));
        assert!(leave_not_sent(&[m]).starts_with("Couldn't send your leave, so player abababab will see"));
    }
}
