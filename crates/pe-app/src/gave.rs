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
use pe_seams::{Advance, CellKey, Frame, HostTime, MemberKey};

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
    /// Who is still to hear of what, and when all of it is said again.
    tells: BTreeMap<MemberKey, BTreeMap<CellKey, Tell>>,
    next: Option<HostTime>,
}

/// A cube that somebody is still to hear of.
#[derive(Clone, Copy, Debug)]
struct Tell {
    until: HostTime,
    /// It was said since it changed, and they haven't asked for it yet: whatever else changes in it until then, they get with that.
    said: bool,
}

impl Tell {
    /// `cell` is another now.
    fn put(tells: &mut BTreeMap<CellKey, Tell>, cell: CellKey, now: HostTime) {
        tells.entry(cell).or_insert(Tell { until: now, said: false }).until = until(now);
    }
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

    /// Every action from before `upto` is here now, and in effect.
    pub fn complete(&mut self, upto: Frame) {
        self.complete = upto;
    }

    /// Whether every action from before the end of `f` was here already at the last tick.
    pub fn is_complete(&self, f: Frame) -> bool {
        f < self.complete
    }

    /// An action of `from` that nobody waited for any more is in effect ([`Late`]).
    pub fn changed_from(&mut self, from: Frame) {
        self.late = Some(self.late.map_or(from, |f| f.min(from)));
    }

    /// These cubes were wrong here, and now they are as `by` has them.
    pub fn replaced(&mut self, by: &MemberKey, cubes: &[Lack], now: HostTime) {
        for g in self.given.iter().filter(|g| g.to != *by) {
            for c in g.cubes.iter().flat_map(|c| cubes.iter().filter_map(move |r| both(c, r))) {
                Tell::put(self.tells.entry(g.to).or_default(), c, now);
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
                    Tell::put(self.tells.entry(g.to).or_default(), c.cell, now);
                }
            }
        }
        for tells in self.tells.values_mut() {
            tells.retain(|_, t| now < t.until);
        }
        self.tells.retain(|_, tells| !tells.is_empty());
        // What is new goes out at once, by itself. With all the rest each time, whoever hears it looked for hundreds of places anew several times a second while a friend
        // came in (case 32; @chunks-reviewer).
        let all = self.next.is_none_or(|n| now >= n);
        if all && !self.tells.is_empty() {
            self.next = Some(now.plus(AGAIN));
        }
        let mut out = Vec::new();
        for (m, cubes) in &mut self.tells {
            let say = |(c, t): (&CellKey, &mut Tell)| {
                let was = std::mem::replace(&mut t.said, true);
                (all || !was).then_some(*c)
            };
            let cubes: Vec<CellKey> = cubes.iter_mut().filter_map(say).collect();
            if !cubes.is_empty() {
                out.push((*m, cubes));
            }
        }
        out
    }
}

/// The late actions that the replica was given and that aren't in effect yet: it steps them beside the game (@engine-architect, @chunks-reviewer).
/// Each with whether nobody waited for it any more as it came. By the time it is in effect all may be here that is newer, so that says nothing.
#[derive(Clone, Debug, Default)]
pub struct Late(BTreeMap<Frame, bool>);

/// Of what came into effect just now, the lowest, and the lowest that nobody had waited for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InEffect {
    pub from: Option<Frame>,
    pub counted_on: Option<Frame>,
}

impl Late {
    pub fn came(&mut self, f: Frame, counted_on: bool) {
        *self.0.entry(f).or_default() |= counted_on;
    }

    /// An action is in effect once the game went back to before it, or once a history that lacks nothing up to there any more was swapped in from
    /// before it. As long as something up to there is still to come, it may be that. If nothing is, it changes nothing here, as one from
    /// before this player was here.
    ///
    /// A place that comes in is swapped in the same way, but nobody did anything late then: what others gave as of later frames is as right as
    /// before, and so is what they were given.
    pub fn in_effect(&mut self, a: &Advance, lacking_from: Option<Frame>) -> InEffect {
        let mut now = InEffect::default();
        self.0.retain(|f, counted_on| {
            let lacks = lacking_from.is_some_and(|l| l <= *f);
            let is = a.rolled_back_to.is_some_and(|k| k <= *f) || !lacks && a.corrected_from.is_some_and(|c| c <= *f);
            if is {
                now.from = now.from.or(Some(*f));
                now.counted_on = now.counted_on.or(counted_on.then_some(*f));
            }
            lacks && !is
        });
        now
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

    /// An action of this frame comes late, and is in effect at once.
    fn late(g: &mut Gave, f: Frame) {
        if g.is_complete(f) {
            g.changed_from(f);
        }
    }

    /// What is told of each advance: the frames given to the replica before it, with whether all from before was here; the frame it went back
    /// to, the one from which on something was swapped in, and the one from which on it still lacks something.
    fn told(l: &mut Late, came: &[(u64, bool)], [back, swap, lacks]: [u64; 3]) -> [u64; 2] {
        let f = |f: u64| (f > 0).then_some(Frame(f));
        came.iter().for_each(|(f, all)| l.came(Frame(*f), *all));
        let a = Advance { rolled_back_to: f(back), corrected_from: f(swap), ..Advance::default() };
        let now = l.in_effect(&a, f(lacks));
        [now.from, now.counted_on].map(|f| f.map_or(0, |f| f.0))
    }

    /// Of whoever only moves, some poses are stepped again up to a tenth of a second after they came. By then all from before a newer frame is here,
    /// but nobody counted on that when they came. A place that comes in is swapped in as an action is that is stepped beside the game, and
    /// is none. Red with every swap taken for a late action, and with lateness judged when it is in effect.
    #[test]
    fn a_pose_and_a_place_are_no_late_actions() {
        let mut g = Gave::default();
        g.complete(Frame(1_000));
        assert!(g.is_complete(Frame(999)) && !g.is_complete(Frame(1_000)), "of that frame itself some may come");
        let mut l = Late::default();
        assert_eq!(told(&mut l, &[(1_000, false)], [999, 0, 0]), [1_000, 0]);
        assert_eq!(told(&mut l, &[], [1_100, 990, 0]), [0, 0], "a place as of 990");
        // The game goes back to the pose directly while something is stepped beside it. After that it is none that is still to come.
        assert_eq!(told(&mut l, &[(1_200, false)], [1_199, 0, 900]), [1_200, 0]);
        assert_eq!(told(&mut l, &[], [1_300, 900, 0]), [0, 0]);
        assert!(l.0.is_empty());
    }

    /// (@chunks-reviewer) Two actions come late, one after the other, and are stepped beside the game. Each is told as it is swapped in, and one that
    /// came too late for the first swap with the next one. Red with only the lowest one known, and with all told at the first swap.
    #[test]
    fn each_late_action_is_told_once_it_is_in_effect() {
        let mut l = Late::default();
        assert_eq!(told(&mut l, &[(250, true)], [0, 0, 250]), [0, 0]);
        assert_eq!(told(&mut l, &[], [400, 250, 0]), [250, 250]);
        assert_eq!(told(&mut l, &[(900, true)], [0, 0, 900]), [0, 0]);
        assert_eq!(told(&mut l, &[(950, true)], [0, 0, 900]), [0, 0]);
        assert_eq!(told(&mut l, &[], [1_000, 900, 950]), [900, 900], "950 waits for the next one");
        assert_eq!(told(&mut l, &[], [1_100, 950, 0]), [950, 950]);
        assert_eq!(told(&mut l, &[], [1_200, 900, 0]), [0, 0], "once");
    }

    /// (@chunks-reviewer) An action from before the player was here changes nothing here, and hides no later one. Where the game goes back only to
    /// the lowest frame it may, an action from before that is told with the swap, and not before. Red with the first one kept for good, and with
    /// what the game reports as changed taken for what is in effect.
    #[test]
    fn what_is_not_in_effect_is_not_told() {
        let mut l = Late::default();
        assert_eq!(told(&mut l, &[(50, true)], [300, 0, 0]), [0, 0]);
        assert!(l.0.is_empty(), "from before this player's start");
        assert_eq!(told(&mut l, &[(500, true)], [499, 0, 0]), [500, 500]);
        assert_eq!(told(&mut l, &[(600, true)], [700, 0, 600]), [0, 0], "back to the floor");
        assert_eq!(told(&mut l, &[], [900, 600, 0]), [600, 600]);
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
        late(&mut g, Frame(1_160));
        assert!(g.due(&there(5, 1_200), (s(20), Frame(1_200)), HZ).is_empty(), "that was still waited for");
        late(&mut g, Frame(1_000));
        assert_eq!(g.due(&there(5, 1_200), (s(20), Frame(1_300)), HZ), [(B, vec![cell(5), cell(6)])]);
        let mut g = gave();
        g.add(B, Frame(1_100), vec![one(30)]);
        late(&mut g, Frame(1_000));
        assert_eq!(g.due(&there(5, 950), (s(20), Frame(1_300)), HZ), [(B, vec![cell(30)])]);
        // Four minutes after what they got nobody remembers it.
        let mut g = gave();
        late(&mut g, Frame(1_000));
        assert_eq!(g.due(&there(5, 1_200), (s(255), Frame(900 + 14_400)), HZ), [(B, vec![cell(6)])]);
    }

    /// It is said again until they ask for it, and for a minute at most. A cube with all in it counts for each cell in it, not the other
    /// way round. Red with it said once.
    #[test]
    fn it_is_said_until_they_ask() {
        let mut g = Gave::default();
        g.add(B, Frame(1_100), vec![one(4), cube(10)]);
        g.complete(Frame(1_150));
        late(&mut g, Frame(1_000));
        let all = there(5, 1_200);
        let due = |g: &mut Gave, t| g.due(&all, (s(t), Frame(1_300)), HZ).into_iter().flat_map(|(_, c)| c).count();
        assert_eq!([20, 21, 22, 23, 24].map(|t| due(&mut g, t)), [2, 0, 2, 0, 2]);
        g.asked(&B, &[ask(one(20)), ask(cube(3))]);
        g.asked(&C, &[ask(one(4)), ask(cube(10))]);
        assert_eq!(due(&mut g, 26), 2, "one cell of the large one, another one, and somebody else");
        g.asked(&B, &[ask(cube(2))]);
        assert_eq!([28, 30, 79, 80].map(|t| due(&mut g, t)), [1, 1, 1, 0]);
    }

    /// Places change one after the other while the first ones aren't asked for yet: each is said at once when it is new, and all of them every two seconds. One that changes
    /// after it was asked for is new again. Red with everything said again for each new one.
    #[test]
    fn what_is_new_is_said_by_itself() {
        let mut g = Gave::default();
        g.add(C, Frame(1_100), vec![one(5), one(6), one(7)]);
        let ms = |t: i64| HostTime(t * 1_000_000);
        let due = |g: &mut Gave, t| {
            let out = g.due(&Presences::default(), (ms(t), Frame(1_300)), HZ);
            out.into_iter().flat_map(|(_, c)| c).map(|c| c.c[0]).collect::<Vec<_>>()
        };
        g.replaced(&A, &[one(5), one(6)], ms(20_000));
        assert_eq!(due(&mut g, 20_000), [5, 6]);
        g.replaced(&A, &[one(5), one(7)], ms(20_500));
        assert_eq!(due(&mut g, 20_500), [7]);
        assert!(due(&mut g, 21_900).is_empty());
        assert_eq!(due(&mut g, 22_000), [5, 6, 7]);
        g.asked(&C, &[ask(one(5))]);
        g.replaced(&A, &[one(5), one(6)], ms(22_500));
        assert_eq!(due(&mut g, 22_500), [5]);
        assert_eq!(due(&mut g, 24_000), [5, 6, 7]);
        // The end of each counts from its last change.
        let end = |t: i64| t + 1_000 * CAME_FOR as i64;
        assert_eq!(due(&mut g, end(20_500)), [5, 6]);
        assert!(due(&mut g, end(22_500)).is_empty());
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
