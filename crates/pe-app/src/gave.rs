//! (Regions, step 5; divergence.md 4.5g; @engine-architect) What this machine gave to others changed afterwards, and they can't know:
//! an action from before they were there came later than anything was still waited for. Whoever is present gets it. Somebody who came
//! after its frame isn't sent it, and doesn't ask for it either, since what was done there before was all here when they asked. So
//! whoever gave them the place says that it is another now, and they ask for it once more, by its hash.
//!
//! - **What counts:** a change from before the frame up to which every action was here already. Anything later is asked for as a matter of
//!   course (`crate::asked_before`).
//! - **Which cubes:** all that somebody got and wasn't present in at that frame, wherever the action was: what it set in motion may have
//!   gone from one cell to another since. Most of them turn out the same, which costs their hash.
//! - **It is passed on.** Where a cube that this machine has given is replaced here since it was wrong, those it went to hear of it too,
//!   but for the one it comes from now.
//! - **It is said again** until they ask for the cube, for a minute. If this machine is gone before that, the statements show the difference.
//!
//! Only where members send each other just what concerns them. Else everybody gets the action itself
//! ([`crate::walking::Walking::changed_from`]). It costs nothing as long as nothing changes.

use std::collections::{BTreeMap, VecDeque};
use std::time::Duration;

use pe_seams::presence::Presences;
use pe_seams::presence::walking::CellAsk;
use pe_seams::statement::Lack;
use pe_seams::{CellKey, Frame, HostTime, MemberKey};

use crate::walking::{CAME_FOR, lies_in};

/// The most cubes remembered: far more than is given in a minute.
const MOST: usize = 1 << 15;
/// How long it is remembered, in seconds, by both: until a return that went in wrong can't be worked out once more any longer (two minutes), and as long
/// again for that.
pub(crate) const KEPT: u64 = 240;
/// How long until it is said again.
const AGAIN: Duration = Duration::from_secs(2);

#[derive(Clone, Debug)]
struct Given {
    to: MemberKey,
    at: Frame,
    cubes: Vec<Lack>,
}

#[derive(Clone, Debug, Default)]
pub struct Gave {
    /// Of the last [`KEPT`] seconds, the oldest first.
    given: VecDeque<Given>,
    cubes: usize,
    /// Up to where every action was here at the last tick.
    complete: Frame,
    /// From where on something changed that lies before that.
    late: Option<Frame>,
    /// Who is still to hear of what, each cube until when, and when it is said again.
    tells: BTreeMap<MemberKey, BTreeMap<CellKey, HostTime>>,
    next: Option<HostTime>,
}

/// Whether one of the two is the other or lies in it, and then the smaller one.
fn both(a: &Lack, b: &Lack) -> Option<CellKey> {
    if a.cell == b.cell || a.within && lies_in(&b.cell, &a.cell) {
        Some(b.cell)
    } else if b.within && lies_in(&a.cell, &b.cell) {
        Some(a.cell)
    } else {
        None
    }
}

impl Gave {
    /// `to` has these cubes from here as of `at`, or was told that theirs are the same.
    pub fn add(&mut self, to: MemberKey, at: Frame, cubes: Vec<Lack>) {
        if cubes.is_empty() {
            return;
        }
        self.cubes += cubes.len();
        self.given.push_back(Given { to, at, cubes });
        while self.cubes > MOST
            && let Some(g) = self.given.pop_front()
        {
            self.cubes -= g.cubes.len();
        }
    }

    /// Every action from before `upto` is here now.
    pub fn complete(&mut self, upto: Frame) {
        self.complete = upto;
    }

    /// The frames from `from` on were stepped again with something else.
    pub fn changed_from(&mut self, from: Frame) {
        if from <= self.complete {
            self.late = Some(self.late.map_or(from, |f| f.min(from)));
        }
    }

    /// These cubes were wrong here, and now they are as `by` has them.
    pub fn replaced(&mut self, by: &MemberKey, cubes: &[Lack], now: HostTime) {
        for g in self.given.iter().filter(|g| g.to != *by) {
            for c in g.cubes.iter().flat_map(|c| cubes.iter().filter_map(move |r| both(c, r))) {
                self.tells.entry(g.to).or_default().insert(c, until(now));
                self.next = None;
            }
        }
    }

    /// `who` asks for these, and gets them as they are now.
    pub fn asked(&mut self, who: &MemberKey, asks: &[CellAsk]) {
        let Some(tells) = self.tells.get_mut(who) else { return };
        tells.retain(|c, _| !asks.iter().any(|a| a.cell == *c || a.within && lies_in(c, &a.cell)));
        if tells.is_empty() {
            self.tells.remove(who);
        }
    }

    /// Who is to hear now that which cubes are others than those they got from here. `all`: who is where.
    pub fn due(
        &mut self,
        all: &Presences,
        (now, present): (HostTime, Frame),
        hz: u32,
    ) -> Vec<(MemberKey, Vec<CellKey>)> {
        self.given.retain(|g| g.at.0 + KEPT * u64::from(hz) > present.0);
        self.cubes = self.given.iter().map(|g| g.cubes.len()).sum();
        if let Some(from) = self.late.take() {
            for g in &self.given {
                // Whoever was present in one gets the action itself. Of a large one they may have been in some cells only.
                let there = |c: &&Lack| !c.within && all.holding(&c.cell).any(|h| h.who == g.to && h.since <= from);
                for c in g.cubes.iter().filter(|c| !there(c)) {
                    self.tells.entry(g.to).or_default().insert(c.cell, until(now));
                    self.next = None;
                }
            }
        }
        for tells in self.tells.values_mut() {
            tells.retain(|_, until| now < *until);
        }
        self.tells.retain(|_, tells| !tells.is_empty());
        if self.tells.is_empty() || self.next.is_some_and(|n| now < n) {
            return Vec::new();
        }
        self.next = Some(now.plus(AGAIN));
        self.tells.iter().map(|(m, cubes)| (*m, cubes.keys().copied().collect())).collect()
    }
}

fn until(now: HostTime) -> HostTime {
    now.plus(Duration::from_secs(CAME_FOR))
}

#[cfg(test)]
mod tests {
    use pe_seams::presence::{Centres, ORDINARY, Reach};
    use pe_seams::{Offset, Pos};

    use super::*;

    const A: MemberKey = MemberKey([1; 32]);
    const B: MemberKey = MemberKey([2; 32]);
    const C: MemberKey = MemberKey([3; 32]);
    const HZ: u32 = 60;

    fn cell(x: i128) -> CellKey {
        CellKey { level: ORDINARY, c: [x, 0, 0] }
    }

    fn one(x: i128) -> Lack {
        Lack { cell: cell(x), within: false }
    }

    /// The cube of eight ordinary cells whose first is `2 * x`, with all in it.
    fn cube(x: i128) -> Lack {
        Lack { cell: CellKey { level: ORDINARY + 1, c: [x, 0, 0] }, within: true }
    }

    fn ask(c: Lack) -> CellAsk {
        CellAsk { cell: c.cell, within: c.within, have: None }
    }

    fn s(t: i64) -> HostTime {
        HostTime(t * 1_000_000_000)
    }

    /// `B` stands in the ordinary cell `x` from `since` on.
    fn there(x: i128, since: u64) -> Presences {
        let mut all = Presences::default();
        all.set_reach(Reach::Cells(1), [], Frame(0));
        let at = Pos::ORIGIN.checked_add(Offset([(x as f64 + 0.5) * 32.0, 1.0, 1.0])).expect("in range");
        all.sign(B, Centres::of(at, ORDINARY).expect("a place"), true, Frame(since), HZ).expect("signed");
        all
    }

    /// Somebody silent is heard again after five seconds, with an action of frame 1,000. B got cells here as of 900 and of 1,100, and came
    /// at 1,200: they are told of both. Of a cell they were present in at frame 1,000 they aren't, for they get the action; nor of a
    /// change that was still waited for when they asked. Red with nobody told, and with only the frames before the cell's own.
    #[test]
    fn whoever_got_a_cell_hears_of_an_action_from_before_they_were_there() {
        let gave = || {
            let mut g = Gave::default();
            g.add(B, Frame(900), vec![one(5)]);
            g.add(B, Frame(1_100), vec![one(6)]);
            g.complete(Frame(1_150));
            g
        };
        let mut g = gave();
        assert!(g.due(&there(5, 1_200), (s(20), Frame(1_200)), HZ).is_empty(), "nothing changed");
        g.changed_from(Frame(1_160));
        assert!(g.due(&there(5, 1_200), (s(20), Frame(1_200)), HZ).is_empty(), "that was still waited for");
        g.changed_from(Frame(1_000));
        assert_eq!(g.due(&there(5, 1_200), (s(20), Frame(1_300)), HZ), [(B, vec![cell(5), cell(6)])]);
        let mut g = gave();
        g.add(B, Frame(1_100), vec![one(30)]);
        g.changed_from(Frame(1_000));
        assert_eq!(g.due(&there(5, 950), (s(20), Frame(1_300)), HZ), [(B, vec![cell(30)])]);
        // Four minutes after what they got nobody remembers it.
        let mut g = gave();
        g.changed_from(Frame(1_000));
        assert_eq!(g.due(&there(5, 1_200), (s(255), Frame(900 + 14_400)), HZ), [(B, vec![cell(6)])]);
    }

    /// It is said again until they ask for it, and for a minute at most. A cube with all in it counts for each cell in it, not the other
    /// way round. Red with it said once.
    #[test]
    fn it_is_said_until_they_ask() {
        let mut g = Gave::default();
        g.add(B, Frame(1_100), vec![one(4), cube(10)]);
        g.complete(Frame(1_150));
        g.changed_from(Frame(1_000));
        let all = there(5, 1_200);
        let due = |g: &mut Gave, t| g.due(&all, (s(t), Frame(1_300)), HZ).into_iter().flat_map(|(_, c)| c).count();
        assert_eq!([20, 21, 22, 23, 24].map(|t| due(&mut g, t)), [2, 0, 2, 0, 2]);
        g.asked(&B, &[ask(one(20)), ask(cube(3))]);
        g.asked(&C, &[ask(one(4)), ask(cube(10))]);
        assert_eq!(due(&mut g, 26), 2, "one cell of the large one, another one, and somebody else");
        g.asked(&B, &[ask(cube(2))]);
        assert_eq!([28, 30, 79, 80].map(|t| due(&mut g, t)), [1, 1, 1, 0]);
    }

    /// B gave C what it had from A. When B's is replaced after A's word, C hears it from B, of the smaller one of what C got and what was
    /// wrong, and A, from whom it comes now, doesn't. Red with nothing passed on.
    #[test]
    fn what_was_given_on_is_passed_on() {
        let mut g = Gave::default();
        g.add(C, Frame(1_100), vec![cube(2), one(9)]);
        g.add(A, Frame(1_100), vec![one(4)]);
        g.replaced(&A, &[one(4), one(30), cube(4)], s(20));
        let mut out = g.due(&Presences::default(), (s(20), Frame(1_300)), HZ);
        assert_eq!(out.pop(), Some((C, vec![cell(4), cell(9)])));
        assert!(out.is_empty(), "{out:?}");
    }
}
