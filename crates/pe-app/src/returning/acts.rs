//! (Regions, step 4; divergence.md 4.5k) What a return needs of what others did and was never sent here ([`pe_diverge::course::Named`]).
//!
//! Two who don't hear each other don't know where the other one went, so what one did somewhere was for nobody else as far as they knew. If the other one came there too, both work that place out, and each needs
//! what the other one did there. The notes name it. Whatever of it isn't in what the small world would step is asked for first, of whoever's notes name it.
//!
//! - **Nobody is waited for for good:** each is asked once for each action. What nobody gives is left out, as it was before, but not without a word.
//! - **It doesn't go into the log.** There it stays what was for others only: this world has it as of the frame at which the return goes in, like everybody's.

use std::collections::{BTreeMap, BTreeSet};

use pe_diverge::MAX_NAMED_ACTS;
use pe_diverge::apart::acts_from_bytes;
use pe_seams::noted::names_act;
use pe_seams::{Class, EntryRef, LineId};

use super::*;

/// An action as somebody's notes name it.
type Name = (Frame, Hash);

#[derive(Default)]
pub(super) struct Acts {
    got: BTreeMap<EntryRef, SignedEntry>,
    /// What is still lacking, each with who may be asked for it.
    lacks: BTreeMap<Name, BTreeSet<MemberKey>>,
    under_way: BTreeMap<MemberKey, ApartOf>,
    /// How many nobody gave, and the first and the last frame of them.
    missing: Option<(usize, Frame, Frame)>,
    waited: bool,
}

impl Acts {
    /// What `job` needs beside what the log has for it.
    pub(super) fn are_for(&mut self, job: &Job, log: Option<&dyn HoldsBack>) {
        (self.lacks, self.missing) = (BTreeMap::new(), None);
        self.under_way.clear();
        let named: Vec<_> = job.named.iter().filter(|n| n.cells.iter().any(|c| job.work.contains_key(c))).collect();
        // By frame. No further than that: the log is gone through for it in one tick.
        let (Some(first), Some(last)) = (named.first(), named.last()) else { return };
        let (from, until) = (first.at, last.at.next());
        let Some(here) = log.and_then(|l| l.both_sides(from, until, &job.take.runs, &self.of(job))) else {
            return;
        };
        for n in named {
            let there = here.get(&n.at).is_some_and(|all| all.iter().any(|e| names_act(&n.act, &e.id())));
            if !there {
                self.lacks.insert((n.at, n.act), n.by.iter().copied().collect());
            }
        }
        self.waited = !self.lacks.is_empty();
    }

    pub(super) fn are_here(&self) -> bool {
        self.lacks.is_empty()
    }

    /// Whether they were waited for since this was last asked.
    pub(super) fn have_come(&mut self) -> bool {
        std::mem::take(&mut self.waited)
    }

    /// For the console, as they begin to be asked for.
    pub(super) fn are_lacking(&self) -> Option<String> {
        let ((first, _), (last, _)) = (self.lacks.first_key_value()?.0, self.lacks.last_key_value()?.0);
        Some(format!(
            "regions: a return: {} actions of steps {} to {} were never sent here, in places that are worked out here: they are asked for",
            self.lacks.len(),
            first.0,
            last.0
        ))
    }

    /// For the console, once nothing more comes.
    pub(super) fn are_missing(&mut self) -> Option<String> {
        let (many, first, last) = self.missing.take()?;
        Some(format!(
            "regions: a return goes on without {many} actions of steps {} to {} that somebody's notes name and nobody gave: what they did in places that are worked out here is missing",
            first.0, last.0
        ))
    }

    /// Those that came, for `job`.
    pub(super) fn of(&self, job: &Job) -> Vec<SignedEntry> {
        let mut named: BTreeMap<Frame, Vec<&Hash>> = BTreeMap::new();
        job.named.iter().for_each(|n| named.entry(n.at).or_default().push(&n.act));
        let is = |(id, e): &(&EntryRef, &SignedEntry)| {
            named.get(&e.entry.stamp).is_some_and(|all| all.iter().any(|n| names_act(n, id)))
        };
        self.got.iter().filter(is).map(|(_, e)| e.clone()).collect()
    }

    /// Asks for what isn't under way yet: of one after the other, one lot at a time of each.
    pub(super) fn ask(&mut self, s: &Step<'_>, apart: &mut ApartPlayers) {
        let gone: BTreeSet<MemberKey> =
            self.lacks.values().flatten().filter(|m| !s.linked.contains(m)).copied().collect();
        for who in gone {
            let all: Vec<Name> = self.lacks.keys().copied().collect();
            self.under_way.remove(&who);
            self.gives_none(&who, &all);
        }
        for who in s.linked.iter().filter(|m| !self.under_way.contains_key(*m)).copied().collect::<Vec<_>>() {
            let first = |by: &BTreeSet<MemberKey>| by.first() == Some(&who);
            let acts: Vec<Name> =
                self.lacks.iter().filter(|(_, by)| first(by)).map(|(n, _)| *n).take(MAX_NAMED_ACTS).collect();
            let Some((from, _)) = acts.first().copied() else { continue };
            let what = ApartOf { of: who, old: None, from, ask: ApartAsk::Acts { acts } };
            if apart.ask(s.line, who, what.clone(), s.now) {
                self.under_way.insert(who, what);
            }
        }
    }

    /// `by` hasn't got these: the next one is asked, if there is one.
    fn gives_none(&mut self, by: &MemberKey, which: &[Name]) {
        for n in which {
            let Some(others) = self.lacks.get_mut(n) else { continue };
            others.remove(by);
            if others.is_empty() {
                self.lacks.remove(n);
                let (many, first, last) = self.missing.unwrap_or((0, n.0, n.0));
                self.missing = Some((many + 1, first.min(n.0), last.max(n.0)));
            }
        }
    }

    pub(super) fn didnt_come(&mut self, by: MemberKey, what: &ApartOf) {
        if self.under_way.get(&by) == Some(what)
            && let ApartAsk::Acts { acts } = &what.ask
        {
            self.under_way.remove(&by);
            self.gives_none(&by, acts);
        }
    }

    /// An answer. How much of it was wrong.
    pub(super) fn came(
        &mut self,
        by: MemberKey,
        what: &ApartOf,
        (line, bytes): (LineId, &[u8]),
        is_signed: &mut dyn FnMut(&SignedEntry) -> bool,
    ) -> u64 {
        let ApartAsk::Acts { acts } = &what.ask else { return 0 };
        if self.under_way.get(&by) != Some(what) {
            return 0;
        }
        self.under_way.remove(&by);
        let all = acts_from_bytes(bytes);
        let mut wrong = u64::from(all.is_none());
        for e in all.unwrap_or_default() {
            let id = e.id();
            let asked = acts.iter().find(|(at, act)| *at == e.entry.stamp && names_act(act, &id));
            // Nothing that says who is a member comes this way.
            let fits = e.entry.line == line && matches!(e.entry.class, Class::Input | Class::Edit);
            match asked.filter(|_| fits && is_signed(&e)) {
                Some(n) => {
                    self.lacks.remove(n);
                    self.got.insert(id, e);
                }
                None => wrong += 1,
            }
        }
        self.gives_none(&by, acts);
        wrong
    }
}

#[cfg(test)]
mod tests {
    use pe_diverge::apart::acts_to_bytes;
    use pe_diverge::course::Named;
    use pe_seams::ChainId;
    use pe_seams::test_util::TestKeys;

    use super::*;

    const A: MemberKey = MemberKey([1; 32]);
    const B: MemberKey = MemberKey([2; 32]);
    const C: MemberKey = MemberKey([3; 32]);

    /// What a log has: these.
    struct Log(Vec<SignedEntry>);

    impl HoldsBack for Log {
        fn held_back(&self) -> Vec<pe_seams::holding::HeldBack> {
            Vec::new()
        }

        fn is_held_back(&self, _: &pe_seams::acting::ActAt) -> bool {
            false
        }

        fn holds(&self) -> Option<Holds> {
            None
        }

        fn holds_below(&self, _: Frame) -> Holds {
            Holds::default()
        }

        fn take_over(&mut self, _: &MemberKey, _: &[pe_seams::acting::ActAt]) -> bool {
            false
        }

        fn take_in(&mut self, _: &[MemberKey], _: &[(ChainId, u64, u64)], _: Option<Frame>) {}

        fn members_with_all(&self) -> Vec<MemberKey> {
            Vec::new()
        }

        fn held_of(&self, _: &MemberKey, _: Option<Frame>) -> Vec<SignedEntry> {
            Vec::new()
        }

        fn both_sides(
            &self,
            from: Frame,
            to: Frame,
            _: &[(ChainId, u64, u64)],
            more: &[SignedEntry],
        ) -> Option<BTreeMap<Frame, Vec<SignedEntry>>> {
            let mut out: BTreeMap<Frame, Vec<SignedEntry>> = BTreeMap::new();
            for e in self.0.iter().chain(more).filter(|e| (from..to).contains(&e.entry.stamp)) {
                out.entry(e.entry.stamp).or_default().push(e.clone());
            }
            Some(out)
        }

        fn all_here(&self, _: Frame) -> bool {
            true
        }

        fn chains_of(&self, _: &MemberKey) -> Vec<(ChainId, u64)> {
            Vec::new()
        }

        fn last_place(&self, _: &ChainId, _: u64, _: Frame) -> Option<u64> {
            None
        }

        fn stamp_from(&self, _: &ChainId, _: u64) -> Option<Frame> {
            None
        }
    }

    fn cell(x: i128) -> CellKey {
        CellKey { level: 0, c: [x, 0, 0] }
    }

    /// Six actions, one every ten frames from 100 on.
    fn six() -> Vec<SignedEntry> {
        let keys = TestKeys::new(9, 1);
        let mut b = pe_seams::test_util::EntryBuilder::new(&keys, 0);
        (0..6).map(|n| b.next(Class::Input, Frame(100 + 10 * n), Bytes::from_static(b"go"))).collect()
    }

    /// A job that works out cell 1, in which B and C name all but the last of `all`; that one lies in cell 2.
    fn job(all: &[SignedEntry]) -> Job {
        let mut job = Job::of(Frame(100), Some(Frame(200)));
        job.work.insert(cell(1), (Frame(100), Base::Common));
        let name = |(i, e): (usize, &SignedEntry)| Named {
            at: e.entry.stamp,
            act: pe_seams::noted::named_short(&e.id().0),
            cells: [cell(if i == 5 { 2 } else { 1 })].into(),
            by: [B, C].into(),
        };
        job.named = std::sync::Arc::new(all.iter().enumerate().map(name).collect());
        job
    }

    fn step<'a>(linked: &'a [MemberKey], all: &'a Presences) -> Step<'a> {
        super::super::tests::step(HostTime(1), linked, all)
    }

    /// Hands what was asked for to `answer`, which says what comes of it. How often each was asked.
    fn answers(
        a: &mut Acts,
        linked: &[MemberKey],
        answer: &dyn Fn(MemberKey, &[Name]) -> Option<Vec<SignedEntry>>,
    ) -> Vec<MemberKey> {
        let (all, mut apart, mut asked) = (Presences::default(), ApartPlayers::default(), Vec::new());
        while !a.are_here() {
            a.ask(&step(linked, &all), &mut apart);
            let under: Vec<_> = a.under_way.iter().map(|(m, w)| (*m, w.clone())).collect();
            assert!(!under.is_empty() || a.are_here(), "nobody is asked, and it still waits");
            for (who, what) in under {
                asked.push(who);
                let ApartAsk::Acts { acts } = &what.ask else { panic!("{what:?}") };
                match answer(who, acts) {
                    Some(e) => _ = a.came(who, &what, (LineId::origin(), &acts_to_bytes(&e)), &mut |_| true),
                    None => a.didnt_come(who, &what),
                }
                apart = ApartPlayers::default();
            }
        }
        asked
    }

    /// (@domain-eng, case 4 in 721) Only what is lacking in a place that is worked out here is asked for: not what the log has, nor what was done elsewhere. What one hasn't got the next one is asked for, and
    /// all that came goes along with the job. Red with nothing asked for, as it was.
    #[test]
    fn what_was_never_sent_here_is_asked_for_of_whoever_names_it() {
        let all = six();
        let (job, log) = (job(&all), Log(all[..2].to_vec()));
        let mut a = Acts::default();
        a.are_for(&job, Some(&log));
        assert_eq!(a.lacks.keys().map(|(f, _)| f.0).collect::<Vec<_>>(), [120, 130, 140]);
        assert!(a.are_lacking().is_some_and(|l| l.contains("3 actions of steps 120 to 140")), "{:?}", a.are_lacking());
        let asked = answers(&mut a, &[B, C], &|who, acts| {
            let has = |e: &&SignedEntry| acts.iter().any(|(f, _)| *f == e.entry.stamp);
            // B has the first of them only.
            Some(all.iter().filter(has).filter(|e| who == C || e.entry.stamp == Frame(120)).cloned().collect())
        });
        assert_eq!(asked, [B, C]);
        assert_eq!(a.are_missing(), None);
        let of: Vec<u64> = a.of(&job).iter().map(|e| e.entry.stamp.0).collect();
        assert_eq!((of.len(), of.iter().min(), of.iter().max()), (3, Some(&120), Some(&140)));
        // Once more nothing is asked for: all of it is here.
        a.are_for(&job, Some(&log));
        assert!(a.are_here());
    }

    /// Whoever doesn't answer is asked once, and whoever has gone isn't waited for. Then it goes on, and says how many are missing. What nobody signed counts as missing, and as wrong. Red if it goes on without a word.
    #[test]
    fn what_nobody_gives_is_missing_and_said_to_be() {
        let all = six();
        let (job, log) = (job(&all), Log(Vec::new()));
        for linked in [&[B, C][..], &[C], &[A], &[]] {
            let mut a = Acts::default();
            a.are_for(&job, Some(&log));
            let there: Vec<MemberKey> = [B, C].into_iter().filter(|m| linked.contains(m)).collect();
            assert_eq!(answers(&mut a, linked, &|_, _| None), there);
            assert!(a.are_missing().is_some_and(|l| l.contains("without 5 actions of steps 100 to 140")), "{linked:?}");
            assert_eq!((a.are_missing(), a.of(&job).len()), (None, 0));
        }
        let mut a = Acts::default();
        a.are_for(&job, Some(&log));
        let (none, mut apart) = (Presences::default(), ApartPlayers::default());
        a.ask(&step(&[B], &none), &mut apart);
        let what = a.under_way[&B].clone();
        assert_eq!(a.came(B, &what, (LineId::origin(), &acts_to_bytes(&all[..5])), &mut |_| false), 5);
        assert_eq!((a.are_here(), a.of(&job).len()), (true, 0));
        assert!(a.are_missing().is_some());
    }
}
