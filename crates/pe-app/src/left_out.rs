//! (Regions; world-model.md 3.5c, divergence.md 4.5k) Edits that are refused for everybody after all, once this machine has settled their frame with what
//! they did: what is there without them is worked out beside the game, by the way of a return ([`crate::returning`]), and goes in as
//! of the frame from which on the log alone refuses them.
//!
//! - **As long as an edit can still be refused,** all is written down from its frame on ([`Returns::may_leave_out_from`]).
//! - **Several with the same frame go in at once,** and others one after the other, the earlier first. While another one is left, or
//!   somebody is away, the kept time before becomes what it is without the first ones too ([`Job::keep`]).
//! - **Where it can't be worked out** (a script lies there), the cells are fetched from somebody who signed that the thing wasn't found: they
//!   had the place and stepped it without the edit. If none of them is here, or nothing was written down from back then, it
//!   stays as it is, and nothing waits. If others have it otherwise, that shows as any other difference and is put right (4.5h).
//!
//! Whoever hadn't settled the frame steps it again without the edit, and has nothing to do here. Whoever had, and saw nothing of the edit, waits for
//! the word of those who did: something it set going may have come to them.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use pe_diverge::course::Whose;
use pe_diverge::returned::Base;
use pe_diverge::{Did, Job};
use pe_seams::returning::{Left, Returns};
use pe_seams::{CellKey, EntryRef, Frame, HostTime, MemberKey};

use crate::returning::Returning;
use crate::walking::Walking;

/// How long until it is tried again after something came between, and how often.
const AGAIN: Duration = Duration::from_secs(2);
const TRIES: u32 = 10;

/// An edit that is refused for good.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    pub at: Frame,
    /// From this frame on it is refused by the log alone.
    pub from: Frame,
    /// Who signed that the thing wasn't found, and counted.
    pub by: Vec<MemberKey>,
}

/// What it goes by in a tick.
pub struct Now<'a> {
    /// The first frame of an edit that can still be refused.
    pub may_refuse_from: Option<Frame>,
    pub refused: &'a BTreeMap<EntryRef, Refusal>,
    /// All parts of the world fit up to here.
    pub settled: Frame,
    /// Somebody else is away, so the time before still counts for them.
    pub apart: bool,
    pub linked: &'a [MemberKey],
    pub now: HostTime,
}

/// What it does it to.
pub trait Here {
    fn writes_down_from(&mut self, from: Option<Frame>);
    /// Frames are being stepped again: what is noted isn't sure until then.
    fn steps_again(&mut self) -> bool;
    fn left_by(&mut self, edits: &BTreeSet<EntryRef>, from: Frame) -> Option<Left>;
    /// Whether it was taken.
    fn work_out(&mut self, job: Job) -> bool;
    fn is_working(&self) -> bool;
    fn came_of_it(&mut self) -> Option<Did>;
    fn fetch(&mut self, cells: &BTreeSet<CellKey>, from: MemberKey);
    /// The first frame of the last ones, while somebody's word may still come on where things went in them
    /// ([`pe_diverge::Course::edits_needed_from`]).
    fn needed_from(&self) -> Option<Frame>;
}

/// The game itself.
pub struct Game<'a> {
    pub replica: &'a mut dyn Returns,
    pub returning: &'a mut Returning,
    pub walking: &'a mut Walking,
    pub me: MemberKey,
    pub hz: f64,
    pub now: HostTime,
}

impl Here for Game<'_> {
    fn writes_down_from(&mut self, from: Option<Frame>) {
        self.replica.may_leave_out_from(from);
    }

    fn steps_again(&mut self) -> bool {
        self.replica.steps_again()
    }

    fn left_by(&mut self, edits: &BTreeSet<EntryRef>, from: Frame) -> Option<Left> {
        self.replica.left_by(edits, from)
    }

    fn work_out(&mut self, job: Job) -> bool {
        self.returning.place(job, self.me, self.hz, self.now)
    }

    fn is_working(&self) -> bool {
        self.returning.is_placing()
    }

    fn came_of_it(&mut self) -> Option<Did> {
        self.returning.take_placed()
    }

    fn fetch(&mut self, cells: &BTreeSet<CellKey>, from: MemberKey) {
        self.walking.take_from(cells, from);
    }

    fn needed_from(&self) -> Option<Frame> {
        self.returning.course()?.edits_needed_from(self.now)
    }
}

struct Doing {
    edits: BTreeSet<EntryRef>,
    cells: BTreeSet<CellKey>,
    by: BTreeSet<MemberKey>,
}

/// ([Module docs](self))
#[derive(Default)]
pub struct LeftOut {
    /// Those there is nothing left to do about.
    done: BTreeSet<EntryRef>,
    doing: Option<Doing>,
    tries: u32,
    next: Option<HostTime>,
    said: Vec<String>,
}

impl LeftOut {
    pub fn take_lines(&mut self) -> Vec<String> {
        std::mem::take(&mut self.said)
    }

    /// The running world is another one from here on, which somebody else gave.
    pub fn begin_anew(&mut self) {
        (self.doing, self.tries, self.next) = (None, 0, None);
    }

    pub fn step(&mut self, now: &Now<'_>, here: &mut dyn Here) {
        self.done.retain(|id| now.refused.contains_key(id));
        if self.doing.is_some() {
            self.go_on(now, here);
        }
        let left = now.refused.iter().filter(|(id, _)| !self.done.contains(id));
        let first = left.clone().map(|(_, r)| r.at).chain(now.may_refuse_from).min();
        // One that is in may have to be worked out once more (@chunks-reviewer).
        here.writes_down_from(first.into_iter().chain(here.needed_from()).min());
        if self.doing.is_some() || self.next.is_some_and(|at| now.now < at) || here.steps_again() {
            return;
        }
        let Some(from) = left.clone().map(|(_, r)| r.from).min().filter(|from| *from <= now.settled) else { return };
        let (due, later): (Vec<_>, Vec<_>) = left.partition(|(_, r)| r.from == from);
        let edits: BTreeSet<EntryRef> = due.iter().map(|(id, _)| **id).collect();
        let by: BTreeSet<MemberKey> = due.iter().flat_map(|(_, r)| &r.by).copied().collect();
        let apart = due.iter().map(|(_, r)| r.at).min().unwrap_or(from);
        let Some(of) = here.left_by(&edits, apart) else {
            // Nothing was written down from back then. If others have it otherwise, that shows as any other difference.
            self.said
                .push(format!("regions: what {} edits did that don't count isn't known here any more", edits.len()));
            self.done.extend(edits);
            return;
        };
        if !of.came_later.is_empty() {
            // They came here with what the edits had done.
            self.get(&of.came_later, &by, now, here, "came here later");
        }
        let cells: BTreeSet<CellKey> = of.cells.keys().copied().collect();
        let work: BTreeMap<CellKey, (Frame, Base)> =
            of.cells.into_iter().map(|(c, f)| (c, (f, Base::Common))).collect();
        let whose = |who: &MemberKey| Whose { old: None, who: *who };
        let job = Job {
            // Something they set going may have come to places of others, who hear of it and work it out too, and from others to a place here,
            // where the edits themselves did nothing (@chunks-reviewer).
            disputed: work.clone(),
            work,
            // Whoever had more of it: each gives only what they were there for.
            ours: now.linked.iter().map(whose).collect(),
            made: of.made,
            without: edits.clone(),
            keep: now.apart || !later.is_empty() || now.may_refuse_from.is_some_and(|f| f < from),
            ..Job::of(apart, Some(from))
        };
        if here.work_out(job) {
            let (n, m) = (edits.len(), cells.len());
            self.said.push(format!("regions: {n} edits don't count after all, {m} places are worked out without them"));
            self.doing = Some(Doing { edits, cells, by });
        }
    }

    fn go_on(&mut self, now: &Now<'_>, here: &mut dyn Here) {
        let did = match here.came_of_it() {
            Some(did) => did,
            None if here.is_working() => return,
            // A return came first.
            None => Did::Gone,
        };
        let Some(d) = self.doing.take() else { return };
        let gives_up = match did {
            Did::Swapped | Did::Worked => false,
            Did::Gone if self.tries < TRIES => {
                (self.tries, self.next) = (self.tries + 1, Some(now.now.plus(AGAIN)));
                return;
            }
            Did::Gone | Did::Cant | Did::Open => true,
        };
        (self.tries, self.next) = (0, None);
        if gives_up {
            self.get(&d.cells, &d.by, now, here, &format!("{did:?}"));
        }
        self.done.extend(d.edits);
    }

    /// These places are fetched from one of those who had them and stepped them without the edits, if one is here.
    fn get(
        &mut self,
        cells: &BTreeSet<CellKey>,
        by: &BTreeSet<MemberKey>,
        now: &Now<'_>,
        here: &mut dyn Here,
        why: &str,
    ) {
        match by.iter().find(|m| now.linked.contains(m)) {
            Some(who) => {
                self.said.push(format!("regions: {} places without them are fetched ({why})", cells.len()));
                here.fetch(cells, *who);
            }
            None => self.said.push(format!("regions: {} places stay as they are ({why})", cells.len())),
        }
    }
}

#[cfg(test)]
mod tests {
    use pe_seams::Hash;

    use super::*;

    const A: MemberKey = MemberKey([1; 32]);
    const B: MemberKey = MemberKey([2; 32]);

    fn at(secs: f64) -> HostTime {
        HostTime((secs * 1e9) as i64)
    }

    fn edit(n: u8) -> EntryRef {
        EntryRef(Hash([n; 32]))
    }

    fn cell(n: u8) -> CellKey {
        CellKey { level: 0, c: [i128::from(n), 0, 0] }
    }

    fn refusal(f: u64, from: u64) -> Refusal {
        Refusal { at: Frame(f), from: Frame(from), by: vec![A, B] }
    }

    /// Each edit did something in the cell of its number, from its frame on.
    #[derive(Default)]
    struct Fake {
        at: BTreeMap<EntryRef, Frame>,
        writes: Option<Frame>,
        steps: bool,
        jobs: Vec<Job>,
        working: bool,
        did: Option<Did>,
        fetched: Vec<(BTreeSet<CellKey>, MemberKey)>,
        /// Nothing was written down before this frame, and these cells came here only later.
        written_from: Frame,
        came_later: BTreeSet<CellKey>,
        needed_from: Option<Frame>,
    }

    impl Here for Fake {
        fn writes_down_from(&mut self, from: Option<Frame>) {
            self.writes = from;
        }

        fn steps_again(&mut self) -> bool {
            self.steps
        }

        fn left_by(&mut self, edits: &BTreeSet<EntryRef>, from: Frame) -> Option<Left> {
            let of = |id: &EntryRef| Some((cell(id.0.0[0]), *self.at.get(id)?));
            let cells: BTreeMap<CellKey, Frame> = edits.iter().filter_map(of).collect();
            let came_later = self.came_later.clone();
            (from >= self.written_from).then(|| Left { cells, came_later, ..Left::default() })
        }

        fn work_out(&mut self, job: Job) -> bool {
            assert!(!self.working, "one after the other");
            self.jobs.push(job);
            self.working = true;
            true
        }

        fn is_working(&self) -> bool {
            self.working
        }

        fn came_of_it(&mut self) -> Option<Did> {
            self.did.take().inspect(|_| self.working = false)
        }

        fn fetch(&mut self, cells: &BTreeSet<CellKey>, from: MemberKey) {
            self.fetched.push((cells.clone(), from));
        }

        fn needed_from(&self) -> Option<Frame> {
            self.needed_from
        }
    }

    fn tick(l: &mut LeftOut, here: &mut Fake, refused: &BTreeMap<EntryRef, Refusal>, settled: u64, secs: f64) {
        let now =
            Now { may_refuse_from: None, refused, settled: Frame(settled), apart: false, linked: &[B], now: at(secs) };
        l.step(&now, here);
    }

    fn fake(edits: &[(u8, u64)]) -> Fake {
        Fake { at: edits.iter().map(|(n, f)| (edit(*n), Frame(*f))).collect(), ..Fake::default() }
    }

    /// It goes in as of the frame the log names, once that is settled, and once. Until then all is written down from the edit's frame on.
    /// Red if it begins before that frame is settled, while frames are stepped again, or once more after it is in.
    #[test]
    fn it_is_worked_out_once_its_refusal_is_settled() {
        let refused = [(edit(1), refusal(100, 700))].into();
        let (mut l, mut here) = (LeftOut::default(), fake(&[(1, 100)]));
        tick(&mut l, &mut here, &refused, 699, 1.0);
        assert_eq!((here.jobs.len(), here.writes), (0, Some(Frame(100))));
        here.steps = true;
        tick(&mut l, &mut here, &refused, 700, 2.0);
        assert_eq!(here.jobs.len(), 0);
        here.steps = false;
        tick(&mut l, &mut here, &refused, 700, 3.0);
        let job = &here.jobs[0];
        assert_eq!((job.apart, job.as_of, job.keep), (Frame(100), Some(Frame(700)), false));
        assert_eq!(job.without, [edit(1)].into());
        assert_eq!(job.work, [(cell(1), (Frame(100), Base::Common))].into());
        assert!(job.is_for_places() && job.disputed == job.work, "the others hear where things went from there");
        assert_eq!(job.ours.iter().map(|w| w.who).collect::<Vec<_>>(), [B], "they may have had more of it");
        tick(&mut l, &mut here, &refused, 800, 4.0);
        assert_eq!(here.writes, Some(Frame(100)), "until it is in");
        here.did = Some(Did::Swapped);
        for i in 0..5 {
            tick(&mut l, &mut here, &refused, 900, 5.0 + f64::from(i));
        }
        assert_eq!((here.jobs.len(), here.writes, here.fetched.len()), (1, None, 0));
    }

    /// One that did nothing here is handed in all the same, with nothing to work out: something it set going elsewhere may have come here. One from
    /// before anything was written down is over at once. Red with the first one over at once too.
    #[test]
    fn an_edit_that_did_nothing_here_may_have_set_something_going() {
        let refused = [(edit(1), refusal(100, 700))].into();
        let (mut l, mut here) = (LeftOut::default(), fake(&[]));
        tick(&mut l, &mut here, &refused, 700, 1.0);
        assert!(here.jobs.len() == 1 && here.jobs[0].work.is_empty() && here.jobs[0].is_for_places());
        (here.did, here.needed_from) = (Some(Did::Swapped), Some(Frame(100)));
        tick(&mut l, &mut here, &refused, 700, 2.0);
        tick(&mut l, &mut here, &refused, 700, 3.0);
        assert_eq!((here.jobs.len(), here.writes), (1, Some(Frame(100))), "a word that comes late needs it");
        here.needed_from = None;
        tick(&mut l, &mut here, &refused, 700, 122.0);
        assert_eq!((here.jobs.len(), here.writes), (1, None));
        let (mut l, mut here) = (LeftOut::default(), Fake { written_from: Frame(101), ..fake(&[]) });
        tick(&mut l, &mut here, &refused, 700, 1.0);
        tick(&mut l, &mut here, &refused, 700, 2.0);
        assert_eq!((here.jobs.len(), here.writes), (0, None));
    }

    /// (@chunks-reviewer) Every now and then an edit is refused, each time before the word about the last one can't come any more: it is written
    /// down from the last one's frame on, not from the first one's. Red with the first frame ever kept.
    #[test]
    fn what_is_written_down_goes_on_with_the_edits() {
        let (mut l, mut here) = (LeftOut::default(), fake(&[]));
        let mut refused = BTreeMap::new();
        for n in 1..=10u8 {
            let f = 6_000 * u64::from(n);
            refused.insert(edit(n), refusal(f, f + 600));
            tick(&mut l, &mut here, &refused, f + 600, 100.0 * f64::from(n));
            assert_eq!(here.jobs.len(), usize::from(n));
            (here.did, here.needed_from) = (Some(Did::Swapped), Some(Frame(f)));
            tick(&mut l, &mut here, &refused, f + 700, 100.0 * f64::from(n) + 2.0);
            assert_eq!(here.writes, Some(Frame(f)), "the {n}th");
        }
    }

    /// A place that came here only after the edit was given with what the edit had done: it is fetched once more, from somebody who stepped it
    /// without. Red with it left as it is.
    #[test]
    fn a_place_that_came_later_is_fetched_again() {
        let refused = [(edit(1), refusal(100, 700))].into();
        let (mut l, mut here) = (LeftOut::default(), Fake { came_later: [cell(9)].into(), ..fake(&[(1, 100)]) });
        for i in 0..4 {
            tick(&mut l, &mut here, &refused, 700, f64::from(i));
            here.did = here.working.then_some(Did::Swapped);
        }
        assert_eq!((here.jobs.len(), here.fetched), (1, vec![([cell(9)].into(), B)]));
    }

    /// Of three, two refused from the same frame on go in together, and the third after them. The time before is kept as long as one is left,
    /// or can still be refused. Red with what comes later forgotten.
    #[test]
    fn others_go_in_one_after_the_other() {
        let refused = [(edit(1), refusal(100, 700)), (edit(2), refusal(90, 700)), (edit(3), refusal(80, 750))].into();
        let (mut l, mut here) = (LeftOut::default(), fake(&[(1, 100), (2, 90), (3, 80)]));
        tick(&mut l, &mut here, &refused, 800, 1.0);
        assert_eq!((here.jobs[0].apart, here.jobs[0].as_of, here.jobs[0].keep), (Frame(90), Some(Frame(700)), true));
        assert_eq!(here.jobs[0].without, [edit(1), edit(2)].into());
        here.did = Some(Did::Swapped);
        tick(&mut l, &mut here, &refused, 800, 2.0);
        assert_eq!((here.jobs[1].apart, here.jobs[1].as_of, here.jobs[1].keep), (Frame(80), Some(Frame(750)), false));

        let (mut l, mut here) = (LeftOut::default(), fake(&[(1, 100)]));
        let one = [(edit(1), refusal(100, 700))].into();
        let now = Now {
            may_refuse_from: Some(Frame(650)),
            refused: &one,
            settled: Frame(700),
            apart: false,
            linked: &[],
            now: at(1.0),
        };
        l.step(&now, &mut here);
        assert!(here.jobs[0].keep, "the other one may need the time from 650 on");
    }

    /// Something came between: it is tried again a little later, and not for ever.
    #[test]
    fn it_is_tried_again_if_a_return_came_first() {
        let refused = [(edit(1), refusal(100, 700))].into();
        let (mut l, mut here) = (LeftOut::default(), fake(&[(1, 100)]));
        tick(&mut l, &mut here, &refused, 700, 1.0);
        here.did = Some(Did::Gone);
        tick(&mut l, &mut here, &refused, 700, 1.5);
        assert_eq!(here.jobs.len(), 1, "not at once");
        for i in 0..200 {
            here.did = here.working.then_some(Did::Gone);
            tick(&mut l, &mut here, &refused, 700, 2.0 + f64::from(i));
        }
        assert_eq!((here.jobs.len(), here.writes), (1 + TRIES as usize, None));
    }

    /// Where a script lies it is fetched from somebody who had the place without the edit, if one is here. Else it stays.
    #[test]
    fn where_it_can_t_be_worked_out_it_is_fetched() {
        for (linked, fetched) in [(&[B][..], vec![([cell(1)].into(), B)]), (&[][..], vec![])] {
            let refused: BTreeMap<EntryRef, Refusal> = [(edit(1), refusal(100, 700))].into();
            let (mut l, mut here) = (LeftOut::default(), fake(&[(1, 100)]));
            for i in 0..4 {
                let (settled, now) = (Frame(700), at(f64::from(i)));
                l.step(
                    &Now { may_refuse_from: None, refused: &refused, settled, apart: false, linked, now },
                    &mut here,
                );
                here.did = here.working.then_some(Did::Cant);
            }
            assert_eq!((here.jobs.len(), here.fetched), (1, fetched));
        }
    }
}
