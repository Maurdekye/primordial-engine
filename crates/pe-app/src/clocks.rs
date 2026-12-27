//! (Regions, step 4; `102-no-wait-without-a-limit.md`, 5 and 6) How long somebody has had to become one with this player again after a time apart. One clock for each of the others, by which
//! the way out ([`crate::way_out`]) and the signature at a standstill ([`crate::standstill`]) go alike.
//!
//! - **It begins** once they are heard again, and counts only while they are. It counts for whoever this machine holds something back of, and for whoever says so of this player: one of
//!   the two may have missed that they were apart.
//! - **Another time apart doesn't begin it anew.** Once, at least [`LEFT`] is left after one: what was worked out until then may be of no use any more.
//! - **It ends** once the two are one and something has settled with their return in it, as the agreement has it ([`pe_seams::HoldsBack::coming_back`]). Where only they say that the two were apart it knows
//!   nothing of that: then once a frame from after that has settled.
//! - **Whoever was let in anew** is somebody else for it.
//!
//! There is no I/O here.

use std::collections::BTreeMap;
use std::time::Duration;

use pe_seams::holding::HeldBack;
use pe_seams::{Frame, GovTable, HostTime, MemberKey};

/// After this whoever isn't one with the others goes to their world, unless their return is going in.
pub const OUT: Duration = Duration::from_secs(300);
/// The same if it is.
pub const OUT_GOING_IN: Duration = Duration::from_secs(540);
/// So much later whoever is still left goes, and the others wait for nobody any longer.
pub const LAST: Duration = Duration::from_secs(60);
/// The longest anybody has.
pub const WHOLE: Duration = Duration::from_secs(600);
/// How much of [`OUT`] is left after another time apart, once.
pub const LEFT: Duration = Duration::from_secs(180);
/// How long somebody may be away before a standstill goes on without waiting for them.
pub const AWAY: Duration = Duration::from_secs(360);

/// What there is to see on a tick.
pub struct Seen<'a> {
    pub me: MemberKey,
    /// Who is a member now.
    pub table: &'a GovTable,
    pub held: &'a [HeldBack],
    /// Who says that what somebody did apart from them isn't in their world yet, each with of whom ([`pe_seams::Stating::lack_a_part`]).
    pub lack: &'a [(MemberKey, MemberKey)],
    /// Whose return hasn't settled yet ([`pe_seams::HoldsBack::coming_back`]).
    pub back: &'a [MemberKey],
    /// The present, and up to where all is settled here.
    pub at: Frame,
    pub settled: Frame,
}

#[derive(Clone, Debug)]
struct Clock {
    ran: Duration,
    /// Since when they are a member: a later one is another game of theirs.
    came: Frame,
    /// Where the two parted, as far as this machine knows.
    parted: Frame,
    apart: bool,
    away: bool,
    /// How often they were away again since it began.
    dropped: u32,
    /// Whether the agreement says when it is over.
    is_told: bool,
    /// The present when the two were one again.
    one: Option<Frame>,
}

#[derive(Debug, Default)]
pub struct Clocks {
    of: BTreeMap<MemberKey, Clock>,
    /// Since when somebody has been away.
    away: BTreeMap<MemberKey, HostTime>,
    last: Option<HostTime>,
    lines: Vec<String>,
}

impl Clocks {
    /// Whether there is nothing to count, so that a tick may be left out if nobody is apart either.
    pub fn is_idle(&self) -> bool {
        self.of.is_empty() && self.away.is_empty()
    }

    /// Whether somebody parted from this player just now, for the first time or again.
    pub fn tick(&mut self, seen: &Seen<'_>, now: HostTime) -> bool {
        let mut parts = false;
        let since = self.last.replace(now).filter(|_| !self.is_idle());
        let went = since.map_or(Duration::ZERO, |at| Duration::from_secs_f64(now.secs_since(at).max(0.0))).min(TICK);
        let members = seen.table.members();
        let came = |k: &MemberKey| members.get(k).map(|m| m.since);
        let lines = &mut self.lines;
        let mut say = |k: &MemberKey, what: String| lines.push(format!("regions: {} {what}", crate::leave::player(*k)));
        // By whom something is held back here, and else by what they say of this player. `None`: they are away.
        let held = |k: &MemberKey| seen.held.iter().find(|h| h.who == *k).and_then(|h| Some((h.plays()?, h.first)));
        let says = |k: &MemberKey| seen.lack.contains(&(*k, seen.me));
        self.of.retain(|k, c| came(k) == Some(c.came));
        self.away.retain(|k, _| came(k).is_some() && held(k).is_some_and(|(again, _)| again.is_none()));
        for (k, m) in members.iter().filter(|(k, _)| **k != seen.me) {
            let held = held(k);
            let is_away = held.is_some_and(|(again, _)| again.is_none());
            if is_away && !self.away.contains_key(k) {
                self.away.insert(*k, now);
                parts = true;
            }
            let apart = held.is_some() || says(k);
            let Some(c) = self.of.get_mut(k) else {
                if apart && !is_away {
                    let parted = held.and_then(|(again, first)| first.or(again)).unwrap_or(seen.at);
                    say(k, format!("is heard again and isn't one with this player yet, since frame {}", parted.0));
                    let ran = Duration::ZERO;
                    let c =
                        Clock { ran, came: m.since, parted, apart, away: false, dropped: 0, is_told: false, one: None };
                    self.of.insert(*k, c);
                }
                continue;
            };
            if is_away && !c.away {
                say(k, format!("is away again, after {} s of being heard", c.ran.as_secs()));
            }
            if c.away && !is_away {
                c.dropped += 1;
                if c.dropped == 1 {
                    c.ran = c.ran.min(OUT - LEFT);
                }
                say(k, format!("is heard again, for the {}. time; {} s count so far", c.dropped + 1, c.ran.as_secs()));
            } else if !is_away {
                c.ran += went;
            }
            if c.apart && !apart {
                c.one = Some(seen.at);
                say(
                    k,
                    format!(
                        "is one with this player again after {} s; it counts once that has settled",
                        c.ran.as_secs()
                    ),
                );
            } else if !c.apart && apart && !is_away {
                say(k, format!("isn't one with this player again, after {} s", c.ran.as_secs()));
            }
            (c.apart, c.away) = (apart, is_away);
            if apart {
                c.one = None;
            }
        }
        for k in seen.back {
            if let Some(c) = self.of.get_mut(k) {
                c.is_told = true;
            }
        }
        self.of.retain(|k, c| match c.one {
            None => true,
            Some(_) if c.is_told => seen.back.contains(k),
            Some(at) => seen.settled < at,
        });
        parts
    }

    /// Those who are heard and aren't one with this player.
    pub fn apart(&self) -> impl Iterator<Item = MemberKey> + '_ {
        self.of.iter().filter(|(_, c)| c.apart && !c.away).map(|(k, _)| *k)
    }

    /// How long that has been so for `k`, over all their times apart.
    pub fn ran(&self, k: &MemberKey) -> Option<Duration> {
        self.of.get(k).map(|c| c.ran)
    }

    /// Where the two parted.
    pub fn parted(&self, k: &MemberKey) -> Option<Frame> {
        self.of.get(k).map(|c| c.parted)
    }

    /// Whether they were away again since.
    pub fn has_dropped(&self, k: &MemberKey) -> bool {
        self.of.get(k).is_some_and(|c| c.dropped > 0)
    }

    /// The longest of all who are apart from this player now.
    pub fn longest(&self) -> Option<Duration> {
        self.apart().filter_map(|k| self.ran(&k)).max()
    }

    /// Whether nobody waits any longer for `k`, who is apart from this player or away. `said`: how long ago they said last that they can't say yet that nothing settles; said after [`OUT`], it
    /// means that their return is going in ([`crate::standstill`]).
    pub fn is_over(&self, k: &MemberKey, said: Option<Duration>, now: HostTime) -> bool {
        if let Some(since) = self.away.get(k) {
            return now >= since.plus(AWAY);
        }
        let Some(c) = self.of.get(k) else { return false };
        // It is said once a minute.
        let goes_in = said.is_some_and(|ago| ago <= crate::standstill::SAYS + LATE && c.ran + LATE >= OUT + ago);
        c.ran >= LAST + if goes_in { OUT_GOING_IN } else { OUT }
    }

    /// The agreement waits for `k` no longer, so it doesn't say when it is over either.
    pub fn is_written_off(&mut self, k: &MemberKey) {
        if let Some(c) = self.of.get_mut(k) {
            c.is_told = false;
        }
    }

    pub fn take_lines(&mut self) -> Vec<String> {
        std::mem::take(&mut self.lines)
    }
}

/// How much one tick counts at most: while the game does something else first nothing is counted, and all of it would come at once afterwards.
const TICK: Duration = Duration::from_secs(15);
/// How much later than on their own machine something may be known here, and how far two clocks may be apart.
const LATE: Duration = Duration::from_secs(15);

#[cfg(test)]
mod tests {
    use super::*;

    const A: MemberKey = MemberKey([1; 32]);
    const B: MemberKey = MemberKey([2; 32]);

    fn at(secs: u64) -> HostTime {
        HostTime(1_000_000_000 * secs as i64)
    }

    #[derive(Clone, Copy)]
    enum Is {
        One,
        Apart,
        Away,
        /// Only B says that the two are apart.
        Says,
    }

    /// A's clock of B, a second at a time from 0 on. `how`: what B is, and what has settled.
    fn run(until: u64, how: impl Fn(u64) -> (Is, u64)) -> Clocks {
        let mut t = GovTable::default();
        t.set_rights(A, 1, Frame(0));
        t.set_rights(B, 1, Frame(60));
        let mut c = Clocks::default();
        for s in 0..=until {
            let (is, settled) = how(s);
            let held = |again| {
                vec![HeldBack {
                    who: B,
                    again: Some(again),
                    anew: None,
                    old: None,
                    out: false,
                    left: false,
                    count: 1,
                    first: None,
                }]
            };
            let (held, lack) = match is {
                Is::One => (vec![], vec![]),
                Is::Apart => (held(Some(Frame(600))), vec![]),
                Is::Away => (held(None), vec![]),
                Is::Says => (vec![], vec![(B, A)]),
            };
            let seen =
                Seen { me: A, table: &t, held: &held, lack: &lack, back: &[], at: Frame(s), settled: Frame(settled) };
            c.tick(&seen, at(s));
        }
        c
    }

    fn ran(c: &Clocks) -> Option<u64> {
        c.ran(&B).map(|d| d.as_secs())
    }

    /// The game freezes for four seconds every minute, and each time the others take B for away and heard again (`l46-1001b`). Red if each time begins it anew.
    #[test]
    fn a_new_time_apart_doesn_t_begin_it_anew() {
        let c = run(330, |s| (if s % 60 >= 56 { Is::Away } else { Is::Apart }, 0));
        assert!(ran(&c).is_some_and(|r| (285..=305).contains(&r)), "{:?}", ran(&c));
    }

    /// B is away for a minute 240 s after they were heard again: three minutes are left, and it doesn't count meanwhile. The second time only what was left is. Red without the three minutes, and
    /// with them for each time.
    #[test]
    fn three_minutes_are_left_once_after_another_time_apart() {
        let how = |s: u64| (if (240..300).contains(&s) || (400..410).contains(&s) { Is::Away } else { Is::Apart }, 0);
        assert_eq!(ran(&run(299, how)), Some(239));
        assert_eq!(ran(&run(300, how)), Some(120));
        assert_eq!(ran(&run(399, how)), Some(219));
        assert_eq!(ran(&run(410, how)), Some(219));
        assert_eq!(ran(&run(420, how)), Some(229));
    }

    /// What settles among the others while B is apart doesn't end it, nor does B's being one again before anything has settled since. Red if either does.
    #[test]
    fn it_ends_only_once_something_has_settled_with_them() {
        let c = run(200, |s| (Is::Apart, s));
        assert_eq!(ran(&c), Some(200));
        let one = |s: u64| (if s < 100 { Is::Apart } else { Is::One }, if s < 150 { 50 } else { 100 });
        assert_eq!(ran(&run(149, one)), Some(149));
        assert_eq!(ran(&run(150, one)), None);
        // They part again in between.
        let again =
            |s: u64| (if (100..120).contains(&s) { Is::One } else { Is::Apart }, if s < 150 { 50 } else { 119 });
        assert_eq!(ran(&run(160, again)), Some(160));
    }

    /// The game did something else for ten minutes. Red if all of that counts at once.
    #[test]
    fn what_no_tick_saw_doesn_t_count() {
        let mut t = GovTable::default();
        t.set_rights(A, 1, Frame(0));
        t.set_rights(B, 1, Frame(60));
        let held = [HeldBack {
            who: B,
            again: Some(Some(Frame(600))),
            anew: None,
            old: None,
            out: false,
            left: false,
            count: 1,
            first: None,
        }];
        let mut c = Clocks::default();
        for s in [0, 1, 601, 602] {
            let seen = Seen { me: A, table: &t, held: &held, lack: &[], back: &[], at: Frame(s), settled: Frame(0) };
            c.tick(&seen, at(s));
        }
        assert_eq!(ran(&c), Some(17));
    }

    /// The agreement says when it is over, however long ago the two were one again, and until it has written B off. Red if only the settled frame counts.
    #[test]
    fn it_ends_when_the_agreement_says_so() {
        let mut t = GovTable::default();
        t.set_rights(A, 1, Frame(0));
        t.set_rights(B, 1, Frame(60));
        let run = |until: u64, off: bool| {
            let mut c = Clocks::default();
            for s in 0..=until {
                let held = HeldBack {
                    who: B,
                    again: Some(Some(Frame(600))),
                    anew: None,
                    old: None,
                    out: false,
                    left: false,
                    count: 1,
                    first: None,
                };
                let held = if s < 100 { vec![held] } else { vec![] };
                let back = if s < 150 && !(off && s >= 90) { &[B][..] } else { &[] };
                if off && s == 90 {
                    c.is_written_off(&B);
                }
                let settled = Frame(if s < 120 { 50 } else { 119 });
                let seen = Seen { me: A, table: &t, held: &held, lack: &[], back, at: Frame(s), settled };
                c.tick(&seen, at(s));
            }
            ran(&c)
        };
        assert_eq!([run(149, false), run(150, false)], [Some(149), None]);
        assert_eq!([run(119, true), run(120, true)], [Some(119), None]);
    }

    /// Only B knows that the two are apart (B and W in `l46-1001b`). Red if only this machine's own word counts.
    #[test]
    fn it_counts_by_the_other_one_s_word_too() {
        let c = run(100, |s| (Is::Says, s));
        assert_eq!((ran(&c), c.apart().collect::<Vec<_>>()), (Some(100), vec![B]));
    }

    /// Nobody waits longer than six minutes, or ten if theirs is going in and they say so, or six for somebody who is away. What they said before the five minutes says nothing. Red without a limit.
    #[test]
    fn nobody_is_waited_for_without_end() {
        let over = |until: u64, said: Option<u64>| {
            run(until, |_| (Is::Apart, 0)).is_over(&B, said.map(Duration::from_secs), at(until))
        };
        assert_eq!([over(359, None), over(360, None)], [false, true]);
        assert_eq!([over(360, Some(58)), over(599, Some(58)), over(600, Some(58))], [false, false, true]);
        assert_eq!([over(360, Some(80)), over(420, Some(100))], [true, true]);
        let away = |until: u64| run(until, |_| (Is::Away, 0)).is_over(&B, None, at(until));
        assert_eq!([away(359), away(360)], [false, true]);
    }
}
