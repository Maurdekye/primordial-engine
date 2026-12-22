//! (M3 A8, 1c-4; divergence.md 4.5d) "Some of what Ann did while away isn't here yet." What a player reads whose world started
//! above an absent player's work, while the others merge it: such a joiner waits for their merged world
//! ([`pe_diverge::Holds`]), and things may jump when it comes in. The words are @gnosarium-ux's.
//!
//! - **The first line** shows once, for [`SHOWN`], when the wait still goes on [`AFTER`] after the player is in: a short
//!   merge says nothing.
//! - **The second** shows for [`HERE_SHOWN`] when the world with the work comes in, only for work the first line named. A message of
//!   the game's own on the status line goes first, and this one comes after it (@gnosarium-ux).
//! - **No number:** what is left is counted in actions first and in seconds of play then, and would read as waiting time.
//! - When nobody has the work, the wait ends with neither: the out-of-sync notice says so ([`Arriving::given_up`]).
//!
//! The players who merge read nothing.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use pe_seams::{HostTime, MemberKey};

/// How long the wait goes on, with the player in, before the first line.
pub const AFTER: Duration = Duration::from_secs(3);
/// How long the first line shows.
pub const SHOWN: Duration = Duration::from_secs(10);
/// How long the second line shows.
pub const HERE_SHOWN: Duration = Duration::from_secs(6);
/// How long a player's work isn't waited for any more before it counts as in: at a re-base every chain is told of again.
const SETTLED: Duration = Duration::from_millis(500);

/// One player's work.
#[derive(Clone, Copy, Debug)]
struct Wait {
    since: HostTime,
    /// The first line named it.
    told: bool,
    /// It is downloaded from the others instead: it is in once this machine has merged it itself.
    fetched: bool,
    /// Since when nothing of it is waited for.
    over: Option<HostTime>,
}

/// What [`Arriving::observe`] reads.
pub struct Reading<'a> {
    /// The players whose work waits for the others' merge.
    pub held: &'a BTreeSet<MemberKey>,
    /// The player whose action the history fetch under way is for, or the one waiting to start.
    pub fetching: &'a BTreeSet<MemberKey>,
    /// The players whose work this machine is merging itself.
    pub merging: &'a BTreeSet<MemberKey>,
    /// The player is in this domain.
    pub playing: bool,
    /// No message of the game's own stands on the status line.
    pub free: bool,
}

/// Whose work this member waits for, and what its player was told of it.
#[derive(Clone, Debug, Default)]
pub struct Arriving {
    waits: BTreeMap<MemberKey, Wait>,
    /// Whose work, named by the first line, is in, and the second line hasn't said so yet.
    arrived: BTreeSet<MemberKey>,
    /// Until when the second line shows: a first line for somebody else comes after it.
    here_until: Option<HostTime>,
}

impl Arriving {
    /// Whether there is nothing to follow while nothing is held.
    pub fn is_empty(&self) -> bool {
        self.waits.is_empty() && self.arrived.is_empty()
    }

    /// The line to show now, and for how long.
    pub fn observe(&mut self, r: &Reading<'_>, now: HostTime) -> Option<(String, Duration)> {
        for k in r.held {
            self.arrived.remove(k);
            self.waits.entry(*k).or_insert(Wait { since: now, told: false, fetched: false, over: None });
        }
        for (k, w) in &mut self.waits {
            w.fetched |= r.fetching.contains(k);
            let waited = r.held.contains(k) || r.fetching.contains(k) || (w.fetched && r.merging.contains(k));
            w.over = if waited { None } else { w.over.or(Some(now)) };
            if !(r.playing && r.free) && !w.told {
                w.since = now;
            }
        }
        let arrived = &mut self.arrived;
        self.waits.retain(|k, w| {
            let over = w.over.is_some_and(|t| now >= t.plus(SETTLED));
            if over && w.told {
                arrived.insert(*k);
            }
            !over
        });
        // Not seen from another domain: nothing jumps for a player who isn't here.
        if !r.playing {
            self.arrived.clear();
            return None;
        }
        if !r.free {
            return None;
        }
        if !self.arrived.is_empty() {
            let here: Vec<MemberKey> = std::mem::take(&mut self.arrived).into_iter().collect();
            self.here_until = Some(now.plus(HERE_SHOWN));
            return Some((format!("What {} is here now.", did(&here)), HERE_SHOWN));
        }
        let untold = |w: &Wait| !w.told && w.over.is_none();
        if self.here_until.is_some_and(|t| now < t)
            || !self.waits.values().any(|w| untold(w) && now >= w.since.plus(AFTER))
        {
            return None;
        }
        let mut names = Vec::new();
        for (k, w) in self.waits.iter_mut().filter(|(_, w)| untold(w)) {
            w.told = true;
            names.push(*k);
        }
        Some((format!("Some of what {} isn't here yet. Things may jump when it arrives.", did(&names)), SHOWN))
    }

    /// Nobody present has the work: the desync says so, and nothing arrives.
    pub fn given_up(&mut self) {
        self.waits.clear();
        self.arrived.clear();
    }
}

/// "player 1a2b3c4d did while away"; the line is filled in with names when it is drawn (crate::player_name).
fn did(who: &[MemberKey]) -> String {
    let name = |k: &MemberKey| crate::leave::player(*k);
    let who = match who {
        [] => String::new(),
        [a] => name(a),
        [a, b] => format!("{} and {}", name(a), name(b)),
        [a, rest @ ..] => format!("{} and {} others", name(a), rest.len()),
    };
    format!("{who} did while away")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(i: u8) -> MemberKey {
        MemberKey([i; 32])
    }
    fn set(keys: &[u8]) -> BTreeSet<MemberKey> {
        keys.iter().map(|i| key(*i)).collect()
    }
    fn at(ms: i64) -> HostTime {
        HostTime(ms * 1_000_000)
    }
    /// The lines of a player in the domain, looked at ten times a second from `from` to `to` ms, with when each came.
    fn lines(a: &mut Arriving, [held, fetching, merging]: [&[u8]; 3], from: i64, to: i64) -> Vec<(i64, String)> {
        let (held, fetching, merging) = (set(held), set(fetching), set(merging));
        let r = Reading { held: &held, fetching: &fetching, merging: &merging, playing: true, free: true };
        (from..to).step_by(100).filter_map(|ms| Some((ms, a.observe(&r, at(ms))?.0))).collect()
    }
    fn missing(who: &str) -> String {
        format!("Some of what {who} did while away isn't here yet. Things may jump when it arrives.")
    }
    fn here(who: &str) -> String {
        format!("What {who} did while away is here now.")
    }

    /// Both lines, once each. A gap of a tick or two, as at a re-base, is no arrival.
    #[test]
    fn a_long_wait_is_told_once_and_so_is_its_end() {
        let mut a = Arriving::default();
        assert_eq!(lines(&mut a, [&[1], &[], &[]], 0, 60_000), [(3_000, missing("player 01010101"))]);
        assert!(lines(&mut a, [&[], &[], &[]], 60_000, 60_200).is_empty());
        assert!(lines(&mut a, [&[1], &[], &[]], 60_200, 70_000).is_empty());
        assert_eq!(lines(&mut a, [&[], &[], &[]], 70_000, 90_000), [(70_500, here("player 01010101"))]);
        assert!(a.is_empty());
    }

    /// A wait over within 3 s says nothing, at its end neither. A joiner's 3 s start once it is in, and a player in another
    /// domain is told on coming here.
    #[test]
    fn a_short_wait_says_nothing_and_its_time_starts_once_the_player_is_in() {
        let mut a = Arriving::default();
        assert!(lines(&mut a, [&[1], &[], &[]], 0, 2_900).is_empty());
        assert!(lines(&mut a, [&[], &[], &[]], 2_900, 20_000).is_empty());
        let (held, none) = (set(&[1]), BTreeSet::new());
        let r = Reading { held: &held, fetching: &none, merging: &none, playing: false, free: true };
        for ms in (20_000..50_000).step_by(100) {
            assert_eq!(a.observe(&r, at(ms)), None);
        }
        assert_eq!(lines(&mut a, [&[1], &[], &[]], 50_000, 60_000), [(52_900, missing("player 01010101"))]);
    }

    /// Work that comes in under a message of the game's own is told of once that is gone. A player in another domain
    /// isn't told.
    #[test]
    fn the_second_line_waits_for_the_game_s_own_message_to_go() {
        let none = BTreeSet::new();
        for (playing, want) in [(true, vec![(15_000, here("player 01010101"))]), (false, vec![])] {
            let mut a = Arriving::default();
            assert_eq!(lines(&mut a, [&[1], &[], &[]], 0, 10_000).len(), 1);
            let r = Reading { held: &none, fetching: &none, merging: &none, playing, free: false };
            for ms in (10_000..15_000).step_by(100) {
                assert_eq!(a.observe(&r, at(ms)), None, "{ms}");
            }
            assert_eq!(a.is_empty(), !playing);
            assert_eq!(lines(&mut a, [&[], &[], &[]], 15_000, 30_000), want);
        }
    }

    /// Two are named together, three or more by one name and a number. One whose work comes in first is told of alone, and
    /// somebody new only once that line has had its time.
    #[test]
    fn several_players_are_named_together_and_arrive_one_by_one() {
        let mut a = Arriving::default();
        let two = "player 01010101 and player 02020202";
        assert_eq!(lines(&mut a, [&[1, 2], &[], &[]], 0, 10_000), [(3_000, missing(two))]);
        let got = lines(&mut a, [&[2, 3], &[], &[]], 10_000, 30_000);
        assert_eq!(got, [(10_500, here("player 01010101")), (16_500, missing("player 03030303"))]);
        let got = lines(&mut a, [&[], &[], &[]], 30_000, 40_000);
        assert_eq!(got, [(30_500, here("player 02020202 and player 03030303"))]);
        let got = lines(&mut a, [&[4, 5, 6], &[], &[]], 40_000, 50_000);
        assert_eq!(got, [(43_000, missing("player 04040404 and 2 others"))]);
    }

    /// Nobody gives a merged world, and the history is downloaded: the work is in once this machine has merged it, not when
    /// the download is done. If that fails too, nothing arrived.
    #[test]
    fn a_download_arrives_once_it_is_merged_here_and_never_if_it_fails() {
        let mut a = Arriving::default();
        assert_eq!(lines(&mut a, [&[1], &[], &[]], 0, 10_000).len(), 1);
        let mut failed = a.clone();
        assert!(lines(&mut a, [&[], &[1], &[]], 10_000, 40_000).is_empty());
        assert!(lines(&mut a, [&[], &[], &[1]], 40_000, 80_000).is_empty());
        assert_eq!(lines(&mut a, [&[], &[], &[]], 80_000, 90_000), [(80_500, here("player 01010101"))]);
        assert!(lines(&mut failed, [&[], &[1], &[]], 10_000, 40_000).is_empty());
        failed.given_up();
        assert!(lines(&mut failed, [&[], &[], &[]], 40_000, 60_000).is_empty());
        // An ordinary fetch, and this machine's own merge of somebody it never waited for, say nothing.
        assert!(lines(&mut failed, [&[], &[2], &[3]], 60_000, 90_000).is_empty());
    }
}
