//! (Regions, step 4; `43-a-place-gets-its-real-state.md` 5 and 9) Real states of cells that this machine has and somebody else used without
//! them: before it says so in the session ([`pe_world::presence::Started::Here`]), a second machine has them too. Else whoever has the only one
//! could say so and leave, and the cell would never get it.
//!
//! - **It is offered to one after the other,** and whoever is offered it fetches it like any copy ([`super::copies`]) and says that they
//!   have got it. Alone, there is nobody to offer it to, and it is said at once.
//! - **It is said again until the world names it,** or until nobody lacks it any more. While a better one waits for an admin's yes, it
//!   is only kept, and offered if that is declined.
//! - **What somebody else offered is kept for them** for a while; once the world names it, as long as that does.

use pe_world::presence::Counts;

use super::copies::Which;
use super::*;

/// How long one who was offered a copy has time to fetch it, before the next one is offered it.
const FETCHES: Duration = Duration::from_secs(20);
/// How long one who didn't isn't offered it again.
const NOT_AGAIN: Duration = Duration::from_secs(60);
/// How long what was offered is kept, unless the world names it by then.
const KEEPS: Duration = Duration::from_secs(300);
/// How soon it is said again if the world hasn't heard of it.
const SAID_AGAIN: Duration = Duration::from_secs(10);
/// How many are offered at a time, and how many are said in one tick.
const AT_A_TIME: usize = 64;
const SAID_AT_ONCE: usize = 8;
/// The most that are kept for one other.
const MOST_KEPT: usize = 512;

/// Of what this machine has.
struct Mine {
    /// Up to this frame of the session it has what was done in the cell.
    shared: Frame,
    /// Who else has it.
    second: Option<MemberKey>,
    offered: Option<(MemberKey, HostTime)>,
    not: BTreeMap<MemberKey, HostTime>,
    said: Option<HostTime>,
    /// A better one waits ([`Counts::Later`]).
    waits: bool,
}

/// Of what another one has.
struct Kept {
    /// Whether they were told that it is here.
    told: bool,
    until: HostTime,
}

#[derive(Default)]
pub(super) struct Offers {
    mine: BTreeMap<Which, Mine>,
    kept: BTreeMap<(MemberKey, Which), Kept>,
}

impl Offers {
    pub fn is_idle(&self) -> bool {
        self.mine.is_empty() && self.kept.is_empty()
    }

    /// This machine has it.
    pub fn have(&mut self, which: Which, shared: Frame) {
        let new = || Mine { shared, second: None, offered: None, not: BTreeMap::new(), said: None, waits: false };
        self.mine.entry(which).or_insert_with(new);
    }

    /// `by` offers it. Whether it is taken.
    pub fn is_offered(&mut self, by: MemberKey, which: Which, now: HostTime) -> bool {
        let takes = self.kept.contains_key(&(by, which)) || self.kept.keys().filter(|k| k.0 == by).count() < MOST_KEPT;
        if takes {
            // Offered once more, they are told once more.
            self.kept.insert((by, which), Kept { told: false, until: now.plus(KEEPS) });
        }
        takes
    }

    /// `by` has got it from here.
    pub fn is_got(&mut self, by: MemberKey, which: &Which) {
        if let Some(m) = self.mine.get_mut(which).filter(|m| m.offered.is_some_and(|(to, _)| to == by)) {
            (m.second, m.offered) = (Some(by), None);
        }
    }

    /// Whether it has to stay here on their account.
    pub fn needs(&self, which: &Which) -> bool {
        self.mine.contains_key(which) || self.kept.keys().any(|(_, w)| w == which)
    }

    /// Who offered a copy of this cell.
    pub fn giver(&self, cell: &CellKey) -> Option<MemberKey> {
        self.kept.keys().find(|(_, (c, ..))| c == cell).map(|k| k.0)
    }

    /// Forgets those of this machine's own that never count, and what was kept for long enough.
    pub fn look(&mut self, counts: impl Fn(&Which) -> Counts, now: HostTime) {
        self.mine.retain(|w, m| {
            let counts = counts(w);
            m.waits = counts == Counts::Later;
            if m.waits {
                // Nobody keeps it for that long ([`KEEPS`]): once it counts, it's offered like a new one.
                (m.second, m.offered) = (None, None);
            }
            counts != Counts::Never
        });
        self.kept.retain(|_, k| now < k.until);
    }

    /// Those that are `here` by now, for whoever offered them to be told.
    pub fn arrived(&mut self, here: impl Fn(&Which) -> bool) -> BTreeMap<MemberKey, Vec<Which>> {
        let mut out: BTreeMap<MemberKey, Vec<Which>> = BTreeMap::new();
        for ((by, w), k) in self.kept.iter_mut().filter(|((_, w), k)| !k.told && here(w)) {
            k.told = true;
            out.entry(*by).or_default().push(*w);
        }
        out
    }

    /// What is to be offered now, and to whom.
    pub fn offer(&mut self, linked: &[MemberKey], now: HostTime) -> BTreeMap<MemberKey, Vec<Which>> {
        let mut out: BTreeMap<MemberKey, Vec<Which>> = BTreeMap::new();
        for m in self.mine.values_mut() {
            m.second = m.second.filter(|k| linked.contains(k));
            m.not.retain(|_, until| now < *until);
            if let Some((to, _)) = m.offered.take_if(|(to, at)| !linked.contains(to) || now >= at.plus(FETCHES)) {
                m.not.insert(to, now.plus(NOT_AGAIN));
            }
        }
        let mut under_way = self.mine.values().filter(|m| m.offered.is_some()).count();
        for (w, m) in self.mine.iter_mut().filter(|(_, m)| !m.waits && m.second.is_none() && m.offered.is_none()) {
            if under_way >= AT_A_TIME {
                break;
            }
            let Some(to) = linked.iter().copied().find(|k| !m.not.contains_key(k)) else { continue };
            m.offered = Some((to, now));
            under_way += 1;
            out.entry(to).or_default().push(*w);
        }
        out
    }

    /// Those to be said now, each with up to where it has the session's history.
    pub fn say(&mut self, linked: &[MemberKey], now: HostTime) -> Vec<(Which, Frame)> {
        let has = |m: &Mine| m.second.is_some() || linked.is_empty();
        let due = |m: &Mine| !m.waits && has(m) && m.said.is_none_or(|at| now >= at.plus(SAID_AGAIN));
        let these = self.mine.iter_mut().filter(|(_, m)| due(m)).take(SAID_AT_ONCE);
        these
            .map(|(w, m)| {
                m.said = Some(now);
                (*w, m.shared)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: MemberKey = MemberKey([1; 32]);
    const B: MemberKey = MemberKey([2; 32]);

    fn at(secs: u64) -> HostTime {
        HostTime(secs as i64 * 1_000_000_000)
    }

    fn which(x: i128) -> Which {
        (CellKey { level: 0, c: [x, 0, 0] }, Copied { hash: Hash([7; 32]), step: 5 }, Hash([8; 32]))
    }

    /// Nothing is said before somebody else has it, and it is offered to one after the other. If the second one leaves, it is
    /// offered again before it is said again. Red with it said as soon as it is offered.
    #[test]
    fn a_second_one_has_it_before_it_is_said() {
        let (mut o, w) = (Offers::default(), which(1));
        o.have(w, Frame(90));
        let to = |k: MemberKey| BTreeMap::from([(k, vec![w])]);
        assert_eq!((o.offer(&[A, B], at(0)), o.say(&[A, B], at(0))), (to(A), vec![]));
        assert!(o.offer(&[A, B], at(19)).is_empty());
        assert_eq!(o.offer(&[A, B], at(20)), to(B), "the first one didn't fetch it");
        o.is_got(A, &w);
        assert_eq!(o.say(&[A, B], at(21)), [], "whoever wasn't offered it hasn't got it from here");
        o.is_got(B, &w);
        assert_eq!(o.say(&[A, B], at(21)), [(w, Frame(90))]);
        assert_eq!((o.say(&[A, B], at(30)), o.say(&[A, B], at(31))), (vec![], vec![(w, Frame(90))]));
        assert!(o.offer(&[A], at(32)).is_empty(), "a minute");
        assert_eq!((o.offer(&[A], at(80)), o.say(&[A], at(80))), (to(A), vec![]));
        assert!(o.offer(&[], at(81)).is_empty());
        assert_eq!(o.say(&[], at(81)), [(w, Frame(90))], "nobody else is here");
        o.look(|_| Counts::Never, at(82));
        assert!(o.is_idle());
    }

    /// One that is older than somebody else's which waits for a yes is kept and nobody hears of it, and once that is declined it is offered and
    /// said, also if a second one had it before: they may have let it go since. Red with it forgotten, with it said meanwhile, and with the
    /// second one still counted.
    #[test]
    fn an_older_one_waits_for_what_becomes_of_the_newer() {
        let (mut o, w) = (Offers::default(), which(1));
        o.have(w, Frame(90));
        o.look(|_| Counts::Later, at(0));
        assert!(o.offer(&[A], at(0)).is_empty() && o.say(&[], at(0)).is_empty() && o.needs(&w));
        o.look(|_| Counts::Now, at(1));
        assert_eq!(o.offer(&[A], at(1)), [(A, vec![w])].into());
        o.is_got(A, &w);
        assert_eq!(o.say(&[A], at(1)), [(w, Frame(90))]);
        o.look(|_| Counts::Later, at(2));
        o.look(|_| Counts::Now, at(600));
        assert_eq!((o.say(&[A], at(600)), o.offer(&[A], at(600))), (vec![], [(A, vec![w])].into()));
        o.is_got(A, &w);
        assert_eq!(o.say(&[A], at(601)), [(w, Frame(90))]);
        o.look(|_| Counts::Never, at(602));
        assert!(o.is_idle(), "the newer one went in");
    }

    /// What somebody offers is kept for them, they are told once it is here, and again if they offer it again. It goes after a while.
    #[test]
    fn what_is_offered_is_kept_and_told_of() {
        let (mut o, w) = (Offers::default(), which(1));
        assert!(o.is_offered(A, w, at(0)) && o.needs(&w) && !o.needs(&which(2)));
        assert_eq!((o.giver(&w.0), o.giver(&which(2).0)), (Some(A), None));
        assert!(o.arrived(|_| false).is_empty());
        assert_eq!(o.arrived(|_| true), [(A, vec![w])].into());
        assert!(o.arrived(|_| true).is_empty());
        o.is_offered(A, w, at(100));
        assert_eq!(o.arrived(|_| true), [(A, vec![w])].into());
        for x in 2..600 {
            o.is_offered(A, which(x), at(100));
        }
        assert_eq!(o.kept.len(), MOST_KEPT);
        assert!(o.is_offered(B, which(600), at(100)), "the others' are counted by themselves");
        o.look(|_| Counts::Now, at(399));
        assert!(o.needs(&w));
        o.look(|_| Counts::Now, at(400));
        assert!(o.is_idle());
    }
}
