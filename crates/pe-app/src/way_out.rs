//! (Regions, step 4; divergence.md 4.5s) The way out of a return that never gets in. Two who were apart are to have one world again
//! ([`crate::returning`]). Where that doesn't work, for whatever reason, neither would settle anything any more. So after a while one side
//! goes on in the world of the other.
//!
//! - **It goes by one thing alone:** somebody is heard again, and [`AFTER`] later the two still don't count as one. That holds whether no
//!   return was ever planned, one is tried without end, or one went in and came out otherwise on each side. While what they did apart still
//!   comes in nothing can be planned, so [`AFTER`] counts from the last of it, but no longer than until [`WORKING`]. One that is being
//!   worked on has until then too, and so on for as long as it gets on or is being planned
//!   ([`crate::returning::Returning::gets_on`] says what counts). The next one after one that came to nothing has [`NEXT_ONE`] to begin, also after [`WORKING`] if that
//!   one got on until it ended. Nobody goes before [`LONGEST`] while theirs gets on, nor once it is in: the others may
//!   still be at theirs.
//! - **Who goes** both sides work out alike, from what everybody knows ([`goes`]).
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

/// How long the two may take to be one again, from when they hear each other or the last of what one did apart came in, while no return is
/// being worked on.
pub const AFTER: Duration = Duration::from_secs(120);
/// The same while one is. It has to be well above what a return takes that gets in: whoever went out just before it did would lose what they did for nothing.
pub const WORKING: Duration = Duration::from_secs(300);
/// How long they may take at the most while the return that is being worked on gets on, or once one is in. It ends all the same: returns that come to nothing one after the other get on as well, and some that
/// go in don't help.
pub const LONGEST: Duration = Duration::from_secs(600);
/// How long the next one has to begin after one came to nothing, within [`WORKING`], or within [`LONGEST`] if that one got on until it ended: it is planned only some seconds later, and may go in at once since the others have theirs in by then. Without this whoever
/// had worked on one for more than two minutes was out two seconds after it failed (case 4).
pub const NEXT_ONE: Duration = Duration::from_secs(60);
/// How much later the side goes that would stay if only the keys counted ([`goes`]).
pub const LATER: Duration = Duration::from_secs(60);
/// How long until a version that couldn't be saved is tried again.
const REST: Duration = Duration::from_secs(60);

/// What there is to see on each tick.
pub struct Seen<'a> {
    pub me: MemberKey,
    /// Who is a member now.
    pub table: &'a GovTable,
    pub held: &'a [HeldBack],
    /// Those this machine has a link to now. Whoever is heard only through somebody else isn't among them.
    pub linked: &'a [MemberKey],
    /// A return has just gone in, and is being stepped up to the present.
    pub busy: bool,
    /// A return is being worked on, and how many have gone in.
    pub works: bool,
    /// That one gets on, or the next one is being planned, so it may still get in ([`crate::returning::Returning::gets_on`]).
    pub moves: bool,
    pub joined: u64,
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
    /// How many returns had gone in at the last look, and when the last one did.
    joined: (u64, Option<HostTime>),
    /// When a return was worked on last, for those who are heard now.
    worked: Option<HostTime>,
    /// The same if something still came of it then.
    got_on: Option<HostTime>,
    saving: Option<Receiver<Result<(), String>>>,
    rests: Option<HostTime>,
    over: bool,
}

/// To whom this player goes, if they go and not the others; and whether only [`LATER`]. `mine`: whoever is one with this player, themselves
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
            seen.held.iter().filter(|h| member(&h.who)).filter_map(|h| Some((h.who, (h.again??, h.count)))).collect();
        self.since.retain(|k, a| theirs.get(k).is_some_and(|(from, _)| *from == a.from));
        for (k, &(from, count)) in &theirs {
            let a = self.since.entry(*k).or_insert(Again { from, since: now, most: count, grew: None });
            if count > a.most {
                (a.most, a.grew) = (count, Some(now));
            }
        }
        if seen.works || self.since.is_empty() {
            self.worked = Some(now).filter(|_| seen.works);
            self.got_on = self.worked.filter(|_| seen.moves);
        }
        if seen.joined != self.joined.0 {
            self.joined = (seen.joined, Some(now));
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
        let theirs: BTreeSet<MemberKey> = self.since.keys().copied().collect();
        if seen.busy || !theirs.iter().any(|k| seen.linked.contains(k)) {
            return None;
        }
        let apart = |k: &MemberKey| seen.held.iter().any(|h| h.who == *k && h.again.is_some());
        let members = seen.table.members().keys().copied();
        let mine = members.filter(|k| !apart(k)).chain([seen.me]).collect();
        let of = seen.held.iter().filter(|h| theirs.contains(&h.who));
        let parted = of.filter_map(|h| h.first.or(h.again?)).min()?;
        let (to, later) = goes(seen.table, &mine, &theirs, parted)?;
        let more = if later { LATER } else { Duration::ZERO };
        let past = |time: Duration| self.since.values().any(|a| now >= a.since.plus(time + more));
        let all_here = self.since.values().all(|a| a.grew.is_none_or(|at| now >= at.plus(AFTER + more)));
        let at_it = seen.works || seen.moves || self.worked.is_some_and(|at| now < at.plus(NEXT_ONE));
        // Once this one's is in the others may still be at theirs, and until these are in too nobody counts as one. Theirs may take minutes longer (case 4 in 739).
        let is_in = self.joined.1.is_some_and(|at| self.since.values().any(|a| at >= a.since));
        // However slow the PC is: what they did would be lost for nothing, a moment before it is in (@engine-architect).
        // Nor between two of them: the next one is planned only after this one has ended (@chunks-reviewer).
        let between = !seen.works && self.got_on.is_some_and(|at| now < at.plus(NEXT_ONE));
        let too_long = past(if seen.moves || is_in || between { LONGEST } else { WORKING });
        (too_long || !at_it && !is_in && all_here && past(AFTER)).then_some(to)
    }

    /// Nobody is apart from this player, and nothing is being written.
    pub fn is_idle(&self) -> bool {
        self.since.is_empty() && self.saving.is_none()
    }

    /// The version is being written, and this is where it is told how that went.
    pub fn saves(&mut self, how: Receiver<Result<(), String>>) {
        self.saving = Some(how);
    }
}

/// What the player reads once their game goes. `saved`: their version is under Domains, and not only gone from here since nothing of this
/// world is ever saved.
pub fn line(saved: bool) -> String {
    let what =
        if saved { "Yours is saved under Domains." } else { "What you did while you were away isn't in theirs." };
    format!("You were away too long for your version and the others' to be put together. {what}")
}

/// The same while the game joins the others again.
pub const JOINS_AGAIN: &str = "You're joining the others again.";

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

    fn apart(who: MemberKey, again: Option<u64>) -> HeldBack {
        HeldBack { who, again: Some(again.map(Frame)), anew: None, old: None, count: 1, first: None }
    }

    fn set(of: &[MemberKey]) -> BTreeSet<MemberKey> {
        of.iter().copied().collect()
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
        let (mut c, mut a) = (table(Some(C)), table(Some(C)));
        c.set_rights(C, 0, Frame(0));
        c.set_rights(C, 1, Frame(1_000));
        assert_eq!(goes(&c, &set(&[C]), &set(&[A]), Frame(900)), Some((A, false)));
        assert_eq!(goes(&a, &set(&[A]), &set(&[C]), Frame(900)), Some((C, true)), "only later");
        let mut w = WayOut::default();
        let mut see = |held: &[HeldBack], secs: f64| {
            w.next(
                &Seen { me: A, table: &a, held, linked: &[C], busy: false, works: false, moves: false, joined: 0 },
                at(secs),
            )
        };
        assert_eq!(see(&[apart(C, Some(900))], 0.0), Do::Nothing);
        assert_eq!(see(&[apart(C, Some(900))], 179.0), Do::Nothing);
        assert_eq!(see(&[apart(C, Some(900))], 180.0), Do::Save);
        // And not at all once C has gone.
        a.set_rights(C, 0, Frame(0));
        let mut w = WayOut::default();
        let held = [apart(C, Some(900))];
        let seen =
            Seen { me: A, table: &a, held: &held, linked: &[], busy: false, works: false, moves: false, joined: 0 };
        assert!([0.0, 200.0, 900.0].iter().all(|secs| w.next(&seen, at(*secs)) == Do::Nothing));
    }

    /// A opened the session and is one with C. B hears A only through C and has no link to them. All three know by what is held back who is on which side, so
    /// exactly B goes, and to A's world. Red with the sides told by the links: then B stays as well, and nothing ever settles.
    #[test]
    fn whoever_hears_the_others_only_through_a_third_one_goes() {
        let t = table(Some(A));
        // By key B would stay if A weren't known to be there.
        let t = &{
            let mut t = t;
            t.set_rights(C, 0, Frame(0));
            t.set_rights(MemberKey([9; 32]), 1, Frame(60));
            t
        };
        let c = MemberKey([9; 32]);
        let go = |me: MemberKey, held: &[HeldBack], linked: &[MemberKey]| {
            let mut w = WayOut::default();
            let seen = Seen { me, table: t, held, linked, busy: false, works: false, moves: false, joined: 0 };
            assert_eq!(w.next(&seen, at(0.0)), Do::Nothing);
            w.next(&seen, at(130.0))
        };
        assert_eq!(go(A, &[apart(B, Some(600))], &[c]), Do::Nothing);
        assert_eq!(go(c, &[apart(B, Some(600))], &[A, B]), Do::Nothing);
        assert_eq!(go(B, &[apart(A, Some(600)), apart(c, Some(600))], &[c]), Do::Save);
        assert_eq!(go(B, &[apart(A, Some(600)), apart(c, Some(600))], &[]), Do::Nothing, "there is nobody to go to");
    }

    /// B hears A again and isn't one with them. Nothing for as long as a return may take, also not while one is just in, nor if they lose each
    /// other once more; then the version is saved, and only then they go, once. Red with the time counted from the first of it, and without
    /// waiting for the version.
    #[test]
    fn they_go_after_a_while_once_their_version_is_saved() {
        let t = table(Some(A));
        let mut w = WayOut::default();
        let mut see = |held: &[HeldBack], busy: bool, secs: f64| {
            let linked = if held.iter().any(|h| h.again == Some(None)) { vec![] } else { vec![A] };
            w.next(
                &Seen { me: B, table: &t, held, linked: &linked, busy, works: false, moves: false, joined: 0 },
                at(secs),
            )
        };
        assert_eq!(see(&[], false, 0.0), Do::Nothing);
        assert_eq!(see(&[apart(A, Some(600))], false, 10.0), Do::Nothing);
        assert_eq!(see(&[apart(A, None)], false, 100.0), Do::Nothing);
        assert_eq!(see(&[apart(A, Some(6_300))], false, 105.0), Do::Nothing);
        assert_eq!(see(&[apart(A, Some(6_300))], false, 224.0), Do::Nothing);
        assert_eq!(see(&[apart(A, Some(6_300))], true, 226.0), Do::Nothing);
        assert_eq!(see(&[apart(A, Some(6_300))], false, 227.0), Do::Save);

        let held = [apart(A, Some(6_300))];
        let next = |w: &mut WayOut, held: &[HeldBack], secs: f64| {
            w.next(
                &Seen { me: B, table: &t, held, linked: &[A], busy: false, works: false, moves: false, joined: 0 },
                at(secs),
            )
        };
        let (tx, rx) = channel();
        w.saves(rx);
        assert_eq!(next(&mut w, &held, 228.0), Do::Nothing, "it isn't there yet");
        tx.send(Err("the disk is full".to_string())).expect("heard");
        assert_eq!(next(&mut w, &held, 229.0), Do::NotSaved("the disk is full".to_string()));
        assert_eq!(next(&mut w, &held, 288.0), Do::Nothing);
        assert_eq!(next(&mut w, &held, 290.0), Do::Save);
        let (tx, rx) = channel();
        w.saves(rx);
        tx.send(Ok(())).expect("heard");
        assert_eq!(next(&mut w, &held, 291.0), Do::Go(A));
        assert_eq!(next(&mut w, &held, 400.0), Do::Nothing, "once");
    }

    /// A return that is being worked on has five minutes and not two, and once one is in there are ten until the two count as one. Red with two minutes for all of them, and with five.
    #[test]
    fn whoever_works_on_a_return_has_longer() {
        let t = table(Some(A));
        let held = [apart(A, Some(600))];
        let see = |w: &mut WayOut, works: bool, joined: u64, secs: f64| {
            w.next(
                &Seen { me: B, table: &t, held: &held, linked: &[A], busy: false, works, moves: false, joined },
                at(secs),
            )
        };
        let mut w = WayOut::default();
        assert_eq!(see(&mut w, true, 0, 0.0), Do::Nothing);
        assert_eq!(see(&mut w, true, 0, 299.0), Do::Nothing);
        assert_eq!(see(&mut w, true, 0, 300.0), Do::Save, "however it gets on");
        let mut w = WayOut::default();
        assert_eq!(see(&mut w, true, 0, 0.0), Do::Nothing);
        assert_eq!(see(&mut w, false, 1, 130.0), Do::Nothing, "it is in");
        assert_eq!(see(&mut w, false, 1, 190.0), Do::Nothing);
        assert_eq!(see(&mut w, false, 1, 299.0), Do::Nothing, "the others may still be at theirs (case 44)");
        assert_eq!(see(&mut w, false, 1, 599.0), Do::Nothing);
        assert_eq!(see(&mut w, false, 1, 600.0), Do::Save, "and they still aren't one");
        // One that goes in while the version is written counts as well: nobody goes for that one.
        let mut w = WayOut::default();
        assert_eq!(see(&mut w, true, 0, 0.0), Do::Nothing);
        assert_eq!(see(&mut w, true, 0, 300.0), Do::Save);
        let (tx, rx) = channel();
        w.saves(rx);
        tx.send(Ok(())).expect("heard");
        assert_eq!(see(&mut w, false, 1, 301.0), Do::Nothing);
        assert_eq!(see(&mut w, false, 1, 599.0), Do::Nothing);
        assert_eq!(see(&mut w, false, 1, 600.0), Do::Save, "ten minutes at the most");
    }

    /// (@engine-architect; case 4 in 739) One player's return takes seven minutes and is in, and that of the others is only 24 s, or two minutes, later. Nobody goes, neither while theirs waits for the others,
    /// nor in the tick in which it is in, nor after that; if the two never are one they go after ten minutes. Red with five minutes once it is in: they were thrown out 0.16 s after it was.
    #[test]
    fn whoever_has_theirs_in_waits_for_the_others() {
        let t = table(Some(A));
        let held = [apart(A, Some(600))];
        // From when on the others' is in as well.
        let goes = |one: u32| {
            let mut w = WayOut::default();
            (0..1_000).find(|secs| {
                let held = if *secs < one { &held[..] } else { &[] };
                // Worked on from 3 s on, and in at 437 s.
                let at_it = (3..437).contains(secs);
                let joined = u64::from(*secs >= 437);
                let seen =
                    Seen { me: B, table: &t, held, linked: &[A], busy: false, works: at_it, moves: at_it, joined };
                w.next(&seen, at(f64::from(*secs))) == Do::Save
            })
        };
        assert_eq!([461, 557, 1_000].map(goes), [None, None, Some(600)]);
    }

    /// (@engine-architect; case 4, 704 part 4) A return that still gets on after five minutes isn't given up: the player goes once nothing comes of it any more, or after ten minutes at the most. One in
    /// which nothing happens has five. Red with five minutes for all of them.
    #[test]
    fn nobody_goes_while_their_return_gets_on() {
        let t = table(Some(A));
        let held = [apart(A, Some(600))];
        let goes = |until: u32| {
            let mut w = WayOut::default();
            (0..1_000).find(|secs| {
                let moves = *secs < until;
                let seen =
                    Seen { me: B, table: &t, held: &held, linked: &[A], busy: false, works: true, moves, joined: 0 };
                w.next(&seen, at(f64::from(*secs))) == Do::Save
            })
        };
        assert_eq!([0, 200, 420, 1_000].map(goes), [Some(300), Some(300), Some(420), Some(600)]);
    }

    /// (@provenance-eng, case 4) A return was worked on for three minutes and came to nothing. The next one has a minute to begin, and then as long as there is; if none does they go. Red without that minute: they
    /// were out two seconds later, though the others had theirs in.
    #[test]
    fn after_one_that_came_to_nothing_the_next_one_has_a_minute_to_begin() {
        let t = table(Some(A));
        let held = [apart(A, Some(600))];
        // Until when the first one is worked on, and from when on the next one.
        let goes = |until: u32, next: Option<u32>| {
            let mut w = WayOut::default();
            (0..1_000).find(|secs| {
                let works = (10..until).contains(secs) || next.is_some_and(|next| *secs >= next);
                let seen =
                    Seen { me: B, table: &t, held: &held, linked: &[A], busy: false, works, moves: false, joined: 0 };
                w.next(&seen, at(f64::from(*secs))) == Do::Save
            })
        };
        assert_eq!([goes(180, None), goes(180, Some(200)), goes(180, Some(260))], [Some(239), Some(300), Some(239)]);
        assert_eq!(
            [goes(30, None), goes(290, None)],
            [Some(120), Some(300)],
            "not before the two minutes, nor after the five"
        );
    }

    /// (@engine-architect; case 4 in 747) Nothing is worked out yet, since what it is planned by still comes in, or this machine is stepping something again. Nobody goes meanwhile, for ten minutes at the most.
    /// Red with two minutes for that.
    #[test]
    fn nobody_goes_while_their_return_is_being_planned() {
        let t = table(Some(A));
        let held = [apart(A, Some(600))];
        let goes = |until: u32| {
            let mut w = WayOut::default();
            (0..1_000).find(|secs| {
                let moves = *secs < until;
                let seen =
                    Seen { me: B, table: &t, held: &held, linked: &[A], busy: false, works: false, moves, joined: 0 };
                w.next(&seen, at(f64::from(*secs))) == Do::Save
            })
        };
        assert_eq!([0, 100, 200, 400, 1_000].map(goes), [Some(120), Some(120), Some(200), Some(400), Some(600)]);
    }

    /// (@chunks-reviewer, @engine-architect) A return gets on for more than five minutes and comes to nothing. The next one has a minute to begin then as well, and nobody goes in between; if it gets on too they have
    /// ten minutes in all, and if it doesn't they go at once. Red without that minute: they went the moment the first one ended.
    #[test]
    fn nobody_goes_between_a_return_that_got_on_and_the_next_one() {
        let t = table(Some(A));
        let held = [apart(A, Some(600))];
        // The first one gets on until 310 s. From when on the next one is worked on, and whether it gets on.
        let goes = |next: Option<(u32, bool)>| {
            let mut w = WayOut::default();
            (0..1_000).find(|secs| {
                let second = next.filter(|(from, _)| secs >= from);
                let first = (10..310).contains(secs);
                let (works, moves) = (first || second.is_some(), first || second.is_some_and(|(_, moves)| moves));
                let seen = Seen { me: B, table: &t, held: &held, linked: &[A], busy: false, works, moves, joined: 0 };
                w.next(&seen, at(f64::from(*secs))) == Do::Save
            })
        };
        let all = [None, Some((320, true)), Some((320, false)), Some((400, true))];
        assert_eq!(all.map(goes), [Some(369), Some(600), Some(320), Some(369)]);
    }

    /// What A did apart takes 130 s to come in, and until then no return can be planned. The two minutes count from there, but it is no more
    /// than five in all, and what goes in slice by slice doesn't count as more. Red with the two minutes from when they heard each other.
    #[test]
    fn while_what_they_did_still_comes_in_nobody_goes() {
        let t = table(Some(A));
        let first = |comes_for: u32| {
            let mut w = WayOut::default();
            let mut see = |secs: u32| {
                // From 200 s on it swings, and never gets above what it was.
                let count =
                    1_000 + 512 * u64::from(secs.min(comes_for)) - if secs >= 200 { u64::from(secs % 7) } else { 0 };
                let held = [HeldBack { count, ..apart(A, Some(600)) }];
                let seen = Seen {
                    me: B,
                    table: &t,
                    held: &held,
                    linked: &[A],
                    busy: false,
                    works: false,
                    moves: false,
                    joined: 0,
                };
                w.next(&seen, at(f64::from(secs)))
            };
            (0..1_000).find(|secs| see(*secs) == Do::Save)
        };
        assert_eq!([0, 130, 400].map(first), [Some(120), Some(250), Some(300)]);
    }

    /// A return goes in every 50 seconds, and the two never count as one. It ends all the same, after ten minutes. Red with a minute more for each of them.
    #[test]
    fn returns_that_go_in_and_don_t_help_don_t_put_it_off_for_good() {
        let t = table(Some(A));
        let held = [apart(A, Some(600))];
        let mut w = WayOut::default();
        let mut see = |secs: u32| {
            let joined = u64::from(secs / 50);
            let seen = Seen {
                me: B,
                table: &t,
                held: &held,
                linked: &[A],
                busy: false,
                works: secs % 50 < 40,
                moves: false,
                joined,
            };
            w.next(&seen, at(f64::from(secs)))
        };
        let first = (0..1_000).find(|secs| see(*secs) == Do::Save);
        assert_eq!(first, Some(600));
    }

    /// Whoever stays does nothing, and whoever became one with the others while their version was written stays too.
    #[test]
    fn whoever_stays_does_nothing() {
        let t = table(Some(A));
        let see = |w: &mut WayOut, me: MemberKey, held: &[HeldBack], secs: f64| {
            let linked = if me == A { [B] } else { [A] };
            w.next(
                &Seen { me, table: &t, held, linked: &linked, busy: false, works: false, moves: false, joined: 0 },
                at(secs),
            )
        };
        let (mut a, mut b) = (WayOut::default(), WayOut::default());
        for secs in 0..1_000 {
            assert_eq!(see(&mut a, A, &[apart(B, Some(600))], f64::from(secs)), Do::Nothing);
        }
        assert_eq!(see(&mut b, B, &[apart(A, Some(600))], 0.0), Do::Nothing);
        assert_eq!(see(&mut b, B, &[apart(A, Some(600))], 120.0), Do::Save);
        let (tx, rx) = channel();
        b.saves(rx);
        tx.send(Ok(())).expect("heard");
        assert_eq!(see(&mut b, B, &[], 121.0), Do::Nothing);
        assert_eq!(see(&mut b, B, &[], 500.0), Do::Nothing);
    }
}
