//! (Regions, step 4; divergence.md 4.5s) The way out of a return that never gets in. Two who were apart are to have one world again
//! ([`crate::returning`]). Where that doesn't work, for whatever reason, neither would settle anything any more. So after a while one side
//! goes on in the world of the other.
//!
//! - **It goes by one thing alone:** for how long somebody has been heard again while the two still don't count as one ([`crate::clocks`]). That holds whether no
//!   return was ever planned, one is tried without end, or one went in and came out otherwise on each side, and another time apart doesn't begin it anew.
//! - **After [`OUT`] one side goes.** If their return is going in by then, or is in while the others may still be at theirs, after [`OUT_GOING_IN`]: from there on there is no way back, and it only
//!   has to be stepped up to the present.
//! - **Nobody goes by an old word:** once all that the others did apart is in here, their word that they lack this player's counts only after [`SAYS`]. It was from before theirs went in.
//! - **[`LAST`] later whoever is left goes too:** who isn't one with somebody who is one with whoever stays.
//! - **Where nothing is tried at all** they go [`AFTER`] they hear each other, or [`AFTER`] the last of what they did apart came in. Where a return can't work, since something that lies in no place
//!   has a script that did something here, or this machine keeps no state from before the two parted, the tries don't count. Not after another time apart: then all that is left is theirs.
//! - **Who goes** both sides work out alike, from what everybody knows ([`goes`]).
//! - **If all begin anew and still nothing settles,** whoever has another world than whoever stays goes as well ([`WayOut::is_to_go`]).
//! - **Their version is saved first** ([`crate::home::versions`]). If that fails they stay, read why, and it is tried again.
//! - **Then their game ends here and joins again,** as if the player had left and come back ([`crate::session`]). So the others are free at
//!   once, and what was done apart stays in the log as an old game's.
//!
//! `Sim` does what this says; there is no I/O here.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::Duration;

use pe_seams::holding::HeldBack;
use pe_seams::{Frame, GovTable, HostTime, MemberKey};

use crate::clocks::{Clocks, LAST, OUT, OUT_GOING_IN};

/// How long the two may take to be one again while no return is being worked on, from when they hear each other or the last of what one did apart came in.
pub const AFTER: Duration = Duration::from_secs(120);
/// How long the next one has to begin after one came to nothing: it is planned only some seconds later.
pub const NEXT_ONE: Duration = Duration::from_secs(60);
/// For how long after theirs is in here the others' word that they lack this player's may be from before.
pub const SAYS: Duration = Duration::from_secs(60);
/// How long until a version that couldn't be saved is tried again.
pub const REST: Duration = Duration::from_secs(60);

/// What there is to see on each tick.
pub struct Seen<'a> {
    pub me: MemberKey,
    /// Who is a member now.
    pub table: &'a GovTable,
    pub held: &'a [HeldBack],
    pub clocks: &'a Clocks,
    /// Who says that what somebody did apart from them isn't in their world yet, each with of whom.
    pub lack: &'a [(MemberKey, MemberKey)],
    /// Those this machine has a link to now. Whoever is heard only through somebody else isn't among them.
    pub linked: &'a [MemberKey],
    /// This player is going over to another world already.
    pub busy: bool,
    /// A return is being worked on, and how many have gone in.
    pub works: bool,
    /// That one gets on, or the next one is being planned, so it may still get in ([`crate::returning::Returning::gets_on`]).
    pub moves: bool,
    pub joined: u64,
    /// Up to where all is settled here.
    pub settled: Frame,
    /// It can't work, however often it is tried ([`crate::returning::Returning::cant_work`]): no try holds this up then.
    pub cant: bool,
    /// The one that is being worked on is worked out, and goes in as soon as the others have said theirs ([`crate::returning::Returning::is_there`]).
    pub there: bool,
}

impl Seen<'_> {
    /// Whether somebody who goes is one with everybody, so that they only fell too far behind: then nothing of what they did apart is missing for the others. And whether nothing else is known to be
    /// otherwise there either (`alike`). `None`: they are apart from somebody, or their own part has ended, and what they did since may be missing.
    pub fn only_behind(&self, alike: bool) -> Option<bool> {
        let lacks = |(who, of): &(MemberKey, MemberKey)| *who == self.me || *of == self.me;
        let apart = !self.held.is_empty() || self.clocks.apart().next().is_some() || self.lack.iter().any(lacks);
        (!apart && !self.busy).then_some(alike)
    }
}

/// What is to be done now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Do {
    Nothing,
    /// This player's version is to be saved ([`WayOut::saves`]).
    Save,
    /// It is, and this player goes, to the world of this one.
    Go(MemberKey),
    /// It couldn't be, for this reason.
    NotSaved(String),
}

/// Somebody who is heard again and doesn't count as one with this player yet.
#[derive(Debug)]
struct Again {
    from: Frame,
    since: HostTime,
    /// The most that was ever held back of them, and when that last grew. What they do from `from` on goes in at once, so once all they
    /// did apart is here it grows no more.
    most: u64,
    grew: Option<HostTime>,
}

#[derive(Debug, Default)]
pub struct WayOut {
    since: BTreeMap<MemberKey, Again>,
    /// Of whom nothing is held back any more, since a return went in, and since when. They may still say that they lack what this player did.
    in_here: BTreeMap<MemberKey, HostTime>,
    /// How many returns had gone in at the last look, and when the last one did.
    joined: (u64, Option<HostTime>),
    /// When a return was worked on last, for those who are heard now.
    worked: Option<HostTime>,
    saving: Option<Receiver<Result<(), String>>>,
    rests: Option<HostTime>,
    /// To whom this player goes though nobody is apart from them ([`Self::is_to_go`]).
    sent: Option<(MemberKey, Frame)>,
    /// They want to leave and join again, by this one, though nobody of the others is heard ([`Self::joins_again`]).
    joins_again: Option<MemberKey>,
    over: bool,
}

/// Whose world stays whatever happens, of these: whoever opened the session, or else the lowest key.
pub fn stays(table: &GovTable, there: impl Iterator<Item = MemberKey> + Clone) -> Option<MemberKey> {
    let mut opened = there.clone().filter(|k| table.members().get(k).is_some_and(|m| m.since == Frame(0)));
    opened.next().filter(|_| opened.next().is_none()).or(there.min())
}

/// To whom this player goes, if they go and not the others; and whether only [`LAST`] later. `mine`: whoever is one with this player, themselves
/// among them; `theirs`: who is heard and isn't. They parted at frame `parted`.
///
/// The side of whoever opened the session stays: it is their home as a rule, and their game saves it. They have been a member since the first
/// frame, and nobody else has. Where they aren't there, or several are like that, the side with the lowest key stays, of those who were in
/// before the two parted: the others may know nothing of whoever came later. How many are on each side isn't asked: where three are apart
/// from each other, nobody knows of the other two whether they are one, and all three would go.
///
/// The two may know different things all the same, as when whoever opened the session left and came back meanwhile. So that not both go, the
/// one that has the lowest key goes only later, when the other one is gone already if it goes.
pub fn goes(
    table: &GovTable,
    mine: &BTreeSet<MemberKey>,
    theirs: &BTreeSet<MemberKey>,
    parted: Frame,
) -> Option<(MemberKey, bool)> {
    let since = |k: &MemberKey| table.members().get(k).map(|m| m.since);
    let lowest = |of: &BTreeSet<MemberKey>| {
        let was_in = |k: &&MemberKey| since(k).is_some_and(|f| f < parted);
        of.iter().find(was_in).or_else(|| of.first()).copied()
    };
    let (own, other) = (lowest(mine)?, lowest(theirs)?);
    let mut opened = table.members().iter().filter(|(_, m)| m.since == Frame(0)).map(|(k, _)| *k);
    match opened.next().filter(|_| opened.next().is_none()) {
        Some(k) if mine.contains(&k) => None,
        Some(k) if theirs.contains(&k) => Some((k, own < other)),
        _ => (other < own).then_some((other, false)),
    }
}

impl WayOut {
    /// One tick.
    pub fn next(&mut self, seen: &Seen<'_>, now: HostTime) -> Do {
        if self.over {
            return Do::Nothing;
        }
        // By what is held back, and not by who has a link: somebody may be heard only through a third player, and be told of by all as one side.
        let member = |k: &MemberKey| seen.table.members().contains_key(k);
        let theirs: BTreeMap<MemberKey, (Frame, u64)> =
            seen.held.iter().filter(|h| member(&h.who)).filter_map(|h| Some((h.who, (h.plays()??, h.count)))).collect();
        if seen.joined != self.joined.0 {
            self.joined = (seen.joined, Some(now));
        }
        let is_held = |k: &MemberKey| seen.held.iter().any(|h| h.who == *k);
        let went_in = |a: &Again| self.joined.1.is_some_and(|at| at >= a.since);
        self.in_here.extend(self.since.iter().filter(|(k, a)| !is_held(k) && went_in(a)).map(|(k, _)| (*k, now)));
        self.in_here.retain(|k, _| member(k) && !is_held(k) && seen.clocks.ran(k).is_some());
        self.since.retain(|k, a| theirs.get(k).is_some_and(|(from, _)| *from == a.from));
        for (k, &(from, count)) in &theirs {
            let a = self.since.entry(*k).or_insert(Again { from, since: now, most: count, grew: None });
            if count > a.most {
                (a.most, a.grew) = (count, Some(now));
            }
        }
        self.joins_again = self.joins_again.filter(member);
        // Something settles after all, or they are gone.
        self.sent = self.sent.filter(|(to, at)| seen.settled <= *at && member(to));
        if seen.works || self.since.is_empty() {
            self.worked = seen.works.then_some(now);
        }
        if let Some(saving) = &self.saving {
            let saved = match saving.try_recv() {
                Err(TryRecvError::Empty) => return Do::Nothing,
                Err(TryRecvError::Disconnected) => Err("the game stopped writing it".to_string()),
                Ok(saved) => saved,
            };
            self.saving = None;
            if let Err(why) = saved {
                self.rests = Some(now.plus(REST));
                return Do::NotSaved(why);
            }
            // A return may have gone in meanwhile, or the others have gone themselves.
            let Some(to) = self.due(seen, now) else { return Do::Nothing };
            self.over = true;
            return Do::Go(to);
        }
        if self.rests.is_some_and(|until| now < until) || self.due(seen, now).is_none() {
            return Do::Nothing;
        }
        Do::Save
    }

    /// To whom this player is to go now.
    fn due(&self, seen: &Seen<'_>, now: HostTime) -> Option<MemberKey> {
        // Whoever plays on in their own version has no link that counts.
        if self.joins_again.is_some() {
            return self.joins_again;
        }
        if seen.linked.is_empty() {
            return None;
        }
        let members = seen.table.members();
        if let Some((to, _)) = self.sent {
            return Some(to);
        }
        let theirs: BTreeSet<MemberKey> = seen.clocks.apart().collect();
        let ran = seen.clocks.longest()?;
        // That has a limit of its own ([`crate::leap::OVER`]).
        if seen.busy {
            return None;
        }
        // By their word alone, and that may be from before theirs was in: they count as one here as soon as any statement of theirs fits, and what they stated as of a later frame stands until they have come to
        // that one anew (`l45-1157b`: sent away 7 s after this player's was in, and 0.2 s after that of whoever said so).
        if theirs.iter().all(|k| self.in_here.get(k).is_some_and(|at| now < at.plus(SAYS))) {
            return None;
        }
        // Once this one's is in the others may still be at theirs, and until these are in too nobody counts as one (case 4 in 739). Also if nothing of them is held back here any more.
        let is_in = self.joined.1.is_some_and(|at| self.since.values().any(|a| at >= a.since))
            || theirs.iter().any(|k| self.in_here.contains_key(k));
        let out = if seen.there || is_in { OUT_GOING_IN } else { OUT };
        let apart = |k: &MemberKey| theirs.contains(k) || seen.held.iter().any(|h| h.who == *k && h.again.is_some());
        let mine: BTreeSet<MemberKey> = members.keys().copied().filter(|k| !apart(k)).chain([seen.me]).collect();
        let parted = theirs.iter().filter_map(|k| seen.clocks.parted(k)).min()?;
        let Some((to, later)) = goes(seen.table, &mine, &theirs, parted) else {
            return self.goes_last(
                seen,
                &theirs,
                out,
                seen.cant && self.nothing_helps(seen, &theirs, is_in, LAST, now),
            );
        };
        let more = if later { LAST } else { Duration::ZERO };
        if seen.clocks.ran(&to).unwrap_or(ran) >= out + more {
            return Some(to);
        }
        self.nothing_helps(seen, &theirs, is_in, more, now).then_some(to)
    }

    /// Nothing is tried that could still work, none of this player's is in, and all that the others did apart came in long enough ago: nobody waits for [`OUT`] then.
    fn nothing_helps(
        &self,
        seen: &Seen<'_>,
        theirs: &BTreeSet<MemberKey>,
        is_in: bool,
        more: Duration,
        now: HostTime,
    ) -> bool {
        let past = self.since.values().any(|a| now >= a.since.plus(AFTER + more));
        let all_here = self.since.values().all(|a| a.grew.is_none_or(|at| now >= at.plus(AFTER + more)));
        let tried = seen.works || seen.moves || self.worked.is_some_and(|at| now < at.plus(NEXT_ONE));
        // The next one would come to nothing as well, and each would hold it up for another minute.
        let at_it = tried && !seen.cant;
        let dropped = theirs.iter().any(|k| seen.clocks.has_dropped(k));
        !at_it && !is_in && !dropped && all_here && past
    }

    /// Both this player and somebody they are apart from count as one with whoever stays, so by [`goes`] neither would go. The one with the higher key does. Whoever is
    /// apart from whoever stays goes by themselves, and nobody goes in their place. `cant`: their return can't work, so they needn't wait for `out`.
    fn goes_last(&self, seen: &Seen<'_>, theirs: &BTreeSet<MemberKey>, out: Duration, cant: bool) -> Option<MemberKey> {
        let away = |k: &MemberKey| seen.held.iter().any(|h| h.who == *k && h.plays() == Some(None));
        let there = seen.table.members().keys().copied().filter(|k| !away(k));
        let to = stays(seen.table, there).filter(|k| *k != seen.me)?;
        let one = |k: &MemberKey| !seen.lack.contains(&(to, *k)) && !seen.lack.contains(&(*k, to));
        let mut left = theirs.iter().filter(|k| **k == to || **k < seen.me && one(k));
        left.any(|k| cant || seen.clocks.ran(k).is_some_and(|ran| ran >= out + LAST)).then_some(to)
    }

    /// Nothing settles past `settled` though all have begun anew, and this player has another world than `to`, whose stays. It holds until something does, unless it is said again: whoever never gets to
    /// the others' world goes whatever settles ([`crate::leap::OVER`]).
    pub fn is_to_go(&mut self, to: MemberKey, settled: Frame) {
        self.sent = Some((to, settled));
    }

    /// This machine couldn't build a script and plays on in its own version ([`crate::own_version`]), so nobody is heard. The player wants to leave and join again by `to`: theirs is saved first.
    pub fn joins_again(&mut self, to: MemberKey) {
        self.joins_again = Some(to);
    }

    /// Whether they do.
    pub fn is_to_join_again(&self) -> bool {
        self.joins_again.is_some()
    }

    /// What they were to go for is over.
    pub fn stays_after_all(&mut self) {
        self.sent = None;
    }

    /// Nobody is apart from this player, and nothing is being written.
    pub fn is_idle(&self) -> bool {
        self.since.is_empty() && self.saving.is_none() && self.sent.is_none() && self.joins_again.is_none()
    }

    /// The version is being written, and this is where it is told how that went.
    pub fn saves(&mut self, how: Receiver<Result<(), String>>) {
        self.saving = Some(how);
    }
}

/// What the player reads once their game goes. `saved`: their version is under Domains. `later`: with all that it takes to merge it later ([`crate::home::apart`]).
pub fn line(saved: bool, later: bool) -> String {
    let what = match (saved, later) {
        (true, true) => {
            "What you built while you were away is saved in your own version under Domains, and can be merged later."
        }
        (true, false) => "What you built while you were away is saved in your own version under Domains.",
        (false, _) => "What you did while you were away isn't in theirs.",
    };
    format!("Your game couldn't rejoin in time. {what}")
}

/// The same if they were one with the others ([`Seen::only_behind`]). `all_there`: they only fell too far behind, and the others have all that they did. Else their world is known to be another one, which may be just why they
/// go (@chunks-reviewer). `saved`: as in [`line`].
pub fn behind_line(all_there: bool, saved: bool) -> String {
    let what = match (all_there, saved) {
        (true, _) => "Your game fell too far behind the others. Everything you did is still there.",
        (false, true) => "Something in your version may differ from theirs, so it's saved under Domains.",
        (false, false) => "Something in your version may differ from theirs.",
    };
    what.to_string()
}

/// The same if they chose to ([`WayOut::joins_again`]). `saved`: as in [`line`].
pub fn chosen_line(saved: bool) -> String {
    let what = if saved { "Your own version is saved under Domains." } else { "You left your own version." };
    what.to_string()
}

/// The same while the game joins the others again.
pub const JOINS_AGAIN: &str = "You're coming in anew.";

/// If the version was saved, but not what it is merged from later ([`crate::home::apart`]).
pub const NOT_MERGED_LATER: &str =
    "Your version was saved, but not what's needed to put it together with the others' later.";

/// If what is done apart can't be written while it goes on ([`crate::home::kept`]).
pub const FULL: &str =
    "Your drive is almost full. If the game crashes now, what you did while you were cut off can't be merged later.";

/// The same of the world that is kept as it goes on without somebody.
pub const FULL_FOR_OTHERS: &str =
    "Your drive is almost full. Merging what somebody did while they were cut off may need another admin who was here.";

/// If the version couldn't be saved.
pub fn not_saved(why: &str) -> String {
    format!(
        "Your version and the others' couldn't be put together. You stay in yours, because it couldn't be saved ({why}). \
         That's tried again in a minute."
    )
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::channel;

    use super::*;

    const A: MemberKey = MemberKey([1; 32]);
    const B: MemberKey = MemberKey([2; 32]);
    const C: MemberKey = MemberKey([3; 32]);

    /// `opener` is in from the first frame on, everybody else from later ones.
    fn table(opener: Option<MemberKey>) -> GovTable {
        let mut t = GovTable::default();
        for (n, k) in [A, B, C].into_iter().enumerate() {
            let since = if Some(k) == opener { Frame(0) } else { Frame(60 * (n as u64 + 1)) };
            t.set_rights(k, 1, since);
        }
        t
    }

    fn at(secs: f64) -> HostTime {
        HostTime((secs * 1e9) as i64)
    }

    /// Somebody who is apart: away, or heard again from this frame on.
    fn apart(who: MemberKey, again: Option<u64>) -> HeldBack {
        HeldBack {
            who,
            again: Some(again.map(Frame)),
            anew: None,
            old: None,
            out: false,
            left: false,
            count: 1,
            first: None,
        }
    }

    fn set(of: &[MemberKey]) -> BTreeSet<MemberKey> {
        of.iter().copied().collect()
    }

    /// What one player sees at a second.
    #[derive(Clone, Default)]
    struct Sees {
        held: Vec<HeldBack>,
        lack: Vec<(MemberKey, MemberKey)>,
        linked: Vec<MemberKey>,
        busy: bool,
        works: bool,
        moves: bool,
        joined: u64,
        cant: bool,
        there: bool,
        settled: u64,
    }

    impl Sees {
        /// They hear the others, and aren't one with these.
        fn from(of: &[MemberKey]) -> Sees {
            Sees { held: of.iter().map(|k| apart(*k, Some(600))).collect(), linked: of.to_vec(), ..Sees::default() }
        }
    }

    /// One player's machine, with their clocks.
    struct One {
        me: MemberKey,
        table: GovTable,
        way: WayOut,
        clocks: Clocks,
    }

    impl One {
        fn new(me: MemberKey, table: GovTable) -> One {
            One { me, table, way: WayOut::default(), clocks: Clocks::default() }
        }

        fn see(&mut self, s: &Sees, secs: u32) -> Do {
            self.with(s, secs, |way, seen, now| way.next(seen, now))
        }

        fn with<R>(&mut self, s: &Sees, secs: u32, f: impl FnOnce(&mut WayOut, &Seen<'_>, HostTime) -> R) -> R {
            let now = at(f64::from(secs));
            let (me, table, held, lack) = (self.me, &self.table, &s.held[..], &s.lack[..]);
            let clock =
                crate::clocks::Seen { me, table, held, lack, back: &[], at: Frame(u64::from(secs)), settled: Frame(0) };
            self.clocks.tick(&clock, now);
            let (clocks, linked) = (&self.clocks, &s.linked[..]);
            let Sees { busy, works, moves, joined, cant, there, .. } = *s;
            let settled = Frame(s.settled);
            let seen = Seen { me, table, held, clocks, lack, linked, busy, works, moves, joined, settled, cant, there };
            f(&mut self.way, &seen, now)
        }

        /// The first second within 1,000 at which their version is to be saved.
        fn goes(mut self, mut how: impl FnMut(u32) -> Sees) -> Option<u32> {
            (0..1_000).find(|secs| self.see(&how(*secs), *secs) == Do::Save)
        }
    }

    /// B isn't one with A, who opened the session: when B goes.
    fn b_goes(how: impl Fn(u32, &mut Sees)) -> Option<u32> {
        One::new(B, table(Some(A))).goes(|secs| {
            let mut s = Sees::from(&[A]);
            how(secs, &mut s);
            s
        })
    }

    /// (@chunks-reviewer) A opened the session and has left, and the return with what they did last never gets in. B and C are one, and neither goes to A's world: nobody is there any more. Red with A counted as somebody who
    /// is heard: then both go.
    #[test]
    fn nobody_goes_to_the_world_of_somebody_who_has_left() {
        for (me, other) in [(B, C), (C, B)] {
            let goes = |left: bool| {
                One::new(me, table(Some(A))).goes(|_| {
                    let held = vec![HeldBack { left, ..apart(A, Some(600)) }];
                    Sees { held, linked: vec![other], ..Sees::default() }
                })
            };
            assert!(goes(false).is_some(), "it tests nothing");
            assert_eq!(goes(true), None);
        }
    }

    /// Of two sides exactly one goes, whichever of them works it out: the one without whoever opened the session, and else the one without
    /// the lowest key. Where three are apart from each other two go. Red by size, and with the opener not asked for.
    #[test]
    fn one_side_goes_and_the_other_knows_it() {
        let parted = Frame(900);
        for opener in [None, Some(A), Some(B), Some(C)] {
            let t = table(opener);
            for (x, y) in [([A].as_slice(), [B, C].as_slice()), (&[B], &[A, C]), (&[C], &[A, B]), (&[A], &[B])] {
                let (x, y) = (set(x), set(y));
                let to = [goes(&t, &x, &y, parted), goes(&t, &y, &x, parted)].map(|to| to.map(|(k, _)| k));
                let there = opener.filter(|k| x.contains(k) || y.contains(k)).unwrap_or(A);
                let want = if y.contains(&there) { [Some(there), None] } else { [None, Some(there)] };
                assert_eq!(to, want, "{opener:?}: {x:?} and {y:?}");
            }
            let three = [(A, [B, C]), (B, [A, C]), (C, [A, B])];
            let go = three.iter().filter(|(k, others)| goes(&t, &set(&[*k]), &set(others), parted).is_some());
            assert_eq!(go.count(), 2, "{opener:?}");
        }
        // Who opened it can't be told: the lowest key.
        let mut t = table(Some(C));
        t.set_rights(B, 0, Frame(0));
        t.set_rights(B, 1, Frame(0));
        assert_eq!(goes(&t, &set(&[A]), &set(&[B, C]), parted), None);
        assert_eq!(goes(&t, &set(&[B, C]), &set(&[A]), parted), Some((A, false)));
    }

    /// What one side doesn't know. Somebody whom the other side let in only after they had parted doesn't count, however low their key is. And
    /// whoever opened the session left and came back meanwhile, which their own side knows alone: both go then, but not at the same time, and
    /// the later one finds the other one gone. Red with everybody's key counted, and with both going at once.
    #[test]
    fn what_only_one_side_knows_doesn_t_send_both_away_or_none() {
        // A came to B's side at 1,000, and C knows nothing of it.
        let (mut b, mut c) = (GovTable::default(), GovTable::default());
        for t in [&mut b, &mut c] {
            t.set_rights(B, 1, Frame(60));
            t.set_rights(C, 1, Frame(120));
        }
        b.set_rights(A, 1, Frame(1_000));
        assert_eq!(goes(&b, &set(&[A, B]), &set(&[C]), Frame(900)), None);
        assert_eq!(goes(&c, &set(&[C]), &set(&[B]), Frame(900)), Some((B, false)));
        c.set_rights(A, 1, Frame(1_000));
        assert_eq!(goes(&c, &set(&[A, C]), &set(&[B]), Frame(900)), Some((B, false)), "with A on theirs");

        // C opened it, and came back at 1,000.
        let (mut c, a) = (table(Some(C)), table(Some(C)));
        c.set_rights(C, 0, Frame(0));
        c.set_rights(C, 1, Frame(1_000));
        assert_eq!(goes(&c, &set(&[C]), &set(&[A]), Frame(900)), Some((A, false)));
        assert_eq!(goes(&a, &set(&[A]), &set(&[C]), Frame(900)), Some((C, true)), "only later");
        let seen = Sees::from(&[C]);
        assert_eq!(One::new(A, a.clone()).goes(|_| seen.clone()), Some(180));
        assert_eq!(One::new(A, a.clone()).goes(|_| Sees { works: true, ..seen.clone() }), Some(360));
        // And not at all once C has gone.
        let mut gone = a;
        gone.set_rights(C, 0, Frame(0));
        assert_eq!(One::new(A, gone).goes(|_| Sees { linked: vec![], ..seen.clone() }), None);
    }

    /// A opened the session and is one with C. B hears A only through C and has no link to them. All three know by what is held back who is on which side, so
    /// exactly B goes, and to A's world. Red with the sides told by the links: then B stays as well, and nothing ever settles.
    #[test]
    fn whoever_hears_the_others_only_through_a_third_one_goes() {
        let c = MemberKey([9; 32]);
        let mut t = table(Some(A));
        t.set_rights(C, 0, Frame(0));
        t.set_rights(c, 1, Frame(60));
        let goes = |me: MemberKey, of: &[MemberKey], linked: &[MemberKey]| {
            // A says that of B too.
            let seen = Sees { linked: linked.to_vec(), lack: vec![(A, B)], ..Sees::from(of) };
            One::new(me, t.clone()).goes(|_| seen.clone())
        };
        assert_eq!(goes(A, &[B], &[c]), None);
        assert_eq!(goes(c, &[B], &[A, B]), None);
        assert_eq!(goes(B, &[A, c], &[c]), Some(120));
        // Also if C has gone over to B's side by what B knows, so that only A is apart, whom B has no link to.
        assert_eq!(goes(B, &[A], &[c]), Some(120));
        assert_eq!(goes(B, &[A, c], &[]), None, "there is nobody to go to");
    }

    /// B hears A again and isn't one with them. Nothing for as long as a return may take; then the version is saved, and only then they go, once. Red without waiting for the version.
    #[test]
    fn they_go_after_a_while_once_their_version_is_saved() {
        let mut b = One::new(B, table(Some(A)));
        let seen = Sees::from(&[A]);
        assert_eq!(b.see(&Sees::default(), 0), Do::Nothing);
        assert!((10..130).all(|s| b.see(&seen, s) == Do::Nothing));
        assert_eq!(b.see(&seen, 130), Do::Save);
        let (tx, rx) = channel();
        b.way.saves(rx);
        assert_eq!(b.see(&seen, 131), Do::Nothing, "it isn't there yet");
        tx.send(Err("the disk is full".to_string())).expect("heard");
        assert_eq!(b.see(&seen, 132), Do::NotSaved("the disk is full".to_string()));
        assert!((133..192).all(|s| b.see(&seen, s) == Do::Nothing));
        assert_eq!(b.see(&seen, 192), Do::Save);
        let (tx, rx) = channel();
        b.way.saves(rx);
        tx.send(Ok(())).expect("heard");
        assert_eq!(b.see(&seen, 193), Do::Go(A));
        assert_eq!(b.see(&seen, 400), Do::Nothing, "once");
    }

    /// While a return is tried they have five minutes, whether it gets on or not, and nine once it is going in. Red with the ten minutes for whichever gets on, and without the nine.
    #[test]
    fn whoever_tries_has_five_minutes_and_nine_once_it_goes_in() {
        for moves in [false, true] {
            assert_eq!(b_goes(|_, s| (s.works, s.moves) = (true, moves)), Some(300));
        }
        // Only planned.
        assert_eq!(b_goes(|_, s| s.moves = true), Some(300));
        let there = |from: u32, until: u32| {
            b_goes(move |t, s| (s.works, s.moves, s.there) = (true, true, (from..until).contains(&t)))
        };
        assert_eq!(there(290, 2_000), Some(540));
        assert_eq!(there(290, 420), Some(420), "it came to nothing after all");
        assert_eq!(there(301, 2_000), Some(300));
        // One that goes in while the version is written counts as well: nobody goes for that one.
        let mut b = One::new(B, table(Some(A)));
        let at_it = Sees { works: true, ..Sees::from(&[A]) };
        assert!((0..300).all(|s| b.see(&at_it, s) == Do::Nothing));
        assert_eq!(b.see(&at_it, 300), Do::Save);
        let (tx, rx) = channel();
        b.way.saves(rx);
        tx.send(Ok(())).expect("heard");
        let there = Sees { there: true, ..at_it };
        assert!((301..540).all(|s| b.see(&there, s) == Do::Nothing));
        assert_eq!(b.see(&there, 540), Do::Save);
    }

    /// (`l46-1001b`) Each time a game freezes the others take it for away and heard again. Red if each of them begins the time anew: then nobody ever goes.
    #[test]
    fn being_away_for_a_moment_again_and_again_doesn_t_put_it_off() {
        let goes = b_goes(|t, s| {
            s.works = true;
            if t % 50 >= 45 {
                (s.held, s.linked) = (vec![apart(A, None)], vec![]);
            }
        });
        // Five minutes of being heard, and the pauses.
        assert!(goes.is_some_and(|t| (300..=360).contains(&t)), "{goes:?}");
    }

    /// The line drops once more after four minutes, for a minute. They have three minutes then, also if nothing is tried just then. Red without them.
    #[test]
    fn there_are_three_minutes_after_another_time_apart() {
        for works in [true, false] {
            let goes = b_goes(|t, s| {
                s.works = works || t < 240;
                if (240..300).contains(&t) {
                    (s.held, s.linked) = (vec![apart(A, None)], vec![]);
                }
            });
            assert_eq!(goes, Some(480), "{works}");
        }
    }

    /// (`l46-1001b`) W opened the session, and isn't one with B by its own word alone: B missed that the two were apart. B goes all the same. Red if only what this machine holds back counts.
    #[test]
    fn whoever_missed_that_they_were_apart_goes_too() {
        let (w, t) = (A, table(Some(A)));
        let seen = |lack: &[(MemberKey, MemberKey)]| Sees {
            linked: vec![w, C],
            works: true,
            lack: lack.to_vec(),
            ..Sees::from(&[C])
        };
        assert_eq!(One::new(B, t.clone()).goes(|_| seen(&[(w, B)])), Some(300));
        // C is the one: B stays.
        assert_eq!(One::new(B, t.clone()).goes(|_| seen(&[(w, C)])), None);
        // B and C aren't one, and each is with W, by all that W says: the one with the higher key goes, a minute later. Red if neither does.
        assert_eq!(One::new(B, t.clone()).goes(|_| seen(&[])), None);
        let c = Sees { linked: vec![w, B], works: true, ..Sees::from(&[B]) };
        assert_eq!(One::new(C, t).goes(|_| c.clone()), Some(360));
    }

    /// (@engine-architect; case 4 in 739) One player's return is in, and that of the others only 24 s, or two minutes, later. Nobody goes meanwhile; if the two never are one they go after nine
    /// minutes. Red with five minutes once it is in.
    #[test]
    fn whoever_has_theirs_in_waits_for_the_others() {
        // From when on the others' is in as well.
        let goes = |one: u32| {
            b_goes(move |t, s| {
                (s.works, s.moves, s.joined) = ((3..250).contains(&t), (3..250).contains(&t), u64::from(t >= 250));
                if t >= one {
                    s.held.clear();
                }
            })
        };
        assert_eq!([324, 420, 1_000].map(goes), [None, None, Some(540)]);
    }

    /// (`l45-1157b`, @provenance-eng, @engine-architect) Three were apart, and each has worked for more than five minutes. B's return is in after 497 s, and C is one with them. What A did is in here too some seconds later, but
    /// A's word that they lack what B did is still the old one, or A is really at it for longer. B stays, and only goes after nine minutes if A never has it. Red with only those counted of whom something is held back:
    /// then five minutes counted again, and B was sent away at once, with everything of theirs in A's world.
    #[test]
    fn nobody_whose_return_is_in_goes_by_an_old_word() {
        // When what A did is in here, and up to when A says that they lack B's.
        let goes = |here: u32, says: u32| {
            One::new(B, table(Some(A))).goes(|t| {
                let mut of = vec![];
                of.extend((t < here).then_some(A));
                of.extend((t < 497).then_some(C));
                let (works, joined) = (t < 497, u64::from(t >= 497));
                let lack = if t < says { vec![(A, B)] } else { vec![] };
                Sees {
                    linked: vec![A, C],
                    works,
                    moves: works,
                    there: works && t > 200,
                    joined,
                    lack,
                    ..Sees::from(&of)
                }
            })
        };
        assert_eq!([goes(504, 505), goes(497, 498), goes(504, 530)], [None; 3]);
        assert_eq!(goes(535, 550), None, "also as the nine minutes are over");
        assert_eq!([goes(504, 1_000), goes(497, 1_000), goes(1_000, 1_000)], [Some(564), Some(557), Some(540)]);
        // They lose each other once more: what was in here says nothing of that.
        let again = One::new(B, table(Some(A))).goes(|t| match t {
            0..200 => Sees { works: true, moves: true, ..Sees::from(&[A]) },
            200..220 => Sees { linked: vec![A], joined: 1, lack: vec![(A, B)], ..Sees::default() },
            220..230 => Sees { held: vec![apart(A, None)], joined: 1, ..Sees::default() },
            _ => Sees { joined: 1, held: vec![apart(A, Some(900))], linked: vec![A], ..Sees::default() },
        });
        assert_eq!(again, Some(410));
    }

    /// A script that lies in no place spoils every try, and one is made each half minute. After two minutes they go all the same, and not while one that may still work is being tried. Red if each try
    /// holds it up.
    #[test]
    fn tries_that_can_t_work_hold_nobody_up() {
        let goes = |cant: bool| b_goes(move |t, s| (s.works, s.moves, s.cant) = (t % 30 < 2, t % 30 < 2, cant));
        assert_eq!([goes(true), goes(false)], [Some(120), Some(300)]);
    }

    /// (@chunks-reviewer, `l45-1050e`) The same for whoever goes last: A opened the session and counts as one with B and with C, who aren't one with each other. C goes a minute later than they
    /// would otherwise, and B never does. Not that early if the two lost each other once more. Red if that goes by the clock alone: C was held up for six minutes.
    #[test]
    fn tries_that_can_t_work_don_t_hold_up_whoever_goes_last() {
        let goes = |me: MemberKey, of: MemberKey, cant: bool, drops: bool| {
            One::new(me, table(Some(A))).goes(|t| {
                let tries = t % 30 < 2;
                let mut s = Sees { linked: vec![A, of], works: tries, moves: tries, cant, ..Sees::from(&[of]) };
                if drops && (100..110).contains(&t) {
                    s.held = vec![apart(of, None)];
                }
                s
            })
        };
        assert_eq!([goes(C, B, true, false), goes(C, B, false, false)], [Some(180), Some(360)]);
        assert_eq!([goes(B, C, true, false), goes(B, C, false, false)], [None, None]);
        let dropped = goes(C, B, true, true);
        assert!(dropped.is_some_and(|t| t >= 360), "{dropped:?}");
    }

    /// (@provenance-eng, case 4) A return was worked on for three minutes and came to nothing. The next one has a minute to begin, and then as long as there is; if none does they go. Red without that minute: they
    /// were out two seconds later, though the others had theirs in.
    #[test]
    fn after_one_that_came_to_nothing_the_next_one_has_a_minute_to_begin() {
        // Until when the first one is worked on, and from when on the next one.
        let goes = |until: u32, next: Option<u32>| {
            b_goes(move |t, s| s.works = (10..until).contains(&t) || next.is_some_and(|next| t >= next))
        };
        assert_eq!([goes(180, None), goes(180, Some(200)), goes(180, Some(260))], [Some(239), Some(300), Some(239)]);
        assert_eq!([goes(30, None), goes(290, None)], [Some(120), Some(300)]);
    }

    /// What A did apart takes 130 s to come in, and until then no return can be planned. The two minutes count from there, but it is no more
    /// than five in all, and what goes in slice by slice doesn't count as more. Red with the two minutes from when they heard each other.
    #[test]
    fn while_what_they_did_still_comes_in_nobody_goes() {
        let first = |comes_for: u32| {
            b_goes(move |t, s| {
                // From 200 s on it swings, and never gets above what it was.
                let swings = if t >= 200 { u64::from(t % 7) } else { 0 };
                s.held[0].count = 1_000 + 512 * u64::from(t.min(comes_for)) - swings;
            })
        };
        assert_eq!([0, 130, 400].map(first), [Some(120), Some(250), Some(300)]);
    }

    /// A return goes in every 50 seconds, and the two never count as one. It ends all the same. Red with a minute more for each of them.
    #[test]
    fn returns_that_go_in_and_don_t_help_don_t_put_it_off_for_good() {
        assert_eq!(b_goes(|t, s| (s.works, s.joined) = (t % 50 < 40, u64::from(t / 50))), Some(540));
    }

    /// Going over to another world comes first, but not for good.
    #[test]
    fn going_over_comes_first_for_a_while() {
        assert_eq!(b_goes(|t, s| (s.works, s.busy) = (true, t < 400)), Some(400));
        // After five minutes of it they are sent, and that isn't held up by it.
        let mut b = One::new(B, table(Some(A)));
        let seen = Sees { works: true, busy: true, ..Sees::from(&[A]) };
        assert!((0..700).all(|s| b.see(&seen, s) == Do::Nothing));
        b.way.is_to_go(A, Frame(0));
        assert_eq!(b.see(&seen, 700), Do::Save);
        // It worked after all.
        let mut b = One::new(B, table(Some(A)));
        b.way.is_to_go(A, Frame(0));
        b.way.stays_after_all();
        assert_eq!(b.see(&seen, 0), Do::Nothing);
    }

    /// (@chunks-reviewer) B has been on their way to another world for too long. While their version is written something settles, and A leaves, so that C is who they go to. B goes all the same, as it is said on each
    /// tick. Red if it is said once: then nobody ever sends them again.
    #[test]
    fn whoever_never_gets_over_goes_whatever_settles() {
        for leaves in [false, true] {
            let mut b = One::new(B, table(Some(A)));
            let mut seen = Sees { linked: vec![A, C], busy: true, ..Sees::default() };
            b.way.is_to_go(A, Frame(0));
            assert_eq!(b.see(&seen, 0), Do::Save);
            let (tx, rx) = channel();
            b.way.saves(rx);
            let to = if leaves { C } else { A };
            if leaves {
                b.table.set_rights(A, 0, Frame(100));
            }
            seen.settled = 120;
            b.way.is_to_go(to, Frame(120));
            assert_eq!(b.see(&seen, 1), Do::Nothing);
            tx.send(Ok(())).expect("heard");
            seen.settled = 240;
            b.way.is_to_go(to, Frame(240));
            assert_eq!(b.see(&seen, 2), Do::Go(to), "{leaves}");
        }
    }

    /// (`l45-1107c`, @engine-architect) B's return was in for everybody, and 20 minutes later B was sent since their machine was minutes behind. They read that what they had done wasn't there, and all of it was.
    /// Red with the old line for whoever goes, and if anybody they are apart from isn't looked at.
    #[test]
    fn whoever_is_one_with_all_and_goes_lost_nothing() {
        let of = |b: &mut One, s: &Sees, secs: u32, alike: bool| b.with(s, secs, |_, seen, _| seen.only_behind(alike));
        let one = Sees { linked: vec![A, C], ..Sees::default() };
        let new = || One::new(B, table(Some(A)));
        assert_eq!([true, false].map(|alike| of(&mut new(), &one, 0, alike)), [Some(true), Some(false)]);
        // They were apart, and nothing has settled since they are one again.
        let mut b = new();
        assert_eq!(of(&mut b, &Sees::from(&[A]), 0, true), None);
        assert_eq!(of(&mut b, &one, 300, true), Some(true));
        assert!(b.clocks.ran(&A).is_some(), "it is over for the clocks too: it tests nothing");
        let lack = |who, of| Sees { lack: vec![(who, of)], ..one.clone() };
        for (what, seen, want) in [
            ("A doesn't have theirs", lack(A, B), None),
            ("they don't have A's", lack(B, A), None),
            ("A doesn't have C's", lack(A, C), Some(true)),
            ("C is away", Sees { held: vec![apart(C, None)], ..one.clone() }, None),
            ("their part has ended", Sees { busy: true, ..one.clone() }, None),
        ] {
            assert_eq!(of(&mut new(), &seen, 0, true), want, "{what}");
        }
        for saved in [false, true] {
            assert!(behind_line(true, saved).ends_with("Everything you did is still there."));
            // They go because their world is another one, so being behind isn't the reason, and they read where theirs is.
            let other = behind_line(false, saved);
            assert!(other.contains("may differ from theirs") && !other.contains("behind"), "{other}");
            assert_eq!(other.contains("saved under Domains"), saved, "{other}");
        }
    }

    /// Whoever stays does nothing, and whoever became one with the others while their version was written stays too.
    #[test]
    fn whoever_stays_does_nothing() {
        assert_eq!(One::new(A, table(Some(A))).goes(|_| Sees::from(&[B])), None);
        let mut b = One::new(B, table(Some(A)));
        let seen = Sees::from(&[A]);
        assert!((0..120).all(|s| b.see(&seen, s) == Do::Nothing));
        assert_eq!(b.see(&seen, 120), Do::Save);
        let (tx, rx) = channel();
        b.way.saves(rx);
        tx.send(Ok(())).expect("heard");
        let one = Sees { linked: vec![A], ..Sees::default() };
        assert!([121, 500].iter().all(|s| b.see(&one, *s) == Do::Nothing));
    }

    /// All began anew twice, nothing settles, and B's world isn't A's: B goes though nobody is apart from them.
    #[test]
    fn whoever_has_another_world_after_all_began_anew_goes() {
        let mut b = One::new(B, table(Some(A)));
        let one = Sees { linked: vec![A], ..Sees::default() };
        assert_eq!(b.see(&one, 0), Do::Nothing);
        assert!(b.way.is_idle());
        b.way.is_to_go(A, Frame(0));
        assert!(!b.way.is_idle());
        assert_eq!(b.see(&one, 1), Do::Save);
        let (tx, rx) = channel();
        b.way.saves(rx);
        tx.send(Ok(())).expect("heard");
        assert_eq!(b.see(&one, 2), Do::Go(A));

        // Not if something settles after all, or once A is gone, also if they come back later. Red if it holds for good.
        let mut b = One::new(B, table(Some(A)));
        b.way.is_to_go(A, Frame(0));
        assert_eq!(b.see(&Sees { settled: 120, ..one.clone() }, 1), Do::Nothing);
        assert_eq!(b.see(&one, 2), Do::Nothing);
        let mut b = One::new(B, table(Some(A)));
        b.way.is_to_go(A, Frame(0));
        b.table.set_rights(A, 0, Frame(100));
        assert_eq!(b.see(&one, 1), Do::Nothing);
        b.table.set_rights(A, 1, Frame(200));
        assert_eq!(b.see(&one, 2), Do::Nothing);
    }

    /// B can't build a script and hears nobody any more. Nothing happens by itself, however long that lasts. Then B wants to join again: theirs is saved, and only then B goes, once. Not if A has left by then. Red if somebody who isn't
    /// heard is nobody to go to.
    #[test]
    fn whoever_has_fallen_silent_can_join_again() {
        for there in [true, false] {
            let mut b = One::new(B, table(Some(A)));
            let silent = Sees { held: vec![apart(A, None)], ..Sees::default() };
            assert!((0..1_000).all(|s| b.see(&silent, s) == Do::Nothing));
            b.way.joins_again(A);
            if !there {
                b.table.set_rights(A, 0, Frame(0));
                assert_eq!(b.see(&silent, 1_000), Do::Nothing);
                continue;
            }
            assert_eq!(b.see(&silent, 1_000), Do::Save);
            let (tx, rx) = channel();
            b.way.saves(rx);
            assert_eq!(b.see(&silent, 1_001), Do::Nothing, "it isn't saved yet");
            tx.send(Ok(())).expect("heard");
            assert_eq!((b.see(&silent, 1_002), b.way.is_to_join_again()), (Do::Go(A), true));
            assert_eq!(b.see(&silent, 1_003), Do::Nothing, "once");
        }
    }
}
