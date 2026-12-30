//! For the log: how long a place that nobody has as it is now took until it was there ([`super::handed`]), and how much of that went by waiting for whose answer.
//!
//! **Only places that went on from an older copy or began empty are named.** What somebody gave after all, or what this player had all the while, isn't.

use std::collections::BTreeMap;
use std::fmt::Write;
use std::time::Duration;

use pe_seams::{CellKey, HostTime, MemberKey};

/// Places that come within this time are said in one line.
const TOGETHER: Duration = Duration::from_secs(1);
/// A wait for an answer shorter than this is the way there and back, and is only counted.
const SHORT: f64 = 1.0;

/// What an answer was waited for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum What {
    /// Whether they have it as it is now.
    Now,
    /// How old their copy is.
    Age,
    /// The copy itself.
    Copy,
    /// They were there first, so they look for it for all.
    First,
}

/// Whose answer to what, and whether they said "not yet" (else nothing).
pub(super) type Whose = (MemberKey, What, bool);

/// One place that is looked for.
#[derive(Clone, Debug)]
pub(super) struct Waited {
    /// Since when it was lacking, while this player was there or beside it.
    since: HostTime,
    /// How long it took until all had been asked for it as it is now, and who hadn't said that they don't have it by then.
    first: Option<(Duration, Vec<(MemberKey, bool)>)>,
    /// For whom it has waited since the last look, and how long for whom before that.
    on: Vec<Whose>,
    looked: HostTime,
    waits: BTreeMap<Whose, Duration>,
    /// How long for anybody at all.
    any: Duration,
}

impl Waited {
    pub fn since(now: HostTime) -> Waited {
        Waited { since: now, first: None, on: Vec::new(), looked: now, waits: BTreeMap::new(), any: Duration::ZERO }
    }

    /// The same for one that all have been asked for since then. `unsaid`: who hasn't said that they don't have it, and whether they said "not yet".
    pub fn after_all(since: HostTime, unsaid: Vec<(MemberKey, bool)>, now: HostTime) -> Waited {
        let first = Duration::from_secs_f64(now.secs_since(since).max(0.0));
        Waited { first: Some((first, unsaid)), since: since.min(now), ..Waited::since(now) }
    }

    /// Another look: what has gone by since the last one went by waiting for those named then. `on`: for whom it waits from now on.
    pub fn look(&mut self, on: Vec<Whose>, now: HostTime) {
        let took = Duration::from_secs_f64(now.secs_since(self.looked).max(0.0));
        let was = std::mem::replace(&mut self.on, on);
        self.any += if was.is_empty() { Duration::ZERO } else { took };
        was.into_iter().for_each(|w| *self.waits.entry(w).or_default() += took);
        self.looked = now;
    }

    /// It waits for this one as well.
    pub fn waits_for(&mut self, whose: Whose) {
        if !self.on.contains(&whose) {
            self.on.push(whose);
        }
    }

    /// How long answers were waited for, in both rounds.
    fn for_answers(&self) -> f64 {
        self.any.as_secs_f64() + self.first.as_ref().map_or(0.0, |f| f.0.as_secs_f64())
    }

    fn say(&self) -> String {
        let mut said = String::new();
        if let Some((took, unsaid)) = &self.first {
            _ = write!(said, "{:.1} s until all had been asked for it as it is now", took.as_secs_f64());
            for (i, (m, not_yet)) in unsaid.iter().enumerate() {
                let (sep, how) = (if i == 0 { ": " } else { ", " }, how(*not_yet));
                _ = write!(said, "{sep}{} said {how}", crate::leave::player(*m));
            }
            said += "; ";
        }
        _ = write!(said, "{:.1} s for answers after that", self.any.as_secs_f64());
        let mut each: Vec<_> = self.waits.iter().filter(|(_, d)| d.as_secs_f64() >= 0.05).collect();
        each.sort_by_key(|(_, d)| std::cmp::Reverse(**d));
        for (i, ((m, what, not_yet), d)) in each.into_iter().enumerate() {
            let (sep, who) = (if i == 0 { ": " } else { ", " }, crate::leave::player(*m));
            let of = match what {
                What::Now => "whether they have it as it is now",
                What::Age => "how old theirs is",
                What::Copy => "their copy",
                What::First => "it from them, who were there first",
            };
            _ = write!(said, "{sep}{:.1} s for {who} ({of}; said {})", d.as_secs_f64(), how(*not_yet));
        }
        said
    }
}

fn how(not_yet: bool) -> &'static str {
    if not_yet { "\"not yet\"" } else { "nothing" }
}

/// Those that are there and haven't been said yet.
#[derive(Clone, Debug, Default)]
pub(super) struct Came {
    /// Each with whether somebody is there; else it is only beside this player's range.
    all: Vec<(bool, CellKey, Waited, HostTime)>,
}

impl Came {
    pub fn add(&mut self, there: bool, cell: CellKey, mut waited: Waited, now: HostTime) {
        waited.look(Vec::new(), now);
        self.all.push((there, cell, waited, now));
    }

    /// The lines for those that came at least [`TOGETHER`] ago, and with them for all that came since.
    pub fn say(&mut self, now: HostTime) -> Vec<String> {
        if self.all.first().is_none_or(|a| now < a.3.plus(TOGETHER)) {
            return Vec::new();
        }
        let all = std::mem::take(&mut self.all);
        let took = |a: &(bool, CellKey, Waited, HostTime)| a.3.secs_since(a.2.since);
        let line = |there: bool| {
            let of = || all.iter().filter(|a| a.0 == there);
            let longest = of().max_by(|a, b| took(a).total_cmp(&took(b)))?;
            let long = of().filter(|a| a.2.for_answers() >= SHORT).count();
            Some(format!(
                "regions: {} places {} went on from an older copy or empty, {long} of them after {SHORT:.0} s or more of waiting for answers; the longest took {:.1} s, level {} at {:?}: {}",
                of().count(),
                if there { "that somebody is in" } else { "beside this player's range" },
                took(longest),
                longest.1.level,
                longest.1.c,
                longest.2.say()
            ))
        };
        [true, false].into_iter().filter_map(line).collect()
    }
}
