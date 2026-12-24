//! A standing desync, told and chosen (M2 F6; @gnosarium-ux's desync-choice design 2, as @coordinator-opus ruled it
//! with @fable-reviewer's changes): when pe-diverge's episode stands, the player is told why, and where
//! the choice is open they can take another player's world from the dash's People page.
//!
//! - **The notice:** crate::desync's "Out of sync with player 1a2b: your worlds differ." is followed, once per
//!   standing kind per episode, by a line saying why it stands ([`stand_line`]). A failed take is told once per
//!   episode with its cause (no world could be had, or it went in and they still differ), never once per automatic
//!   retry. Both players pressing at once (pe-diverge's `refused_while_taking`) is told every time it happens.
//! - **The choice:** [`View`] gives the People page a "Worlds split" section, one row per member this machine is
//!   desynced with, with **Take their world** only where pe-diverge lets a player choose (`Choice`, `Tied` and after a
//!   failed take; never for a script this machine can't run, nor in the single largest group). The press is a 1.5 s
//!   hold (menu.rs), and it moves only this machine's world (`Sim::take_world`): nobody decides for anyone else.
//! - **Takes nobody pressed** (a failed self-check, the odd one out) show the same "Taking their world…" row with a
//!   short reason, so a world that shifts is never unexplained.
//! - **The other side:** while a member is taking this machine's world (`takers`, an observed fact that grants
//!   nothing), their row says so and has no button; once the pair is back in step, "Player 1a2b took your world."
//! - **Shared:** the simulation writes the view and reads the presses through [`DesyncChoice`], which the menu holds
//!   (as crate::dash_pose's `DashPoses`); a new session starts with none.
//!
//! Player text never names roots, frames, a host or a "right" world (C4; the user's no-host and no-authority facts).

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use pe_diverge::Standing;
use pe_seams::MemberKey;

use crate::people_page::name;

/// Both players pressed at once and each machine refused the other's ask: told every time.
const BOTH_TRIED: &str =
    "You both tried to take the other's world at once, so neither went through. Agree on one; only that player takes.";

/// The hold that confirms Take their world, in seconds (ruled O3).
pub const HOLD_S: f64 = 1.5;

/// What the simulation saw of the episode this reading (`Sim::desync_seen`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Seen {
    /// Why the episode stands, if it does.
    pub standing: Option<Standing>,
    /// For `Standing::Module`: the script's label.
    pub script: Option<String>,
    /// The members this machine is desynced with; empty with no episode.
    pub with: Vec<MemberKey>,
    /// Those taking this machine's world now.
    pub takers: Vec<MemberKey>,
    /// The present members grouped by being in step, this machine's group first.
    pub groups: Vec<Vec<MemberKey>>,
    /// A world is being taken here.
    pub taking: bool,
    /// Who the episode's world was last asked of (pe-diverge's `took_from`), in order, and once it went in whose it was.
    pub took_from: Vec<MemberKey>,
    /// Those whose ask for this machine's world was refused because it was taking (pe-diverge's
    /// `refused_while_taking`): not takers.
    pub refused: Vec<MemberKey>,
    /// Who is said to have dropped (crate::desync).
    pub gone: Vec<MemberKey>,
}

impl Seen {
    /// What the player is told of: nobody can take the world of somebody who dropped, and nothing of the episode shows if it
    /// is only with them.
    fn shown(mut self) -> Seen {
        let any = !self.with.is_empty();
        self.with.retain(|k| !self.gone.contains(k));
        if any && self.with.is_empty() {
            (self.standing, self.script) = (None, None);
        }
        self
    }
}

/// One row of the People page's "Worlds split" section.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub who: MemberKey,
    pub detail: String,
    /// Take their world is offered.
    pub take: bool,
}

/// What the dash shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct View {
    /// An episode stands: the dial marks People.
    pub alert: bool,
    pub rows: Vec<Row>,
}

#[derive(Default)]
struct Inner {
    view: View,
    presses: Vec<MemberKey>,
}

/// The view and the presses, shared between the simulation and the menu.
#[derive(Clone, Default)]
pub struct DesyncChoice(Arc<Mutex<Inner>>);

impl DesyncChoice {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
    /// What the dash shows now.
    pub fn view(&self) -> View {
        self.lock().view.clone()
    }
    /// The player held Take their world on `who`'s row.
    pub fn press(&self, who: MemberKey) {
        self.lock().presses.push(who);
    }
    /// The simulation's side: the presses since the last call.
    pub fn take_presses(&self) -> Vec<MemberKey> {
        std::mem::take(&mut self.lock().presses)
    }
    /// The simulation's side: the view after a reading.
    pub fn set_view(&self, v: View) {
        self.lock().view = v;
    }
    /// A new session: nothing stands.
    pub fn clear(&self) {
        *self.lock() = Inner::default();
    }
}

/// Where this machine's own take is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Idle,
    Taking,
    /// The take ended; the next reading tells whether it went in (the pairs settle) or failed.
    Ended,
    /// It went in, and the pairs have their time to come back in step.
    Settling,
}

/// The simulation's tracker (module doc).
#[derive(Default)]
pub struct Tracker {
    /// The standing kinds told this episode.
    told: Vec<Standing>,
    /// An automatic take's failure was told this episode (a pressed take's is told every time).
    failed_told: bool,
    /// The last reading stood on a failed take.
    was_failed: bool,
    /// The member this player chose to take from, until the take ends.
    pressed: Option<MemberKey>,
    phase: Phase,
    /// Who the take was from (the pressed member; for a take nobody pressed, the members pe-diverge asked, and at its end
    /// the one whose world went in), and why, when nobody pressed.
    took_from: Vec<MemberKey>,
    auto_reason: Option<&'static str>,
    /// Members seen taking this machine's world this episode.
    takers_seen: BTreeSet<MemberKey>,
    prev_with: Vec<MemberKey>,
    /// Who had dropped at the last reading: if they leave `with` now, they were taken off the list and aren't back in step.
    prev_gone: Vec<MemberKey>,
}

impl Tracker {
    /// A player's press reached the simulation and the take started.
    pub fn pressed(&mut self, who: MemberKey) {
        self.pressed = Some(who);
    }

    /// Whether a reading is due now, between the once-a-second ones (`Sim` asks every tick): a take here started or
    /// ended, or someone new is taking this machine's world. So a take that starts and ends within a second is
    /// still seen.
    pub fn due(&self, taking: bool, takers: &[MemberKey]) -> bool {
        taking != (self.phase == Phase::Taking) || takers.iter().any(|k| !self.takers_seen.contains(k))
    }

    /// One reading (once a second, and when [`Tracker::due`]): the notices to tell, and the dash's view.
    pub fn observe(&mut self, seen: &Seen) -> (Vec<String>, View) {
        let mut notices = Vec::new();
        let shown = seen.clone().shown();
        // Whoever dropped takes nothing any more. If they come back and take again, they are seen anew.
        self.takers_seen.retain(|k| !seen.gone.contains(k) && !self.prev_gone.contains(k));
        // Members who took this machine's world and are back in step (they left `with`).
        for k in self.prev_with.iter().filter(|k| !seen.with.contains(k)) {
            if self.takers_seen.remove(k) {
                notices.push(format!("{} took your world.", capitalise(&name(k))));
            }
        }
        // This machine's own take.
        if seen.taking {
            if self.phase != Phase::Taking {
                self.phase = Phase::Taking;
                self.took_from = match self.pressed {
                    Some(p) => vec![p],
                    None if !seen.took_from.is_empty() => seen.took_from.clone(),
                    None => seen.with.clone(),
                };
                self.auto_reason = self.pressed.is_none().then(|| auto_reason(seen));
                // Asks for this machine's world are refused while it takes: only those serving now still count.
                self.takers_seen.retain(|k| seen.takers.contains(k));
            }
        } else if self.phase == Phase::Taking {
            self.phase = Phase::Ended;
            // Of all those asked, only one gave its world.
            if self.pressed.is_none() && !seen.took_from.is_empty() {
                self.took_from.clone_from(&seen.took_from);
            }
        }
        let ended = matches!(self.phase, Phase::Ended | Phase::Settling);
        if ended && !self.took_from.is_empty() && self.took_from.iter().all(|k| !seen.with.contains(k)) {
            // Those taken from are back in step: it went in (others may still be split, in a 3-way split).
            let from = names(&self.took_from);
            // Unless somebody of them only went away: nobody compared the two worlds then.
            let compared = !self.took_from.iter().any(|k| seen.gone.contains(k) || self.prev_gone.contains(k));
            if compared {
                notices.push(if self.pressed.is_some() {
                    format!("You took {from}'s world.")
                } else {
                    format!("This machine took {from}'s world.")
                });
            }
            self.end_take();
        } else if ended && matches!(&seen.standing, Some(s) if *s != Standing::TakeFailed) {
            // The episode stands again for another reason: its own line says so.
            self.end_take();
        } else if self.phase == Phase::Ended && seen.standing.is_none() {
            self.phase = Phase::Settling;
        }
        let nobody_left = !self.took_from.is_empty() && self.took_from.iter().all(|k| seen.gone.contains(k));
        if self.phase == Phase::Settling && nobody_left {
            // It went in, and nobody is left to compare with. That they dropped is told by itself.
            self.end_take();
        }
        let failed = seen.standing == Some(Standing::TakeFailed);
        if failed && !self.was_failed {
            // A round of takes just failed: whoever was taking this machine's world didn't get it. Only on the reading
            // it begins, so a member who takes again while it stands is still told.
            self.takers_seen.clear();
        }
        self.was_failed = failed;
        self.takers_seen.extend(seen.takers.iter().filter(|k| !seen.gone.contains(k)));
        // A failure is told also if whoever it was from has dropped since; everything else only of those who are here.
        let failing = seen.standing.as_ref().filter(|s| **s == Standing::TakeFailed);
        match failing.or(shown.standing.as_ref()) {
            Some(Standing::TakeFailed) => {
                if matches!(self.phase, Phase::Ended | Phase::Settling) {
                    let went_in = self.phase == Phase::Settling;
                    let from = names(&self.took_from);
                    let crossed = self.took_from.iter().any(|k| seen.refused.contains(k));
                    if self.pressed.is_some() && crossed && !went_in {
                        notices.push(BOTH_TRIED.into());
                    } else if self.pressed.is_some() || !self.failed_told {
                        notices.push(if went_in {
                            format!("Took {from}'s world, but the two still differ.")
                        } else {
                            format!("Couldn't get {from}'s world. Your worlds still differ.")
                        });
                        self.failed_told |= self.pressed.is_none();
                    }
                    self.end_take();
                }
                // With no take of this machine's to account for (it went in, or there was none), there's nothing to
                // tell; the choice is offered again.
                if !self.told.contains(&Standing::TakeFailed) {
                    self.told.push(Standing::TakeFailed);
                }
            }
            Some(s) if !self.told.contains(s) => {
                notices.push(stand_line(s, &shown));
                self.told.push(s.clone());
            }
            _ => {}
        }
        if seen.with.is_empty() || (shown.with.is_empty() && self.phase == Phase::Idle) {
            // The episode is over (or none was open): start the next from nothing. So it is if it is only with somebody who
            // dropped, once no take of this machine's is under way; if they come back and still differ, it is told anew.
            *self = Tracker::default();
        }
        (self.prev_with, self.prev_gone) = (seen.with.clone(), seen.gone.clone());
        (notices, self.view(&shown))
    }

    fn end_take(&mut self) {
        self.pressed = None;
        self.phase = Phase::Idle;
        self.took_from.clear();
        self.auto_reason = None;
    }

    fn view(&self, seen: &Seen) -> View {
        let choice = matches!(seen.standing, Some(Standing::Choice | Standing::Tied | Standing::TakeFailed));
        let rows = seen
            .with
            .iter()
            .map(|k| {
                let shared = seen.groups.iter().find(|g| g.contains(k)).map_or(0, |g| g.len().saturating_sub(1));
                let split = match shared {
                    0 => "Worlds split".to_string(),
                    1 => "Worlds split · shared with 1 other".to_string(),
                    n => format!("Worlds split · shared with {n} others"),
                };
                let (detail, take) = if seen.takers.contains(k) {
                    (format!("{} is taking your world", capitalise(&name(k))), false)
                } else if seen.taking || self.phase == Phase::Settling {
                    let detail = match (self.pressed, self.auto_reason) {
                        _ if !self.took_from.is_empty() && !self.took_from.contains(k) => split,
                        (Some(_), _) | (None, None) => "Taking their world…".into(),
                        (None, Some(why)) => format!("Taking their world… ({why})"),
                    };
                    (detail, false)
                } else {
                    (split, choice)
                };
                Row { who: *k, detail, take }
            })
            .collect();
        View { alert: seen.standing.is_some(), rows }
    }
}

/// Why a take nobody pressed began: the odd one out (alone, against a group of two or more), or a fault this machine
/// found in itself (a failed self-check, a late action it couldn't apply).
fn auto_reason(seen: &Seen) -> &'static str {
    let mine = seen.groups.first().map_or(1, Vec::len);
    if mine <= 1 && seen.groups.iter().skip(1).any(|g| g.len() >= 2) {
        "out of step with everyone"
    } else {
        "this machine found a fault in itself"
    }
}

/// The notice's second line: why the episode stands (the table of design 2, section 1).
pub fn stand_line(s: &Standing, seen: &Seen) -> String {
    let with = names(&seen.with);
    match s {
        Standing::Choice => format!(
            "Your world and {with}'s have split, and neither machine found a fault in itself. Agree with them which \
             world to keep; whoever gives theirs up takes the other's, from the dash (People)."
        ),
        Standing::Tied => "There's no clear majority to follow. Agree which world to keep; you can take another \
                           player's from the dash (People)."
            .into(),
        Standing::Majority => {
            let one = if seen.with.len() == 1 { "machine is" } else { "machines are" };
            format!("{}'s {one} out of step with everyone and taking the shared world.", capitalise(&with))
        }
        Standing::Larger => {
            let others: Vec<String> = seen.groups.iter().skip(1).filter(|g| g.len() >= 2).map(|g| names(g)).collect();
            let other = match others.split_first() {
                None => format!("{} share another", capitalise(&with)),
                Some((first, rest)) => {
                    let mut s = format!("{} share another", capitalise(first));
                    for r in rest {
                        s.push_str(&format!(", and {r} another"));
                    }
                    s
                }
            };
            format!("More players share your world than any other. {other}; they can take yours from their dash.")
        }
        Standing::Module { failed, .. } => {
            let script = seen.script.as_deref().map_or("a script".to_string(), |l| format!("the script {l}"));
            if *failed {
                format!(
                    "This machine can't run {script} (its build failed here). You can keep playing, but your world \
                     stays apart from theirs."
                )
            } else {
                let cap = capitalise(&script);
                format!(
                    "{cap} hasn't arrived here yet. You can keep playing; your world stays apart from theirs until \
                     it does."
                )
            }
        }
        Standing::TakeFailed => format!("Couldn't get {with}'s world. Your worlds still differ."),
    }
}

/// "player 1a2b", "player 1a2b and player 3c4d", "player 1a2b, player 3c4d and player 5e6f" (mid-sentence, as
/// crate::desync's lines name players).
fn names(ks: &[MemberKey]) -> String {
    let all: Vec<String> = ks.iter().map(|k| name(k).replacen("Player", "player", 1)).collect();
    match all.as_slice() {
        [] => "the other player".into(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

fn capitalise(s: &str) -> String {
    let mut c = s.chars();
    c.next().map_or_else(String::new, |f| f.to_uppercase().chain(c).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An episode that is only with somebody who dropped shows nothing: no row, no mark on Kin, and no world to take.
    #[test]
    fn nobody_takes_the_world_of_somebody_who_dropped() {
        let (b, c) = (MemberKey([0x3c; 32]), MemberKey([0x5e; 32]));
        let seen = Seen { standing: Some(Standing::Choice), with: vec![b, c], ..Default::default() };
        let (said, view) = Tracker::default().observe(&Seen { gone: vec![b], ..seen.clone() });
        assert!(said.len() == 1 && !said[0].contains(&name(&b)), "{said:?}");
        assert_eq!((view.rows.iter().map(|r| r.who).collect::<Vec<_>>(), view.alert), (vec![c], true));
        let mut t = Tracker::default();
        let (said, view) = t.observe(&Seen { gone: vec![b, c], ..seen.clone() });
        assert!(said.is_empty() && view.rows.is_empty() && !view.alert, "{said:?}");
        assert_eq!(t.observe(&seen).0.len(), 1, "back, and still different: told");
    }

    /// Whoever drops while a world is being taken, in either direction, is never told to have taken or given it: they are off
    /// the list then, and not back in step. If they come back in step, it is told as ever.
    /// Red: "Player a1a1a1a1 took your world." and "You took player a1a1a1a1's world." after A's crash.
    #[test]
    fn a_take_that_somebody_s_crash_ends_is_no_take() {
        let split = one_v_one();
        let gone = |s: &Seen| Seen { gone: vec![A], ..s.clone() };
        let over = Seen::default();
        // A takes this machine's world and crashes. Later A is taken off the list.
        let taker = Seen { takers: vec![A], ..split.clone() };
        let mut t = Tracker::default();
        t.observe(&taker);
        for s in [gone(&taker), gone(&split), over.clone()] {
            assert_eq!(t.observe(&s).0, [""; 0], "{s:?}");
        }
        // The same while C stays split from both, so that the episode goes on after A.
        let three = standing(Standing::Tied, &[A, C], &[&[ME], &[A], &[C]]);
        let taker = Seen { takers: vec![A], ..three.clone() };
        let mut t = Tracker::default();
        t.observe(&taker);
        for s in [gone(&taker), gone(&three), standing(Standing::Tied, &[C], &[&[ME], &[C]])] {
            let said = t.observe(&s).0;
            assert!(!said.iter().any(|n| n.contains("took")), "{said:?}, {s:?}");
        }
        // This machine takes A's world and A crashes: it fails, or goes in with nobody left to compare with, or A is taken off
        // the list while it runs.
        let taking = Seen { standing: None, taking: true, ..split.clone() };
        let failed = Seen { standing: Some(Standing::TakeFailed), ..split.clone() };
        let went_in = Seen { standing: None, ..split.clone() };
        let couldn_t = "Couldn't get player a1a1a1a1's world. Your worlds still differ.";
        for (end, says) in [(gone(&failed), vec![couldn_t]), (gone(&went_in), vec![]), (over.clone(), vec![])] {
            for pressed in [true, false] {
                let mut t = Tracker::default();
                t.observe(&split);
                if pressed {
                    t.pressed(A);
                }
                t.observe(&taking);
                let mut said = Vec::new();
                for s in [&gone(&taking), &gone(&taking), &end, &over, &over] {
                    said.extend(t.observe(s).0);
                }
                assert_eq!(said, says, "pressed {pressed}, {end:?}");
            }
        }
        // A only drops for a moment, comes back, and the two are in step.
        let mut t = Tracker::default();
        t.observe(&split);
        t.pressed(A);
        for s in [&taking, &gone(&taking), &taking] {
            assert_eq!(t.observe(s).0, [""; 0]);
        }
        assert_eq!(t.observe(&over).0, ["You took player a1a1a1a1's world."]);
    }

    const ME: MemberKey = MemberKey([0x11; 32]);
    const A: MemberKey = MemberKey([0xa1; 32]);
    const B: MemberKey = MemberKey([0xb2; 32]);
    const C: MemberKey = MemberKey([0xc3; 32]);

    fn standing(s: Standing, with: &[MemberKey], groups: &[&[MemberKey]]) -> Seen {
        Seen {
            standing: Some(s),
            with: with.to_vec(),
            groups: groups.iter().map(|g| g.to_vec()).collect(),
            ..Seen::default()
        }
    }

    fn one_v_one() -> Seen {
        standing(Standing::Choice, &[A], &[&[ME], &[A]])
    }

    /// One against one: the reason is told once, the dial marks People, and A's row offers the take; the line names
    /// no right world, root or frame.
    #[test]
    fn a_one_v_one_tells_why_once_and_offers_the_take() {
        let mut t = Tracker::default();
        let (said, view) = t.observe(&one_v_one());
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(said[0].contains("neither machine found a fault in itself"), "{said:?}");
        for banned in ["right", "correct", "host", "frame", "root"] {
            assert!(!said[0].to_lowercase().contains(banned), "{banned}: {said:?}");
        }
        assert!(view.alert);
        assert_eq!(view.rows, vec![Row { who: A, detail: "Worlds split".into(), take: true }]);
        let (again, _) = t.observe(&one_v_one());
        assert!(again.is_empty(), "told once: {again:?}");
    }

    /// Where the choice isn't open the rows have no button: the single largest group, and a script this machine
    /// can't run; each says why.
    #[test]
    fn no_button_in_the_largest_group_or_for_a_script() {
        let mut t = Tracker::default();
        let (said, view) = t.observe(&standing(Standing::Majority, &[A], &[&[ME, B, C], &[A]]));
        assert_eq!(said, vec!["Player a1a1a1a1's machine is out of step with everyone and taking the shared world."]);
        assert!(view.rows.iter().all(|r| !r.take));
        let mut t = Tracker::default();
        let (said, view) = t.observe(&standing(Standing::Larger, &[A, B], &[&[ME, C], &[A, B]]));
        assert_eq!(
            said,
            vec![
                "More players share your world than any other. Player a1a1a1a1 and player b2b2b2b2 share another; \
                 they can take yours from their dash."
            ]
        );
        assert!(view.rows.iter().all(|r| !r.take));
        assert_eq!(view.rows[0].detail, "Worlds split · shared with 1 other");
        let mut t = Tracker::default();
        let mut s = standing(Standing::Module { module: Default::default(), failed: false }, &[A], &[&[ME], &[A]]);
        s.script = Some("9f3a07c1".into());
        let (said, view) = t.observe(&s);
        assert_eq!(
            said,
            vec![
                "The script 9f3a07c1 hasn't arrived here yet. You can keep playing; your world stays apart from \
                  theirs until it does."
            ]
        );
        assert!(!view.rows[0].take);
    }

    /// The player's take: the row says it's under way, and once the pair is back in step, "You took…". The episode
    /// over, the next one is told afresh.
    #[test]
    fn a_pressed_take_shows_its_progress_and_its_end() {
        let mut t = Tracker::default();
        t.observe(&one_v_one());
        t.pressed(A);
        let mut taking = Seen { standing: None, taking: true, ..one_v_one() };
        taking.standing = None;
        let (said, view) = t.observe(&taking);
        assert!(said.is_empty(), "{said:?}");
        assert_eq!(view.rows[0].detail, "Taking their world…");
        assert!(!view.rows[0].take && !view.alert);
        // Settling, then in step.
        let settling = Seen { taking: false, ..taking.clone() };
        assert!(t.observe(&settling).0.is_empty());
        let (said, view) = t.observe(&Seen::default());
        assert_eq!(said, vec!["You took player a1a1a1a1's world."]);
        assert!(view.rows.is_empty() && !view.alert);
        assert_eq!(t.observe(&one_v_one()).0.len(), 1, "a new episode is told again");
    }

    /// A take nobody pressed shows why on the row: the odd one out, or a fault this machine found in itself.
    #[test]
    fn an_automatic_take_shows_its_reason() {
        let mut t = Tracker::default();
        let odd = Seen { taking: true, with: vec![A, B], groups: vec![vec![ME], vec![A, B]], ..Seen::default() };
        assert_eq!(t.observe(&odd).1.rows[0].detail, "Taking their world… (out of step with everyone)");
        let mut t = Tracker::default();
        let fault = Seen { taking: true, with: vec![A], groups: vec![vec![ME], vec![A]], ..Seen::default() };
        assert_eq!(t.observe(&fault).1.rows[0].detail, "Taking their world… (this machine found a fault in itself)");
        // Its end names only those pe-diverge asked.
        let mut t = Tracker::default();
        let asked = Seen { took_from: vec![A], ..odd.clone() };
        t.observe(&asked);
        let left = Seen { taking: false, with: vec![B], groups: vec![vec![ME, A], vec![B]], ..Seen::default() };
        assert_eq!(t.observe(&left).0, vec!["This machine took player a1a1a1a1's world."]);
    }

    /// Two were asked, A out of sync with this machine and B only catching up with it, and B's world went in (found by
    /// @design-reviewer): B is named alone. If neither gave one, both are. Red with those asked named: "player A and player
    /// B's world", though A gave nothing.
    #[test]
    fn the_end_of_a_take_names_only_the_one_whose_world_went_in() {
        let asked = Seen {
            taking: true,
            with: vec![A],
            groups: vec![vec![ME], vec![A], vec![B]],
            took_from: vec![A, B],
            ..Seen::default()
        };
        let mut t = Tracker::default();
        t.observe(&asked);
        let went_in = Seen { taking: false, took_from: vec![B], ..asked.clone() };
        let mut said = t.observe(&went_in).0;
        said.extend(t.observe(&Seen::default()).0);
        assert_eq!(said, vec!["This machine took player b2b2b2b2's world."]);
        let mut t = Tracker::default();
        t.observe(&asked);
        let failed = Seen { standing: Some(Standing::TakeFailed), taking: false, ..asked };
        let said = t.observe(&failed).0;
        assert_eq!(said, vec!["Couldn't get player a1a1a1a1 and player b2b2b2b2's world. Your worlds still differ."]);
    }

    /// A failed take is told with its cause, once per episode however often the automatic retry fails; the button
    /// comes back (a player may still choose).
    #[test]
    fn a_failed_take_is_told_once_with_its_cause() {
        let mut t = Tracker::default();
        let fault = Seen { taking: true, with: vec![A], groups: vec![vec![ME], vec![A]], ..Seen::default() };
        let failed = Seen { standing: Some(Standing::TakeFailed), taking: false, ..fault.clone() };
        t.observe(&fault);
        let (said, view) = t.observe(&failed);
        assert_eq!(said, vec!["Couldn't get player a1a1a1a1's world. Your worlds still differ."]);
        assert!(view.rows[0].take, "the choice is open after a failed take");
        // A retry that goes in but leaves the worlds apart: not told again this episode.
        t.observe(&fault);
        t.observe(&Seen { taking: false, ..fault.clone() });
        assert!(t.observe(&failed).0.is_empty());
        // A new episode whose take went in and still differs says so.
        t.observe(&Seen::default());
        t.observe(&fault);
        t.observe(&Seen { taking: false, ..fault.clone() });
        assert_eq!(t.observe(&failed).0, vec!["Took player a1a1a1a1's world, but the two still differ."]);
    }

    /// Both players press at once: each machine refuses the other's ask while taking (pe-diverge's
    /// `refused_while_taking`, not a taker), so both fail; told each time, with no tie-break, and the button is back.
    #[test]
    fn both_pressing_at_once_is_told_and_the_choice_stays_open() {
        let mut t = Tracker::default();
        t.observe(&one_v_one());
        for _ in 0..2 {
            t.pressed(A);
            let (_, view) = t.observe(&Seen { standing: None, taking: true, refused: vec![A], ..one_v_one() });
            assert_eq!(view.rows[0].detail, "Taking their world…");
            let failed = Seen { standing: Some(Standing::TakeFailed), refused: vec![A], ..one_v_one() };
            let (said, view) = t.observe(&failed);
            assert_eq!(
                said,
                vec![
                    "You both tried to take the other's world at once, so neither went through. Agree on one; only \
                     that player takes."
                ]
            );
            assert_eq!(view.rows, vec![Row { who: A, detail: "Worlds split".into(), take: true }]);
        }
        // A plain failure (nobody else asked) keeps its own line.
        t.pressed(A);
        t.observe(&Seen { standing: None, taking: true, ..one_v_one() });
        let failed = Seen { standing: Some(Standing::TakeFailed), ..one_v_one() };
        assert_eq!(t.observe(&failed).0, vec!["Couldn't get player a1a1a1a1's world. Your worlds still differ."]);
    }

    /// One against one against one: a press names only the pressed member; once that pair is back in step the end is
    /// told and the choice is open again for the other.
    #[test]
    fn a_three_way_take_names_the_pressed_and_frees_the_other_row() {
        let mut t = Tracker::default();
        let three = standing(Standing::Tied, &[A, B], &[&[ME], &[A], &[B]]);
        t.observe(&three);
        t.pressed(A);
        t.observe(&Seen { standing: None, taking: true, ..three.clone() });
        let one_left = standing(Standing::Choice, &[B], &[&[ME, A], &[B]]);
        let (said, view) = t.observe(&Seen { standing: None, ..one_left.clone() });
        assert_eq!(said, vec!["You took player a1a1a1a1's world."]);
        assert!(!view.rows[0].take, "nothing stands yet");
        let (said, view) = t.observe(&one_left);
        assert_eq!(said.len(), 1, "Choice is a new kind this episode: {said:?}");
        assert_eq!(view.rows, vec![Row { who: B, detail: "Worlds split".into(), take: true }]);
        // pe-diverge's late TakeFailed after a take that went in tells nothing and keeps the choice open.
        let (said, view) = t.observe(&standing(Standing::TakeFailed, &[B], &[&[ME, A], &[B]]));
        assert!(said.is_empty(), "{said:?}");
        assert!(view.rows[0].take);
    }

    /// A take that starts and ends between two once-a-second readings is still seen: `due` asks for a reading.
    #[test]
    fn a_fast_take_is_due_a_reading() {
        let mut t = Tracker::default();
        t.observe(&one_v_one());
        assert!(!t.due(false, &[]));
        assert!(t.due(true, &[]), "a take started");
        t.observe(&Seen { standing: None, taking: true, ..one_v_one() });
        assert!(!t.due(true, &[]));
        assert!(t.due(false, &[]), "it ended");
        t.observe(&Seen { standing: None, ..one_v_one() });
        assert!(t.due(false, &[A]), "someone new is taking this machine's world");
        let (_, view) = t.observe(&Seen { standing: None, takers: vec![A], ..one_v_one() });
        assert_eq!(view.rows[0].detail, "Player a1a1a1a1 is taking your world");
        assert!(!t.due(false, &[A]));
    }

    /// While this machine stands on a failed take, B takes again and lands: B is told, and no reading is due between
    /// the once-a-second ones while B's take runs.
    #[test]
    fn a_taker_while_a_failed_take_stands_is_told() {
        let mut t = Tracker::default();
        t.observe(&one_v_one());
        t.pressed(A);
        t.observe(&Seen { standing: None, taking: true, ..one_v_one() });
        let failed = Seen { standing: Some(Standing::TakeFailed), ..one_v_one() };
        t.observe(&failed);
        let taken = Seen { takers: vec![A], ..failed.clone() };
        assert!(t.due(false, &[A]));
        t.observe(&taken);
        assert!(!t.due(false, &[A]), "seen once is enough");
        t.observe(&taken);
        assert!(!t.due(false, &[A]));
        assert_eq!(t.observe(&Seen::default()).0, vec!["Player a1a1a1a1 took your world."]);
    }

    /// A pressed take that fails is answered every time; an automatic retry's failure only once an episode.
    #[test]
    fn a_pressed_failure_is_told_each_time() {
        let mut t = Tracker::default();
        t.observe(&one_v_one());
        let failed = Seen { standing: Some(Standing::TakeFailed), ..one_v_one() };
        for _ in 0..2 {
            t.pressed(A);
            t.observe(&Seen { standing: None, taking: true, ..one_v_one() });
            assert_eq!(t.observe(&failed).0.len(), 1);
        }
    }

    /// Two or more other groups larger than one are all named.
    #[test]
    fn larger_names_every_other_group() {
        let seen = standing(Standing::Larger, &[A, B, C, ME], &[&[ME, ME, ME], &[A, B], &[C, ME]]);
        assert_eq!(
            stand_line(&Standing::Larger, &seen),
            "More players share your world than any other. Player a1a1a1a1 and player b2b2b2b2 share another, \
             and player c3c3c3c3 and player 11111111 another; they can take yours from their dash."
        );
    }

    /// The other side: while A takes this machine's world the row says so and offers nothing; back in step, "took
    /// your world".
    #[test]
    fn the_donor_sees_the_take_and_its_end() {
        let mut t = Tracker::default();
        t.observe(&one_v_one());
        let (_, view) = t.observe(&Seen { takers: vec![A], ..one_v_one() });
        assert_eq!(view.rows, vec![Row { who: A, detail: "Player a1a1a1a1 is taking your world".into(), take: false }]);
        let (said, _) = t.observe(&Seen::default());
        assert_eq!(said, vec!["Player a1a1a1a1 took your world."]);
    }

    #[test]
    fn the_shared_slot_carries_presses_one_way_and_the_view_the_other() {
        let s = DesyncChoice::default();
        s.press(A);
        s.press(B);
        assert_eq!(s.take_presses(), vec![A, B]);
        assert!(s.take_presses().is_empty());
        s.set_view(View { alert: true, rows: vec![] });
        assert!(s.view().alert);
        s.clear();
        assert_eq!(s.view(), View::default());
    }
}
