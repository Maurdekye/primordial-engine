//! (Regions, step 4; divergence.md 4.5m) A player whose machine can't keep up goes on where the others are, in a domain of which nobody
//! has everything. This says what comes when; `Sim` does it, and there is no I/O here.
//!
//! 1. **They say that their part ends** with their last statement (entry 22), and go on computing and showing it. Nobody waits for
//!    them from then on. If something late changes a frame before that, they say so again with the statement's new number.
//! 2. **The whole domain is asked for,** as a newcomer does ([`crate::part_start`]), and a second world begins with it beside the
//!    running one. What is old in it around the player comes into that ([`crate::walking`]).
//! 3. **Once all near them is here,** the second world takes the place of the first, and they say that they go on (entry 23). That entry
//!    comes last, so nothing has begun if the fetching fails: it is tried again after [`REST`].
//! 4. **What nobody else had since their end** goes in from their own old world, as it was at that end and not a step later: so they
//!    can't have gained any time there. That is an answer of theirs like anybody's, by thing ([`pe_seams::Places::own_behind`]), and it goes in as soon as
//!    they are in the second world, before they are anywhere in it. The others hear of it with the next round ([`crate::exchange`]).
//!
//! **Whoever is left alone meanwhile, or with nobody who is ahead** ([`AHEAD`]), goes on with the world they have. Where others were since
//! their end it isn't the newest: that is asked for first, and only then do they say that they go on. From their end on time stood
//! still in what was theirs alone, in their own running world too.
//!
//! **Nobody waits for somebody for good** ([`ENDS`]): whoever is that far behind and doesn't catch up says that their part ends even while
//! something else keeps them from going over. That comes once it is done.
//!
//! **The same way helps against an action from before a world began** that comes late ([`pe_seams::Replica::lacks_from_before`]): the
//! world can't take it in, so a later one is begun beside it. Whoever hasn't been anywhere yet, since they are only joining, has nothing
//! to end and nothing of their own: for them the new world just takes the old one's place.
//!
//! **And for somebody whose own world is known to be wrong** ([`Leap::lost`]), since something in it couldn't be stepped again in time. They
//! state nothing from there on, and as long as that lasts nothing settles for anybody. So it's tried until it works, with everybody who is there
//! and whether they are ahead or not.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::time::Duration;

use pe_seams::statement::Ends;
use pe_seams::{Frame, GoesOn, HostTime, MemberKey};

use crate::part_start::Starting;

/// How long the cells near the player may take before it is given up for now, and how long until it is tried again.
pub const FETCH: Duration = Duration::from_secs(60);
pub const REST: Duration = Duration::from_secs(30);
/// How long the second world may lag behind the present once all is there: whoever can't step it up to that either goes on from where it
/// is, which is later than where they are.
pub const LAGS: Duration = Duration::from_secs(5);
/// How far behind somebody says that their part ends, whatever keeps them from going over just now, unless they are catching up: over
/// the time they are looked at for, they make up a quarter of it.
pub const ENDS: Duration = Duration::from_secs(15);
pub const LOOKED_AT: Duration = Duration::from_secs(5);
/// How far ahead another world has to be for it to be worth going over.
pub const AHEAD: Duration = Duration::from_secs(5);
/// How long nobody has to be there or ahead before the player goes on by themselves, and how long what others changed may take then.
pub const ALONE: Duration = Duration::from_secs(5);
pub const WHOLE: Duration = Duration::from_secs(60);
/// After how many failures those who were ahead don't count as ahead any more, and for how long: else somebody who is ahead and gives
/// nothing would keep the player from ever going on.
pub const TRIES: u32 = 2;
pub const GAVE_NOTHING: Duration = Duration::from_secs(300);

/// What there is to see on each tick.
#[derive(Clone, Copy, Debug, Default)]
pub struct Seen {
    /// The number of this player's newest statement.
    pub number: u64,
    /// The last frame of theirs that counts, as the second world has it, and as the running one has.
    pub last: Option<Frame>,
    pub last_here: Option<Frame>,
    /// Whether anybody is linked, and by how many frames the one who is furthest has stated more than the running world has.
    pub linked: bool,
    pub ahead: u64,
    /// Of the second world: an action is here that it can't take in any more, it has come to the present, and all near the place is here.
    pub lacks: bool,
    pub at_present: bool,
    pub ready: bool,
    /// Of the running world, while the player stays in it: nothing around them is missing or may be old.
    pub whole: bool,
    /// The running world's frame, and whether this player's part still counts as ended there.
    pub frame: Frame,
    pub ended: bool,
    /// Every action up to the frame at which they go on is here, and what is their own there is known
    /// ([`crate::walking::Walking::knows_own`]).
    pub knows_own: bool,
    /// All of those whose world is taken have begun to go to another one first ([`goes_first`]).
    pub theirs_goes: bool,
}

/// What is to be done now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Do {
    Wait,
    /// The second world is given up; what every part has is asked for again.
    Anew,
    /// The second world is given up for now.
    Rest,
    /// It takes the running one's place.
    GoOver,
    /// The same, and that is all.
    GoOverAndOn,
    /// Nobody is there or ahead: the running one stays, and the second one goes.
    Stay,
    /// The same, and that is all: nobody could say where this player's part ended, so it hasn't.
    StayAsBefore,
    /// The player goes on since this frame. What nobody else had goes in, and all of this is over.
    PutOwn(Frame),
    /// The player goes on since this frame in the world that they had all the time, and all of this is over.
    GoOn(Frame),
}

/// What is to be signed now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sign {
    Ends(u64),
    GoesOn,
}

#[derive(Debug)]
enum Phase {
    /// Something else has to be over first.
    Held,
    Starting(Box<Starting>),
    /// Since when, and since when all is there.
    Fetching {
        since: HostTime,
        ready: Option<HostTime>,
    },
    Resting {
        until: HostTime,
    },
    /// The player stays in the running world, and what others changed there is asked for. Since when.
    Staying(HostTime),
    /// The running world is the one to go on in; when that was said. `stays`: it is the one they always had.
    Over {
        said: Option<Frame>,
        stays: bool,
    },
}

#[derive(Debug)]
pub struct Leap {
    /// The running world's frame at the beginning.
    pub from: Frame,
    /// They aren't anywhere yet.
    joins: bool,
    unsure: bool,
    phase: Phase,
    /// The statement last named as the end, and the frame of that word.
    ends: Option<(u64, Frame)>,
    alone: Option<HostTime>,
    /// How often nothing came of the second world.
    failures: u32,
    /// The player was told why things stand still around them.
    pub stands_still: bool,
    /// The frame at which the second world begins, and what came along to go on from with the others.
    pub began: Option<(Frame, GoesOn)>,
    /// Their own world is wrong, so there is no staying in it while anybody is there: whose world is taken instead, whoever is ahead. `None`:
    /// they are too slow, and go to whoever is ahead.
    takes: Option<BTreeSet<MemberKey>>,
}

/// The last frame of `me`'s that counts, if their part has ended and that is known.
pub fn last_of(ends: &Ends, me: &MemberKey) -> Option<Frame> {
    ends.of(me).last().filter(|g| g.again.is_none()).map(|g| g.last)
}

/// The same once they have gone on at `on`.
pub fn last_before(ends: &Ends, me: &MemberKey, on: Frame) -> Option<Frame> {
    ends.of(me).iter().rev().find(|g| g.again == Some(on)).map(|g| g.last)
}

/// Whether all of `theirs`, whose world this player `me` is about to take, have begun to take another one first. Of two both find that alike: how
/// far somebody's part goes may be known later than that it ended, but whoever knows their own end sees each one before it.
pub fn goes_first(ended: &BTreeMap<MemberKey, Frame>, me: &MemberKey, theirs: &BTreeSet<MemberKey>) -> bool {
    let of = |m: &MemberKey| ended.get(m).map(|at| (*at, *m));
    let mine = of(me);
    !theirs.is_empty() && theirs.iter().all(|t| of(t).is_some_and(|t| mine.is_none_or(|m| t < m)))
}

impl Leap {
    /// `joins`: this player isn't anywhere yet. `unsure`: whether there may be players this one has no link to yet
    /// ([`crate::entering::Confirm`]).
    pub fn new(from: Frame, joins: bool, unsure: bool) -> Leap {
        let phase = Phase::Starting(Box::new(Starting::new(None, unsure).with_all()));
        Leap {
            from,
            joins,
            unsure,
            phase,
            ends: None,
            alone: None,
            failures: 0,
            stands_still: false,
            began: None,
            takes: None,
        }
    }

    /// Their own world is wrong from some frame on, and they take that of one of these, who are there.
    pub fn lost(from: Frame, unsure: bool, theirs: BTreeSet<MemberKey>) -> Leap {
        Leap { takes: Some(theirs), ..Leap::new(from, false, unsure) }
    }

    pub fn is_lost(&self) -> bool {
        self.takes.is_some()
    }

    /// On their way because they are too slow, their own world turned out to be wrong too: there is no staying in it any more. Not for whoever only
    /// joins, nor once they have gone over.
    pub fn is_lost_too(&mut self, theirs: impl FnOnce() -> BTreeSet<MemberKey>) {
        if self.takes.is_none() && !self.joins && !matches!(self.phase, Phase::Held | Phase::Over { stays: false, .. })
        {
            self.takes = Some(theirs()).filter(|t| !t.is_empty());
        }
    }

    /// Whoever of them has begun to go to another world themselves isn't asked any more, as long as one of them stays: they may have one version
    /// or the other (@engine-architect).
    pub fn leave_out(&mut self, goes: impl Fn(&MemberKey) -> bool) {
        if let Some(t) = self.takes.as_mut().filter(|t| t.iter().any(|m| !goes(m))) {
            t.retain(|m| !goes(m));
        }
    }

    /// Whose world it is, if it isn't that of whoever is ahead.
    pub fn takes(&self) -> Option<&BTreeSet<MemberKey>> {
        self.takes.as_ref()
    }

    /// They only say that their part ends, until [`Self::free`].
    pub fn held(from: Frame, unsure: bool) -> Leap {
        Leap { phase: Phase::Held, ..Leap::new(from, false, unsure) }
    }

    pub fn is_held(&self) -> bool {
        matches!(self.phase, Phase::Held)
    }

    pub fn free(&mut self) {
        self.phase = Phase::Starting(Box::new(Starting::new(None, self.unsure).with_all()));
    }

    /// While what every part has is asked for.
    pub fn starting(&mut self) -> Option<&mut Starting> {
        match &mut self.phase {
            Phase::Starting(s) => Some(s),
            _ => None,
        }
    }

    /// The second world has begun.
    pub fn started(&mut self, now: HostTime) {
        self.phase = Phase::Fetching { since: now, ready: None };
    }

    /// Nobody could give what every part has.
    pub fn failed(&mut self, now: HostTime) {
        self.failures += 1;
        self.phase = Phase::Resting { until: now.plus(REST) };
    }

    /// Nobody who is ahead has given enough, however often they were asked.
    pub fn got_nothing(&self) -> bool {
        self.failures >= TRIES
    }

    /// Whether cells are fetched for the second world.
    pub fn fetches(&self) -> bool {
        matches!(self.phase, Phase::Fetching { .. })
    }

    /// Whether the running world is the one to go on in, and what was this player's own isn't in it yet.
    pub fn is_over(&self) -> bool {
        matches!(self.phase, Phase::Over { .. })
    }

    /// The frame at which they go on, once that is said, if what was their own is still to go in.
    pub fn goes_on(&self) -> Option<Frame> {
        match self.phase {
            Phase::Over { said, stays: false } => said,
            _ => None,
        }
    }

    /// Whether the player stays in the running world and isn't through with it.
    pub fn stays(&self) -> bool {
        matches!(self.phase, Phase::Staying(_))
    }

    /// What is to be signed. Once their last frame is known, the others reckon with it, and another word would count for nothing.
    pub fn to_sign(&self, s: &Seen) -> Option<Sign> {
        match self.phase {
            _ if self.joins => None,
            Phase::Over { said: None, .. } => Some(Sign::GoesOn),
            Phase::Over { .. } => None,
            _ => (s.last.is_none() && s.last_here.is_none() && self.ends.is_none_or(|(n, _)| n != s.number))
                .then_some(Sign::Ends(s.number)),
        }
    }

    /// Agreement took it, at this stamp.
    pub fn signed(&mut self, what: Sign, at: Frame) {
        match (what, &mut self.phase) {
            (Sign::Ends(n), _) => self.ends = Some((n, at)),
            (Sign::GoesOn, Phase::Over { said, .. }) => *said = Some(at),
            _ => {}
        }
    }

    /// One tick, at `hz` frames a second.
    pub fn next(&mut self, s: &Seen, hz: u32, now: HostTime) -> Do {
        if let Phase::Over { said, stays } = &mut self.phase {
            return match *said {
                Some(at) if s.frame > at && !s.ended && *stays => Do::GoOn(at),
                // Whoever has begun one of their places before that has said so by then, but for somebody nobody hears.
                Some(at) if s.frame > at && !s.ended && s.knows_own => Do::PutOwn(at),
                // It didn't count: their last frame wasn't known there, or is known otherwise by now.
                Some(at) if s.ended && s.frame.0 > at.0 + u64::from(hz) / 2 => {
                    *said = None;
                    Do::Wait
                }
                _ => Do::Wait,
            };
        }
        // Their word that their part ends didn't count, as so soon after they came or went on: it is said again until it does. Else nobody ever learned
        // how far their part goes, and all would wait for it (case 27).
        if self.ends.is_some_and(|(_, at)| !s.ended && s.last.is_none() && s.frame.0 > at.0 + u64::from(hz) / 2) {
            self.ends = None;
        }
        if let Phase::Staying(since) = self.phase {
            if s.whole || !s.linked || now >= since.plus(WHOLE) {
                self.phase = Phase::Over { said: None, stays: true };
            }
            return Do::Wait;
        }
        // A world that is here already is gone over to in any case.
        let there = matches!(self.phase, Phase::Fetching { ready: Some(_), .. });
        // Nobody takes a world that is about to go itself.
        let drops = self.is_lost() && s.theirs_goes;
        let worth = there || self.joins || self.is_lost() || s.ahead >= AHEAD.as_secs() * u64::from(hz);
        if s.linked && worth && !drops {
            self.alone = None;
        } else if self.joins {
            // Somebody who joins and finds nobody is another matter.
        } else if drops || now >= self.alone.get_or_insert(now).plus(ALONE) {
            // Whether they have come to their own word in the running world.
            let there = self.ends.is_none_or(|(_, at)| s.frame > at);
            if there && !s.ended {
                return Do::StayAsBefore;
            }
            if s.last_here.is_some() {
                self.phase = if s.linked { Phase::Staying(now) } else { Phase::Over { said: None, stays: true } };
                return Do::Stay;
            }
            if drops {
                // Until their word that their part ends has come to pass, so that they can take it back.
                return Do::Wait;
            }
        }
        if let Phase::Fetching { ready, .. } = &mut self.phase {
            *ready = if s.ready && s.last.is_some() { ready.or(Some(now)) } else { None };
        }
        match self.phase {
            Phase::Fetching { .. } if s.lacks => {
                self.phase = Phase::Starting(Box::new(Starting::new(None, self.unsure).with_all()));
                Do::Anew
            }
            Phase::Fetching { .. } if self.joins && s.at_present => Do::GoOverAndOn,
            Phase::Fetching { ready: Some(ready), .. } if s.at_present || now >= ready.plus(LAGS) => {
                self.phase = Phase::Over { said: None, stays: false };
                Do::GoOver
            }
            Phase::Fetching { since, .. } if now >= since.plus(FETCH) => {
                self.failed(now);
                Do::Rest
            }
            Phase::Resting { until } if now >= until => {
                self.phase = Phase::Starting(Box::new(Starting::new(None, self.unsure).with_all()));
                Do::Wait
            }
            _ => Do::Wait,
        }
    }
}

/// How far behind the player was lately: whether they are catching up.
#[derive(Clone, Debug, Default)]
pub struct Lags(VecDeque<(HostTime, u64)>);

impl Lags {
    /// They are `lag` frames behind now.
    pub fn is(&mut self, lag: u64, now: HostTime) {
        // The game stood still: what was before that says nothing of how they go on.
        if self.0.back().is_some_and(|(t, _)| now >= t.plus(LOOKED_AT)) {
            self.0.clear();
        }
        if self.0.back().is_none_or(|(t, _)| now >= t.plus(LOOKED_AT / 10)) {
            self.0.push_back((now, lag));
        }
        while self.0.get(1).is_some_and(|(t, _)| now >= t.plus(LOOKED_AT)) {
            self.0.pop_front();
        }
    }

    /// Whether they are too far behind to wait for, and it doesn't get better, at `hz` frames a second.
    pub fn are_too_long(&self, hz: u32) -> bool {
        let (Some(&(t0, was)), Some(&(t1, lag))) = (self.0.front(), self.0.back()) else { return false };
        // For less than that nobody can say yet.
        let time = t1.secs_since(t0);
        time >= 0.9 * LOOKED_AT.as_secs_f64()
            && lag >= ENDS.as_secs() * u64::from(hz)
            && was.saturating_sub(lag) as f64 * 4.0 < time * f64::from(hz)
    }
}

#[cfg(test)]
mod tests {
    use pe_seams::statement::Gap;

    use super::*;

    fn at(s: f64) -> HostTime {
        HostTime((s * 1e9) as i64)
    }

    /// 15 s behind, and it doesn't get better. Whoever stood still for 20 s and goes twice as fast then keeps their part, however
    /// far behind. Red with the way they are going left out, and with the first moment after the freeze compared with the last before it.
    #[test]
    fn whoever_is_catching_up_isn_t_too_slow() {
        // Whether they are at the end, going so fast from `lag` seconds behind on, for so many seconds.
        let is = |lag: f64, speed: f64, secs: f64| {
            let mut l = Lags::default();
            for n in 0..=(secs * 60.0) as u64 {
                let t = n as f64 / 60.0;
                l.is(((lag + t * (1.0 - speed)) * 60.0).max(0.0) as u64, at(t));
            }
            l.are_too_long(60)
        };
        assert!(is(14.5, 0.8, 6.0) && !is(13.0, 0.8, 6.0));
        assert!(is(16.0, 1.0, 5.0) && is(20.0, 1.2, 10.0));
        assert!(!is(20.0, 1.3, 10.0) && !is(60.0, 2.0, 10.0));
        assert!(!is(30.0, 0.5, 3.0), "nobody can say yet");
        // On time, then a freeze of 20 s, and from there on as fast as that.
        let after_a_freeze = |speed: f64| {
            let mut l = Lags::default();
            (0..60).for_each(|n| l.is(0, at(f64::from(n) / 10.0)));
            (0..100).map(|n| f64::from(n) / 10.0).any(|t| {
                l.is(((20.0 + t * (1.0 - speed)) * 60.0) as u64, at(26.0 + t));
                l.are_too_long(60)
            })
        };
        assert!(!after_a_freeze(2.0) && after_a_freeze(1.0));
    }

    /// While something else has to be over first they say that their part ends, and nothing is asked for.
    #[test]
    fn their_part_ends_before_they_can_go_over() {
        let mut l = Leap::held(Frame(900), false);
        let s = Seen {
            number: 7,
            linked: true,
            ahead: 900,
            frame: Frame(900),
            at_present: true,
            ready: true,
            ..Seen::default()
        };
        assert_eq!((l.next(&s, 60, at(0.0)), l.to_sign(&s)), (Do::Wait, Some(Sign::Ends(7))));
        l.signed(Sign::Ends(7), Frame(1_500));
        assert!(l.starting().is_none() && !l.fetches());
        assert_eq!((l.next(&s, 60, at(90.0)), l.to_sign(&s)), (Do::Wait, None));
        l.free();
        assert!(l.starting().is_some() && !l.is_held());
    }

    /// Their word that their part ends doesn't count, since they have only just come. They say it again until it does, and then no more. Red with it
    /// said once for each statement: they make none any more.
    #[test]
    fn that_their_part_ends_is_said_until_it_counts() {
        let mut l = Leap::lost(Frame(900), false, BTreeSet::from([MemberKey([1; 32])]));
        let mut s = Seen { number: 7, linked: true, frame: Frame(900), ..Seen::default() };
        let mut said = Vec::new();
        for f in 900..1_200 {
            s.frame = Frame(f);
            // It counts from the third one on.
            s.ended = said.len() > 2 && s.frame > said[2];
            assert_eq!(l.next(&s, 60, at((f - 900) as f64 / 60.0)), Do::Wait, "frame {f}");
            if let Some(what) = l.to_sign(&s) {
                assert_eq!(what, Sign::Ends(7));
                // An action is stamped a little ahead.
                l.signed(what, Frame(f + 6));
                said.push(Frame(f + 6));
            }
        }
        assert_eq!(said, [906, 943, 980].map(Frame));
    }

    /// Fetching, with their end said as statement 7 and known as frame 600.
    fn fetching() -> (Leap, Seen) {
        let mut l = Leap::new(Frame(900), false, false);
        let s = Seen { number: 7, linked: true, ahead: 600, frame: Frame(900), ended: true, ..Seen::default() };
        assert_eq!(l.to_sign(&s), Some(Sign::Ends(7)));
        l.signed(Sign::Ends(7), Frame(1_500));
        l.started(at(0.0));
        (l, Seen { last: Some(Frame(600)), at_present: true, ..s })
    }

    /// All in its order: the end, the second world, the word that they go on, and what was their own.
    #[test]
    fn a_slow_player_goes_on_where_the_others_are() {
        let (mut l, mut s) = fetching();
        assert_eq!((l.next(&s, 60, at(1.0)), l.to_sign(&s)), (Do::Wait, None));
        s.ready = true;
        assert_eq!(l.next(&s, 60, at(2.0)), Do::GoOver);
        s.frame = Frame(1_600);
        assert_eq!((l.next(&s, 60, at(2.1)), l.to_sign(&s)), (Do::Wait, Some(Sign::GoesOn)));
        l.signed(Sign::GoesOn, Frame(1_605));
        s.frame = Frame(1_605);
        assert_eq!((l.next(&s, 60, at(2.2)), l.to_sign(&s)), (Do::Wait, None));
        (s.frame, s.ended) = (Frame(1_700), false);
        assert_eq!((l.goes_on(), l.next(&s, 60, at(3.7))), (Some(Frame(1_605)), Do::Wait));
        assert_eq!(l.to_sign(&s), None, "it counts, but somebody may have begun one of their places before that");
        s.knows_own = true;
        assert_eq!(l.next(&s, 60, at(3.8)), Do::PutOwn(Frame(1_605)));
    }

    /// Nothing goes over before their last frame is known, or with something missing; and not before the second world is at the present,
    /// unless it doesn't get there.
    #[test]
    fn it_doesn_t_go_over_too_early() {
        #[allow(clippy::type_complexity)]
        let cases: [(&str, fn(&mut Seen)); 3] = [
            ("the end isn't known", |s| s.last = None),
            ("still behind", |s| s.at_present = false),
            ("not all is here", |s| s.ready = false),
        ];
        for (what, change) in cases {
            let (mut l, mut s) = fetching();
            s.ready = true;
            change(&mut s);
            assert_eq!(l.next(&s, 60, at(2.0)), Do::Wait, "{what}");
            let then = l.next(&s, 60, at(7.0));
            assert_eq!(then, if s.at_present { Do::Wait } else { Do::GoOver }, "{what}");
        }
    }

    /// The end is said again if the statement gets another number, until everybody has named the frame.
    #[test]
    fn the_end_is_said_again_until_it_is_known() {
        let (l, mut s) = fetching();
        s.number = 9;
        assert_eq!(l.to_sign(&s), None);
        s.last = None;
        assert_eq!(l.to_sign(&s), Some(Sign::Ends(9)));
        s.number = 7;
        assert_eq!(l.to_sign(&s), None);
    }

    /// An action from before the second world began: that world is made anew. What takes too long rests, and is tried again.
    #[test]
    fn what_can_t_go_on_begins_anew() {
        let (mut l, mut s) = fetching();
        (s.ready, s.lacks) = (true, true);
        assert_eq!(l.next(&s, 60, at(2.0)), Do::Anew);
        assert!(l.starting().is_some() && !l.fetches());
        let (mut l, s) = fetching();
        assert_eq!(l.next(&s, 60, at(59.0)), Do::Wait);
        assert_eq!(l.next(&s, 60, at(60.0)), Do::Rest);
        assert_eq!(l.next(&s, 60, at(89.0)), Do::Wait);
        assert!(l.starting().is_none());
        assert_eq!((l.next(&s, 60, at(90.0)), l.got_nothing()), (Do::Wait, false));
        assert!(l.starting().is_some());
        l.failed(at(95.0));
        assert!(l.got_nothing(), "twice");
    }

    /// Whoever only joins has nothing to say and nothing of their own.
    #[test]
    fn whoever_joins_begins_anew_without_a_word() {
        let mut l = Leap::new(Frame(900), true, false);
        let mut s = Seen { number: 7, linked: true, frame: Frame(900), ..Seen::default() };
        l.started(at(0.0));
        assert_eq!((l.next(&s, 60, at(0.1)), l.to_sign(&s)), (Do::Wait, None));
        s.at_present = true;
        assert_eq!(l.next(&s, 60, at(0.2)), Do::GoOverAndOn);
    }

    /// Alone, the player goes on in the world they have, once their last frame is known there; a moment without anybody isn't that.
    #[test]
    fn alone_the_running_world_stays() {
        let (mut l, mut s) = fetching();
        s.linked = false;
        assert_eq!(l.next(&s, 60, at(1.0)), Do::Wait);
        s.linked = true;
        assert_eq!(l.next(&s, 60, at(5.0)), Do::Wait);
        s.linked = false;
        assert_eq!(l.next(&s, 60, at(6.0)), Do::Wait);
        assert_eq!(l.next(&s, 60, at(11.0)), Do::Wait, "their last frame isn't known here");
        s.last_here = Some(Frame(600));
        assert_eq!(l.next(&s, 60, at(11.0)), Do::Stay);
        assert_eq!(l.to_sign(&s), Some(Sign::GoesOn));
        // All have left before one of them could say it: then nothing has ended. That shows once this player has come to their word.
        let (mut l, mut s) = fetching();
        (s.linked, s.ended) = (false, false);
        l.next(&s, 60, at(1.0));
        assert_eq!(l.next(&s, 60, at(7.0)), Do::Wait);
        s.frame = Frame(1_501);
        assert_eq!(l.next(&s, 60, at(7.1)), Do::StayAsBefore);
    }

    /// The only one who was ahead has left, and a slow one is there yet: the player stays in the world they have, once what others changed
    /// in it is here, or after a minute without. Somebody who is 5 s ahead is enough to go over, however far behind they are
    /// themselves, and a second world that is ready is taken. Red with the present counted instead of the others, and with the
    /// word that they go on said at once.
    #[test]
    fn with_nobody_ahead_the_running_world_stays_once_it_is_as_the_others_have_it() {
        let (mut l, mut s) = fetching();
        (s.ahead, s.last_here, s.at_present) = (299, Some(Frame(600)), false);
        assert_eq!(l.next(&s, 60, at(1.0)), Do::Wait);
        assert_eq!((l.next(&s, 60, at(6.0)), l.to_sign(&s), l.stays()), (Do::Stay, None, true));
        assert_eq!((l.next(&s, 60, at(65.9)), l.to_sign(&s)), (Do::Wait, None));
        for (whole, t) in [(true, 7.0), (false, 66.0)] {
            let mut l = Leap { phase: Phase::Staying(at(6.0)), ..Leap::new(Frame(900), false, false) };
            let mut s = Seen { whole, ..s };
            assert_eq!((l.next(&s, 60, at(t)), l.to_sign(&s)), (Do::Wait, Some(Sign::GoesOn)));
            l.signed(Sign::GoesOn, Frame(1_605));
            (s.frame, s.ended) = (Frame(1_606), false);
            assert_eq!(l.next(&s, 60, at(t + 0.1)), Do::GoOn(Frame(1_605)));
        }
        let (mut l, mut s) = fetching();
        (s.ahead, s.last_here) = (300, Some(Frame(600)));
        assert_eq!([1.0, 20.0].map(|t| l.next(&s, 60, at(t))), [Do::Wait; 2]);
        (s.ahead, s.ready, s.at_present) = (0, true, false);
        assert_eq!([21.0, 26.0].map(|t| l.next(&s, 60, at(t))), [Do::Wait, Do::GoOver]);
    }

    /// Whoever's own world is wrong tries again, however often it fails, and stays only if nobody is there any more. Red with it given up
    /// like another version that can't be had.
    #[test]
    fn whoever_lost_something_goes_on_trying() {
        let a = MemberKey([2; 32]);
        let mut l = Leap::lost(Frame(900), false, [a].into());
        let s = Seen { number: 7, linked: true, frame: Frame(900), ..Seen::default() };
        assert_eq!((l.next(&s, 60, at(0.0)), l.to_sign(&s)), (Do::Wait, Some(Sign::Ends(7))));
        l.signed(Sign::Ends(7), Frame(905));
        let ended = Seen { ended: true, last_here: Some(Frame(600)), last: Some(Frame(600)), frame: Frame(950), ..s };
        for n in 0..3 {
            let t = 40.0 * f64::from(n);
            l.failed(at(t));
            assert_eq!([1.0, 20.0, 31.0].map(|d| l.next(&ended, 60, at(t + d))), [Do::Wait; 3], "{n}");
            assert!(l.starting().is_some(), "{n}: they ask once more");
        }
        l.started(at(130.0));
        assert_eq!(l.next(&Seen { ready: true, at_present: true, ..ended }, 60, at(131.0)), Do::GoOver);
        let mut l = Leap::lost(Frame(900), false, [a].into());
        let alone = Seen { linked: false, ended: false, last: None, last_here: None, ..ended };
        assert_eq!([0.0, 4.9, 5.0].map(|t| l.next(&alone, 60, at(t))), [Do::Wait, Do::Wait, Do::StayAsBefore]);
    }

    /// Somebody slow is on their way, and their own world turns out to be wrong. From then on they don't stay in it, though nobody is ahead. Of several
    /// who are there, whoever goes to another world themselves isn't asked any more, but the last one stays. If that one went first, this player's
    /// own world counts. Red with only whoever is ahead gone over to.
    #[test]
    fn whoever_is_slow_and_lost_something_does_not_stay() {
        let [me, a, b] = [1, 2, 3].map(|n| MemberKey([n; 32]));
        let (mut l, s) = fetching();
        let s = Seen { ahead: 0, ready: false, last_here: Some(Frame(600)), ..s };
        l.is_lost_too(|| [a, b].into());
        assert_eq!([1.0, 20.0].map(|t| l.next(&s, 60, at(t))), [Do::Wait; 2]);
        l.leave_out(|m| *m == a);
        assert_eq!(l.takes(), Some(&[b].into()));
        l.leave_out(|_| true);
        assert_eq!(l.takes(), Some(&[b].into()));
        let ended = |of: &[(MemberKey, u64)]| of.iter().map(|(m, f)| (*m, Frame(*f))).collect();
        assert!(goes_first(&ended(&[(b, 900), (me, 901)]), &me, &[b].into()));
        assert!(!goes_first(&ended(&[(b, 900), (me, 900)]), &me, &[b].into()), "by the name in the same frame");
        assert!(goes_first(&ended(&[(b, 900), (me, 900)]), &b, &[me].into()), "so exactly one of the two stays");
        let too_soon = Seen { theirs_goes: true, ready: true, last_here: None, ..s };
        assert_eq!(l.next(&too_soon, 60, at(21.0)), Do::Wait, "all is there, and it isn't gone over to");
        assert_eq!(l.next(&Seen { theirs_goes: true, ..s }, 60, at(22.0)), Do::Stay);
        // Whoever only joins never stays anyway.
        let mut l = Leap::new(Frame(900), true, false);
        l.is_lost_too(|| [a].into());
        assert!(!l.is_lost());
    }

    /// The word that they go on is said again if it didn't count.
    #[test]
    fn a_word_that_didn_t_count_is_said_again() {
        let (mut l, mut s) = fetching();
        s.ready = true;
        assert_eq!(l.next(&s, 60, at(2.0)), Do::GoOver);
        l.signed(Sign::GoesOn, Frame(1_605));
        s.frame = Frame(1_635);
        assert_eq!((l.next(&s, 60, at(2.5)), l.to_sign(&s)), (Do::Wait, None));
        s.frame = Frame(1_636);
        assert_eq!((l.next(&s, 60, at(2.6)), l.to_sign(&s)), (Do::Wait, Some(Sign::GoesOn)));
    }

    #[test]
    fn which_end_it_is_about() {
        let me = MemberKey([1; 32]);
        let gap = |begun, last, again: Option<u64>| {
            (me, Gap { begun: Frame(begun), last: Frame(last), again: again.map(Frame) })
        };
        let ends: Ends = [gap(300, 200, Some(400)), gap(1_500, 600, None)].into_iter().collect();
        assert_eq!(last_of(&ends, &me), Some(Frame(600)));
        assert_eq!(
            (last_before(&ends, &me, Frame(400)), last_before(&ends, &me, Frame(401))),
            (Some(Frame(200)), None)
        );
        let ends: Ends = [gap(300, 200, Some(400))].into_iter().collect();
        assert_eq!(last_of(&ends, &me), None);
    }
}
