//! (Regions, step 2) A player who is in while the rest of the domain still arrives: what they read of it, and since when.
//! `Sim` drives the fetch; this module holds no I/O. The words are @gnosarium-ux's (`80-player.md` 3).
//!
//! - **One line** says that more is still arriving, once, if that takes longer than [`AFTER`].
//! - **Two others** tell what the world as it is with more of it here changed for the player: that it put them back by more
//!   than [`FAR_M`], or that something they did no longer counts. At most one of the two each [`APART`], or somebody on a
//!   slow line would read nothing else.
//! - An act that was refused the first time says nothing the second: nothing changed for the player.
//!
//! **What goes over the whole world waits until it is all here** ([`NOT_ALL_HERE`]): what somebody made is counted and deleted
//! by what is here, and what isn't can't be told from what isn't there. So somebody's things far off would stay, unseen
//! (@engine-architect). A single thing deleted by hand goes as ever, and one is kept as soon as all of it is here
//! (world-model.md 2.5).

use std::collections::{BTreeMap, VecDeque};
use std::time::Duration;

use pe_seams::{Class, EntryRef, Frame, Hash, HostTime, MemberKey, Outcome, Pos, StepRecord};

/// How long the rest may take before the player is told of it.
pub const AFTER: Duration = Duration::from_secs(5);
/// How long a line shows: that more is arriving, and that the player was put back.
pub const SHOWN: Duration = Duration::from_secs(6);
/// How long the line shows that something they did didn't count.
pub const LOST_SHOWN: Duration = Duration::from_secs(8);
/// How far apart two lines of the same kind are.
pub const APART: Duration = Duration::from_secs(60);
/// How far a player is put back before it is said, in metres.
pub const FAR_M: f64 = 1.0;
/// How long a player who is in waits for somebody who can give the rest: with nobody left who has it, and with somebody here whom
/// only the connection is missing to, as after a dropout of the player's own. That long a lost link is dialled again.
pub const ALONE: Duration = Duration::from_secs(30);
pub const CUT_OFF: Duration = Duration::from_secs(120);
/// How far back of the present the player's places are kept, in frames: further than a swap puts the live world back.
const PLACES: usize = 256;

pub const STILL_ARRIVING: &str = "You're in. More of this domain is still arriving.";
pub const PUT_BACK: &str = "This place arrived late, so you were put back.";
pub const NOT_COUNTED: &str = "This place arrived late, and something you did there didn't count.";
pub const NOT_ALL_HERE: &str = "More of this domain is still arriving. Try again once it's all here.";

/// (@gnosarium-ux) What is said until the surroundings are there.
const LOADING: &str = "Loading what's around you…";

/// The status line of a join until then.
pub fn loading_status() -> String {
    format!("Joining: {}", LOADING.replacen('L', "l", 1))
}

/// The same while the whole domain comes, of which so many bytes of so many are here: in steps of five percent, since each is written to the log too.
pub fn loading_all_status((here, of): (usize, usize)) -> String {
    let percent = (here * 20).checked_div(of).unwrap_or(0).min(20) * 5;
    format!("Joining: loading the domain, {percent}%…")
}

/// And that of a player who is in and has had no body for a while, whatever the reason.
pub fn no_body_status() -> String {
    LOADING.into()
}

/// Since the surroundings are in.
#[derive(Clone, Debug)]
pub struct Entering {
    /// The frame the player came in at: nothing from there on is vouched for until all of the world is here.
    pub frame: Frame,
    since: HostTime,
    told: bool,
    /// The swaps so far, as last read: one more, and the world is another.
    swaps: u64,
    /// Where the player's body was after each of the last frames.
    places: VecDeque<(Frame, Pos)>,
    /// What the player did since, and whether it counted as last told.
    acts: BTreeMap<EntryRef, bool>,
    /// A line that waits for the status line, and when one of the two last showed.
    line: Option<(&'static str, Duration)>,
    last: Option<HostTime>,
    /// Since when nobody is there who could give the rest, and when it is asked for again.
    alone: Option<HostTime>,
    pub again: Option<HostTime>,
    /// How far the player was put back, all told, and how much of what they did no longer counts: for the log.
    pub back_m: f64,
    pub not_counted: u64,
}

impl Entering {
    pub fn new(frame: Frame, swaps: u64, now: HostTime) -> Entering {
        Entering {
            frame,
            since: now,
            told: false,
            swaps,
            places: VecDeque::new(),
            acts: BTreeMap::new(),
            line: None,
            last: None,
            alone: None,
            again: None,
            back_m: 0.0,
            not_counted: 0,
        }
    }

    pub fn since(&self) -> HostTime {
        self.since
    }

    /// Nobody can be asked for the rest now. `there`: somebody who has it is still in the domain, only not connected to this player.
    /// Why the join ends, once that has lasted too long.
    pub fn nobody_gives(&mut self, there: bool, now: HostTime) -> Option<&'static str> {
        let since = *self.alone.get_or_insert(now);
        let (most, why) = match there {
            true => (CUT_OFF, "the connection was lost to everybody who has all of the domain"),
            false => (ALONE, "everybody who had all of the domain left before it was here"),
        };
        (now >= since.plus(most)).then_some(why)
    }

    /// Somebody is asked for the rest.
    pub fn asked(&mut self) {
        (self.alone, self.again) = (None, None);
    }

    /// The newest view: the frame it shows, where the player's body is, and how many swaps there were. Each at most once.
    pub fn stands(&mut self, frame: Frame, at: Option<Pos>, swaps: u64) {
        let Some(at) = at else { return };
        let swapped = std::mem::replace(&mut self.swaps, swaps) != swaps;
        if swapped {
            // Where they were at that frame, in the world as it was.
            let was = self.places.iter().rev().find(|(f, _)| *f <= frame);
            let moved = was.map_or(0.0, |(_, was)| was.dist2(&at).sqrt());
            self.places.clear();
            if moved > FAR_M {
                self.back_m += moved;
                // The other line says more.
                self.line.get_or_insert((PUT_BACK, SHOWN));
            }
        }
        if self.places.back().is_none_or(|(f, _)| *f < frame) {
            self.places.push_back((frame, at));
            if self.places.len() > PLACES {
                self.places.pop_front();
            }
        }
    }

    /// The entries stepped since the last view: whether what `me` did still counts. Poses count always, and say nothing.
    pub fn stepped(&mut self, me: MemberKey, records: &[StepRecord]) {
        for r in records.iter().filter(|r| r.author == me && r.frame >= self.frame) {
            let counts = matches!(r.outcome, Outcome::Applied { .. });
            // Where it isn't known, nothing is said of it.
            if r.class == Class::Protocol || matches!(r.outcome, Outcome::Unknown { .. } | Outcome::Dropped { .. }) {
                continue;
            }
            if self.acts.insert(r.entry, counts) == Some(true) && !counts {
                self.not_counted += 1;
                self.line = Some((NOT_COUNTED, LOST_SHOWN));
            }
        }
    }

    /// Whether something is to be said of the last swap: the world being whole takes nothing from that.
    pub fn has_news(&self) -> bool {
        self.line.is_some()
    }

    /// The line to show now, and for how long. `free`: nothing of the game's own stands there.
    pub fn line(&mut self, free: bool, now: HostTime) -> Option<(String, Duration)> {
        if !free {
            return None;
        }
        if let Some((line, shown)) = self.line.take()
            && self.last.is_none_or(|t| now >= t.plus(APART))
        {
            self.last = Some(now);
            return Some((line.into(), shown));
        }
        (now >= self.since.plus(AFTER) && !std::mem::replace(&mut self.told, true))
            .then(|| (STILL_ARRIVING.into(), SHOWN))
    }
}

/// How long whoever else may be there has to show up, where the welcome names other players than the invite did.
pub const UNSURE: Duration = Duration::from_secs(5);
/// How far apart two asks for another player's word are, and how long one waits before the same player is asked again.
pub const NEXT_WITNESS: Duration = Duration::from_secs(1);
pub const WITNESS_AGAIN: Duration = Duration::from_secs(4);

/// Whether the world a giver offers is more than their own word. Whoever makes up a whole world and signs its root passes every
/// check of its parts, and a player who is in before the end would act in it for real. So somebody else has to have signed the
/// same root for the same actions first.
///
/// | Present besides this player | Then |
/// |---|---|
/// | Only the giver | in early: there is no other world to be out of step with |
/// | Others, and one of them signed the same | in early |
/// | Others, and one signed another root for the same actions | not early: the whole world decides, as ever |
/// | Others, and none of them says anything | not before one does, or the world is whole |
///
/// **That nobody else is there must not rest on the giver's word:** whoever is linked to this player counts, and where the
/// welcome names other players than the invite did, others get [`UNSURE`] to show up.
#[derive(Clone, Debug)]
pub struct Confirm {
    /// The giver, the frame, the root and the digest of the actions in it.
    pub giver: MemberKey,
    pub frame: Frame,
    root: Hash,
    digest: Hash,
    since: HostTime,
    unsure: bool,
    asked: BTreeMap<MemberKey, HostTime>,
    last: Option<HostTime>,
    /// Decided: whether this player may be in early.
    said: Option<bool>,
}

/// What [`Confirm::next`] wants done.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Next {
    Wait,
    Ask(MemberKey),
    Enter,
}

impl Confirm {
    pub fn new(giver: MemberKey, frame: Frame, root: Hash, digest: Hash, unsure: bool, now: HostTime) -> Confirm {
        Confirm { giver, frame, root, digest, since: now, unsure, asked: BTreeMap::new(), last: None, said: None }
    }

    /// What somebody else signed at the frame, its signature checked: `None` where they couldn't say.
    pub fn heard(&mut self, said: Option<(Hash, Hash)>) {
        // Another set of actions says nothing about this one's root: their late action may only be on its way to the giver.
        if let Some((root, digest)) = said
            && digest == self.digest
            && self.said.is_none()
        {
            self.said = Some(root == self.root);
        }
    }

    /// Whether another player signed another root for the same actions.
    pub fn is_contradicted(&self) -> bool {
        self.said == Some(false)
    }

    /// What to do now, with these players linked to this one. [`Next::Enter`] once.
    pub fn next(&mut self, linked: impl IntoIterator<Item = MemberKey>, now: HostTime) -> Next {
        match self.said {
            Some(true) => {
                // Only once: nothing after it changes anything.
                self.said = Some(false);
                return Next::Enter;
            }
            Some(false) => return Next::Wait,
            None => {}
        }
        let others: Vec<MemberKey> = linked.into_iter().filter(|k| *k != self.giver).collect();
        if others.is_empty() && self.asked.is_empty() {
            if self.unsure && now < self.since.plus(UNSURE) {
                return Next::Wait;
            }
            self.said = Some(false);
            return Next::Enter;
        }
        if self.last.is_some_and(|t| now < t.plus(NEXT_WITNESS)) {
            return Next::Wait;
        }
        let due = |k: &MemberKey| self.asked.get(k).is_none_or(|t| now >= t.plus(WITNESS_AGAIN));
        // Whoever wasn't asked yet goes first, then the one asked longest ago.
        let next = others.into_iter().filter(due).min_by_key(|k| (self.asked.get(k).copied(), *k));
        if let Some(k) = next {
            self.asked.insert(k, now);
            self.last = Some(now);
            return Next::Ask(k);
        }
        Next::Wait
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn both_lines_say_the_same() {
        assert_eq!(super::loading_status(), "Joining: loading what's around you…");
        assert_eq!(super::no_body_status(), "Loading what's around you…");
        let all = [(0, 400), (199, 400), (200, 400), (400, 400), (0, 0)].map(super::loading_all_status);
        assert_eq!(all, [0, 45, 50, 100, 0].map(|n| format!("Joining: loading the domain, {n}%…")));
    }

    use super::*;
    use pe_seams::{Offset, Reason};

    const ME: MemberKey = MemberKey([1; 32]);
    const GIVER: MemberKey = MemberKey([2; 32]);
    const ANN: MemberKey = MemberKey([3; 32]);
    const BEN: MemberKey = MemberKey([4; 32]);
    const ROOT: Hash = Hash([7; 32]);
    const SET: Hash = Hash([8; 32]);

    fn offered(unsure: bool) -> Confirm {
        Confirm::new(GIVER, Frame(100), ROOT, SET, unsure, s(0.0))
    }

    /// With nobody but the giver there, no second word is needed: at once, or after five seconds where the players aren't those of
    /// the invite. Somebody who shows up within them is asked instead.
    #[test]
    fn with_only_the_giver_there_nobody_is_asked() {
        let mut c = offered(false);
        assert_eq!((c.next([GIVER], s(0.0)), c.next([GIVER], s(0.1))), (Next::Enter, Next::Wait));
        let mut c = offered(true);
        assert_eq!((c.next([GIVER], s(4.9)), c.next([GIVER], s(5.0))), (Next::Wait, Next::Enter));
        let mut c = offered(true);
        assert_eq!((c.next([GIVER], s(1.0)), c.next([GIVER, ANN], s(2.0))), (Next::Wait, Next::Ask(ANN)));
        assert_eq!(c.next([GIVER], s(9.0)), Next::Wait, "she was there: that nobody is left says nothing now");
    }

    /// Another player's word lets this one in if it is the same, and never if they have another root. Where they had other
    /// actions, or can't say, the next is asked, and they again later.
    #[test]
    fn another_player_s_word_decides() {
        let mut c = offered(false);
        assert_eq!(c.next([GIVER, ANN, BEN], s(0.0)), Next::Ask(ANN));
        c.heard(None);
        assert_eq!((c.next([ANN, BEN], s(0.5)), c.next([ANN, BEN], s(1.0))), (Next::Wait, Next::Ask(BEN)));
        c.heard(Some((Hash([9; 32]), Hash([9; 32]))));
        assert_eq!((c.next([ANN, BEN], s(3.0)), c.next([ANN, BEN], s(4.0))), (Next::Wait, Next::Ask(ANN)));
        c.heard(Some((ROOT, SET)));
        assert_eq!((c.next([ANN, BEN], s(4.1)), c.next([ANN, BEN], s(9.0))), (Next::Enter, Next::Wait));

        let mut c = offered(false);
        assert_eq!(c.next([ANN], s(0.0)), Next::Ask(ANN));
        c.heard(Some((Hash([9; 32]), SET)));
        c.heard(Some((ROOT, SET)));
        assert_eq!(
            (c.next([ANN], s(1.0)), c.next([ANN], s(60.0)), c.is_contradicted()),
            (Next::Wait, Next::Wait, true)
        );
    }

    fn s(secs: f64) -> HostTime {
        HostTime((secs * 1e9) as i64)
    }

    fn x(m: f64) -> Option<Pos> {
        Pos::ORIGIN.checked_add(Offset([m, 0.0, 0.0])).ok()
    }

    fn act(n: u8, frame: u64, counts: bool) -> StepRecord {
        let outcome = match counts {
            true => Outcome::Applied { created: Vec::new(), overwrote: Vec::new(), notes: Vec::new(), inverse: None },
            false => Outcome::Refused { op: None, reason: Reason::Invalid { field: None } },
        };
        let entry = EntryRef(Hash([n; 32]));
        StepRecord { entry, author: ME, class: Class::Edit, frame: Frame(frame), outcome, corrected: false }
    }

    /// With nobody left who has all of the domain, the join ends after half a minute. Whom only the connection is missing to is
    /// waited for two minutes, and the reason isn't that they left.
    #[test]
    fn a_player_cut_off_from_the_others_waits_longer_for_the_rest() {
        let mut e = Entering::new(Frame(100), 0, s(0.0));
        assert_eq!((e.nobody_gives(true, s(10.0)), e.nobody_gives(true, s(129.9))), (None, None));
        assert!(e.nobody_gives(true, s(130.0)).is_some_and(|why| why.contains("connection")));
        assert!(e.nobody_gives(false, s(130.0)).is_some_and(|why| why.contains("left")));
        e.asked();
        assert_eq!((e.nobody_gives(false, s(200.0)), e.nobody_gives(false, s(229.9))), (None, None));
        assert!(e.nobody_gives(false, s(230.0)).is_some());
    }

    /// That more is arriving is said once, after five seconds, and waits for the line to be free.
    #[test]
    fn a_rest_that_takes_long_is_said_once() {
        let mut e = Entering::new(Frame(100), 0, s(0.0));
        assert_eq!(e.line(true, s(4.9)), None);
        assert_eq!(e.line(false, s(6.0)), None);
        assert_eq!(e.line(true, s(7.0)), Some((STILL_ARRIVING.into(), SHOWN)));
        assert_eq!(e.line(true, s(70.0)), None);
    }

    /// Walking says nothing, nor does a swap that leaves the player where they were. One that puts them back by 2 m does; by
    /// half a metre it doesn't.
    #[test]
    fn a_player_who_is_put_back_is_told() {
        for (back, line) in [(0.0, None), (0.5, None), (2.0, Some((PUT_BACK.into(), SHOWN)))] {
            let mut e = Entering::new(Frame(100), 3, s(0.0));
            for f in 0..60 {
                e.stands(Frame(100 + f), x(f as f64 * 0.1), 3);
            }
            assert_eq!(e.line(true, s(1.0)), None);
            // The swap goes back to frame 150, where they were at 5 m.
            e.stands(Frame(150), x(5.0 - back), 4);
            assert_eq!(e.line(true, s(1.0)), line, "{back} m");
        }
    }

    /// Something that counted and no longer does is said, and goes before being put back. What was refused both times, or
    /// counts only now, isn't.
    #[test]
    fn what_no_longer_counts_is_told() {
        let mut e = Entering::new(Frame(100), 0, s(0.0));
        e.stepped(ME, &[act(1, 110, true), act(2, 111, false), act(3, 112, false), act(4, 90, true)]);
        e.stepped(ME, &[act(1, 110, true), act(2, 111, false), act(3, 112, true), act(4, 90, false)]);
        assert_eq!(e.line(true, s(1.0)), None);
        e.stands(Frame(120), x(0.0), 0);
        e.stands(Frame(120), x(9.0), 1);
        e.stepped(ME, &[act(1, 110, false)]);
        assert_eq!((e.line(true, s(1.0)), e.not_counted), (Some((NOT_COUNTED.into(), LOST_SHOWN)), 1));
        // Not again within a minute.
        e.stands(Frame(130), x(0.0), 2);
        assert_eq!(e.line(true, s(30.0)), Some((STILL_ARRIVING.into(), SHOWN)));
        e.stands(Frame(140), x(9.0), 3);
        assert_eq!(e.line(true, s(62.0)), Some((PUT_BACK.into(), SHOWN)));
    }
}
