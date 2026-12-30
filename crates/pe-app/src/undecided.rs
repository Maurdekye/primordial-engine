//! (Regions, for the log) Why what this player guesses and nobody has for real doesn't end: how far the round came that says whose version counts, whom it stopped for, and what it says of which things
//! ([`pe_seams::Stating::undecided`]). In case 46 two such guesses held up settling for 36 s, and no log said what everybody waited for. A line whenever that changes, and not for the frames alone: every
//! round has others.

use std::collections::{BTreeMap, BTreeSet};

use pe_seams::statement::{Stays, Undecided};
use pe_seams::{CellKey, MemberKey, ObjectId};

use crate::leave::player;

/// How many of several are named.
const NAMED: usize = 3;

#[derive(Default)]
pub struct Said(String);

fn first<T>(all: &[T], name: impl Fn(&T) -> String) -> String {
    let more = all.len().saturating_sub(NAMED);
    let named = all.iter().take(NAMED).map(name).collect::<Vec<_>>().join(", ");
    if more > 0 { format!("{named} and {more} more") } else { named }
}

fn whom(who: &[MemberKey]) -> String {
    first(who, |m| player(*m))
}

fn place(c: &CellKey) -> String {
    format!("level {} at {:?}", c.level, c.c)
}

/// What the round stopped for, by what it is.
fn stops_for(who: &[(MemberKey, &'static str)]) -> String {
    let mut by: BTreeMap<&str, Vec<MemberKey>> = BTreeMap::new();
    who.iter().for_each(|(m, what)| by.entry(what).or_default().push(*m));
    let all: Vec<String> = by.iter().map(|(what, who)| format!("{what} ({})", whom(who))).collect();
    if all.is_empty() { "nothing of it is here".into() } else { all.join(", ") }
}

impl Said {
    /// The line, if it says something else than the last one. `otherwise`: the places in which the last return came out otherwise, and at whom.
    pub fn line(
        &mut self,
        of: Option<&(Undecided, Vec<Stays>)>,
        otherwise: &BTreeMap<CellKey, BTreeSet<MemberKey>>,
    ) -> Option<String> {
        let Some((u, stays)) = of else {
            let had = !std::mem::take(&mut self.0).is_empty();
            return had.then(|| "regions: this player guesses nothing any more".into());
        };
        let mut by: BTreeMap<(&str, Option<MemberKey>), Vec<ObjectId>> = BTreeMap::new();
        u.things.iter().for_each(|(x, why, who)| by.entry((why, *who)).or_default().push(*x));
        let things = by.iter().map(|((why, who), all)| {
            let who = who.map(|m| format!(" ({})", player(m))).unwrap_or_default();
            format!("{} things: {why}{who}: {}", all.len(), first(all, |x| format!("{x:?}")))
        });
        let mut says: Vec<String> = things.collect();
        says.extend(stays.iter().map(|s| {
            let mut out = format!("{:?} counts as it is here and stays a guess: {}", s.what, s.why);
            if !s.who.is_empty() {
                out += &format!(", waiting for {}", whom(&s.who));
            }
            if !s.places.is_empty() {
                out += &format!(", in {}", first(&s.places, place));
            }
            if !s.with.is_empty() {
                out += &format!(", touching {}", first(&s.with, |x| format!("{x:?}")));
            }
            out
        }));
        let unlike = u.places.iter().filter_map(|c| {
            let who: Vec<MemberKey> = otherwise.get(c)?.iter().copied().collect();
            Some(format!("{}, where the last return came out otherwise at {}", place(c), whom(&who)))
        });
        let unlike: Vec<String> = unlike.collect();
        let places: Vec<CellKey> = u.places.iter().filter(|c| !otherwise.contains_key(c)).copied().collect();
        let places: Vec<String> =
            unlike.into_iter().chain((!places.is_empty()).then(|| first(&places, place))).collect();
        says.push(format!("they lie in {}", places.join("; ")));
        if u.common.is_none() {
            says.push("there's no frame that everybody has stated".into());
        }
        let stops = u.stops.as_ref().map(|(at, who)| (at, stops_for(who)));
        let key = format!("{:?} {says:?}", stops.as_ref().map(|(_, why)| why));
        if key == self.0 {
            return None;
        }
        self.0 = key;
        let stops = match stops {
            Some((at, why)) => format!("looked at up to step {}, and stopped there: {why}", at.0),
            None => "looked at up to its end".into(),
        };
        let common = u.common.map(|f| format!(" The newest step that everybody has stated is {}.", f.0));
        Some(format!(
            "regions: guesses that don't end, by the round from step {} on, {stops}.{} {}",
            u.round.0,
            common.unwrap_or_default(),
            says.join("; ")
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pe_seams::Frame;

    /// It names whom the round stopped for and what counts, and says the same only once, whatever round it is from.
    #[test]
    fn why_a_guess_stays_is_said_once() {
        let c = CellKey { level: -5, c: [31, 0, -5] };
        let (a, x) = (MemberKey([0xa3; 32]), ObjectId::from_u128(7));
        let of = |round: u64, why| {
            let stops = Some((Frame(round + 40), vec![(a, "unstated")]));
            let things = vec![(x, why, Some(a))];
            (Undecided { round: Frame(round), stops, things, places: [c].into(), common: None }, Vec::new())
        };
        let unlike = BTreeMap::from([(c, BTreeSet::from([MemberKey([0xb1; 32])]))]);
        let mut said = Said::default();
        assert_eq!(said.line(None, &unlike), None);
        let line = said.line(Some(&of(600, "their version counts")), &unlike).expect("new");
        for part in [
            "no frame",
            "at player b1b1b1b1",
            "[31, 0, -5]",
            "step 600",
            "step 640",
            "unstated (player a3a3a3a3)",
            "their version counts (player a3a3a3a3)",
        ] {
            assert!(line.contains(part), "{part}: {line}");
        }
        assert_eq!(said.line(Some(&of(1200, "their version counts")), &unlike), None);
        assert!(said.line(Some(&of(1200, "something else")), &unlike).is_some());
        assert!(said.line(None, &unlike).is_some());
        assert_eq!(said.line(None, &unlike), None);
    }
}
