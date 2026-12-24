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
//!   M5). The remaining member is told at once when the
//!   link drops with the leaver's signed `Leave` in hand, and a silent drop says the other may come back.
//! - **The world plays on for whoever stays, at any player count** (M2 F6: nothing waits for a vote, and a `Leave`
//!   needs nobody's confirmation). So no line here tells anyone to leave it or says changes stop being shared.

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
/// What a wait that is cut short still gets, from the simulation's first tick after it was asked to leave. That tick sends
/// the `Leave`, which has to reach the others before the links close: one who misses it counts this player in for good, and
/// nothing settles there.
pub const CUT_WAIT: Duration = Duration::from_secs(1);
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
    /// `down` those whose link is down, and `silent` those nothing had been heard of for a while when the `Leave` went out.
    ///
    /// A member that confirmed closed its link to do so, so it is down too: it doesn't make the rest alone. While one
    /// has confirmed, an unconfirmed member whose link is down is waited for, up to the bound: a close of its link read
    /// as a drop is dialled again, and its refusal of the redial (code 9, once it took the `Leave`) confirms it. Tier 2
    /// run 48383156674 (linux-x64 debug, loaded): at n = 3, B's code 9 came through, A's close came through as one to
    /// dial again, and the quit ended Alone after 1.1 s.
    ///
    /// A silent one is not waited for once all the rest have confirmed: they pass the `Leave` on. While nobody else is there it
    /// is waited for, up to the bound, or the `Leave` would be lost.
    pub(crate) fn once_left(
        settled: bool,
        others: &[MemberKey],
        confirmed: &[MemberKey],
        down: &BTreeSet<MemberKey>,
        silent: &BTreeSet<MemberKey>,
    ) -> LeaveStatus {
        let there: Vec<&MemberKey> = others.iter().filter(|m| !silent.contains(*m)).collect();
        let waits_for = if there.is_empty() { others.iter().collect() } else { there };
        if settled || (!waits_for.is_empty() && waits_for.iter().all(|m| confirmed.contains(m))) {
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

/// The remaining member, when `m`'s link goes quiet (pe-net's `LinkDegraded`, nothing heard for `T_degraded`) or
/// closes (`T_idle`) while `m` is in its epoch with no `Leave` in hand: the link resumes on the same connection within
/// `T_idle`, or on a redialled one whenever the path is back (transport.md 6.5), while `m` is a member. It promises no
/// return: a machine that was switched off looks the same from here (@shader-lang).
pub fn dropped(m: MemberKey) -> String {
    format!("{}'s connection dropped. Play goes on, and this game keeps trying to reconnect.", capitalized(player(m)))
}

/// The member's link is back after [`dropped`].
pub fn back(m: MemberKey) -> String {
    format!("{}'s connection is back.", capitalized(player(m)))
}

/// The remaining member, when pe-net lost `m`'s link for good (`Lost`: a close, or a refused redial) with no
/// `Leave` from it in hand. `m` stays a member (nobody is removed for silence). It is back if its redial still reaches
/// this machine (`Sim::link_up`). Said only
/// once `m` is unheard on every path too (`Sim::tell_drops`). It doesn't hold a join: since M2 F6 the present set is
/// the fold's table with every held membership entry applied (pe-agree's `refresh_present`), with no settled frame
/// awaited, and a join ends once the joiner is in it (crate::join, step 6); v0.1.3's join guard went with the switch.
/// Everyone who stays plays on, at any player count. A game that closed comes back by joining again, in its old one's
/// place (`Return`, M3 A8 1i). This machine can't tell a closed game from a lost path, so the line says "if"
/// (@coordinator-opus's ruling on M3 A8, 1h).
pub fn gone(m: MemberKey) -> String {
    format!(
        "{}'s connection closed. You can keep playing. If their game closed, they can join again.",
        capitalized(player(m))
    )
}

/// What the menu shows about a member's link (app.md 4.1): the last of [`dropped`] or [`gone`], until the link is back.
/// The panel's lines are its own short ones: a panel row cuts text past about 35 characters (pe-render's menu, 480 px
/// at 30 px text; @xr-eng's Medium), so the console's long lines would lose their end.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkNote {
    pub lines: Vec<String>,
    /// A link closed for good: the note stays up (a dropped link's note doesn't replace it, another closed one does).
    pub gone: bool,
}

/// The most characters a menu note line may have: a panel row is 480 px less its margins, about 430 px of 30 px text.
pub const NOTE_LINE_MAX: usize = 34;

impl LinkNote {
    /// [`dropped`]'s note.
    pub fn dropped(m: MemberKey) -> LinkNote {
        LinkNote {
            lines: vec![format!("{}'s link dropped", capitalized(player(m))), "Still trying to reconnect".to_string()],
            gone: false,
        }
    }

    /// [`gone`]'s note. Each line stands alone: the Sessions page joins them with " · ".
    pub fn gone(m: MemberKey) -> LinkNote {
        let lines = vec![
            format!("{}'s link closed", capitalized(player(m))),
            "You can keep playing".to_string(),
            "A closed game can't rejoin yet".to_string(),
        ];
        LinkNote { lines, gone: true }
    }
}

/// The simulation thread sets it, the menu reads it.
pub type LinkNotes = std::sync::Arc<std::sync::Mutex<Option<LinkNote>>>;

/// The remaining member, when `m` left: its `Leave` is in hand, folded yet or not.
pub fn left(m: MemberKey) -> String {
    capitalized(format!("{} left the session.", player(m)))
}

/// The members named for the console: "player 1a2b3c4d and player …", or "the other players" for none.
fn players(others: &[MemberKey]) -> String {
    let names: Vec<String> = others.iter().map(|&m| player(m)).collect();
    if names.is_empty() { "the other players".to_string() } else { names.join(" and ") }
}

/// The leaver, when its bound passed before every remaining member in `others` was known to have its `Leave`. Nobody
/// has to confirm it (M2 F6): it takes effect at its stamp on each machine that receives it.
pub fn left_unconfirmed(others: &[MemberKey]) -> String {
    let had = match others {
        [one] => format!("{}'s game had", player(*one)),
        _ => format!("the games of {} had all", players(others)),
    };
    format!("Left before {had} received it. They may see you as disconnected.")
}

/// The leaver, when its bound passed before agreement ever took its `Leave` (@design-reviewer's Low 1): the others
/// see only a dropped connection.
pub fn leave_not_sent(others: &[MemberKey]) -> String {
    let who = players(others);
    format!("Couldn't send your leave, so {who} will see your connection drop.")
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
            LeaveStatus::once_left(false, others, confirmed, &down(d), &down(&[]))
        };
        assert_eq!(once(&[a, b], &[b], &[a, b]), LeaveStatus::Waiting, "B confirmed, A's link dialled again");
        assert_eq!(once(&[a, b], &[a, b], &[a, b]), LeaveStatus::Settled, "both confirmed by closing");
        assert_eq!(once(&[a, b], &[], &[a, b]), LeaveStatus::Alone, "both links down, neither confirmed");
        assert_eq!(once(&[a, b], &[], &[a]), LeaveStatus::Waiting, "B's link is up");
        assert_eq!(once(&[a, b], &[b], &[b]), LeaveStatus::Waiting, "B confirmed, A's link is up");
        assert_eq!(once(&[a], &[], &[a]), LeaveStatus::Alone, "n = 2, the other's link down");
        assert_eq!(once(&[], &[], &[]), LeaveStatus::Alone, "no other member");
        assert_eq!(
            LeaveStatus::once_left(true, &[a, b], &[], &down(&[a, b]), &down(&[])),
            LeaveStatus::Settled,
            "S3's leave_settled"
        );
    }

    /// Whoever crashed and was never removed can't confirm anything. The quit waits for the others, who pass the `Leave` on,
    /// and for the silent one only while nobody else is there. Red when everybody has to confirm: every quit then takes the
    /// whole bound.
    #[test]
    fn nobody_waits_for_one_who_was_silent_before() {
        let (a, b, dead) = (MemberKey([1; 32]), MemberKey([2; 32]), MemberKey([3; 32]));
        let set = |ms: &[MemberKey]| ms.iter().copied().collect::<BTreeSet<_>>();
        let once = |others: &[MemberKey], confirmed: &[MemberKey], d: &[MemberKey]| {
            LeaveStatus::once_left(false, others, confirmed, &set(d), &set(&[dead]))
        };
        assert_eq!(once(&[a, b, dead], &[a, b], &[a, b, dead]), LeaveStatus::Settled);
        assert_eq!(once(&[a, b, dead], &[a], &[a, dead]), LeaveStatus::Waiting, "B hasn't");
        assert_eq!(once(&[dead], &[], &[]), LeaveStatus::Waiting, "nobody else is there");
        assert_eq!(once(&[dead], &[], &[dead]), LeaveStatus::Alone);
        assert_eq!(once(&[dead], &[dead], &[dead]), LeaveStatus::Settled, "it was there after all");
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

    #[test]
    fn the_messages_name_the_player() {
        let m = MemberKey([0xab; 32]);
        assert_eq!(
            dropped(m),
            "Player abababab's connection dropped. Play goes on, and this game keeps trying to reconnect."
        );
        assert_eq!(back(m), "Player abababab's connection is back.");
        let (a, b) = (MemberKey([0x0a; 32]), MemberKey([0x0b; 32]));
        assert_eq!(
            gone(m),
            "Player abababab's connection closed. You can keep playing. If their game closed, they can join again."
        );
        // The menu's note says the same in short lines, each fitting a panel row (@xr-eng's Medium).
        assert_eq!(
            LinkNote::gone(m).lines.join(" · "),
            "Player abababab's link closed · You can keep playing · A closed game can't rejoin yet"
        );
        assert!(LinkNote::gone(m).gone && !LinkNote::dropped(m).gone);
        for n in [LinkNote::dropped(m), LinkNote::gone(m)] {
            assert!(n.lines.iter().all(|l| l.chars().count() <= NOTE_LINE_MAX), "{:?}", n.lines);
        }
        assert_eq!(left(m), "Player abababab left the session.");
        assert_eq!(
            left_unconfirmed(&[m]),
            "Left before player abababab's game had received it. They may see you as disconnected."
        );
        assert_eq!(
            left_unconfirmed(&[a, b]),
            "Left before the games of player 0a0a0a0a and player 0b0b0b0b had all received it. They may see you as \
             disconnected."
        );
        // The world plays on for whoever stays, so no line sends a player off to another session, names a host or an
        // invite, or tells them to remove anyone (players have no Kick; People's "Take back invite" only uninvites).
        for line in [gone(m), dropped(m), back(m), left(m), left_unconfirmed(&[m]), leave_not_sent(&[m])] {
            for stale in
                ["can't go on", "New session", "Leave this domain", "shared", "confirm", "invite", "host", "emove"]
            {
                assert!(!line.contains(stale), "{stale}: {line}");
            }
        }
        assert!(leave_not_sent(&[m]).starts_with("Couldn't send your leave, so player abababab will see"));
    }
}
