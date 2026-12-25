//! Places somebody looks at from afar, in the inspector, the Domain Index or through an agent ([`pe_api::looked`]): what lies in them is asked for at once, not
//! only with the next round of [`crate::exchange`], and again as long as they go on looking.
//!
//! No I/O and no clock.

use std::collections::BTreeMap;
use std::time::Duration;

use pe_seams::{CellKey, Frame, HostTime};

/// How soon a place that is still looked at is asked for again: the newest within about a second.
const AGAIN: Duration = Duration::from_secs(1);
/// How long an answer is waited for after the last look. The next round of the exchange brings it too.
const GIVES_UP: Duration = Duration::from_secs(10);

struct Place {
    /// The frame up to which it is to be right.
    up_to: Frame,
    asked: HostTime,
    looked: HostTime,
}

#[derive(Default)]
pub struct Looking(BTreeMap<CellKey, Place>);

impl Looking {
    /// Somebody looks at what lies in `cells`. `horizon`: up to which frame anybody could have everything now.
    pub fn at(&mut self, cells: impl IntoIterator<Item = CellKey>, horizon: Frame, now: HostTime) {
        for c in cells {
            let p = self.0.entry(c).or_insert(Place { up_to: horizon, asked: now, looked: now });
            p.looked = now;
        }
    }

    /// What is to be asked for, each up to which frame, together with `also`. `right_to`: up to which frame a place is right here.
    pub fn wants(
        &mut self,
        also: &BTreeMap<CellKey, Frame>,
        right_to: impl Fn(&CellKey) -> Frame,
        horizon: Frame,
        now: HostTime,
    ) -> BTreeMap<CellKey, Frame> {
        let mut out = also.clone();
        self.0.retain(|c, p| {
            if right_to(c) >= p.up_to {
                if now < p.asked.plus(AGAIN) {
                    return true;
                }
                // Nobody has looked since it was asked for.
                if p.looked <= p.asked {
                    return false;
                }
                (p.up_to, p.asked) = (horizon, now);
            } else if now >= p.looked.plus(GIVES_UP) {
                return false;
            }
            let up_to = out.entry(*c).or_insert(p.up_to);
            *up_to = p.up_to.max(*up_to);
            true
        });
        out
    }
}

/// After how long the log names a place that is still on its way: whatever goes by it stays a guess until then.
const LONG: Duration = Duration::from_secs(10);

/// The places that are on their way ([`pe_world::here::CellState::Coming`]), each since when, and whether the log has named it.
#[derive(Default)]
pub struct OnTheirWay(BTreeMap<CellKey, (HostTime, bool)>);

impl OnTheirWay {
    /// Those of `coming`, all that are now, that have been so for long. Each is named once, until it has come.
    pub fn named(&mut self, coming: &[CellKey], now: HostTime) -> Vec<CellKey> {
        self.0.retain(|c, _| coming.contains(c));
        let mut out = Vec::new();
        for c in coming {
            let (since, named) = self.0.entry(*c).or_insert((now, false));
            if !*named && now >= since.plus(LONG) {
                *named = true;
                out.push(*c);
            }
        }
        out
    }
}

/// How long this player's own body stands at a place that is still waking until the log says so, and how often it says it again.
const STANDS: Duration = Duration::from_secs(1);
const STANDS_ON: Duration = Duration::from_secs(5);

/// Since when this player's own body can't move, since the place it has stepped into is still waking (world-model.md 3.5a), and when the log last said so.
#[derive(Default)]
pub struct StandsThere(Option<(HostTime, Option<HostTime>)>);

/// What the log says of it, with how long it has been so.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stands {
    Still(Duration),
    /// It goes on. Only if the log had said that it stands.
    GoesOn(Duration),
}

impl StandsThere {
    /// `stands`: whether it does now.
    pub fn step(&mut self, stands: bool, now: HostTime) -> Option<Stands> {
        let for_long = |since: HostTime| Duration::from_nanos(now.0.saturating_sub(since.0).max(0) as u64);
        if !stands {
            let (since, said) = self.0.take()?;
            return said.map(|_| Stands::GoesOn(for_long(since)));
        }
        let (since, said) = self.0.get_or_insert((now, None));
        let due = said.map_or(since.plus(STANDS), |t| t.plus(STANDS_ON));
        if now < due {
            return None;
        }
        *said = Some(now);
        Some(Stands::Still(for_long(*since)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn cell(x: i128) -> CellKey {
        CellKey { level: pe_seams::presence::ORDINARY, c: [x, 0, 0] }
    }

    fn ms(t: i64) -> HostTime {
        HostTime(t * 1_000_000)
    }

    /// A place is asked for at once, until it is right up to when somebody looked; then again a second later if they still look, and never after that.
    /// Red with it asked for again at once, which would be one question after the other as long as a panel is open; with a look that asks only once; and with
    /// what isn't looked at any more asked for on and on.
    #[test]
    fn a_place_is_asked_for_about_once_a_second_while_somebody_looks() {
        let (mut l, none) = (Looking::default(), BTreeMap::new());
        l.at([cell(5)], Frame(100), ms(0));
        assert_eq!(l.wants(&none, |_| Frame(40), Frame(100), ms(0)), [(cell(5), Frame(100))].into());
        // It is on its way, and they look on.
        l.at([cell(5)], Frame(112), ms(200));
        assert_eq!(l.wants(&none, |_| Frame(40), Frame(112), ms(200)), [(cell(5), Frame(100))].into());
        assert!(l.wants(&none, |_| Frame(104), Frame(118), ms(300)).is_empty(), "it came");
        l.at([cell(5)], Frame(140), ms(700));
        assert!(l.wants(&none, |_| Frame(104), Frame(140), ms(700)).is_empty());
        assert_eq!(l.wants(&none, |_| Frame(104), Frame(160), ms(1_000)), [(cell(5), Frame(160))].into());
        // They have closed it.
        assert!(l.wants(&none, |_| Frame(161), Frame(170), ms(1_200)).is_empty());
        assert!(l.wants(&none, |_| Frame(161), Frame(300), ms(2_100)).is_empty() && l.0.is_empty());
    }

    /// A place is named once it has been on its way for ten seconds, and only once; and again if it comes and is on its way anew.
    #[test]
    fn a_place_that_does_not_come_is_named_once() {
        let mut w = OnTheirWay::default();
        assert!(w.named(&[cell(1)], ms(0)).is_empty() && w.named(&[cell(1), cell(2)], ms(5_000)).is_empty());
        assert_eq!(w.named(&[cell(1), cell(2)], ms(10_000)), [cell(1)]);
        assert_eq!(w.named(&[cell(1), cell(2)], ms(15_000)), [cell(2)]);
        assert!(w.named(&[cell(1), cell(2)], ms(60_000)).is_empty() && w.named(&[], ms(61_000)).is_empty());
        assert!(w.named(&[cell(1)], ms(62_000)).is_empty());
        assert_eq!(w.named(&[cell(1)], ms(72_000)), [cell(1)]);
    }

    /// (@engine-architect) A player stands at a border until the place behind it is awake. The log says so after a second, every five seconds after that, and once they go on.
    /// Nothing for less than a second. Red with each tick said, with nothing at the end, and with the next wait counted from the first one on.
    #[test]
    fn the_log_says_how_long_a_player_stands_at_a_place_that_is_waking() {
        let mut s = StandsThere::default();
        let secs = Duration::from_secs;
        assert_eq!([(true, 0), (true, 900), (false, 990)].map(|(is, t)| s.step(is, ms(t))), [None; 3]);
        let said = |s: &mut StandsThere, is: bool, t: i64| s.step(is, ms(t));
        assert_eq!(said(&mut s, true, 2_000), None);
        assert_eq!(said(&mut s, true, 3_000), Some(Stands::Still(secs(1))));
        assert_eq!([3_016, 5_000, 7_900].map(|t| said(&mut s, true, t)), [None; 3]);
        assert_eq!(said(&mut s, true, 8_000), Some(Stands::Still(secs(6))));
        assert_eq!(said(&mut s, false, 9_000), Some(Stands::GoesOn(secs(7))));
        assert_eq!([(false, 9_100), (true, 20_000)].map(|(is, t)| s.step(is, ms(t))), [None; 2]);
        assert_eq!(said(&mut s, true, 21_000), Some(Stands::Still(secs(1))));
    }

    /// What a guess rests on is asked for whether anybody looks or not, up to the later of both frames. Nobody waits for good for what nobody can give.
    #[test]
    fn what_a_guess_rests_on_goes_along_and_nothing_is_waited_for_for_good() {
        let mut l = Looking::default();
        l.at([cell(1), cell(2)], Frame(100), ms(0));
        let also = BTreeMap::from([(cell(1), Frame(130)), (cell(2), Frame(70)), (cell(3), Frame(9))]);
        let all = [(cell(1), Frame(130)), (cell(2), Frame(100)), (cell(3), Frame(9))];
        assert_eq!(l.wants(&also, |_| Frame(0), Frame(100), ms(0)), all.into());
        assert_eq!(l.wants(&also, |_| Frame(0), Frame(700), ms(10_000)), also);
    }
}
