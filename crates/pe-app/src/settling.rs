//! "Changes aren't settling: waiting on Player 1a2b." (M2 F6 piece D item 9; the coordinator's ruling, condition 3,
//! and the coordinator's words).
//!
//! On the switch a frame is **settled** below the history horizon `h`, the lowest over the present members of each
//! one's `H_a`. One member holds `h` still for everyone: a silent one, a caught liar (`BrokenPromise`) or an
//! equivocator (`Equivocation`), and a flooder's shed entries leave holes that do the same. Nothing but the settled
//! label and the settled signature waits on `h`, and an admin's kick releases it. So the display names the member
//! holding it and the remedy.
//!
//! - **When:** once the present is [`SHOW_AFTER`] past `h` (the same 2 s as the membership news' `TELL_AFTER`: a UI
//!   choice, fixed so the line doesn't follow load; @world-chunks), and gone as soon as it isn't.
//! - **Who:** the holder pe-agree names ([`pe_seams::EntrySource::horizon_holder`]), never this machine's own member.
//!   A holder already shown as not responding (crate::responding) has that line; it gets no second one. A joiner
//!   shown as joining (crate::responding::Joining) holds `h` at its `Admit` until it has its world, so it isn't named
//!   while it is shown so: past [`crate::responding::JOINING_SHOWN_FOR`] it is judged like any member
//!   (@fable-reviewer).
//! - **The remedy,** for admins only: "Kicking them lets it settle.", once the present is [`HINT_AFTER`] past `h`
//!   (at once for a flagged member). Everyone else is told nothing to do, so the line doesn't push players against
//!   each other.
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

/// How far the present must be past `h` before admins read the kick hint for a holder that isn't flagged: the floor
/// of the "isn't responding" bound (crate::responding), so a slow but honest member isn't kicked for a short lag
/// (the coordinator's ruling).
pub const HINT_AFTER: Duration = Duration::from_secs(5);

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
                AgreeEvent::Left { member, undone: false, .. } | AgreeEvent::Kicked { member, undone: false, .. } => {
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
            said.console.push(format!(
                "{}'s actions break this world's rules here. Kicking them lets changes settle.",
                capitalized(player(k))
            ));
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
        let hint_after = HINT_AFTER.as_secs() * u64::from(r.rate_hz.max(1));
        said.status = held.filter(|(k, _)| !r.quiet.contains(k)).map(|(k, h)| {
            let marked = r.admin && flagged(k);
            not_settling(k, marked, marked || (r.admin && r.present.0.saturating_sub(h.0) >= hint_after))
        });
        said
    }
}

/// The console's line when nothing holds settling any more.
pub const SETTLING_AGAIN: &str = "Changes are settling again.";

/// The status line naming `k` as the holder: `marked`, the admins' implausible indicator (which carries the hint);
/// `hint`, the admins' remedy.
pub fn not_settling(k: MemberKey, marked: bool, hint: bool) -> String {
    let who = capitalized(player(k));
    if marked {
        format!("Changes aren't settling: {who}'s actions break this world's rules here. Kicking them lets it settle.")
    } else if hint {
        format!("Changes aren't settling: waiting on {who}. Kicking them lets it settle.")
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
    fn an_admin_reads_the_remedy_and_the_implausible_mark() {
        let quiet = BTreeSet::new();
        let none = |_: MemberKey| false;
        let mut s = Settling::default();
        let line = s.observe(&read(600, 300, B, true, &quiet, &none)).status.unwrap();
        assert_eq!(
            line, "Changes aren't settling: waiting on Player 2b2b2b2b. Kicking them lets it settle.",
            "silent: no mark"
        );
        // pe-agree's fault rule judges B implausible: admins see the mark, others don't.
        let b_bad = |k: MemberKey| k == B;
        let said = s.observe(&read(501, 300, B, true, &quiet, &b_bad));
        assert_eq!(
            said.status.as_deref(),
            Some(
                "Changes aren't settling: Player 2b2b2b2b's actions break this world's rules here. Kicking them lets \
                 it settle."
            )
        );
        assert_eq!(said.console.len(), 1, "told once: {said:?}");
        assert!(s.observe(&read(502, 300, B, true, &quiet, &b_bad)).console.is_empty());
        let mut other = Settling::default();
        let line = other.observe(&read(501, 300, B, false, &quiet, &b_bad)).status.unwrap();
        assert_eq!(line, "Changes aren't settling: waiting on Player 2b2b2b2b.", "no remedy, no mark");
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

    /// (The coordinator's ruling) A slow but honest member can hold `h` 2 to 5 s (a slow link, a loaded
    /// machine): the admins' kick hint waits for 5 s, as "isn't responding" does. A flagged member's comes at once.
    #[test]
    fn an_admin_s_kick_hint_waits_five_seconds_unless_the_holder_is_flagged() {
        let quiet = BTreeSet::new();
        let none = |_: MemberKey| false;
        let b_bad = |k: MemberKey| k == B;
        let mut s = Settling::default();
        let line = |s: &mut Settling, present| s.observe(&read(present, 300, B, true, &quiet, &none)).status;
        assert_eq!(line(&mut s, 300 + 299).as_deref(), Some("Changes aren't settling: waiting on Player 2b2b2b2b."));
        assert_eq!(
            line(&mut s, 300 + 300).as_deref(),
            Some("Changes aren't settling: waiting on Player 2b2b2b2b. Kicking them lets it settle.")
        );
        let mut s = Settling::default();
        let line = s.observe(&read(300 + 120, 300, B, true, &quiet, &b_bad)).status.unwrap();
        assert!(line.ends_with("break this world's rules here. Kicking them lets it settle."), "{line}");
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
