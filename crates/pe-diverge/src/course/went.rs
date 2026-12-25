//! Where things went while disputed places were worked out. Each works out only those its player is in, or that are up to it; but with both
//! sides' actions a ball may roll on from one of them into a place where it was on neither side, and whoever has that place alone can't
//! know. So nobody puts anything in before all have said where things went ([`super::Course`]).
//!
//! - **A name is a group:** the disputed places that something went between, and every other place that anything of theirs left or came to, at
//!   any frame from the parting on. Whoever has one of those needs all the disputed ones of the group.
//! - **It goes by what happened, not by whether it came out otherwise:** nobody has every place to compare with. One name too many costs
//!   work and changes nothing.

use std::collections::{BTreeMap, BTreeSet};

use pe_seams::returning::Reached;
use pe_seams::{CellKey, Frame, HostTime, MemberKey};

use super::together::Sets;

/// How many joinings' words are kept.
const KEPT: usize = 4;

/// The groups in which the things went that lay in `paths`, each in all the cells it lay in.
pub(super) fn groups(disputed: &BTreeSet<CellKey>, paths: &[BTreeSet<CellKey>], strip: f64) -> Vec<Reached> {
    let mut sets = Sets::default();
    let mut busy: BTreeSet<CellKey> = BTreeSet::new();
    for path in paths {
        busy.extend(path);
        path.iter().zip(path.iter().skip(1)).for_each(|(a, b)| sets.join(*a, *b));
    }
    sets.join_near(&busy, strip);
    let mut out: BTreeMap<CellKey, Reached> = BTreeMap::new();
    for c in busy {
        let of = out.entry(sets.top(c)).or_default();
        if disputed.contains(&c) {
            of.disputed.insert(c)
        } else {
            of.reached.insert(c)
        };
    }
    out.into_values().filter(|g| !g.disputed.is_empty()).collect()
}

/// What somebody said of a joining: that they are still at it, or where things went. And when they last said anything.
#[derive(Clone, Debug)]
pub(super) struct Word {
    pub(super) at: HostTime,
    pub(super) went: Option<Vec<Reached>>,
}

/// Everybody's words, by the frame as of which a joining goes in.
#[derive(Clone, Debug, Default)]
pub(super) struct Words {
    by: BTreeMap<Frame, BTreeMap<MemberKey, Word>>,
    /// This machine's own, and to whom it was said.
    mine: BTreeMap<Frame, (Vec<Reached>, BTreeSet<MemberKey>)>,
    /// Who spoke of one that this machine has no word on.
    asked: BTreeSet<(MemberKey, Frame)>,
    /// Of these somebody named places since it was last looked at.
    new: BTreeSet<Frame>,
}

impl Words {
    pub(super) fn heard(&mut self, by: MemberKey, of: Frame, went: Option<Vec<Reached>>, now: HostTime) {
        let all = self.by.entry(of).or_default();
        if went.as_ref().is_some_and(|w| !w.is_empty()) {
            self.new.insert(of);
        }
        // Whoever is still at it says so again after they had said where things went: then they work out more.
        all.insert(by, Word { at: now, went });
        if !self.mine.contains_key(&of) {
            self.asked.insert((by, of));
        }
        while self.by.len() > KEPT {
            self.by.pop_first();
            self.new = self.new.split_off(self.by.keys().next().unwrap_or(&of));
        }
    }

    /// Whether anybody named places of it since this was last asked.
    pub(super) fn is_new(&mut self, of: Frame) -> bool {
        self.new.remove(&of)
    }

    pub(super) fn of(&self, of: Frame) -> impl Iterator<Item = (&MemberKey, &Word)> {
        self.by.get(&of).into_iter().flatten()
    }

    /// This machine has come to an end with it, or once more.
    pub(super) fn say(&mut self, of: Frame, went: Vec<Reached>) {
        self.mine.insert(of, (went, BTreeSet::new()));
        self.asked.retain(|(_, f)| *f != of);
        while self.mine.len() > KEPT {
            self.mine.pop_first();
        }
    }

    /// It works on: what it said doesn't count any more.
    pub(super) fn take_back(&mut self, of: Frame) {
        self.mine.remove(&of);
    }

    /// What is to be said now, each thing once to each of `with`. Of a joining that this machine has nothing to do with: nothing went anywhere, or,
    /// with `at_it`, it can't say yet.
    pub(super) fn due(&mut self, with: &[MemberKey], at_it: bool) -> Vec<(MemberKey, Frame, Option<Vec<Reached>>)> {
        let mut out = Vec::new();
        for (of, (went, told)) in &mut self.mine {
            for m in with {
                if told.insert(*m) {
                    out.push((*m, *of, Some(went.clone())));
                }
            }
            told.retain(|m| with.contains(m));
        }
        let asked = std::mem::take(&mut self.asked);
        out.extend(asked.into_iter().filter(|(m, _)| with.contains(m)).map(|(m, of)| (m, of, (!at_it).then(Vec::new))));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cell(x: i128) -> CellKey {
        CellKey { level: -5, c: [x, 0, 0] }
    }

    fn cells(all: &[i128]) -> BTreeSet<CellKey> {
        all.iter().map(|x| cell(*x)).collect()
    }

    /// What goes from a disputed place to others makes one group with them, and two that meet in a third place are one. What moves where nothing is
    /// disputed is no group. Red with each path by itself.
    #[test]
    fn what_met_on_its_way_is_one_group() {
        let paths = [cells(&[0, 20]), cells(&[40, 20]), cells(&[60]), cells(&[80, 90])];
        let found = groups(&cells(&[0, 40, 60, 70]), &paths, 3.0);
        let want = [
            Reached { disputed: cells(&[0, 40]), reached: cells(&[20]) },
            Reached { disputed: cells(&[60]), reached: cells(&[]) },
        ];
        assert_eq!(found, want);
    }

    /// Each word is said once to each, also to whoever comes later, and anew after it was taken back. Whoever asks of a joining that isn't this
    /// machine's gets an answer.
    #[test]
    fn a_word_is_said_once_to_each() {
        let [a, b] = [1, 2].map(|n| MemberKey([n; 32]));
        let mut w = Words::default();
        w.heard(a, Frame(90), None, HostTime(1));
        assert_eq!(w.due(&[a, b], true), [(a, Frame(90), None)]);
        w.heard(a, Frame(90), None, HostTime(2));
        assert_eq!(w.due(&[a, b], false), [(a, Frame(90), Some(vec![]))]);
        w.say(Frame(90), vec![Reached::default()]);
        assert_eq!(w.due(&[a], false).len(), 1);
        assert_eq!(w.due(&[a, b], false), [(b, Frame(90), Some(vec![Reached::default()]))]);
        assert_eq!(w.due(&[a, b], false), []);
        w.take_back(Frame(90));
        w.say(Frame(90), vec![]);
        assert_eq!(w.due(&[a, b], false).len(), 2);
    }
}
