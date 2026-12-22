//! "Changes aren't settling: waiting on Player 1a2b." (M2 F6 piece D item 9; the coordinator's ruling, condition 3,
//! and the coordinator's words).
//!
//! On the switch a frame is **settled** below the history horizon `h`, the lowest over the present members of each
//! one's `H_a`. One member holds `h` still for everyone: a silent one, a caught liar (`BrokenPromise`) or an
//! equivocator (`Equivocation`), and a flooder's shed entries leave holes that do the same. Play goes on.
//! What waits on `h`: the settled label and the settled frame signature, a jump or "Catch up" past it, repair after a
//! lost re-run, and the settled outcomes pe-api gives. So the display names the member holding it.
//!
//! - **When:** once the present is [`SHOW_AFTER`] past `h` (the same 2 s as the membership news' `TELL_AFTER`: a UI
//!   choice, fixed so the line doesn't follow load; @world-chunks), and gone as soon as it isn't.
//! - **Who:** the holder pe-agree names ([`pe_seams::EntrySource::horizon_holder`]), never this machine's own member.
//!   A holder already shown as not responding (crate::responding) has that line; it gets no second one. A joiner
//!   shown as joining (crate::responding::Joining) holds `h` at its `Admit` until it has its world, so it isn't named
//!   while it is shown so: past [`crate::responding::JOINING_SHOWN_FOR`] it is judged like any member
//!   (@fable-reviewer).
//! - **No remedy, for anyone** (M3 A8): a kick would release `h`, but it throws away what the member did while away,
//!   and the user ruled that a silent machine is never dropped. So the line tells no one to kick, and doesn't push
//!   players against each other. An admin who wants to kick still can, and a member proven to misbehave is split off
//!   without anyone acting (app.md 4.1e).
//! - **The implausible indicator,** for admins only: the line says the member's actions break this world's rules here
//!   when pe-agree's fault rule judges
//!   the member's chain implausible now ([`pe_seams::Agreement::implausible_now`]), or once it was proven to
//!   equivocate or break its stamping promise here. A silent member is not misbehaving and isn't marked. The console
//!   tells an admin once when a member holding `h` that long is first marked.

use std::collections::BTreeSet;
use std::time::Duration;

use pe_seams::{AgreeEvent, Frame, MemberKey};

use crate::leave::{capitalized, player};

/// How far the present must be past `h` before the line shows.
pub const SHOW_AFTER: Duration = Duration::from_secs(2);

/// What [`Settling::observe`] reads.
pub struct Reading<'a> {
    /// The present frame.
    pub present: Frame,
    /// pe-agree's history horizon.
    pub horizon: Option<Frame>,
    /// The present member whose `H_a` gives `h`, and that `H_a`.
    pub holder: Option<(MemberKey, Frame)>,
    /// The world's rate: frames to seconds.
    pub rate_hz: u32,
    /// This machine's member.
    pub me: Option<MemberKey>,
    /// Whether this machine's member holds the admin grant.
    pub admin: bool,
    /// The members shown as not responding here.
    pub quiet: &'a BTreeSet<MemberKey>,
    /// The joiners shown as joining here: never named.
    pub catching_up: &'a BTreeSet<MemberKey>,
    /// pe-agree's fault rule: whether a member's chain is implausible here now.
    pub implausible: &'a dyn Fn(MemberKey) -> bool,
}

/// What [`Settling::observe`] says.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Said {
    /// The status line's part about settling, or `None`.
    pub status: Option<String>,
    /// Lines for the console.
    pub console: Vec<String>,
}

/// The settled frame's display: who holds it, and who was proven to misbehave.
#[derive(Clone, Debug, Default)]
pub struct Settling {
    /// Members proven here to equivocate or to break their stamping promise.
    proven: BTreeSet<MemberKey>,
    /// Members the console has told an admin are implausible.
    marked: BTreeSet<MemberKey>,
    /// The holder the status line names now.
    shown: Option<MemberKey>,
}

/// Whether the present is [`SHOW_AFTER`] or more past `h`.
pub fn held_long(present: Frame, horizon: Option<Frame>, rate_hz: u32) -> bool {
    let after = SHOW_AFTER.as_secs() * u64::from(rate_hz.max(1));
    horizon.is_some_and(|h| present.0.saturating_sub(h.0) >= after)
}

impl Settling {
    /// Whether a holder is named now. While none is and `h` isn't held long, [`Settling::observe`] says nothing, so
    /// the caller may skip the reading.
    pub fn showing(&self) -> bool {
        self.shown.is_some()
    }

    /// The proofs among agreement's `events`. A member that leaves or is kicked takes its proof with it.
    pub fn events(&mut self, events: &[AgreeEvent]) {
        for e in events {
            match *e {
                AgreeEvent::Equivocation { author, .. } | AgreeEvent::BrokenPromise { author, .. } => {
                    self.proven.insert(author);
                }
                // (M3 A8, 1i) A new game's membership is a new one.
                AgreeEvent::Left { member, undone: false, .. }
                | AgreeEvent::Kicked { member, undone: false, .. }
                | AgreeEvent::Returned { member, undone: false, .. } => {
                    self.proven.remove(&member);
                    self.marked.remove(&member);
                }
                _ => {}
            }
        }
    }

    /// Who holds `h` now, as this machine sees it.
    pub fn observe(&mut self, r: &Reading) -> Said {
        let mut said = Said::default();
        let held = match (r.horizon, r.holder) {
            (Some(h), Some((k, _)))
                if Some(k) != r.me && !r.catching_up.contains(&k) && held_long(r.present, r.horizon, r.rate_hz) =>
            {
                Some((k, h))
            }
            _ => None,
        };
        let flagged = |k: MemberKey| self.proven.contains(&k) || (r.implausible)(k);
        if r.admin
            && let Some((k, _)) = held.filter(|(k, _)| flagged(*k))
            && self.marked.insert(k)
        {
            said.console.push(format!("{}'s actions break this world's rules here.", capitalized(player(k))));
        }
        let name = held.map(|(k, _)| k);
        if name != self.shown {
            match held {
                Some((k, h)) => said.console.push(format!(
                    "{} is holding settling (settled up to frame {}, present {}).",
                    capitalized(player(k)),
                    h.0,
                    r.present.0
                )),
                None => said.console.push(SETTLING_AGAIN.to_string()),
            }
            self.shown = name;
        }
        said.status = held.filter(|(k, _)| !r.quiet.contains(k)).map(|(k, _)| not_settling(k, r.admin && flagged(k)));
        said
    }
}

/// The console's line when nothing holds settling any more.
pub const SETTLING_AGAIN: &str = "Changes are settling again.";

/// The status line naming `k` as the holder; `marked`, the admins' implausible indicator.
pub fn not_settling(k: MemberKey, marked: bool) -> String {
    let who = capitalized(player(k));
    if marked {
        format!("Changes aren't settling: {who}'s actions break this world's rules here.")
    } else {
        format!("Changes aren't settling: waiting on {who}.")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: MemberKey = MemberKey([0x1a; 32]);
    const B: MemberKey = MemberKey([0x2b; 32]);
    const C: MemberKey = MemberKey([0x3c; 32]);
    const RATE: u32 = 60;
    static NONE: BTreeSet<MemberKey> = BTreeSet::new();

    fn read<'a>(
        present: u64,
        h: u64,
        holder: MemberKey,
        admin: bool,
        quiet: &'a BTreeSet<MemberKey>,
        implausible: &'a dyn Fn(MemberKey) -> bool,
    ) -> Reading<'a> {
        Reading {
            present: Frame(present),
            horizon: Some(Frame(h)),
            holder: Some((holder, Frame(h))),
            rate_hz: RATE,
            me: Some(ME),
            admin,
            quiet,
            catching_up: &NONE,
            implausible,
        }
    }

    /// The ruling's row: one member holds `h` still, and the line names it once the present is 2 s past.
    #[test]
    fn one_member_holding_h_still_is_named_after_two_seconds() {
        let quiet = BTreeSet::new();
        let none = |_: MemberKey| false;
        let mut s = Settling::default();
        assert_eq!(s.observe(&read(119 + 300, 300, B, false, &quiet, &none)), Said::default(), "under 2 s");
        let said = s.observe(&read(120 + 300, 300, B, false, &quiet, &none));
        assert_eq!(said.status.as_deref(), Some("Changes aren't settling: waiting on Player 2b2b2b2b."));
        assert_eq!(said.console.len(), 1, "{said:?}");
        // Still held: the same line, told on the console once.
        let said = s.observe(&read(900, 300, B, false, &quiet, &none));
        assert!(said.status.is_some() && said.console.is_empty(), "{said:?}");
        // Another member now holds it: named instead.
        let said = s.observe(&read(1000, 400, C, false, &quiet, &none));
        assert!(said.status.unwrap().contains("Player 3c3c3c3c"));
        // h moves up again: the line goes.
        let said = s.observe(&read(1001, 990, C, false, &quiet, &none));
        assert_eq!((said.status, said.console), (None, vec![SETTLING_AGAIN.to_string()]));
    }

    #[test]
    fn an_admin_reads_the_implausible_mark() {
        let quiet = BTreeSet::new();
        let none = |_: MemberKey| false;
        let mut s = Settling::default();
        let line = s.observe(&read(600, 300, B, true, &quiet, &none)).status.unwrap();
        assert_eq!(line, "Changes aren't settling: waiting on Player 2b2b2b2b.", "silent: no mark");
        // pe-agree's fault rule judges B implausible: admins see the mark, others don't.
        let b_bad = |k: MemberKey| k == B;
        let said = s.observe(&read(501, 300, B, true, &quiet, &b_bad));
        assert_eq!(
            said.status.as_deref(),
            Some("Changes aren't settling: Player 2b2b2b2b's actions break this world's rules here.")
        );
        assert_eq!(said.console.len(), 1, "told once: {said:?}");
        assert!(s.observe(&read(502, 300, B, true, &quiet, &b_bad)).console.is_empty());
        let mut other = Settling::default();
        let line = other.observe(&read(501, 300, B, false, &quiet, &b_bad)).status.unwrap();
        assert_eq!(line, "Changes aren't settling: waiting on Player 2b2b2b2b.", "no mark");
        // A proof (an equivocation) marks C for good, until it leaves.
        let mut s = Settling::default();
        s.events(&[AgreeEvent::Equivocation { author: C, chain: pe_seams::ChainId(pe_seams::Hash([0; 32])), seq: 4 }]);
        assert!(
            s.observe(&read(500, 300, C, true, &quiet, &none)).status.unwrap().contains("break this world's rules")
        );
        s.events(&[AgreeEvent::Kicked {
            member: C,
            at: Frame(450),
            undone: false,
            reason: pe_seams::RemoveReason::Admin,
        }]);
        assert!(
            !s.observe(&read(501, 300, C, true, &quiet, &none)).status.unwrap().contains("break this world's rules")
        );
    }

    /// (@fable-reviewer) A joiner shown as joining holds `h` at its `Admit` until it has its world: it
    /// isn't named, nor marked to an admin, until it is no longer shown so. And a member holding `h` under 2 s isn't
    /// told to an admin as implausible: nothing is held yet.
    #[test]
    fn a_joiner_shown_as_joining_is_not_named_and_a_brief_holder_is_not_marked() {
        let quiet = BTreeSet::new();
        let b_bad = |k: MemberKey| k == B;
        let joining = BTreeSet::from([B]);
        let mut s = Settling::default();
        let r = Reading { catching_up: &joining, ..read(900, 300, B, true, &quiet, &b_bad) };
        assert_eq!(s.observe(&r), Said::default(), "B is joining");
        assert_eq!(s.observe(&read(400, 300, B, true, &quiet, &b_bad)), Said::default(), "held under 2 s");
        // No longer shown as joining: judged like any member, marked and told once.
        let said = s.observe(&read(901, 300, B, true, &quiet, &b_bad));
        assert_eq!(said.console.len(), 2, "the mark and the holder: {said:?}");
        assert!(said.status.unwrap().contains("break this world's rules"));
    }

    /// (M3 A8) However long a member holds `h`, and whether or not it is flagged, no line tells an admin to kick it: a
    /// kick throws away what it did while away. Red before: an admin read "Kicking them lets it settle." after 5 s, and
    /// at once for a flagged member.
    #[test]
    fn no_line_ever_tells_an_admin_to_kick() {
        let quiet = BTreeSet::new();
        let none = |_: MemberKey| false;
        let b_bad = |k: MemberKey| k == B;
        for implausible in [&none as &dyn Fn(MemberKey) -> bool, &b_bad] {
            let mut s = Settling::default();
            for held_s in [2, 5, 60, 3600] {
                let said = s.observe(&read(300 + held_s * u64::from(RATE), 300, B, true, &quiet, implausible));
                let line = said.status.expect("the holder is named");
                assert!(line.contains("Player 2b2b2b2b"), "{line}");
                for l in said.console.iter().chain([&line]) {
                    assert!(!l.to_lowercase().contains("kick"), "{held_s} s: {l}");
                }
            }
        }
    }

    #[test]
    fn a_holder_shown_as_not_responding_gets_no_second_line_and_this_machine_is_never_named() {
        let none = |_: MemberKey| false;
        let mut s = Settling::default();
        let quiet = BTreeSet::from([B]);
        let said = s.observe(&read(500, 300, B, true, &quiet, &none));
        assert_eq!(said.status, None, "the not-responding line names B already");
        assert_eq!(said.console.len(), 1, "the console still says why nothing settles: {said:?}");
        let mut s = Settling::default();
        assert_eq!(s.observe(&read(500, 300, ME, true, &BTreeSet::new(), &none)), Said::default());
    }
}
