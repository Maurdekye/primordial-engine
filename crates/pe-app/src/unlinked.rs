//! Who here may lose touch with the others if this player leaves now, so that the menu asks before it
//! (@ticket:primordial-engine/a-player-back-from-a-long-dropout-never-settles-a; @coordinator-opus, @engine-architect).
//!
//! The last player who knows everybody holds the others together while somebody comes back from a dropout. Five signs of it,
//! and each counts:
//! - **A player reports that their world lacks a part** (`pe_diverge::Holds::reporters`). It starts within about a second of
//!   the return, and may end before that player and somebody who came in meanwhile have a link.
//! - **This member passes one player's messages on to another** (`Agreement::passes_messages_on`): the two don't hear each
//!   other directly. On ordinary lines that happens for some seconds now and then between two who are well connected, so it
//!   counts soon only for two who haven't been connected yet since one of them came in or came back ([`Pair`];
//!   @engine-architect's rule, after @harness-eng's ten minutes in which one player would have been asked for 46 s). It
//!   doesn't count while somebody else here is connected with both: they would pass the messages on instead.
//! - **This player has just come back,** from a dropout in which every link was gone, and nobody here has yet what they did
//!   meanwhile (`Agreement::holders_of_mine`). One other player who has it is enough: theirs is the question then, since the
//!   others report that they lack it.
//! - **Somebody is cut off, and only this member knows both them and somebody here** who came in meanwhile: whoever is cut
//!   off would find nobody they know. It counts from [`CUT_OFF_S`] of silence on, so that it doesn't come and go on a bad
//!   line, and for [`WAITED_S`]. That end is a choice and no limit: a game that stays open can come back after any time, but
//!   by then a crash is more likely, and a question that stands all evening is no longer read. Whoever is said to have
//!   dropped counts by this sign alone: their last report, and messages passed on to them, can stand for as long as they are
//!   a member.
//! - **Somebody is still loading the domain, and nobody else here has all of it**: their join ends with this player
//!   (@engine-architect, @diverge-eng). They lose more than touch, so the menu says that instead ([`Unlinked::loading`]).
//!
//! Neither can somebody who is still loading go on once the last player who has all of the world leaves: they are in, but only
//! with what lies around them ([`crate::entering`]), and the rest is nowhere else (regions, step 2; @engine-architect).
//!
//! It only informs. A second press of the same button always leaves, and nothing here waits for anybody.

use std::collections::{BTreeMap, BTreeSet};

use pe_seams::{ChainId, HostTime, MemberKey};

/// Messages passed on between two who haven't been connected yet count after this long, seconds.
pub const NOT_YET_S: f64 = 5.0;
/// Between two who have been, after this long: they may have lost each other for good while both still reach this member.
pub const LOST_S: f64 = 60.0;
/// Two count as connected once nothing was passed on between them for this long. After a return the request to pass
/// messages on can come about 10 s late (pe-agree's `RELAY_AVOID_NS`).
pub const CONNECTED_S: f64 = 20.0;

/// Somebody cut off counts from this long after they were said to have dropped, seconds, and until this long after.
pub const CUT_OFF_S: f64 = 10.0;
pub const WAITED_S: f64 = 600.0;

/// The pairs are looked at this often, seconds: every time above is far longer, and the pairs grow with the square of the
/// players (@chunks-reviewer).
pub const LOOK_S: f64 = 0.25;

/// Whom, or what, it would cut off from the others if this player left now.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Unlinked {
    /// Those here who aren't connected with everybody yet, in the keys' order.
    pub who: Vec<MemberKey>,
    /// Those cut off now who may not find the others again.
    pub cut_off: Vec<MemberKey>,
    /// Those who are still loading the domain, and can get the rest only from this player. They aren't in `who` too.
    pub loading: Vec<MemberKey>,
    /// They load only what is near them, as everybody has it (a domain with a range): nobody here has all of it.
    pub by_place: bool,
    /// What this player did while they were cut off themselves hasn't reached anybody here.
    pub own: bool,
}

impl Unlinked {
    pub fn is_none(&self) -> bool {
        *self == Unlinked::default()
    }

    /// With those of another domain that would be left too.
    pub fn and(mut self, other: Unlinked) -> Unlinked {
        self.own |= other.own;
        self.by_place |= other.by_place;
        let lists =
            [(&mut self.who, other.who), (&mut self.cut_off, other.cut_off), (&mut self.loading, other.loading)];
        for (mine, theirs) in lists {
            mine.extend(theirs);
            mine.sort_unstable();
            mine.dedup();
        }
        self
    }
}

/// Two of the others, as this member sees them.
#[derive(Default)]
struct Pair {
    /// They were connected at some time since both came in, also before a dropout.
    ever: bool,
    /// They have been connected since both came in and their links to this member last came up.
    connected: bool,
    /// Since when messages are passed on between them, or since when none are while both have a link here.
    passing: Option<HostTime>,
    quiet: Option<HostTime>,
}

impl Pair {
    /// Whether they may lose touch without this member. `linked`: both have a link here.
    fn look(&mut self, passing: bool, linked: bool, now: HostTime) -> bool {
        let long = |since: &mut Option<HostTime>, s: f64| now.secs_since(*since.get_or_insert(now)) >= s;
        if !linked {
            (self.connected, self.quiet) = (false, None);
        }
        if passing {
            self.quiet = None;
            return long(&mut self.passing, if self.connected { LOST_S } else { NOT_YET_S });
        }
        self.passing = None;
        self.connected |= linked && long(&mut self.quiet, CONNECTED_S);
        self.ever |= self.connected;
        false
    }
}

/// What one look goes by.
pub struct Seen<'a> {
    /// Who reports that their world lacks a part.
    pub reporters: BTreeSet<MemberKey>,
    /// Whose messages are passed on to whom, by this member; and who says to have no link to whom ([`crate::through`]), whoever passes theirs on.
    pub passed_on: &'a [(MemberKey, MemberKey)],
    /// This player's own world is all here: not while they join.
    pub whole: bool,
    /// Everybody has only what is near them of this domain.
    pub by_place: bool,
    /// Who hasn't signed anything since they were let in (`Joining::unsigned`).
    pub loading: BTreeSet<MemberKey>,
    pub present: &'a [MemberKey],
    /// Those with a link to this member now.
    pub linked: &'a [MemberKey],
    /// Who is said to have dropped, and when.
    pub dropped: &'a BTreeMap<MemberKey, HostTime>,
    pub me: Option<MemberKey>,
    /// This member's own chain and its newest action.
    pub head: Option<(ChainId, u64)>,
    /// Whether somebody who is here has this member's chain up to an action.
    pub held: &'a dyn Fn(ChainId, u64) -> bool,
}

/// The watch over one domain, called once a tick. It goes over the pairs of players every [`LOOK_S`], never over the world.
#[derive(Default)]
pub struct Watch {
    pairs: BTreeMap<(MemberKey, MemberKey), Pair>,
    /// When the pairs were last looked at.
    looked: Option<HostTime>,
    /// Who has had a link here since they, or this player, came in.
    met: BTreeSet<MemberKey>,
    /// Somebody else had a link here before every link was gone, or has one.
    had_link: bool,
    /// This member's newest action while every link was gone, from then until somebody else has it. It is taken before a
    /// link comes back: whoever was away for long starts a new chain with the first message they hear.
    mine: Option<(ChainId, u64)>,
    /// What was said last, and by which sign each was named: their own report, messages passed on.
    named: BTreeMap<MemberKey, (bool, bool)>,
    said: Unlinked,
    /// The log's line since the last look, if who is named or why has changed.
    pub news: Option<String>,
}

impl Watch {
    /// Who may lose touch if this player leaves now.
    pub fn look(&mut self, seen: &Seen<'_>, now: HostTime) -> Unlinked {
        let mut others: Vec<MemberKey> = seen.present.iter().copied().filter(|k| Some(*k) != seen.me).collect();
        others.sort();
        let own = self.own(&others, seen);
        if self.looked.is_some_and(|at| now.secs_since(at) < LOOK_S) {
            let next = Unlinked { own, ..self.said.clone() };
            if next != self.said {
                self.news = Some(line(&self.named, &next));
                self.said = next.clone();
            }
            return next;
        }
        self.looked = Some(now);
        self.met.extend(seen.linked);
        self.met.retain(|k| others.contains(k));
        // Somebody who left and comes in again starts anew.
        self.pairs.retain(|(a, b), _| others.contains(a) && others.contains(b));
        let on = |k: &MemberKey| !seen.dropped.contains_key(k);
        let mut due = Vec::new();
        for (i, a) in others.iter().enumerate() {
            for b in &others[i + 1..] {
                let passing = on(a) && on(b) && seen.passed_on.iter().any(|p| *p == (*a, *b) || *p == (*b, *a));
                let linked = seen.linked.contains(a) && seen.linked.contains(b);
                if self.pairs.entry((*a, *b)).or_default().look(passing, linked, now) {
                    due.push((*a, *b));
                }
            }
        }
        // Somebody else who is connected with both would pass their messages on.
        let connected = |a: MemberKey, b: MemberKey| self.pair(a, b).is_some_and(|p| p.connected);
        due.retain(|(a, b)| !others.iter().any(|d| on(d) && connected(*a, *d) && connected(*d, *b)));
        let passed: BTreeSet<MemberKey> = due.into_iter().flat_map(|(a, b)| [a, b]).collect();
        let named: BTreeMap<MemberKey, (bool, bool)> = (others.iter().filter(|k| on(k)))
            .map(|k| (*k, (seen.reporters.contains(k), passed.contains(k))))
            .filter(|(_, (reports, passed))| *reports || *passed)
            .collect();
        let loading = left_loading(&others, seen);
        let next = Unlinked {
            who: named.keys().copied().filter(|k| !loading.contains(k)).collect(),
            cut_off: self.cut_off(&others, seen, now),
            by_place: seen.by_place && !loading.is_empty(),
            loading,
            own,
        };
        if named != self.named || next != self.said {
            self.news = Some(line(&named, &next));
            (self.named, self.said) = (named, next.clone());
        }
        next
    }

    fn pair(&self, a: MemberKey, b: MemberKey) -> Option<&Pair> {
        self.pairs.get(&(a.min(b), a.max(b)))
    }

    /// Whether what this player did while every link was gone still is nowhere else.
    fn own(&mut self, others: &[MemberKey], seen: &Seen<'_>) -> bool {
        if !others.iter().any(|k| seen.linked.contains(k)) {
            self.had_link &= !others.is_empty();
            self.mine = seen.head.filter(|_| self.had_link);
            return false;
        }
        self.had_link = true;
        self.mine = self.mine.filter(|(chain, seq)| !(seen.held)(*chain, *seq));
        self.mine.is_some()
    }

    /// Those cut off whom somebody here has never been connected with, and nobody else here knows both. Only those this
    /// player has been linked with: whoever came in after the dropout knows them no better.
    fn cut_off(&self, others: &[MemberKey], seen: &Seen<'_>, now: HostTime) -> Vec<MemberKey> {
        let ever = |a: MemberKey, b: MemberKey| self.pair(a, b).is_some_and(|p| p.ever);
        let here: Vec<MemberKey> = others.iter().copied().filter(|k| seen.linked.contains(k)).collect();
        let alone = |c: MemberKey| {
            // Somebody else here who was connected with them, and is with the one they don't know.
            let between = |x: MemberKey| here.iter().any(|d| *d != x && ever(c, *d) && ever(*d, x));
            here.iter().any(|x| !ever(c, *x) && !between(*x))
        };
        let long = |k: &MemberKey| seen.dropped.get(k).map(|at| now.secs_since(*at));
        let due = |k: &MemberKey| long(k).is_some_and(|s| (CUT_OFF_S..WAITED_S).contains(&s));
        others.iter().copied().filter(|k| !here.contains(k) && self.met.contains(k) && due(k) && alone(*k)).collect()
    }
}

/// Those here who are still loading, if nobody but this player has all of the world.
fn left_loading(others: &[MemberKey], seen: &Seen<'_>) -> Vec<MemberKey> {
    if !seen.whole {
        return Vec::new();
    }
    let here: Vec<MemberKey> = others.iter().copied().filter(|k| seen.linked.contains(k)).collect();
    if here.iter().all(|k| seen.loading.contains(k)) { here } else { Vec::new() }
}

/// The log's line, to count from how often the question would come up, and why.
fn line(named: &BTreeMap<MemberKey, (bool, bool)>, all: &Unlinked) -> String {
    let why = |(k, (reports, passed)): (&MemberKey, &(bool, bool))| {
        let why = match (reports, passed) {
            (true, true) => "reports a part missing, messages passed on",
            (true, false) => "reports a part missing",
            _ => "messages passed on",
        };
        format!("{} ({why})", crate::leave::player(*k))
    };
    if all.is_none() {
        return "leaving: everybody is connected".into();
    }
    let cut_off =
        all.cut_off.iter().map(|k| format!("{} (cut off, and knows nobody else here)", crate::leave::player(*k)));
    let loading =
        all.loading.iter().map(|k| format!("{} (still loads, from this player only)", crate::leave::player(*k)));
    let own = all.own.then(|| "this player's own actions aren't with anybody yet".to_string());
    format!(
        "leaving would ask first: {}",
        named.iter().map(why).chain(cut_off).chain(loading).chain(own).collect::<Vec<_>>().join(", ")
    )
}

/// What the menu says before the player leaves; `None` if it would cut nobody off. True of either sign, so it needn't
/// change while it is read.
pub fn warning(u: &Unlinked) -> Option<String> {
    let own = u.own.then(|| {
        "What you did while you were cut off hasn't reached the others yet. If you leave now, they may never get it."
            .to_string()
    });
    let who = named(&u.who).map(|(names, are, they)| {
        format!(
            "{names} {are} fully connected yet. If you leave now, {they} may lose touch with others or miss some of \
             what happened."
        )
    });
    let cut_off = named(&u.cut_off).map(|(names, are, _)| {
        let are = if are == "isn't" { "is" } else { "are" };
        format!("{names} {are} cut off and may not find the others again if you leave now.")
    });
    let loading = named(&u.loading).map(|(names, are, they)| {
        let are = if are == "isn't" { "is" } else { "are" };
        let why = if u.by_place { "nobody else here has what they need" } else { "only you have all of it" };
        format!("{names} {are} still loading the domain, and {why}. If you leave now, {they} can't stay in it.")
    });
    let all: Vec<String> = own.into_iter().chain(loading).chain(who).chain(cut_off).collect();
    (!all.is_empty()).then(|| all.join(" "))
}

/// `who` at the beginning of a sentence, at most two by name, with "isn't" or "aren't" and what to call them after that.
fn named(who: &[MemberKey]) -> Option<(String, &'static str, String)> {
    let name = |k: &MemberKey| crate::leave::player(*k);
    let (names, are, they) = match who {
        [] => return None,
        [a] => (name(a), "isn't", name(a)),
        [a, b] => (format!("{} and {}", name(a), name(b)), "aren't", "they".into()),
        [a, b, ..] => (format!("{}, {} and others", name(a), name(b)), "aren't", "they".into()),
    };
    Some((crate::leave::capitalized(names), are, they))
}

/// Tests: those here who aren't connected yet, and nothing else.
#[cfg(test)]
impl From<Vec<MemberKey>> for Unlinked {
    fn from(who: Vec<MemberKey>) -> Unlinked {
        Unlinked { who, ..Default::default() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: MemberKey = MemberKey([1; 32]);
    const C: MemberKey = MemberKey([2; 32]);
    const X: MemberKey = MemberKey([3; 32]);

    /// One look a second from `from` to `to`, all three here with a link each: who was named at each.
    fn seconds(
        w: &mut Watch,
        span: std::ops::Range<i64>,
        reports: &[MemberKey],
        passed: impl Fn(i64) -> bool,
        linked: &[MemberKey],
    ) -> Vec<Vec<MemberKey>> {
        let none = BTreeMap::new();
        let look = |s: i64| {
            let on = if passed(s) { vec![(C, X)] } else { Vec::new() };
            let reporters = reports.iter().copied().collect();
            let seen = Seen { reporters, passed_on: &on, linked, ..plain(&none) };
            w.look(&seen, HostTime(s * 1_000_000_000)).who
        };
        span.map(look).collect()
    }

    const ALL: [MemberKey; 3] = [ME, C, X];

    /// Everybody here and linked, and nothing else to see.
    fn plain(dropped: &BTreeMap<MemberKey, HostTime>) -> Seen<'_> {
        Seen {
            reporters: BTreeSet::new(),
            passed_on: &[],
            whole: true,
            by_place: false,
            loading: BTreeSet::new(),
            present: &ALL,
            linked: &ALL,
            dropped,
            me: Some(ME),
            head: None,
            held: &|_, _| true,
        }
    }

    /// Two who are connected, with messages passed on for 11 s several times, as on ordinary lines: no question. For more
    /// than a minute: it comes, and goes with it.
    /// Red: with 5 s for every pair, one player was asked for 46 s in ten ordinary minutes.
    #[test]
    fn a_connected_pair_raises_a_question_only_after_a_minute() {
        let mut w = Watch::default();
        let asked = seconds(&mut w, 0..21, &[], |_| false, &ALL);
        assert!(asked.iter().all(Vec::is_empty));
        let asked = seconds(&mut w, 21..200, &[], |s| s % 25 < 11, &ALL);
        assert!(asked.iter().all(Vec::is_empty), "{asked:?}");
        let asked = seconds(&mut w, 200..290, &[], |s| s >= 210, &ALL);
        let first = asked.iter().position(|a| !a.is_empty()).expect("lost each other");
        assert_eq!((first, &asked[first]), (70, &vec![C, X]), "a minute after it began");
        assert_eq!(seconds(&mut w, 290..291, &[], |_| false, &ALL), [vec![]]);
    }

    /// C comes back from a dropout, and the request to pass messages on comes only 10 s later. The question comes, though
    /// the two were connected before, and stays until they are again.
    /// Red: a pair that stays connected through the dropout is asked about a minute late; so is one that counts as connected
    /// at once.
    #[test]
    fn after_a_return_the_question_stands_until_the_two_are_connected() {
        let mut w = Watch::default();
        seconds(&mut w, 0..30, &[], |_| false, &ALL);
        seconds(&mut w, 30..60, &[], |_| false, &[ME, X]);
        let asked = seconds(&mut w, 60..120, &[], |s| s >= 70, &ALL);
        let first = asked.iter().position(|a| !a.is_empty()).expect("asked");
        assert_eq!(first, 15, "5 s after the request");
        assert!(asked[first..].iter().all(|a| *a == [C, X]));
        // Somebody who left and came in again starts anew too.
        seconds(&mut w, 120..150, &[], |_| false, &ALL);
        let none = BTreeMap::new();
        let gone = Seen { present: &[ME, X], ..plain(&none) };
        assert!(w.look(&gone, HostTime(150_000_000_000)).is_none());
        let asked = seconds(&mut w, 151..160, &[], |_| true, &ALL);
        assert_eq!(asked.iter().position(|a| !a.is_empty()), Some(5));
    }

    /// C crashes while messages are passed on to them and after they reported a part missing. Both signs stay for as long as C
    /// is a member, and neither counts once C is said to have dropped.
    /// Red: either one counted all the same, for the rest of the evening.
    #[test]
    fn who_crashed_is_named_by_neither_sign() {
        let dropped = BTreeMap::from([(C, HostTime(0))]);
        let stale = |reporters: &[MemberKey], passed_on: &[(MemberKey, MemberKey)], dropped| {
            let mut w = Watch::default();
            let reporters: BTreeSet<MemberKey> = reporters.iter().copied().collect();
            let look = |s: i64| {
                let seen = Seen { reporters: reporters.clone(), passed_on, linked: &[ME, X], ..plain(dropped) };
                w.look(&seen, HostTime(s * 1_000_000_000)).who
            };
            (0..900).map(look).filter(|who| !who.is_empty()).count()
        };
        let none = BTreeMap::new();
        assert!(stale(&[C], &[], &none) > 0 && stale(&[], &[(X, C)], &none) > 0, "until then they count");
        assert_eq!((stale(&[C], &[], &dropped), stale(&[], &[(X, C)], &dropped)), (0, 0));
    }

    /// C and X never reach each other directly. With D here, who is connected with both, nobody would lose anything by this
    /// player's leaving: D passes the messages on then.
    /// Red: whoever happens to pass them on is asked all evening.
    #[test]
    fn a_pair_somebody_else_could_pass_on_for_raises_no_question() {
        const D: MemberKey = MemberKey([4; 32]);
        let none = BTreeMap::new();
        for (all, expected) in [(&[ME, C, X][..], 5..600), (&[ME, C, X, D][..], 5..20)] {
            let mut w = Watch::default();
            let mut asked = |s: &i64| {
                let seen = Seen { passed_on: &[(C, X)], present: all, linked: all, ..plain(&none) };
                !w.look(&seen, HostTime(*s * 1_000_000_000)).is_none()
            };
            // D and each of the two count as connected from 20 s on; until then only this player holds them together.
            assert_eq!((0..600).filter(|s| asked(s)).collect::<Vec<i64>>(), expected.collect::<Vec<_>>());
        }
    }

    /// The report counts at once and by itself. Neither this player nor somebody who has left is named.
    #[test]
    fn a_report_names_only_others_who_are_here() {
        let mut w = Watch::default();
        assert_eq!(seconds(&mut w, 0..1, &[C], |_| false, &ALL), [[C]]);
        let none = BTreeMap::new();
        let seen = Seen { reporters: ALL.into(), passed_on: &[(X, C)], present: &[ME, C], ..plain(&none) };
        assert_eq!(Watch::default().look(&seen, HostTime(0)).who, [C]);
    }

    /// This player comes back from a dropout in which every link was gone: the question comes with the first link, and goes
    /// once somebody here has their newest action from then. One lost link of two is nothing, and so is coming in for the
    /// first time or being alone.
    /// After a long one the first message heard starts a new chain, which everybody has at once.
    /// Red: asked of the heads others show, which never name one's own actions, it never goes; with the head as it is once a
    /// link is back, it never comes.
    #[test]
    fn whoever_comes_back_is_asked_until_somebody_has_what_they_did() {
        let (none, [old, new]) = (BTreeMap::new(), [7, 8].map(|b| ChainId(pe_seams::Hash([b; 32]))));
        // How far somebody else has the old chain. The new one they have at once.
        let there = std::cell::Cell::new(0);
        let held = |c: ChainId, seq: u64| c == new || there.get() >= seq;
        let mut w = Watch::default();
        let mut own = |linked: &[MemberKey], present: &[MemberKey], head: (ChainId, u64), s: i64| {
            let seen = Seen { linked, present, head: Some(head), held: &held, ..plain(&none) };
            w.look(&seen, HostTime(s * 1_000_000_000)).own
        };
        assert!(!own(&[], &ALL, (old, 3), 0) && !own(&ALL, &ALL, (old, 4), 1), "coming in");
        there.set(4);
        assert!(!own(&[X], &ALL, (old, 5), 2) && !own(&ALL, &ALL, (old, 6), 3), "one link of two");
        assert!(!own(&[], &ALL, (old, 20), 4) && !own(&[], &ALL, (old, 40), 5), "cut off: nobody is here to leave");
        assert!(own(&[C], &ALL, (new, 1), 6) && own(&ALL, &ALL, (new, 5), 7), "back, on a new chain");
        there.set(39);
        assert!(own(&ALL, &ALL, (new, 10), 8), "not all of it");
        there.set(40);
        assert!(!own(&ALL, &ALL, (new, 20), 9) && !own(&ALL, &ALL, (new, 30), 10), "what came after is ordinary play");
        assert!(!own(&[], &[ME], (new, 40), 11) && !own(&ALL, &ALL, (old, 90), 12), "alone, and somebody comes in");
    }

    /// The pairs are looked at four times a second, and this player's own work at every tick.
    #[test]
    fn the_pairs_wait_for_a_quarter_second_and_one_s_own_work_doesn_t() {
        let (none, chain) = (BTreeMap::new(), ChainId(pe_seams::Hash([7; 32])));
        let mut w = Watch::default();
        let mut look = |ms: i64, linked: &[MemberKey], reports: &[MemberKey]| {
            let reporters = reports.iter().copied().collect();
            let seen = Seen { linked, reporters, head: Some((chain, 9)), held: &|_, _| false, ..plain(&none) };
            let u = w.look(&seen, HostTime(ms * 1_000_000));
            (u.who, u.own)
        };
        assert_eq!(look(0, &ALL, &[]), (vec![], false));
        assert_eq!(look(100, &[], &[C]), (vec![], false), "not looked at yet");
        assert_eq!(look(120, &ALL, &[C]), (vec![], true), "back within the quarter second");
        assert_eq!(look(250, &ALL, &[C]), (vec![C], true));
        assert_eq!(look(300, &ALL, &[]), (vec![C], true), "stays until the next look");
    }

    /// C is cut off, and X came in meanwhile. While only this member knows both, leaving would lose C the others: asked from
    /// ten seconds on, and no longer after ten minutes. With D here, who was connected with both, nothing is lost.
    /// Red: without D in the rule it asks all the same; without its end it stands for the rest of the evening.
    #[test]
    fn who_is_cut_off_and_knows_nobody_else_here_is_named() {
        const D: MemberKey = MemberKey([4; 32]);
        for with_d in [false, true] {
            let mut w = Watch::default();
            let before: &[MemberKey] = if with_d { &[ME, C, D] } else { &[ME, C] };
            let after: &[MemberKey] = if with_d { &[ME, X, C, D] } else { &[ME, X, C] };
            let up: Vec<MemberKey> = after.iter().copied().filter(|k| *k != C).collect();
            let at = |s: i64| HostTime(s * 1_000_000_000);
            let none = BTreeMap::new();
            for s in 0..30 {
                assert!(w.look(&Seen { present: before, linked: before, ..plain(&none) }, at(s)).is_none());
            }
            let dropped = BTreeMap::from([(C, at(30))]);
            let mut look = |s: i64| w.look(&Seen { present: after, linked: &up, ..plain(&dropped) }, at(s)).cut_off;
            let asked: Vec<i64> = (30..700).filter(|s| !look(*s).is_empty()).collect();
            // D and X count as connected 20 s after X came in, and until then only this member holds them together.
            let expected: Vec<i64> = if with_d { (40..50).collect() } else { (40..630).collect() };
            assert_eq!(asked, expected, "with D: {with_d}");
        }
    }

    /// Whoever is still loading is named by the last player who has all of the domain, and only there; somebody who is cut
    /// off can't give them the rest. They aren't named as not connected too.
    /// Red: with the giver not asked; with X asked for though X has it all.
    #[test]
    fn whoever_is_still_loading_is_named_by_the_last_who_has_it_all() {
        let none = BTreeMap::new();
        let look = |loading: &[MemberKey], linked: &[MemberKey], reports: &[MemberKey]| {
            let (loading, reporters) = (loading.iter().copied().collect(), reports.iter().copied().collect());
            let u = Watch::default().look(&Seen { loading, linked, reporters, ..plain(&none) }, HostTime(0));
            (u.loading, u.who)
        };
        assert_eq!(look(&[C], &ALL, &[]), (vec![], vec![]), "X has it all");
        assert_eq!(look(&[C, X], &ALL, &[]), (vec![C, X], vec![]));
        assert_eq!(look(&[C], &[ME, C], &[]), (vec![C], vec![]), "X is cut off");
        assert_eq!(look(&[C], &[ME, C], &[C]), (vec![C], vec![]), "named once");
        assert_eq!(look(&[], &ALL, &[]), (vec![], vec![]));
        assert_eq!(look(&[C], &[ME], &[]), (vec![], vec![]), "nobody is here to lose it");
        let seen = Seen { loading: [C, X].into(), whole: false, ..plain(&none) };
        assert!(Watch::default().look(&seen, HostTime(0)).is_none(), "this player hasn't all of it either");
    }

    /// This player came in after C dropped, and never had a link to them. C and D have long known each other, but not here.
    /// Red: asked for ten minutes about somebody this player doesn't know either.
    #[test]
    fn a_newcomer_isn_t_asked_about_somebody_cut_off_before() {
        let dropped = BTreeMap::from([(C, HostTime(0))]);
        let mut w = Watch::default();
        let seen = || Seen { linked: &[ME, X], ..plain(&dropped) };
        assert!((0..700).all(|s| w.look(&seen(), HostTime(s * 1_000_000_000)).is_none()));
    }

    /// The log says who and why at each change, and nothing in between.
    #[test]
    fn the_log_says_who_and_why_at_each_change() {
        let mut w = Watch::default();
        let mut news = |s: i64, reports: &[MemberKey], on: bool| {
            seconds(&mut w, s..s + 1, reports, |_| on, &ALL);
            w.news.take()
        };
        let [c, x] = [C, X].map(crate::leave::player);
        assert_eq!(news(0, &[], false), None);
        assert_eq!(news(1, &[C], true), Some(format!("leaving would ask first: {c} (reports a part missing)")));
        assert_eq!(news(2, &[C], true), None);
        let both = format!("{c} (reports a part missing, messages passed on), {x} (messages passed on)");
        assert_eq!(news(6, &[C], true), Some(format!("leaving would ask first: {both}")));
        assert_eq!(news(9, &[], false), Some("leaving: everybody is connected".into()));
    }

    /// One sentence, with at most two names.
    #[test]
    fn the_warning_names_two_at_most() {
        let [c, x] = [C, X].map(crate::leave::player);
        let first = |s: String| crate::leave::capitalized(s);
        assert_eq!(warning(&Unlinked::default()), None);
        let says = |who: &[MemberKey]| warning(&who.to_vec().into()).unwrap();
        let one = format!("{} isn't fully connected yet. If you leave now, {c} may lose", first(c.clone()));
        assert!(says(&[C]).starts_with(&one), "{}", says(&[C]));
        assert!(says(&[C, X]).starts_with(&first(format!("{c} and {x} aren't fully connected"))));
        let many = says(&[C, X, ME]);
        assert!(many.starts_with(&first(format!("{c}, {x} and others aren't fully connected"))), "{many}");
        let cut = warning(&Unlinked { cut_off: vec![C], ..Default::default() }).unwrap();
        assert_eq!(cut, format!("{} is cut off and may not find the others again if you leave now.", first(c.clone())));
        let loads = warning(&Unlinked { loading: vec![C], ..Default::default() }).unwrap();
        let says_loads = format!(
            "{} is still loading the domain, and only you have all of it. If you leave now, {c} can't stay in it.",
            first(c.clone())
        );
        assert_eq!(loads, says_loads);
        let by_place = warning(&Unlinked { loading: vec![C], by_place: true, ..Default::default() }).unwrap();
        assert_eq!(by_place, says_loads.replace("only you have all of it", "nobody else here has what they need"));
        let both = warning(&Unlinked { own: true, cut_off: vec![C, X], ..Default::default() }).unwrap();
        assert!(
            both.starts_with("What you did while you were cut off") && both.contains(" are cut off and may"),
            "{both}"
        );
    }
}
