//! A session can't exist without an admin (the user's rule): each player's own game ends it for them once none is left
//! (@ticket:primordial-engine/the-session-ends-when-its-last-admin-is-gone-gue; app.md 4.1h). There is no host and no shared
//! clock, so no action says that the session ends:
//!
//! - **The last admin says goodbye:** it ends at once. That they left, and that nobody else is an admin, comes from the agreed record,
//!   once their leaving is settled. A player who crashed can hold that up for good, so it's waited for no longer than the count below.
//! - **The last admin drops out:** each game counts for itself from when it last heard one, for as long as the domain says
//!   ([`GovTable::stays_open`](pe_seams::GovTable::stays_open)). One who is heard again, or let in, ends the count.
//! - **Whoever reaches nobody at all** goes on playing: it may be their own connection. What they do may be lost, and a line says so.
//!   Once somebody else is there and no admin, the count begins anew. Where the last word that came was somebody's goodbye, the connection
//!   works, and the count goes on: with several guests each one's ends a moment after the other's (@design-reviewer).
//!
//! An admin's own game does none of this.

use std::collections::BTreeMap;
use std::time::Duration;

use pe_seams::{AgreeEvent, HostTime, MemberKey};

use crate::join::OwnEnd;

/// Somebody nothing has come from for this long isn't reached. Below it nobody counts as silent anywhere else either.
const QUIET: Duration = Duration::from_secs(3);

/// What there is to see on each tick, from the present roles.
pub struct Seen<'a> {
    pub me_admin: bool,
    /// The other admins and everybody else but me, each with when something of theirs was last heard.
    pub admins: &'a [(MemberKey, Option<HostTime>)],
    pub others: &'a [(MemberKey, Option<HostTime>)],
    /// Whether the settled world has no admin.
    pub settled_without: bool,
    pub stays_open: Duration,
}

/// What comes of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Say {
    Nothing,
    /// Nobody was reached for as long as the domain would stay open.
    Alone,
    /// So many seconds are left.
    Closes(u64),
    /// It is over, once.
    Over(OwnEnd),
}

impl Say {
    pub fn line(self) -> Option<String> {
        match self {
            Say::Nothing | Say::Over(_) => None,
            Say::Alone => Some(
                "You've lost touch with everyone. You can go on here, but what you do is lost if no admin comes back."
                    .into(),
            ),
            Say::Closes(1) => Some("No admin is here. This domain closes in 1 second unless one comes back.".into()),
            Say::Closes(s) => {
                Some(format!("No admin is here. This domain closes in {s} seconds unless one comes back."))
            }
        }
    }
}

/// What the player reads at home about the domain named `label`, for an end of this kind.
pub fn at_home(end: OwnEnd, label: &str) -> Option<String> {
    match end {
        OwnEnd::NoAdmin => Some(format!("{label} closed because no admin was left.")),
        OwnEnd::AdminLeft(who) => Some(format!("{label} closed: {}, its last admin, left.", crate::leave::player(who))),
        _ => None,
    }
}

#[derive(Debug, Default)]
pub struct LastAdmin {
    /// The admins of the last tick with any, and since when each is one, or when they last came in.
    since: BTreeMap<MemberKey, HostTime>,
    /// The last one said goodbye.
    left: Option<MemberKey>,
    /// When an admin was last reached, when nobody was, and when anybody but the last admin said goodbye.
    reached: Option<HostTime>,
    alone: Option<HostTime>,
    parted: Option<HostTime>,
    /// The last tick.
    ticked: Option<HostTime>,
    over: bool,
}

impl LastAdmin {
    /// The membership's news of this tick, with who is an admin now.
    pub fn events(&mut self, events: &[AgreeEvent], admins: &[(MemberKey, Option<HostTime>)], now: HostTime) {
        for e in events {
            match *e {
                AgreeEvent::Left { member, undone: false, .. }
                    if admins.is_empty() && self.since.contains_key(&member) =>
                {
                    self.left = Some(member);
                }
                AgreeEvent::Left { undone: false, .. } => self.parted = Some(now),
                AgreeEvent::Left { member, undone: true, .. } if self.left == Some(member) => self.left = None,
                AgreeEvent::Joined { member, undone: false, .. }
                | AgreeEvent::Returned { member, undone: false, .. }
                    if admins.iter().any(|(k, _)| *k == member) =>
                {
                    self.since.insert(member, now);
                }
                _ => {}
            }
        }
    }

    pub fn tick(&mut self, s: &Seen<'_>, now: HostTime) -> Say {
        if self.over {
            return Say::Nothing;
        }
        let stood_still = self.ticked.replace(now).is_some_and(|t| now >= t.plus(QUIET));
        if stood_still {
            // This game did: what came meanwhile isn't taken in yet, so nobody was reached until now.
            self.alone = Some(now);
        }
        if !s.admins.is_empty() {
            self.since.retain(|k, _| s.admins.iter().any(|(a, _)| a == k));
        }
        for (k, heard) in s.admins {
            let since = *self.since.entry(*k).or_insert(now);
            let last = heard.map_or(since, |h| h.max(since));
            self.reached = Some(self.reached.map_or(last, |r| r.max(last)));
            self.left = None;
        }
        if s.me_admin {
            (self.reached, self.alone, self.left) = (Some(now), None, None);
            return Say::Nothing;
        }
        // No session begins without one: until one was seen, not all is known.
        let Some(reached) = self.reached else { return Say::Nothing };
        if let Some(who) = self.left.filter(|_| s.settled_without || now >= reached.plus(s.stays_open)) {
            self.over = true;
            return Say::Over(OwnEnd::AdminLeft(who));
        }
        let quiet = |t: HostTime| now >= t.plus(QUIET);
        if !quiet(reached) {
            return Say::Nothing;
        }
        let word = s.others.iter().filter_map(|(_, heard)| *heard).max();
        let goodbye = self.parted.is_some_and(|p| p > reached && word.is_none_or(|w| p >= w));
        if !goodbye && word.is_none_or(quiet) {
            self.alone = Some(now);
            return if now >= reached.plus(s.stays_open) { Say::Alone } else { Say::Nothing };
        }
        let closes = self.alone.map_or(reached, |a| a.max(reached)).plus(s.stays_open);
        if now >= closes {
            self.over = true;
            return Say::Over(OwnEnd::NoAdmin);
        }
        // In whole numbers: 30 s as a fraction read as 31.
        Say::Closes(u64::try_from(closes.0 - now.0).unwrap_or(0).div_ceil(1_000_000_000))
    }
}

#[cfg(test)]
mod tests {
    use pe_seams::Frame;

    use super::*;

    const ANA: MemberKey = MemberKey([1; 32]);
    const BEA: MemberKey = MemberKey([2; 32]);
    const GUS: MemberKey = MemberKey([3; 32]);

    fn at(s: f64) -> HostTime {
        HostTime((s * 1e9).round() as i64)
    }

    /// A guest's game: Ana and Bea as its admins and Gus, another guest, each last heard then.
    struct Game {
        of: LastAdmin,
        heard: BTreeMap<MemberKey, f64>,
        admins: Vec<MemberKey>,
        settled_without: bool,
        /// The other guest left.
        by_myself: bool,
    }

    impl Game {
        fn with(admins: &[MemberKey]) -> Game {
            let heard = [ANA, BEA, GUS].map(|k| (k, 0.0)).into();
            Game { of: LastAdmin::default(), heard, admins: admins.to_vec(), settled_without: false, by_myself: false }
        }

        fn admins(&self) -> Vec<(MemberKey, Option<HostTime>)> {
            self.admins.iter().map(|k| (*k, self.heard.get(k).map(|t| at(*t)))).collect()
        }

        fn at(&mut self, t: f64) -> Say {
            let others = [(GUS, self.heard.get(&GUS).map(|t| at(*t)))];
            let (admins, others) = (self.admins(), if self.by_myself { &[][..] } else { &others[..] });
            let (settled_without, stays_open) = (self.settled_without, Duration::from_secs(30));
            self.of.tick(&Seen { me_admin: false, admins: &admins, others, settled_without, stays_open }, at(t))
        }

        /// So long, with these heard all the while.
        fn to(&mut self, from: f64, to: f64, hear: &[MemberKey]) -> Vec<Say> {
            let mut said = Vec::new();
            for s in (from * 10.0) as u64..(to * 10.0) as u64 {
                let t = s as f64 / 10.0;
                self.heard.extend(hear.iter().map(|k| (*k, t)));
                let say = self.at(t);
                if said.last() != Some(&say) {
                    said.push(say);
                }
            }
            said
        }

        fn leaves(&mut self, who: MemberKey, undone: bool, t: f64) {
            self.admins.retain(|k| *k != who);
            let admins = self.admins();
            self.of.events(&[AgreeEvent::Left { member: who, at: Frame(1), undone }], &admins, at(t));
        }
    }

    /// The last admin drops out, and another guest is there: it counts down from when they were last heard, and is over once. Red
    /// without the count.
    #[test]
    fn it_closes_after_the_last_admin_dropped_out() {
        let mut g = Game::with(&[ANA]);
        assert_eq!(g.to(0.0, 10.0, &[ANA, GUS]), [Say::Nothing]);
        let said = g.to(10.0, 45.0, &[GUS]);
        assert_eq!((said[0], said[1], said[2]), (Say::Nothing, Say::Closes(27), Say::Closes(26)));
        assert_eq!(said[said.len() - 3..], [Say::Closes(1), Say::Over(OwnEnd::NoAdmin), Say::Nothing]);
        assert_eq!(said.len(), 30, "once each: {said:?}");
    }

    /// They come back in time, by a new admission and before anything of their new game is heard. Red without their coming in counted.
    #[test]
    fn an_admin_who_comes_back_in_time_keeps_it_open() {
        let mut g = Game::with(&[ANA]);
        g.to(0.0, 10.0, &[ANA, GUS]);
        assert_eq!(g.to(10.0, 38.0, &[GUS]).last(), Some(&Say::Closes(2)));
        let admins = g.admins();
        let back = AgreeEvent::Returned { member: ANA, at: Frame(9), by: GUS, undone: false };
        g.of.events(&[back], &admins, at(38.0));
        assert_eq!(g.to(38.0, 41.0, &[GUS]), [Say::Nothing]);
        assert_eq!(g.to(41.0, 100.0, &[ANA, GUS]), [Say::Nothing]);
    }

    /// The last admin says goodbye: over at once when that is settled, alone or not, and not before. One of two: nothing. Red without
    /// the wait, and with a goodbye counted while another admin is there.
    #[test]
    fn it_closes_at_once_when_the_last_admin_leaves() {
        for company in [&[GUS][..], &[]] {
            let mut g = Game::with(&[ANA, BEA]);
            g.to(0.0, 10.0, &[ANA, BEA, GUS]);
            g.leaves(BEA, false, 10.0);
            assert_eq!(g.to(10.0, 60.0, &[ANA, GUS]), [Say::Nothing]);
            g.leaves(ANA, false, 60.0);
            assert_eq!(g.to(60.0, 61.0, company), [Say::Nothing], "not settled yet");
            g.settled_without = true;
            assert_eq!(g.at(61.0), Say::Over(OwnEnd::AdminLeft(ANA)));
            assert_eq!(g.at(61.1), Say::Nothing, "once");
        }
    }

    /// A goodbye that is undone is none. Ana drops out after Bea left: that isn't a goodbye of Bea's. Red with either kept.
    #[test]
    fn a_goodbye_that_wasn_t_the_last_ones_closes_nothing() {
        let mut g = Game::with(&[ANA, BEA]);
        g.to(0.0, 10.0, &[ANA, BEA, GUS]);
        g.leaves(BEA, false, 10.0);
        g.to(10.0, 20.0, &[ANA, GUS]);
        // However she went, it wasn't by a leave of hers.
        (g.admins, g.settled_without) = (vec![], true);
        assert_eq!(g.to(20.0, 24.0, &[GUS]).last(), Some(&Say::Closes(26)));
        let mut g = Game::with(&[ANA]);
        g.to(0.0, 10.0, &[ANA, GUS]);
        g.leaves(ANA, false, 10.0);
        g.of.events(&[AgreeEvent::Left { member: ANA, at: Frame(1), undone: true }], &[], at(10.0));
        g.settled_without = true;
        assert_eq!(g.at(10.1), Say::Nothing);
    }

    /// Whoever reaches nobody plays on, however long, and reads so after the same time. When another guest is reached, the count begins
    /// from there. Red with a count for whoever is alone, and with one that runs on from before.
    #[test]
    fn whoever_reaches_nobody_plays_on() {
        let mut g = Game::with(&[ANA]);
        g.to(0.0, 10.0, &[ANA, GUS]);
        assert_eq!(g.to(10.0, 500.0, &[]), [Say::Nothing, Say::Alone]);
        let said = g.to(500.0, 540.0, &[GUS]);
        assert_eq!((said[0], said.last()), (Say::Closes(30), Some(&Say::Nothing)));
        assert!(said.contains(&Say::Over(OwnEnd::NoAdmin)));
    }

    /// Two guests' counts end a moment apart: whoever is left then goes home too, for a goodbye was the last word that came. Red with
    /// whoever is left taken for alone.
    #[test]
    fn the_last_guest_goes_home_too() {
        let mut g = Game::with(&[ANA]);
        g.to(0.0, 10.0, &[ANA, GUS]);
        g.to(10.0, 35.0, &[GUS]);
        g.by_myself = true;
        let admins = g.admins();
        g.of.events(&[AgreeEvent::Left { member: GUS, at: Frame(1), undone: false }], &admins, at(35.0));
        let said = g.to(35.0, 45.0, &[]);
        assert_eq!(
            said,
            [5, 4, 3, 2, 1]
                .map(Say::Closes)
                .into_iter()
                .chain([Say::Over(OwnEnd::NoAdmin), Say::Nothing])
                .collect::<Vec<_>>()
        );
    }

    /// Somebody who crashed holds settling up for good. Then the last admin's goodbye counts after as long as the domain stays open, with
    /// company or without. Red with the wait for settling unlimited.
    #[test]
    fn a_goodbye_that_can_t_settle_counts_in_the_end() {
        for company in [&[GUS][..], &[]] {
            let mut g = Game::with(&[ANA]);
            g.to(0.0, 10.0, &[ANA, GUS]);
            g.leaves(ANA, false, 10.0);
            let said = g.to(10.0, 45.0, company);
            assert_eq!(said[said.len() - 2..], [Say::Over(OwnEnd::AdminLeft(ANA)), Say::Nothing], "{company:?}");
        }
    }

    /// Bea was an admin once, and leaves right after Ana, the last one. Red with everybody named who ever was one.
    #[test]
    fn the_one_named_was_the_last() {
        let mut g = Game::with(&[ANA, BEA]);
        g.to(0.0, 10.0, &[ANA, BEA, GUS]);
        g.admins = vec![ANA];
        g.to(10.0, 20.0, &[ANA, BEA, GUS]);
        g.leaves(ANA, false, 20.0);
        g.leaves(BEA, false, 20.1);
        g.settled_without = true;
        assert_eq!(g.at(20.1), Say::Over(OwnEnd::AdminLeft(ANA)));
    }

    /// This game stood still for longer than the domain stays open, and takes in another guest's word first. Red with the count reckoned
    /// through that.
    #[test]
    fn whoever_s_pc_slept_gets_the_whole_count() {
        let mut g = Game::with(&[ANA]);
        g.to(0.0, 10.0, &[ANA, GUS]);
        g.heard.insert(GUS, 100.0);
        assert_eq!(g.at(100.0), Say::Closes(30));
        g.heard.insert(ANA, 100.1);
        assert_eq!(g.at(100.1), Say::Nothing);
    }

    /// An admin's own game goes on alone, and somebody whom no admin was ever seen with isn't sent away.
    #[test]
    fn an_admin_alone_goes_on() {
        let mut of = LastAdmin::default();
        let bea = [(BEA, Some(at(0.0)))];
        let seen = |me_admin| Seen {
            me_admin,
            admins: &bea,
            others: &[(GUS, Some(HostTime(104_000_000_000)))],
            settled_without: false,
            stays_open: Duration::from_secs(30),
        };
        let nobody = Seen { admins: &[], settled_without: true, ..seen(false) };
        assert_eq!(of.tick(&nobody, at(0.0)), Say::Nothing);
        assert!((0..100).all(|t| of.tick(&seen(true), at(f64::from(t))) == Say::Nothing));
        // Made a guest, while the other admin has been away since the beginning: from there on it counts.
        assert_eq!(of.tick(&seen(false), at(101.0)), Say::Nothing);
        assert_eq!(of.tick(&seen(false), at(103.0)), Say::Closes(26));
    }

    #[test]
    fn what_the_player_reads() {
        let line = |s: u64| Say::Closes(s).line().expect("a line");
        assert!(line(30).contains("closes in 30 seconds") && line(1).contains("closes in 1 second unless"));
        assert_eq!(
            at_home(OwnEnd::NoAdmin, "Water Court").as_deref(),
            Some("Water Court closed because no admin was left.")
        );
        let ana = crate::leave::player(ANA);
        let left = at_home(OwnEnd::AdminLeft(ANA), "Water Court");
        assert_eq!(left, Some(format!("Water Court closed: {ana}, its last admin, left.")));
        assert_eq!(at_home(OwnEnd::Kicked, "Water Court"), None);
    }
}
