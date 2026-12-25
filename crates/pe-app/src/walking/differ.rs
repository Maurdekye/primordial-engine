//! (Regions, step 3c, repair by cell; divergence.md 4.5h) Who has a place differently though they did the same: what is done about it
//! before anything is fetched, and what the player reads.
//!
//! - **One's own part is worked out again first** ([`Differ::work_out_again`]), once for as long as anybody is apart: if this machine
//!   went wrong once, that puts it right, and nobody fetches anything.
//! - **The player is asked nothing.** They read one line once a place of theirs is another than before and that shows, and one if it
//!   takes long.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use pe_seams::presence::walking::CellAsk;
use pe_seams::{CellKey, EntrySource, Frame, HostTime, MemberKey, ObjectId, Offset, Pos, Replica};

use super::Step;

/// How long working it out again may take.
const ALONE: Duration = Duration::from_secs(60);
/// How long two are apart before the player reads that it is being sorted out, and that it still is.
const LONG: Duration = Duration::from_secs(30);
const VERY_LONG: Duration = Duration::from_secs(120);
/// From where on a thing visibly lies elsewhere: 5 cm, or 3 degrees; and from where on it is of another size: 2 %.
const MOVED: f64 = 0.05;
const TURNED: f64 = 0.99966;
const GREW: f32 = 0.02;
/// The most places of which it is remembered how often they differed.
const REMEMBERED: usize = 4096;

/// Whom `me` differs from, among these pairs.
pub fn with(me: &MemberKey, pairs: &[(MemberKey, MemberKey)]) -> BTreeSet<MemberKey> {
    let mine = pairs.iter().filter(|(a, b)| a == me || b == me);
    mine.map(|(a, b)| if a == me { *b } else { *a }).collect()
}

/// The first of the frames `held` after `settled` at which two differ. Both work out the same one, once they have the same statements.
pub fn since(held: &[Frame], settled: Option<Frame>, differ: impl Fn(Frame) -> bool) -> Option<Frame> {
    held.iter().copied().filter(|f| settled.is_none_or(|s| *f > s)).find(|f| differ(*f))
}

/// How far working one's own part out again is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Alone {
    Runs,
    /// It is over; `changed`, once, if it ran to its end just now: whether anything is another now.
    Ended {
        changed: Option<bool>,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Again {
    #[default]
    NotYet,
    Since(Frame, HostTime),
    Over,
}

/// Something the player reads.
#[derive(Clone, Debug, PartialEq)]
pub enum News {
    /// These places are as those have them now, and that shows.
    Same { with: Vec<MemberKey>, places: Vec<CellKey> },
    /// It takes long.
    Sorting { with: Vec<MemberKey> },
    /// And longer.
    Still { with: Vec<MemberKey> },
    /// It is over, for whoever read that it takes long and whose place stayed as it was.
    Back { with: Vec<MemberKey> },
}

/// Where a thing is, how it is turned, and how large it is, as the player sees it.
type Pose = (Pos, [f32; 4], f32);
type Seen = BTreeMap<ObjectId, Pose>;

#[derive(Debug, Default)]
pub struct Differ {
    again: Again,
    /// The cells that are taken from somebody, and the newest frame when the last of them was decided.
    taken: BTreeMap<CellKey, MemberKey>,
    decided: Frame,
    /// What lay in them before.
    before: Seen,
    /// Since when each is apart from this member, and what was told of it.
    since: BTreeMap<MemberKey, (HostTime, u8)>,
    /// The newest frame at which everybody's statements fit, when somebody was last apart.
    fitted: Option<Frame>,
    /// How often each place differed.
    times: BTreeMap<CellKey, u32>,
    /// How often in a row each stayed by the lower number against this member, with nobody fetching it.
    stood: BTreeMap<(MemberKey, CellKey), u32>,
    news: Vec<News>,
}

impl Differ {
    /// Works this machine's own part out again from `from`, once until nobody is apart any more. Nothing to wait for if there is no
    /// such frame, or no state from then.
    pub fn work_out_again(
        &mut self,
        from: Option<Frame>,
        now: HostTime,
        replica: &mut dyn Replica,
        source: &dyn EntrySource,
    ) -> Alone {
        match self.again {
            Again::NotYet => {
                let runs = from.filter(|f| replica.recheck(*f, source).is_ok());
                self.again = runs.map_or(Again::Over, |f| Again::Since(f, now));
                if runs.is_some() { Alone::Runs } else { Alone::Ended { changed: None } }
            }
            Again::Since(from, at) => {
                let done = replica.rerun_status().recheck.filter(|r| r.from == from && r.done);
                if done.is_none() && now < at.plus(ALONE) {
                    return Alone::Runs;
                }
                self.again = Again::Over;
                Alone::Ended { changed: done.filter(|r| !r.failed).map(|r| r.changed) }
            }
            Again::Over => Alone::Ended { changed: None },
        }
    }

    /// `cell` is taken from `from`, who has it differently.
    pub fn take(&mut self, cell: CellKey, from: MemberKey, now: HostTime) {
        self.taken.insert(cell, from);
        self.since.entry(from).or_insert((now, 0));
    }

    /// Before anything of [`Self::take`] can have come, at `newest`: what lies there now.
    pub fn remember(&mut self, replica: &dyn Replica, newest: Frame) {
        if !self.taken.is_empty() {
            self.decided = newest;
            self.before = lies_in(replica, self.taken.keys());
        }
    }

    /// Whether `cell` is just being taken from `from`.
    pub fn takes(&self, cell: &CellKey, from: &MemberKey) -> bool {
        self.taken.get(cell) == Some(from)
    }

    /// `cell` differed once more: how often that is by now.
    pub fn again_at(&mut self, cell: CellKey) -> u32 {
        if self.times.len() >= REMEMBERED && !self.times.contains_key(&cell) {
            self.times.pop_first();
        }
        let n = self.times.entry(cell).or_insert(0);
        *n += 1;
        *n
    }

    /// `cell` would stay by the lower number: whether it is taken from `other` after all, since it stayed often enough and nobody
    /// came for it. `higher`: this player's key is the higher one of the two, so they are first, and the two don't swap.
    pub fn yields(&mut self, other: MemberKey, cell: CellKey, higher: bool) -> bool {
        let n = self.stood.entry((other, cell)).or_insert(0);
        *n += 1;
        let yields = *n > if higher { 2 } else { 3 };
        if yields {
            self.stood.remove(&(other, cell));
        }
        yields
    }

    /// Somebody fetches these from here.
    pub fn are_fetched(&mut self, asks: &[CellAsk]) {
        self.stood.retain(|(_, c), _| asks.iter().all(|a| a.cell != *c));
    }

    /// Against `other`, only these stayed by the lower number this time. The others begin to count anew.
    pub fn only_stood(&mut self, other: MemberKey, cells: &BTreeSet<CellKey>) {
        self.stood.retain(|(m, c), _| *m != other || cells.contains(c));
    }

    /// Each look, with those who are apart now, and the newest frame at which everybody's statements fit: what there is to tell.
    pub fn look(&mut self, s: &Step<'_>, others: &BTreeSet<MemberKey>, settled: Option<Frame>, replica: &dyn Replica) {
        if others.is_empty() {
            self.again = Again::NotYet;
            self.stood.clear();
        }
        let here = |m: &MemberKey| s.linked.contains(m) && !s.apart.contains(m);
        // That they are the same is said only once it has been compared.
        let fits = settled > Some(self.decided);
        // Whoever left takes their version with them: nothing is told of it.
        self.taken.retain(|_, m| here(m));
        self.how_long(s.now, here, others, settled);
        let (same, open): (BTreeMap<CellKey, MemberKey>, BTreeMap<CellKey, MemberKey>) =
            std::mem::take(&mut self.taken).into_iter().partition(|(_, m)| fits && !others.contains(m));
        self.taken = open;
        if !same.is_empty() {
            let after = lies_in(replica, same.keys());
            let was = |x: &ObjectId| self.before.get(x);
            let new = after.iter().any(|(x, now)| was(x).is_none_or(|was| shows(was, now)));
            let gone = self.before.iter().any(|(x, at)| {
                !after.contains_key(x)
                    && same.keys().any(|c| holds(c, &at.0))
                    && replica.view().objects.get(*x).is_none()
            });
            if new || gone {
                let with: BTreeSet<MemberKey> = same.values().copied().collect();
                // That says it: they aren't told besides that it is over.
                self.since.retain(|m, _| !with.contains(m));
                self.news.push(News::Same { with: with.into_iter().collect(), places: same.into_keys().collect() });
            }
            if self.taken.is_empty() {
                self.before.clear();
            }
        }
    }

    /// Since when each is apart, and what there is to tell of that.
    fn how_long(
        &mut self,
        now: HostTime,
        here: impl Fn(&MemberKey) -> bool,
        others: &BTreeSet<MemberKey>,
        settled: Option<Frame>,
    ) {
        if !others.is_empty() {
            self.fitted = settled;
        }
        let (fits, mut over) = (settled > self.fitted, Vec::new());
        self.since.retain(|m, (_, said)| {
            let open = others.contains(m) || self.taken.values().any(|t| t == m);
            if here(m) && !open && *said > 0 && fits {
                over.push(*m);
            }
            // Whoever read of it reads of its end, once that has been compared.
            here(m) && (open || *said > 0 && !fits)
        });
        if !over.is_empty() {
            self.news.push(News::Back { with: over });
        }
        for m in others.iter().filter(|m| here(m)) {
            self.since.entry(*m).or_insert((now, 0));
        }
        for (stage, long) in [(0, LONG), (1, VERY_LONG)] {
            // Not of whoever only waits for it to be compared.
            let open = |m: &MemberKey| others.contains(m) || self.taken.values().any(|t| t == m);
            let due = |(at, said): &(HostTime, u8)| *said == stage && now >= at.plus(long);
            let with: Vec<MemberKey> = self.since.iter().filter(|(m, v)| due(v) && open(m)).map(|(m, _)| *m).collect();
            if !with.is_empty() {
                with.iter().for_each(|m| _ = self.since.entry(*m).and_modify(|v| v.1 = stage + 1));
                self.news.push(if stage == 0 { News::Sorting { with } } else { News::Still { with } });
            }
        }
    }

    pub fn take_news(&mut self) -> Vec<News> {
        std::mem::take(&mut self.news)
    }
}

fn holds(cell: &CellKey, at: &Pos) -> bool {
    at.cell(cell.level) == Some(*cell)
}

/// What the player sees in these cells. It goes over what is drawn, once before a place is taken and once after.
fn lies_in<'a>(replica: &dyn Replica, cells: impl Iterator<Item = &'a CellKey> + Clone) -> Seen {
    let view = replica.view();
    let there = view.objects.iter().filter(|o| o.hand_of.is_none() && cells.clone().any(|c| holds(c, &o.pos)));
    there.map(|o| (o.id, (o.pos, o.rotation, o.radius))).collect()
}

/// Whether a thing visibly lies elsewhere.
fn shows((p, r, size): &Pose, (q, t, now): &Pose) -> bool {
    let Offset(d) = *q - *p;
    let turned = r.iter().zip(t).map(|(a, b)| f64::from(*a) * f64::from(*b)).sum::<f64>().abs();
    let grew = (now - size).abs() > GREW * size.max(*now);
    d.iter().map(|x| x * x).sum::<f64>() > MOVED * MOVED || turned < TURNED || grew
}

/// The line a player reads. `named`: for each place what its largest thing is called, the largest first, empty for one without a name.
pub fn line(n: &News, named: &[String]) -> String {
    let names = |of: &[MemberKey]| match of {
        [one] => crate::leave::player(*one),
        all => format!("{} others", all.len()),
    };
    match n {
        News::Same { with, places } => {
            let place = match (places.len(), named.first().filter(|n| !n.is_empty())) {
                (1, Some(name)) => format!("the place around {name}"),
                (1, None) => "a place here".to_string(),
                (n, _) => format!("{n} places"),
            };
            format!(
                "You and {} had {place} differently. You have the same there now. Things may have moved.",
                names(with)
            )
        }
        News::Sorting { with } => {
            format!("Out of sync with {}. Your games are sorting it out by themselves.", names(with))
        }
        News::Still { with } => format!("Still out of sync with {}. Your game keeps trying.", names(with)),
        News::Back { with } => format!("Back in sync with {}.", names(with)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: MemberKey = MemberKey([1; 32]);
    const A: MemberKey = MemberKey([2; 32]);
    const B: MemberKey = MemberKey([3; 32]);

    /// Both sides find the same first frame at which they differ, and whoever differs from this member is named once.
    #[test]
    fn both_find_the_same_first_frame() {
        let held: Vec<Frame> = (1..=6).map(|n| Frame(n * 120)).collect();
        let from = |f: Frame| f.0 >= 360;
        assert_eq!(since(&held, Some(Frame(240)), from), Some(Frame(360)));
        assert_eq!(since(&held, Some(Frame(360)), from), Some(Frame(480)), "nothing before the last one that fits");
        assert_eq!(since(&held, None, |_| false), None);
        assert_eq!(with(&ME, &[(ME, A), (A, B), (B, ME)]), [A, B].into());
    }

    /// Whoever is apart for 30 s reads it, and again after 2 minutes, and then that it is over, once that has been compared. What is over
    /// sooner is told to nobody, and nothing is told of whoever left. Red with the end told to all, or to nobody.
    #[test]
    fn the_end_is_told_to_whoever_read_of_it() {
        let at = |s: u64| HostTime(0).plus(Duration::from_secs(s));
        let (apart, none) = (BTreeSet::from([A]), BTreeSet::new());
        let (was, later) = (Some(Frame(120)), Some(Frame(240)));
        let mut d = Differ::default();
        let mut look = |s: u64, others: &BTreeSet<MemberKey>, settled, there: bool| {
            d.how_long(at(s), |_| there, others, settled);
            d.take_news()
        };
        assert!(look(0, &apart, was, true).is_empty() && look(29, &apart, was, true).is_empty());
        assert!(look(29, &none, later, true).is_empty(), "nobody read of it");
        assert!(look(40, &apart, was, true).is_empty());
        assert_eq!(look(70, &apart, was, true), [News::Sorting { with: vec![A] }]);
        assert!(look(71, &apart, was, true).is_empty());
        assert_eq!(look(160, &apart, was, true), [News::Still { with: vec![A] }]);
        assert!(look(161, &none, was, true).is_empty(), "nothing has been compared since");
        assert_eq!(look(163, &none, later, true), [News::Back { with: vec![A] }]);
        assert!(look(164, &none, later, true).is_empty());
        look(170, &apart, was, true);
        assert_eq!(look(200, &apart, was, true).len(), 1);
        assert!(look(201, &none, later, false).is_empty(), "they left");
        look(210, &apart, was, true);
        assert_eq!(look(240, &apart, was, true).len(), 1);
        assert!(look(331, &none, was, true).is_empty(), "it isn't still so, only not compared yet");
        assert_eq!(look(332, &none, later, true), [News::Back { with: vec![A] }]);
    }

    /// Only what a player can see counts.
    #[test]
    fn a_hair_s_breadth_isn_t_told() {
        let at = |x: f64, turn: f32, size: f32| {
            let half = turn.to_radians() / 2.0;
            (Pos::ORIGIN.checked_add(Offset([x, 0.0, 0.0])).unwrap(), [0.0, half.sin(), 0.0, half.cos()], size)
        };
        let was = at(0.0, 0.0, 0.5);
        for same in [was, at(0.04, 0.0, 0.5), at(0.0, 2.0, 0.5), at(0.0, 0.0, 0.505)] {
            assert!(!shows(&was, &same), "{same:?}");
        }
        for other in [at(0.06, 0.0, 0.5), at(0.0, 5.0, 0.5), at(0.0, 0.0, 1.0)] {
            assert!(shows(&was, &other), "{other:?}");
        }
    }

    /// The words, for one other player and for several, one place and several.
    #[test]
    fn the_lines_name_who_and_where() {
        let cell = |x| CellKey { level: -5, c: [x, 0, 0] };
        let same = |with: &[MemberKey], n: i128| News::Same { with: with.to_vec(), places: (0..n).map(cell).collect() };
        let a = crate::leave::player(A);
        let end = "You have the same there now. Things may have moved.";
        let gate = ["Harbour gate".to_string()];
        let cases = [
            (same(&[A], 1), &gate[..], format!("You and {a} had the place around Harbour gate differently. {end}")),
            (same(&[A], 1), &[], format!("You and {a} had a place here differently. {end}")),
            (same(&[A, B], 3), &gate, format!("You and 2 others had 3 places differently. {end}")),
            (
                News::Sorting { with: vec![A] },
                &[],
                format!("Out of sync with {a}. Your games are sorting it out by themselves."),
            ),
            (News::Back { with: vec![A] }, &[], format!("Back in sync with {a}.")),
            (News::Still { with: vec![A] }, &[], format!("Still out of sync with {a}. Your game keeps trying.")),
        ];
        for (n, named, want) in cases {
            assert_eq!(line(&n, named), want);
        }
    }
}
