//! Where this machine's player says they are (world-model.md 3.5b): once a frame, whether there is something new to sign.
//!
//! What counts is the world's table; what was signed since isn't in it yet, and goes by what was sent. In a domain that is
//! there whole for everybody nothing is ever signed.

use std::collections::VecDeque;

use pe_seams::presence::{BETWEEN_LINKS, Centres, Going, NotThere, Presences, Reach};
use pe_seams::{CellKey, Frame, MemberKey, Pos};

/// The parts of a second over which the speed is measured, twice in a row.
const PARTS: u64 = 8;

/// What was signed, and the player's way lately.
#[derive(Debug, Default)]
pub struct OwnPresence {
    /// The newest one, and before it those the world's table may not have yet: each with whether it was a jump, and its frame.
    sent: VecDeque<(Centres, bool, Frame)>,
    way: VecDeque<(Frame, Pos)>,
    /// It has to be said on the chain that the player goes on on, though they are where they were ([`Self::new_chain`]).
    again: bool,
}

/// The cells this machine's player says they are linked to, since a script near them asks for something there (logic.md 3.6b).
#[derive(Debug, Default)]
pub struct OwnLinks {
    sent: Option<(Vec<CellKey>, Frame)>,
    /// These and no others.
    #[cfg(test)]
    pub by_hand: Option<Vec<CellKey>>,
}

impl OwnLinks {
    /// The links `me` has to sign at `stamp` to have those they `want`, in order. `all` is the world's table at the frame `now`.
    pub fn due(
        &mut self,
        all: &Presences,
        me: MemberKey,
        want: Vec<CellKey>,
        (stamp, now): (Frame, Frame),
        hz: u32,
    ) -> Option<Vec<CellKey>> {
        #[cfg(test)]
        let want = self.by_hand.clone().unwrap_or(want);
        if !matches!(all.reach(), Reach::Cells(_)) || all.range(&me).is_none() {
            self.sent = None;
            return None;
        }
        // What was signed and isn't in the world yet counts too.
        let same = match &self.sent {
            Some((sent, f)) if *f >= now => *sent == want,
            _ => all.links(&me).map(|(c, _)| c).eq(want.iter().copied()),
        };
        // One refused isn't signed again in every frame either.
        let soon = (BETWEEN_LINKS * f64::from(hz)).ceil() as u64;
        let waits = self.sent.as_ref().is_some_and(|(_, f)| stamp.0 < f.0 + soon);
        (!same && !waits && all.clone().link(me, &want, stamp, hz).is_ok()).then_some(want)
    }

    /// `cells` were signed at `stamp`, whether agreement took them or not.
    pub fn sent(&mut self, cells: Vec<CellKey>, stamp: Frame) {
        self.sent = Some((cells, stamp));
    }
}

impl OwnPresence {
    /// What the player `me`, whose head is at `at`, has to sign at `stamp`, and whether they jumped there. `all` is the
    /// world's table at the frame `now`.
    pub fn due(
        &mut self,
        all: &Presences,
        me: MemberKey,
        at: Pos,
        (stamp, now): (Frame, Frame),
        hz: u32,
    ) -> Option<(Centres, bool)> {
        // Where everybody is everywhere, whoever has said once that they are there is done.
        if all.reach() == Reach::Everything || all.reach() == Reach::All && all.known(&me) {
            *self = OwnPresence::default();
            return None;
        }
        let going = Going { at, speed: self.speed(at, stamp, hz), scale: 1.0 };
        while self.sent.len() > 1 && self.sent[0].2 < now {
            self.sent.pop_front();
        }
        // Also while no time runs because of them: once they go on, they are where they signed last.
        let last = match (self.sent.back(), all.signed(&me)) {
            (Some((c, _, f)), _) if *f >= now => Some((c, *f)),
            // As sent, or an older one if that was refused.
            (Some((.., f)), Some(c)) => Some((c, *f)),
            (None, Some(c)) => Some((c, Frame(0))),
            // The first one was refused, as it is until all have said how their last time ended: not again in every frame.
            (Some((.., f)), None) if stamp.0 < f.0 + u64::from(hz) / 4 => return None,
            (_, None) => None,
        };
        let last = last.filter(|_| !self.again);
        let centres = going.signs(last, stamp, hz)?;
        let mut then = all.clone();
        for (c, jumps, f) in self.sent.iter().filter(|(.., f)| *f >= now) {
            // What the table has already changes nothing.
            let _ = then.sign(me, c.clone(), *jumps, *f, hz);
        }
        match then.sign(me, centres.clone(), false, stamp, hz) {
            Ok(()) => Some((centres, false)),
            // Nobody gets there that fast, so it was a jump; right after another it waits.
            Err(NotThere::TooFar) => then.sign(me, centres.clone(), true, stamp, hz).ok().map(|()| (centres, true)),
            Err(_) => None,
        }
    }

    /// The player goes on on another chain, after a while without the others. What it names goes by where its author said they are on that same chain, so until they have said it there no action
    /// can name a place, and each goes to everybody: whoever came back and stood still had all their inputs sent to everybody, for as long as they stood there.
    pub fn new_chain(&mut self) {
        self.again = true;
    }

    /// Agreement took `centres`, signed at `stamp`, by a jump if `jumps`.
    pub fn sent(&mut self, centres: Centres, jumps: bool, stamp: Frame) {
        self.again = false;
        self.sent.push_back((centres, jumps, stamp));
    }

    /// Metres in a second: the lower of the last two eighths of one, so that a jump, which lies in one of them, isn't speed.
    fn speed(&mut self, at: Pos, stamp: Frame, hz: u32) -> f64 {
        let part = (u64::from(hz) / PARTS).max(1);
        if self.way.back().is_none_or(|(f, _)| *f < stamp) {
            self.way.push_back((stamp, at));
        }
        while self.way.get(1).is_some_and(|(f, _)| f.0 + 2 * part <= stamp.0) {
            self.way.pop_front();
        }
        let before = |ago: u64| self.way.iter().rev().find(|(f, _)| f.0 + ago <= stamp.0);
        let (Some(a), Some(b)) = (before(2 * part), before(part)) else { return 0.0 };
        let speed = |from: &(Frame, Pos), to: &(Frame, Pos)| {
            let d = (to.1 - from.1).0;
            let frames = to.0.0.saturating_sub(from.0.0).max(1);
            d.iter().map(|x| x * x).sum::<f64>().sqrt() * f64::from(hz) / frames as f64
        };
        speed(a, b).min(speed(b, &(stamp, at)))
    }
}

#[cfg(test)]
mod tests {
    use pe_seams::Offset;
    use pe_seams::presence::ORDINARY;

    use super::*;

    const ME: MemberKey = MemberKey([7; 32]);
    const HZ: u32 = 60;

    /// New links are signed once, and others after a quarter of a second at the earliest; what the table has already isn't signed
    /// again. Red if they are signed until they are in the world.
    #[test]
    fn links_are_signed_when_they_change() {
        let mut all = Presences::default();
        let mut own = OwnLinks::default();
        let cell = |x| CellKey { level: ORDINARY, c: [x, 0, 0] };
        assert_eq!(own.due(&all, ME, vec![cell(9)], (Frame(5), Frame(1)), HZ), None, "in a world of everything");
        all.set_reach(Reach::Cells(1), [], Frame(0));
        assert_eq!(own.due(&all, ME, vec![cell(9)], (Frame(5), Frame(1)), HZ), None, "nowhere yet");
        let centres = Centres::of(Pos::ORIGIN, ORDINARY).expect("a place");
        all.sign(ME, centres, true, Frame(1), HZ).expect("signed");
        assert_eq!(own.due(&all, ME, Vec::new(), (Frame(8), Frame(4)), HZ), None, "none, and none wanted");
        let mut signed = Vec::new();
        for f in 10..200u64 {
            // They count four frames after they are signed.
            let (now, stamp) = (Frame(f), Frame(f + 4));
            let due: Vec<(u64, Vec<CellKey>)> = signed.iter().filter(|(at, _)| *at == f).cloned().collect();
            due.into_iter().for_each(|(_, c)| all.link(ME, &c, now, HZ).expect("it counts"));
            let want = if f < 100 {
                vec![cell(9)]
            } else if f < 105 {
                vec![cell(8)]
            } else {
                vec![]
            };
            if let Some(c) = own.due(&all, ME, want, (stamp, now), HZ) {
                own.sent(c.clone(), stamp);
                signed.push((stamp.0, c));
            }
        }
        assert_eq!(signed, [(14, vec![cell(9)]), (104, vec![cell(8)]), (119, vec![])]);
    }
    /// Between signing and the table's having it.
    const LEAD: u64 = 3;

    fn place(x: f64) -> Pos {
        Pos::ORIGIN.checked_add(Offset([x, 1.6, 0.0])).expect("in range")
    }

    /// A player on the way `x` for `frames`, whose entries reach the table [`LEAD`] frames later: what was signed, with its
    /// frame, and the table at the end. At every frame the cell of 32 m they are in is in the range they signed.
    fn goes(frames: u64, x: impl Fn(u64) -> f64) -> (Vec<(u64, bool)>, Presences) {
        let mut all = Presences::default();
        all.set_reach(Reach::NEAR, [ME], Frame(0));
        let (mut own, mut signed) = (OwnPresence::default(), Vec::new());
        let mut waits: VecDeque<(Frame, Centres, bool)> = VecDeque::new();
        for f in 1..=frames {
            while let Some((at, c, jumps)) = waits.pop_front_if(|w| w.0.0 + LEAD <= f) {
                all.sign(ME, c, jumps, at, HZ).expect("it counts");
            }
            let at = place(x(f));
            if let Some((c, jumps)) = own.due(&all, ME, at, (Frame(f), Frame(f - LEAD.min(f))), HZ) {
                own.sent(c.clone(), jumps, Frame(f));
                waits.push_back((Frame(f), c, jumps));
                signed.push((f, jumps));
            }
            let mut then = all.clone();
            for (at, c, jumps) in &waits {
                then.sign(ME, c.clone(), *jumps, *at, HZ).expect("it counts");
            }
            let cell = at.cell(ORDINARY).expect("a cell");
            assert!(then.present(&ME, &cell).is_some(), "frame {f}: their own cell");
        }
        (signed, all)
    }

    /// Standing still is one entry; walking, one or two a second, for the borders of cells from 2 m up; at any speed four at most,
    /// once the speed is known. Until then whoever is fast signs in every frame, since they leave their small cells behind.
    /// Red with what was sent forgotten until the table has it.
    #[test]
    fn who_walks_signs_where_they_are() {
        assert_eq!(goes(600, |_| 0.0).0, [(1, false)]);
        for (speed, most) in [(1.5, 120), (20.0, 240), (100.0, 240)] {
            let (signed, _) = goes(3600, |f| f as f64 / 60.0 * speed);
            let known: Vec<u64> = signed.iter().map(|(f, _)| *f).filter(|f| *f > 2 * 60 / PARTS + 1).collect();
            assert!((10..=most).contains(&known.len()), "{speed} m/s: {} entries", known.len());
            assert!(known.windows(2).all(|w| w[1] - w[0] >= 15), "{speed} m/s: {known:?}");
            assert!(signed.iter().all(|(_, jumps)| !jumps));
        }
    }

    /// A jump says that it is one, and isn't taken for speed: the small cells stay in range. Two within a second: the second
    /// is signed as soon as it may be. Red with the speed over one stretch alone.
    #[test]
    fn a_jump_is_no_speed() {
        let (signed, all) = goes(300, |f| if f < 100 { 0.0 } else { 1.0e6 });
        assert_eq!(signed, [(1, false), (100, true)]);
        let small = place(1.0e6).cell(all.range(&ME).unwrap().floor()).unwrap();
        assert!(small.level < ORDINARY - 4 && all.present(&ME, &small).is_some(), "{small:?}");
    }

    /// Whoever comes back and stands still signs where they are until it counts: at first it is refused, since not all have said how
    /// their last time ended. Not in every frame. Red with what agreement took counted as done.
    #[test]
    fn who_stands_still_signs_until_it_counts() {
        let mut all = Presences::default();
        all.set_reach(Reach::NEAR, [], Frame(0));
        let (mut own, mut signed) = (OwnPresence::default(), Vec::new());
        for f in 1..=200u64 {
            if let Some((c, jumps)) = own.due(&all, ME, place(5.0), (Frame(f), Frame(f - 1)), HZ) {
                own.sent(c.clone(), jumps, Frame(f));
                signed.push(f);
                if f > 100 {
                    all.sign(ME, c, jumps, Frame(f), HZ).expect("it counts");
                }
            }
        }
        assert_eq!(signed.last(), Some(&106), "{signed:?}");
        assert!(signed.windows(2).all(|w| w[1] == w[0] + 15), "{signed:?}");
    }

    /// While no time runs because of them, somebody who stands still has nothing new to sign. Red with their place taken as unknown.
    #[test]
    fn nothing_is_signed_again_while_time_is_over() {
        let mut all = Presences::default();
        all.set_reach(Reach::NEAR, [], Frame(0));
        let mut own = OwnPresence::default();
        let (c, jumps) = own.due(&all, ME, place(5.0), (Frame(1), Frame(0)), HZ).expect("the first");
        own.sent(c.clone(), jumps, Frame(1));
        all.sign(ME, c, jumps, Frame(1), HZ).unwrap();
        all.end(ME);
        assert!((2..200).all(|f| own.due(&all, ME, place(5.0), (Frame(f), Frame(f - 1)), HZ).is_none()));
        assert!(own.due(&all, ME, place(40.0), (Frame(200), Frame(199)), HZ).is_some(), "they went on");
    }

    /// There by a jump and back before the table has it: the way back is one too, and waits until it may be. Red with only the
    /// table looked at: it would be signed as a walk, and refused.
    #[test]
    fn there_and_back_at_once_is_two_jumps() {
        let mut all = Presences::default();
        all.set_reach(Reach::NEAR, [], Frame(0));
        let (mut own, mut signed, mut waits) = (OwnPresence::default(), Vec::new(), VecDeque::new());
        for f in 1..=300u64 {
            while let Some((at, c, jumps)) = waits.pop_front_if(|w: &mut (Frame, Centres, bool)| w.0.0 + 10 <= f) {
                all.sign(ME, c, jumps, at, HZ).expect("it counts");
            }
            let at = place(if (100..102).contains(&f) { 1.0e6 } else { 0.0 });
            if let Some((c, jumps)) = own.due(&all, ME, at, (Frame(f), Frame(f.saturating_sub(10))), HZ) {
                own.sent(c.clone(), jumps, Frame(f));
                waits.push_back((Frame(f), c, jumps));
                signed.push((f, jumps));
            }
        }
        assert_eq!(signed, [(1, false), (100, true), (160, true)]);
    }

    /// In a domain that is there whole for everybody nothing is signed.
    #[test]
    fn nothing_is_signed_in_a_whole_domain() {
        let all = Presences::default();
        let mut own = OwnPresence::default();
        assert_eq!(own.due(&all, ME, place(0.0), (Frame(1), Frame(1)), HZ), None);
    }
}
