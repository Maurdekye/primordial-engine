//! (Regions; `docs/spec/world-model.md` 3.5f) A machine that can't build a script the others run plays on in its own version: from then on it says nothing of the game to anybody and hears nothing of it
//! ([`crate::traffic::Counted::falls_silent`]), as if its line were cut. So nobody waits for it, and nothing that it has otherwise counts for them.
//!
//! - **Only a build that really failed** begins this, never a slow one. And only once the script's start is certain: up to then somebody else's failure may still cancel it.
//! - **It says so first,** with the scripts' names, and again every [`SAY`], to whoever comes later. Those words alone still go through. Each says it of itself: nobody's word about somebody else counts.
//! - **The others leave it out** of whoever they ask or wait for from the first word on, as long as it is in the game by the same admission.
//! - **It ends by itself** once nobody of them is there any more. If one of them comes back it begins anew.
//!
//! What both sides read is here too. There is no I/O.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use pe_seams::returning::Scripts;
use pe_seams::{Frame, HostTime, MemberKey};

use crate::leave::{capitalized, player};

/// How often it is said again.
pub const SAY: Duration = Duration::from_secs(5);

/// What there is to see on each tick.
pub struct Seen<'a> {
    /// Since when each member is in the game.
    pub since: &'a BTreeMap<MemberKey, Frame>,
    /// Those this machine has a line to, whether anything of the game goes over it or not.
    pub up: &'a [MemberKey],
    /// Scripts that run in the world here and whose build failed, their start certain.
    pub failed: Scripts,
}

/// What stands at the top of Domains.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Shown {
    pub line: String,
    /// Whether "leave and join again" is offered.
    pub joins_again: bool,
}

#[derive(Debug, Default)]
pub struct OwnVersion {
    /// Those that this machine couldn't build, and to whom it said so.
    own: Scripts,
    to: BTreeSet<MemberKey>,
    /// One of them runs in this machine's world now.
    runs: bool,
    silent: bool,
    next: Option<HostTime>,
    others: BTreeMap<MemberKey, (Frame, Scripts)>,
    told: BTreeSet<MemberKey>,
    shown: Option<Shown>,
}

impl OwnVersion {
    /// One tick. What is to be said to everybody now, if anything is.
    pub fn tick(&mut self, seen: Seen<'_>, now: HostTime) -> Option<Scripts> {
        // Whoever came in anew has built what runs.
        self.others.retain(|k, (since, _)| seen.since.get(k) == Some(since));
        self.runs = !seen.failed.is_empty();
        self.own.extend(seen.failed);
        let was = self.silent;
        self.silent = self.runs && !seen.up.is_empty() || seen.up.iter().any(|k| self.to.contains(k));
        if self.silent {
            self.to.extend(seen.up);
        }
        self.shown = self.line();
        if !self.silent || (was && self.next.is_some_and(|at| now < at)) {
            return None;
        }
        self.next = Some(now.plus(SAY));
        Some(self.own.clone())
    }

    /// `of` says that they couldn't build these. `since`: since when they are in the game, if they are.
    pub fn hears(&mut self, of: MemberKey, since: Option<Frame>, scripts: Scripts) {
        if let Some(since) = since {
            self.others.insert(of, (since, scripts));
        }
    }

    /// Whether nothing of the game goes out or comes in here.
    pub fn is_silent(&self) -> bool {
        self.silent
    }

    /// To whom nothing goes out, and from whom nothing comes in: to everybody, or to these. It holds before their line is up again as well.
    pub fn is_silent_to(&self) -> (bool, &BTreeSet<MemberKey>) {
        (self.runs, &self.to)
    }

    /// Whether nobody can come into this player's version: they'd have a script that this machine doesn't have, or the others hear nothing of them.
    pub fn is_closed(&self) -> bool {
        self.silent || self.runs
    }

    /// Whether `of` plays on in a version of their own: nobody asks them for anything, or waits for them.
    pub fn is_apart(&self, of: &MemberKey) -> bool {
        self.others.contains_key(of)
    }

    /// What is told once, for each player whose machine couldn't build one.
    pub fn take_notice(&mut self, me: &MemberKey) -> Option<String> {
        self.told.retain(|k| k == me || self.others.contains_key(k));
        let own = self.silent.then_some(*me).filter(|k| !self.told.contains(k));
        let who = own.or_else(|| self.others.keys().find(|k| !self.told.contains(*k)).copied())?;
        self.told.insert(who);
        if who == *me { Some(own_line(&self.own)) } else { self.others.get(&who).map(|(_, of)| line_of(&who, of)) }
    }

    /// What stands at the top of Domains now.
    pub fn shown(&self) -> Option<&Shown> {
        self.shown.as_ref()
    }

    fn line(&self) -> Option<Shown> {
        if self.silent {
            return Some(Shown { line: own_line(&self.own), joins_again: true });
        }
        let lines: Vec<String> = self.others.iter().map(|(who, (_, of))| line_of(who, of)).collect();
        (!lines.is_empty()).then(|| Shown { line: lines.join(" "), joins_again: false })
    }
}

/// Whom of `lines`, those there is a line to, this machine counts as there. Whoever left doesn't, also where their line hasn't closed yet. But whoever is silent (`silent`) hears of nobody who comes in or leaves: for them everybody with
/// a line counts, and so somebody who came in since hears why nothing comes from here.
pub fn there(
    lines: impl Iterator<Item = MemberKey>,
    since: &BTreeMap<MemberKey, Frame>,
    silent: bool,
) -> Vec<MemberKey> {
    let up: BTreeSet<MemberKey> = lines.filter(|k| silent || since.contains_key(k)).collect();
    up.into_iter().collect()
}

fn own_line(of: &Scripts) -> String {
    format!("Your PC couldn't build {}, so you're playing on in your own version.", scripts(of))
}

fn line_of(who: &MemberKey, of: &Scripts) -> String {
    let who = player(*who);
    format!("{}'s PC couldn't build {}, so they're playing on in their own version.", capitalized(who), scripts(of))
}

/// What a player reads who was still coming in, as the end of "Couldn't join the session: …".
pub fn ends_a_join(of: &Scripts) -> String {
    format!("your PC couldn't build {}", scripts(of))
}

/// `the script "Door"`, `the scripts "Door" and "Lift"`. One without a name is "a script".
fn scripts(of: &Scripts) -> String {
    let mut names: Vec<String> = of.values().filter(|n| !n.is_empty()).map(|n| format!("\"{n}\"")).collect();
    names.sort();
    match (of.len(), names.as_slice()) {
        (1, [one]) => format!("the script {one}"),
        (n, [some @ .., last]) if n == some.len() + 1 && n > 1 => {
            format!("the scripts {} and {last}", some.join(", "))
        }
        (0 | 1, _) => "a script".into(),
        (n, _) => format!("{n} scripts"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ANA: MemberKey = MemberKey([1; 32]);
    const BEN: MemberKey = MemberKey([2; 32]);
    const CARL: MemberKey = MemberKey([3; 32]);

    fn at(secs: u32) -> HostTime {
        HostTime(i64::from(secs) * 1_000_000_000)
    }

    fn door() -> Scripts {
        [([7; 32], "Door".to_owned())].into()
    }

    fn see(o: &mut OwnVersion, up: &[MemberKey], failed: Scripts, secs: u32) -> Option<Scripts> {
        let since = [(ANA, Frame(0)), (BEN, Frame(60))].into();
        o.tick(Seen { since: &since, up, failed }, at(secs))
    }

    /// It is said at once and every five seconds, and only while somebody is there. Once they have all left the silence ends, and begins anew as they come back, though the script may no longer run here by then. Red with the
    /// silence going by what runs now alone, and with one that goes on by itself.
    #[test]
    fn whoever_cant_build_one_is_silent_as_long_as_somebody_is_there() {
        let mut o = OwnVersion::default();
        assert_eq!((see(&mut o, &[BEN], Scripts::new(), 0), o.is_silent()), (None, false));
        assert_eq!((see(&mut o, &[BEN], door(), 1), o.is_silent()), (Some(door()), true));
        assert_eq!(see(&mut o, &[BEN], door(), 2), None);
        assert_eq!(see(&mut o, &[BEN], door(), 6), Some(door()));
        assert_eq!((see(&mut o, &[], door(), 7), o.is_silent(), o.is_closed()), (None, false, true));
        // Alone they took it out: then anybody else can come in, and Ben hears it again.
        assert_eq!((see(&mut o, &[CARL], Scripts::new(), 8), o.is_silent(), o.is_closed()), (None, false, false));
        assert_eq!((see(&mut o, &[BEN], Scripts::new(), 9), o.is_silent()), (Some(door()), true));
    }

    /// Whoever says it is left out until they come in anew. Red with one that is left out for good, and with somebody who isn't in the game any more.
    #[test]
    fn somebody_is_left_out_until_they_come_in_anew() {
        let mut o = OwnVersion::default();
        o.hears(BEN, None, door());
        assert!(!o.is_apart(&BEN));
        o.hears(BEN, Some(Frame(60)), door());
        assert_eq!(see(&mut o, &[BEN], Scripts::new(), 0), None);
        assert!(o.is_apart(&BEN) && !o.is_silent());
        let since = [(ANA, Frame(0)), (BEN, Frame(900))].into();
        o.tick(Seen { since: &since, up: &[BEN], failed: Scripts::new() }, at(1));
        assert!(!o.is_apart(&BEN));
    }

    /// Somebody who came in while this machine was silent is told as well, though it never heard that they came. Red with only those counting whom it knows as members.
    #[test]
    fn whoever_comes_in_during_the_silence_is_told_why() {
        let mut o = OwnVersion::default();
        let since = [(ANA, Frame(0)), (BEN, Frame(60))].into();
        let up = there([BEN, CARL].into_iter(), &since, o.is_silent());
        assert_eq!(up, [BEN], "somebody who left still counts");
        o.tick(Seen { since: &since, up: &up, failed: door() }, at(0));
        let up = there([BEN, CARL].into_iter(), &since, o.is_silent());
        assert_eq!(up, [BEN, CARL], "whoever comes in hears nothing");
        assert_eq!(o.tick(Seen { since: &since, up: &up, failed: door() }, at(5)), Some(door()));
        assert!(o.is_silent_to().1.contains(&CARL));
    }

    /// Both sides' words, once as a notice and as long as it is so at the top of Domains. Only whoever it is about has the button.
    #[test]
    fn both_sides_read_whose_pc_couldnt_build_it() {
        let mut o = OwnVersion::default();
        see(&mut o, &[BEN], door(), 0);
        let own = "Your PC couldn't build the script \"Door\", so you're playing on in your own version.";
        assert_eq!(o.shown(), Some(&Shown { line: own.into(), joins_again: true }));
        assert_eq!((o.take_notice(&ANA).as_deref(), o.take_notice(&ANA)), (Some(own), None));
        let mut o = OwnVersion::default();
        o.hears(BEN, Some(Frame(60)), door());
        see(&mut o, &[BEN], Scripts::new(), 0);
        let ben = capitalized(player(BEN));
        let line =
            format!("{ben}'s PC couldn't build the script \"Door\", so they're playing on in their own version.");
        assert_eq!(o.shown(), Some(&Shown { line: line.clone(), joins_again: false }));
        assert_eq!((o.take_notice(&ANA), o.take_notice(&ANA)), (Some(line), None));
    }

    #[test]
    fn scripts_are_named_as_one_reads_them() {
        let of = |names: &[&str]| scripts(&names.iter().zip(0..).map(|(n, i)| ([i; 32], n.to_string())).collect());
        assert_eq!(of(&["Door"]), "the script \"Door\"");
        assert_eq!(of(&["Lift", "Door"]), "the scripts \"Door\" and \"Lift\"");
        assert_eq!((of(&[""]), of(&["", "Door"])), ("a script".into(), "2 scripts".into()));
    }
}
