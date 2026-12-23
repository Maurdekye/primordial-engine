//! When a re-run stays behind a player whose missed actions are still coming in.
//!
//! Somebody was cut off for two minutes. What they did comes in pieces, oldest first, and each piece starts a re-run of
//! its own, nearly two minutes long, though the next piece lies just above it. So the re-run is fed only up to where that
//! player's actions are here without a gap: each piece then lies ahead of it and is taken along, and there is one re-run
//! instead of one for every piece.
//!
//! Waiting costs the others their corrections meanwhile, so it is bounded:
//!
//! 1. It waits only for a long gap, more than [`LONG_S`], with pieces really coming in.
//! 2. It goes on only while the gap closes by half a second or more in a second, measured over [`OVER_S`]. So it ends
//!    after twice the gap's length at the latest.
//! 3. It waits for the same player again only once nothing of theirs was missing for [`CLEAN_S`].
//! 4. Somebody else's late action that needs a re-run is corrected as soon as without the wait: the re-run that takes it
//!    goes on to the present, and only the next one waits again ([`Behind::other`]). Some of everybody's actions come
//!    that late all the time, so ending the wait there would mean never to wait.

use std::collections::{BTreeMap, VecDeque};

use pe_seams::{Frame, MemberKey};

/// How many seconds of a player's actions must be missing for a re-run to wait for them.
const LONG_S: u64 = 10;
/// Over how many seconds the closing of a gap is measured.
const OVER_S: u64 = 2;
/// How many seconds nothing of a player's may have been missing before a re-run waits for them again.
const CLEAN_S: u64 = 60;
/// Less than this many seconds missing is an ordinary delay, not a gap.
const SHORT_S: u64 = 1;

/// One player whose actions are, or lately were, missing.
#[derive(Debug)]
struct Player {
    /// Through where their actions are here without a gap.
    through: Frame,
    /// Whether that moved up at the last look, and from where.
    moved_from: Option<Frame>,
    /// When something of theirs was last missing.
    missing: Frame,
    /// A wait for them has ended, so none begins until nothing was missing for a while.
    waited: bool,
    /// While a re-run waits for them: how much was missing at which present, the oldest first.
    waiting: Option<VecDeque<(Frame, u64)>>,
}

/// The players a re-run waits for or may have to.
#[derive(Debug, Default)]
pub(crate) struct Behind {
    players: BTreeMap<MemberKey, Player>,
    /// No re-run waits until this many have been swapped in.
    until: u64,
    /// How many waits have ended because everything was here, and because the gap closed too slowly or its player left.
    pub ended: (u64, u64),
}

impl Behind {
    /// Whether [`Behind::look`] has anything to do at `present`, with every player's actions here through `horizon`. In
    /// ordinary play it hasn't, and nobody asks the source through where each player's are here.
    pub fn looks(&self, present: Frame, horizon: Option<Frame>, hz: u64) -> bool {
        !self.players.is_empty() || horizon.is_some_and(|h| present.0.saturating_sub(h.0) > LONG_S * hz)
    }

    /// At `present`, each player's actions are here without a gap through `through`.
    pub fn look(&mut self, present: Frame, through: &[(MemberKey, Frame)], hz: u64) {
        // Somebody who left, or of whom nothing was missing for a while, is forgotten.
        let gone = |m: &MemberKey| !through.iter().any(|(k, _)| k == m);
        self.ended.1 += self.players.iter().filter(|(m, p)| gone(m) && p.waiting.is_some()).count() as u64;
        self.players.retain(|m, p| !gone(m) && present.0.saturating_sub(p.missing.0) < CLEAN_S * hz);
        for (m, at) in through {
            let gap = present.0.saturating_sub(at.0);
            if gap <= SHORT_S * hz && !self.players.contains_key(m) {
                continue;
            }
            let p = self.players.entry(*m).or_insert(Player {
                through: *at,
                moved_from: None,
                missing: present,
                waited: false,
                waiting: None,
            });
            p.moved_from = (*at > p.through).then_some(p.through);
            p.through = *at;
            if gap <= SHORT_S * hz {
                // Everything is here.
                if p.waiting.take().is_some() {
                    p.waited = true;
                    self.ended.0 += 1;
                }
                continue;
            }
            p.missing = present;
            match p.waiting.as_mut() {
                None => {
                    if gap > LONG_S * hz && p.moved_from.is_some() && !p.waited {
                        p.waiting = Some([(present, gap)].into());
                    }
                }
                Some(gaps) => {
                    // A few looks a second are enough.
                    if gaps.back().is_none_or(|(f, _)| present.0 >= f.0 + (hz / 4).max(1)) {
                        gaps.push_back((present, gap));
                    }
                    while gaps.get(1).is_some_and(|(f, _)| f.0 + OVER_S * hz <= present.0) {
                        gaps.pop_front();
                    }
                    let (then, was) = gaps[0];
                    let past = present.0.saturating_sub(then.0);
                    if past >= OVER_S * hz && gap + past / 2 > was {
                        (p.waited, p.waiting) = (true, None);
                        self.ended.1 += 1;
                    }
                }
            }
        }
    }

    /// A late action at `f` needs a re-run, with `done` of them swapped in so far. `passed`: the running one is past `f`,
    /// so the one after it takes the action; otherwise the running one does, or the next with none running. If no piece
    /// explains the action that just came from a player waited for, it is somebody else's, and nothing waits up to and
    /// including the re-run that takes it. One that comes in the same tick as such a piece, and lies above it, is taken
    /// for part of the piece. True if a wait is interrupted by it.
    pub fn other(&mut self, f: Frame, done: u64, passed: bool) -> bool {
        let explained =
            self.players.values().any(|p| p.waiting.is_some() && p.moved_from.is_some_and(|from| f >= from));
        if explained {
            return false;
        }
        let waited = self.below(done).is_some();
        self.until = self.until.max(done + 1 + u64::from(passed));
        waited
    }

    /// The frame the running re-run, fed up to `fed`, isn't fed at or past while it waits for somebody; `done` have been
    /// swapped in so far. One that is past it already doesn't wait at all: what is missing lands behind it all the same,
    /// so only the one after it can save anything.
    pub fn feed_to(&mut self, fed: Frame, done: u64) -> Option<Frame> {
        let below = self.below(done)?;
        if below < fed {
            self.until = done + 1;
            return None;
        }
        Some(below)
    }

    fn below(&self, done: u64) -> Option<Frame> {
        let waited_for = self.players.values().filter(|p| p.waiting.is_some());
        waited_for.map(|p| p.through).min().filter(|_| done >= self.until)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HZ: u64 = 60;
    const A: MemberKey = MemberKey([1; 32]);
    const B: MemberKey = MemberKey([2; 32]);

    /// Seconds waited, of the `seconds` in which `through` says, by the second, through where whose actions are here.
    /// A `late(second)` action of somebody else's comes at the present, and the re-run that takes it is swapped in half a
    /// second later.
    fn waited(seconds: u64, through: impl Fn(f64) -> Vec<(MemberKey, f64)>, late: impl Fn(f64) -> bool) -> f64 {
        let mut b = Behind::default();
        let (mut waits, mut done, mut swap) = (0, 0, None);
        for f in 0..seconds * HZ {
            let (present, s) = (Frame(10_000 + f), f as f64 / HZ as f64);
            let at = |s: f64| Frame((10_000.0 + s * HZ as f64) as u64);
            let all: Vec<_> = through(s).into_iter().map(|(m, s)| (m, at(s))).collect();
            let horizon = all.iter().map(|(_, f)| *f).min();
            if b.looks(present, horizon, HZ) {
                b.look(present, &all, HZ);
            }
            if swap == Some(f) {
                (done, swap) = (done + 1, None);
            }
            if late(s) {
                b.other(present, done, false);
                swap = swap.or(Some(f + HZ / 2));
            }
            if let Some(below) = b.below(done) {
                assert!(all.iter().any(|(_, f)| *f == below), "it waits where somebody's actions end");
                waits += 1;
            }
        }
        waits as f64 / HZ as f64
    }

    /// Two minutes of A's actions come in within 12 s, ten seconds of them a second: one wait until all are here.
    #[test]
    fn it_waits_for_what_comes_in_fast() {
        let through = |s: f64| vec![(A, (-120.0 + (s.floor() * 11.0)).min(s)), (B, s)];
        let s = waited(60, through, |_| false);
        assert!((10.0..13.0).contains(&s), "{s}");
    }

    /// Nobody waits for somebody of whom nothing comes, whose line has just gone, or who is only a little late.
    #[test]
    fn it_does_not_wait_for_nothing() {
        assert_eq!(waited(100, |s| vec![(A, 0.0), (B, s)], |_| false), 0.0);
        assert_eq!(waited(100, |s| vec![(A, s - 5.0), (B, s)], |_| false), 0.0);
    }

    /// Somebody who is always 20 s late and sends one action a second: two seconds are lost on them, once.
    #[test]
    fn somebody_who_is_always_late_is_waited_for_once() {
        let s = waited(600, |s| vec![(A, s.floor() - 20.0), (B, s)], |_| false);
        assert!((1.9..3.1).contains(&s), "{s}");
    }

    /// A gap that closes by a quarter of a second in a second isn't waited for past the first two seconds.
    #[test]
    fn a_gap_that_closes_slowly_is_not_waited_for() {
        let s = waited(300, |s| vec![(A, -60.0 + s * 1.25), (B, s)], |_| false);
        assert!((1.9..2.6).contains(&s), "{s}");
    }

    /// Somebody who opens a gap of 12 s every 15 s and closes it at once is waited for once, not each time: something of
    /// theirs is missing in every minute.
    #[test]
    fn somebody_who_opens_gap_after_gap_is_waited_for_once() {
        let through = |s: f64| {
            let in_turn = s % 15.0;
            let from = s - in_turn;
            vec![(A, if in_turn < 12.0 { from } else { (from + (in_turn - 12.0) * 8.0).min(s) }), (B, s)]
        };
        let one = waited(15, through, |_| false);
        assert!(one > 0.5, "{one}");
        assert_eq!(waited(600, through, |_| false), one);
    }

    /// Two long gaps with more than a minute between them are waited for both times.
    #[test]
    fn a_second_gap_much_later_is_waited_for_again() {
        let through = |s: f64| {
            let in_turn = s % 150.0;
            let from = s - in_turn;
            vec![(A, if in_turn < 30.0 { from } else { (from + (in_turn - 30.0) * 8.0).min(s) }), (B, s)]
        };
        let one = waited(150, through, |_| false);
        assert!(one > 2.0, "{one}");
        assert_eq!(waited(300, through, |_| false), 2.0 * one);
    }

    /// Somebody else is late once a second while A's actions come in fast: the re-run that takes theirs doesn't wait, and
    /// the next one does. So about half of the time is waited.
    #[test]
    fn somebody_else_s_late_action_only_interrupts_the_wait() {
        let through = |s: f64| vec![(A, (-120.0 + (s * 4.0).floor() * 2.5).min(s)), (B, s)];
        let every_second = |s: f64| (s * HZ as f64).round() as u64 % HZ == 7;
        let (alone, with) = (waited(60, through, |_| false), waited(60, through, every_second));
        assert!((12.0..14.0).contains(&alone), "{alone}");
        assert!((0.4..0.6).contains(&(with / alone)), "{with} of {alone}");
    }

    /// An action behind the running re-run is taken by the one after it: neither waits.
    #[test]
    fn an_action_the_running_re_run_has_passed_lets_the_next_one_go_too() {
        let mut b = Behind::default();
        for f in 0..HZ {
            b.look(Frame(10_000 + f), &[(A, Frame(1_000 + f * 10))], HZ);
        }
        assert!(b.below(3).is_some());
        assert!(b.other(Frame(500), 3, true), "it waited");
        assert_eq!([3, 4, 5].map(|done| b.below(done).is_some()), [false, false, true]);
        assert!(!b.other(Frame(500), 3, false), "it didn't wait any more");
        assert_eq!([4, 5].map(|done| b.below(done).is_some()), [false, true], "no sooner for a second one");
    }

    /// A re-run that is past what is missing runs to its end, though the missing actions overtake it meanwhile. The next
    /// one waits.
    #[test]
    fn a_re_run_past_the_missing_actions_is_not_held() {
        let mut b = Behind::default();
        for f in 0..HZ {
            b.look(Frame(10_000 + f), &[(A, Frame(1_000 + f * 10))], HZ);
        }
        let below = b.below(0).expect("it waits");
        assert_eq!(b.feed_to(below, 0), Some(below), "fed just up to it");
        assert_eq!(b.feed_to(Frame(below.0 + 1), 0), None);
        assert_eq!(b.feed_to(Frame(0), 0), None, "nor later, in the same re-run");
        assert_eq!(b.feed_to(Frame(0), 1), Some(below), "the next one");
        assert_eq!(b.ended, (0, 0));
        b.look(Frame(10_000 + HZ), &[(A, Frame(10_000))], HZ);
        assert_eq!((b.below(1), b.ended), (None, (1, 0)), "everything is here");
    }

    /// With two players behind, the re-run waits below the one furthest behind, and goes on without them once theirs
    /// stop coming.
    #[test]
    fn it_waits_below_the_one_furthest_behind() {
        let mut b = Behind::default();
        let mut below = Vec::new();
        for f in 0..8 * HZ {
            let a = 1_000 + if f < 2 * HZ { f * 10 } else { 2 * HZ * 10 };
            let through = [(A, Frame(a)), (B, Frame(3_000 + f * 5))];
            b.look(Frame(10_000 + f), &through, HZ);
            below.push(b.below(0));
        }
        assert_eq!(below[HZ as usize], Some(Frame(1_000 + HZ * 10)), "A is furthest behind");
        assert_eq!(below[7 * HZ as usize], Some(Frame(3_000 + 7 * HZ * 5)), "only B's still come");
    }
}
