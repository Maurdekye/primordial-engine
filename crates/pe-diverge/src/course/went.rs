//! Where things went while disputed places were worked out. Each works out only those its player is in, or that are up to it; but with both
//! sides' actions a ball may roll on from one of them into a place where it was on neither side, and whoever has that place alone can't
//! know. So nobody puts anything in before all have said where things went ([`super::Course`]).
//!
//! - **A name is a group:** the disputed places that something went between, and every other place that anything of theirs left or came to, at
//!   any frame from the parting on. Whoever has one of those needs all the disputed ones of the group.
//! - **It goes by what happened, not by whether it came out otherwise:** nobody has every place to compare with. One name too many costs
//!   work and changes nothing.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound;

use pe_seams::returning::{Kept, Reached};
use pe_seams::{CellKey, Frame, HostTime, MemberKey};

use super::together::Sets;
use crate::msg::{MAX_ITEMS, MAX_WENT};

/// How many joinings' words are kept of each, and of this machine's own.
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

/// Those of `groups` that others are to hear of: whatever something came to that isn't disputed, those with a place that only this machine takes for disputed (`took`), and whatever hangs together in several. If
/// these are too many to be named, the last kind is left out: else nobody would hear of any ([`crate::ApartPlayers::say`]).
pub(super) fn to_say(groups: &[Reached], took: &BTreeSet<CellKey>) -> Vec<Reached> {
    let is_new = |g: &&Reached| !g.reached.is_empty() || !g.disputed.is_disjoint(took);
    let several = |g: &&Reached| g.disputed.len() > 1 && g.disputed.len() <= MAX_ITEMS;
    let mut out: Vec<Reached> = groups.iter().filter(is_new).cloned().collect();
    let many = |all: &[Reached]| all.iter().map(|g| g.disputed.len() + g.reached.len()).sum::<usize>();
    let more: Vec<Reached> = groups.iter().filter(|g| !is_new(g) && several(g)).cloned().collect();
    if many(&out) + many(&more) <= MAX_WENT && out.len() + more.len() <= MAX_ITEMS {
        out.extend(more);
    }
    out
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
    /// Who gave up working something out, and what stays there instead; and to whom this machine has said its own.
    kept: BTreeMap<MemberKey, Vec<Kept>>,
    kept_told: BTreeSet<MemberKey>,
    /// Somebody has said so since it was last looked at.
    kept_new: bool,
}

/// Which of several who gave up in the same place has the version that stays: the least. First the side of whoever did the first thing that the two don't
/// share, then the earliest joining, or their versions would differ by what was done in between.
pub(super) type Rank = (bool, Frame, MemberKey);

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
        // Of each their own, or whoever names a few frames far ahead would have everybody else's forgotten.
        let named = self.by.iter().filter(|(_, all)| all.contains_key(&by)).map(|(f, _)| *f);
        let named: Vec<Frame> = named.collect();
        for f in named.iter().take(named.len().saturating_sub(KEPT)) {
            if let Some(all) = self.by.get_mut(f) {
                all.remove(&by);
            }
        }
        self.by.retain(|_, all| !all.is_empty());
        self.new.retain(|f| self.by.contains_key(f));
    }

    /// Whether anybody named places of it since this was last asked.
    pub(super) fn is_new(&mut self, of: Frame) -> bool {
        self.new.remove(&of)
    }

    pub(super) fn of(&self, of: Frame) -> impl Iterator<Item = (&MemberKey, &Word)> {
        self.by.get(&of).into_iter().flatten()
    }

    /// All as of a frame after `f`, which may be the last one there is: it is somebody's stamp, and nothing comes after that.
    fn after(&self, f: Frame) -> impl Iterator<Item = (&Frame, &BTreeMap<MemberKey, Word>)> {
        self.by.range((Bound::Excluded(f), Bound::Unbounded))
    }

    /// The newest joining as of a frame after `after` of which one of those for whom `by` holds named places: that frame, and the places. With
    /// those of the joinings before that one: whatever came out of them counts as much.
    pub(super) fn newest(&self, after: Frame, by: impl Fn(&MemberKey) -> bool) -> Option<(Frame, Vec<Reached>)> {
        let named = |w: &Word| w.went.clone().filter(|w| !w.is_empty());
        let of = |(f, all): (&Frame, &BTreeMap<MemberKey, Word>)| {
            Some((*f, all.iter().filter(|(m, _)| by(m)).find_map(|(_, w)| named(w))?))
        };
        let (mut newest, mut went) = (None, Vec::new());
        for (f, w) in self.after(after).filter_map(of) {
            newest = Some(f);
            went.extend(w.into_iter().filter(|g| !went.contains(g)).collect::<Vec<_>>());
        }
        newest.map(|f| (f, went))
    }

    /// Which joinings as of a frame after `after` somebody has come to the end of, and when that was heard last.
    pub(super) fn ended(&self, after: Frame) -> impl Iterator<Item = ((MemberKey, Frame), HostTime)> + '_ {
        let all = self.after(after).flat_map(|(f, all)| all.iter().map(|(by, w)| (*by, *f, w)));
        all.filter(|(.., w)| w.went.is_some()).map(|(by, f, w)| ((by, f), w.at))
    }

    /// `by` gave up. More places of the same joining come one after the other.
    pub(super) fn keeps(&mut self, by: MemberKey, kept: Kept) {
        let all = self.kept.entry(by).or_default();
        let same =
            |k: &Kept| (k.of, k.parted, k.first) == (kept.of, kept.parted, kept.first) && k.against == kept.against;
        self.kept_new = true;
        match all.iter().position(same) {
            Some(i) => {
                let more = MAX_WENT.saturating_sub(all[i].cells.len());
                all[i].cells.extend(kept.cells.into_iter().take(more));
            }
            None => all.push(kept),
        }
        if all.len() > KEPT {
            all.remove(0);
        }
    }

    /// The same of this machine itself: everybody hears of it.
    pub(super) fn keep(&mut self, me: MemberKey, kept: Kept) {
        // What came meanwhile is still to be looked at (@chunks-reviewer).
        let new = self.kept_new;
        self.keeps(me, kept);
        (self.kept_told, self.kept_new) = (BTreeSet::new(), new);
    }

    /// Whether anybody else gave up since this was last asked.
    pub(super) fn is_kept_new(&mut self) -> bool {
        std::mem::take(&mut self.kept_new)
    }

    /// Whose version stays in each place, of those who gave up, by whichever of their words `counts`.
    pub(super) fn stays(&self, counts: impl Fn(&MemberKey, &Kept) -> bool) -> BTreeMap<CellKey, Rank> {
        let mut out: BTreeMap<CellKey, Rank> = BTreeMap::new();
        for (by, k) in self.kept.iter().flat_map(|(by, all)| all.iter().map(move |k| (*by, k))) {
            let rank = (!k.first, k.of, by);
            for c in k.cells.iter().filter(|_| counts(&by, k)) {
                out.entry(*c).and_modify(|r| *r = rank.min(*r)).or_insert(rank);
            }
        }
        out
    }

    /// The newest joining as of a frame after `after` in which one of those for whom `by` holds gave up.
    pub(super) fn newest_kept(&self, after: Frame, by: impl Fn(&MemberKey) -> bool) -> Option<Frame> {
        let of = self.kept.iter().filter(|(m, _)| by(m)).flat_map(|(_, all)| all.iter().map(|k| k.of));
        of.filter(|f| *f > after).max()
    }

    /// Those of `with` who haven't heard yet what stays at this machine, each with all of it.
    pub(super) fn kept_due(&mut self, me: &MemberKey, with: &[MemberKey]) -> Vec<(MemberKey, Kept)> {
        let Some(own) = self.kept.get(me) else { return Vec::new() };
        self.kept_told.retain(|m| with.contains(m));
        let to: Vec<MemberKey> = with.iter().copied().filter(|m| self.kept_told.insert(*m)).collect();
        to.into_iter().flat_map(|m| own.iter().map(move |k| (m, k.clone()))).collect()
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

    /// Whoever speaks of joinings that never were, far ahead, has nobody else's word forgotten: else all would put in what they have without a
    /// word of where things went. Of their own the newest stay. Red with so many kept of all together.
    #[test]
    fn nobody_can_have_another_one_s_word_forgotten() {
        let [a, b] = [1, 2].map(|n| MemberKey([n; 32]));
        let mut w = Words::default();
        w.heard(a, Frame(90), Some(vec![Reached::default()]), HostTime(1));
        for n in 0..10 {
            w.heard(b, Frame(u64::MAX - n), Some(vec![Reached::default()]), HostTime(2));
        }
        assert_eq!(w.of(Frame(90)).map(|(by, _)| *by).collect::<Vec<_>>(), [a]);
        assert!(w.is_new(Frame(90)));
        assert_eq!(w.by.len(), 1 + KEPT);
    }

    /// An action may be stamped for the last frame there is: nothing is after it, and whoever asks goes on. For any other frame it is what is as of a later one. Red with the frame after it as the first: the game stops.
    #[test]
    fn nothing_is_after_the_last_frame_there_is() {
        let [a, b] = [1, 2].map(|n| MemberKey([n; 32]));
        let (mut w, last) = (Words::default(), Frame(u64::MAX));
        for (by, of) in [(a, Frame(90)), (b, Frame(91)), (a, last)] {
            w.heard(by, of, Some(vec![Reached { disputed: cells(&[1]), reached: cells(&[]) }]), HostTime(1));
        }
        let ended = |f: Frame| w.ended(f).map(|(who, _)| who).collect::<Vec<_>>();
        assert_eq!(ended(Frame(89)), [(a, Frame(90)), (b, Frame(91)), (a, last)]);
        assert_eq!(ended(Frame(90)), [(b, Frame(91)), (a, last)]);
        assert_eq!(ended(Frame(u64::MAX - 1)), [(a, last)]);
        assert_eq!(ended(last), []);
        let newest = |f: Frame| w.newest(f, |_| true).map(|(f, _)| f);
        assert_eq!((newest(Frame(90)), newest(last)), (Some(last), None));
        assert_eq!(w.newest(Frame(90), |m| *m == b).map(|(f, _)| f), Some(Frame(91)));
    }

    /// Whoever hears that several gave up goes by the side that did the first thing the two don't share, whatever frame they put it in as of; of one side by the
    /// earliest. What only the other side has is theirs. Of another parting nothing counts. It is said once to each, and again to whoever comes back.
    #[test]
    fn of_several_who_gave_up_one_counts_in_each_place() {
        let [a, a2, b, me] = [1, 2, 3, 4].map(|n| MemberKey([n; 32]));
        let parted = (Frame(100), a);
        let against = BTreeSet::from([me]);
        let kept = |of: u64, first: bool, x: &[i128]| Kept {
            of: Frame(of),
            parted,
            first,
            against: against.clone(),
            cells: cells(x),
        };
        let mut w = Words::default();
        w.keeps(b, kept(150, false, &[1, 2]));
        w.keeps(a, kept(210, true, &[1]));
        w.keeps(a2, kept(200, true, &[1, 3]));
        w.keeps(a2, kept(200, true, &[4]));
        w.keeps(a2, Kept { parted: (Frame(90), a), ..kept(100, true, &[1, 2]) });
        let want = [(1, (false, 200, a2)), (2, (true, 150, b)), (3, (false, 200, a2)), (4, (false, 200, a2))];
        let want: BTreeMap<CellKey, Rank> =
            want.into_iter().map(|(x, (n, f, m))| (cell(x), (n, Frame(f), m))).collect();
        assert_eq!(w.stays(|_, k| k.parted == parted), want);
        assert!(w.is_kept_new() && !w.is_kept_new());
        w.keep(me, kept(250, false, &[5]));
        assert!(!w.is_kept_new(), "its own isn't news");
        w.keeps(b, kept(160, false, &[6]));
        w.keep(me, kept(250, false, &[7]));
        assert!(w.is_kept_new(), "nobody has looked at that one yet");
        let to = |all: Vec<(MemberKey, Kept)>| all.into_iter().map(|(m, _)| m).collect::<Vec<_>>();
        assert_eq!(to(w.kept_due(&me, &[a, b])), [a, b]);
        assert_eq!(to(w.kept_due(&me, &[a])), []);
        assert_eq!(to(w.kept_due(&me, &[a, b])), [b]);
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
