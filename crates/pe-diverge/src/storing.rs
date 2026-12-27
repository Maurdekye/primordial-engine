//! (Regions, step S; `47-storing-far-places.md` 2) A member stores places that they aren't in: they ask whoever is there what has changed
//! since they were told last, fetch that ([`crate::Cells::ask_far`]), and say what is on their disk.
//!
//! - **Whoever stores asks, nobody pushes,** one question at a time for each member. What to ask whom, and when, is the driver's to say.
//! - **Whoever is asked keeps the state they told of last** for each who asks, so that an answer costs what has changed since, and nothing in
//!   an idle world ([`pe_seams::Part::changed`]). The states share what is the same in both. If that one is gone, all cells are named.
//! - **A long list comes in portions** of one state, however far the world has gone on meanwhile, and is worked out once. Nobody gets a new
//!   one more often than every [`ANEW`]: the first names all cells, on the simulation's thread.
//! - **Never more than [`EACH`] bytes a second of each member, and [`ALL`] in all,** over a while: a [`Purse`].
//! - **"It is stored" is the word that lets the giver forget a place** ([`Storing::unstored`]). So it is said only of what is on the disk,
//!   with its hash, and it counts only for the same hash, and never for a guess: only where its state still is can it be worked out again,
//!   once those who are silent are heard.
//!
//! Sans-IO, and it decides nothing that has to agree between machines.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use pe_seams::{CellIs, CellKey, Frame, Hash, HostTime, LineId, MemberKey, Part};

use crate::cells::{MAX_CELLS, SILENT};
use crate::ladder::Diverge;
use crate::msg::{Key, Msg};

/// For how long what was told is remembered with nobody asking on.
pub const FORGETS: Duration = Duration::from_secs(300);
/// So long after a list was worked out for somebody no other one is.
pub const ANEW: Duration = Duration::from_secs(1);
/// The bytes a second that go for storing, from each member and in all.
pub const EACH: f64 = 10_000.0;
pub const ALL: f64 = 100_000.0;
/// So many seconds' worth of them may go at once: a round's.
const SAVED_UP: f64 = 30.0;
/// About what a cell takes in an answer.
pub(crate) const A_CELL: usize = 82;

/// What somebody wants to know.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Asked {
    pub re: u32,
    /// The state that they were told of last, whole; `None` for whoever begins.
    pub since: Option<Frame>,
    /// How the list goes on that they are being told, of that state, after that cell.
    pub on: Option<(Frame, CellKey)>,
}

/// What somebody says has changed at theirs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SaysChanged {
    /// Of which state.
    pub at: Frame,
    /// These are all the cells that hold anything there, and not only those that changed: they don't know any more what they told last. So
    /// a cell that has become empty isn't among them, and whoever stores has to ask for those that they have themselves.
    pub all: bool,
    /// The list goes on ([`Asked::on`]).
    pub more: bool,
    pub cells: Vec<CellIs>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StoreEvent {
    /// `asker` wants to know what has changed. Answered with [`Storing::tell`].
    Asked { asker: MemberKey, asked: Asked },
    /// The answer to [`Storing::ask`].
    Says { from: MemberKey, says: SaysChanged },
    /// Nothing came of it.
    Silent { from: MemberKey },
    /// `by` is about to leave, and wants to be asked before that ([`Storing::call`]).
    Calls { by: MemberKey },
}

/// Bytes that may go, so many a second. What is spent is known only once it has come, so it may be in debt.
#[derive(Clone, Copy, Debug)]
pub struct Purse {
    a_second: f64,
    left: f64,
    at: HostTime,
}

impl Purse {
    pub fn new(a_second: f64, now: HostTime) -> Purse {
        Purse { a_second, left: a_second * SAVED_UP, at: now }
    }

    fn fill(&mut self, now: HostTime) {
        let more = now.secs_since(self.at).max(0.0) * self.a_second;
        (self.left, self.at) = ((self.left + more).min(self.a_second * SAVED_UP), now.max(self.at));
    }

    pub fn has(&mut self, now: HostTime) -> bool {
        self.fill(now);
        self.left > 0.0
    }

    pub fn spend(&mut self, bytes: usize, now: HostTime) {
        self.fill(now);
        self.left -= bytes as f64;
    }
}

/// A question under way.
#[derive(Clone, Copy, Debug)]
struct Question {
    #[allow(
        dead_code,
        reason = "nobody stores far places separately any more: `exchange` asks instead. Goes with `Rounds` of pe-app after v0.4.0"
    )]
    asked: Asked,
    until: HostTime,
}

/// A state, by its frame.
type State = (Frame, Arc<dyn Part>);

/// What somebody is told of this member's.
#[derive(Clone, Debug)]
struct Told {
    /// The state they are told of, and the one that it is compared with, if they knew one that is still here.
    now: State,
    than: Option<State>,
    /// What is other in it, all of it, and since when that is known.
    list: Vec<CellIs>,
    since: HostTime,
    last: HostTime,
    /// What they were told of and haven't said is on their disk, as it was told last.
    owed: BTreeMap<CellKey, CellIs>,
    /// The state of which they were told all cells, and whether they have everything of it, also what wasn't in that list.
    first: (Frame, bool),
}

/// What this member asks of others to store it, and what others who store ask of it.
#[derive(Clone, Debug, Default)]
pub struct Storing {
    last_re: u32,
    under_way: BTreeMap<MemberKey, Question>,
    purses: BTreeMap<MemberKey, Purse>,
    all: Option<Purse>,
    asked: BTreeMap<MemberKey, Asked>,
    told: BTreeMap<MemberKey, Told>,
    events: Vec<StoreEvent>,
    out: Vec<(MemberKey, Msg)>,
}

impl Storing {
    /// Whether anything may be asked of `of` now: nothing is under way to them, and neither they nor all together have sent too much lately.
    pub fn may_ask(&mut self, of: &MemberKey, now: HostTime) -> bool {
        let each = self.purses.entry(*of).or_insert_with(|| Purse::new(EACH, now)).has(now);
        let all = self.all.get_or_insert_with(|| Purse::new(ALL, now)).has(now);
        each && all && !self.under_way.contains_key(of)
    }

    /// So much came from `from` to be stored.
    pub fn came(&mut self, from: &MemberKey, bytes: usize, now: HostTime) {
        self.purses.entry(*from).or_insert_with(|| Purse::new(EACH, now)).spend(bytes, now);
        self.all.get_or_insert_with(|| Purse::new(ALL, now)).spend(bytes, now);
    }

    /// Asks `of` what has changed at theirs since the state of `since`, or for the next portion of what they are telling. The answer is
    /// [`StoreEvent::Says`], or [`StoreEvent::Silent`].
    pub fn ask(
        &mut self,
        line: LineId,
        of: MemberKey,
        (since, on): (Option<Frame>, Option<(Frame, CellKey)>),
        now: HostTime,
    ) {
        self.last_re = self.last_re.wrapping_add(1);
        let re = self.last_re;
        self.under_way.insert(of, Question { asked: Asked { re, since, on }, until: now.plus(SILENT) });
        self.out
            .push((of, Msg::StoreAsk { at: Key::new(line, Frame(0)), root: Hash::ZERO, re, since, on, call: false }));
    }

    /// Answers `asker` with what is here as of `now`, this member's newest state that it has stated. Nothing is said if they
    /// haven't asked, or want another list so soon.
    pub fn tell(&mut self, line: LineId, asker: MemberKey, now: State, time: HostTime) {
        let Some(Asked { re, since, on }) = self.asked.remove(&asker) else { return };
        let goes_on = |t: &Told| on.is_some_and(|(f, _)| t.now.0 == f);
        if self.told.get(&asker).is_some_and(|t| !goes_on(t) && time < t.since.plus(ANEW)) {
            return;
        }
        let was = self.told.remove(&asker);
        let (told, after) = match (was, on) {
            (Some(t), Some((f, after))) if t.now.0 == f => (Told { last: time, ..t }, Some(after)),
            (was, _) => {
                let before = was.as_ref().map(|t| (t.owed.clone(), t.first));
                // What they know is the state they were told of last, or, if they never heard the end of that, the one before.
                let known = was.into_iter().flat_map(|t| [Some(t.now), t.than]).flatten();
                let than = since.and_then(|f| known.into_iter().find(|s| s.0 == f));
                let list = now.1.changed(than.as_ref().map(|t| &*t.1));
                let (mut owed, first) = match (&than, before) {
                    (Some(_), Some(before)) => before,
                    _ => (BTreeMap::new(), (now.0, false)),
                };
                owed.extend(list.iter().map(|c| (c.cell, *c)));
                (Told { now, than, list, since: time, last: time, owed, first }, None)
            }
        };
        let rest = &told.list[after.map_or(0, |a| told.list.partition_point(|c| c.cell <= a))..];
        let (cells, more) = (rest[..rest.len().min(MAX_CELLS)].to_vec(), rest.len() > MAX_CELLS);
        let (at, all) = (Key::new(line, told.now.0), told.than.is_none());
        self.out.push((asker, Msg::StoreSays { at, root: Hash::ZERO, re, all, more, cells }));
        self.told.insert(asker, told);
    }

    /// Tells `to` that these cells are on the disk as they have them, each with the hash of what lies in it.
    pub fn say_stored(&mut self, line: LineId, to: MemberKey, cells: &[(CellKey, Hash)]) {
        for cells in cells.chunks(MAX_CELLS) {
            let at = Key::new(line, Frame(0));
            self.out.push((to, Msg::Stored { at, root: Hash::ZERO, cells: cells.to_vec() }));
        }
    }

    /// Tells `to` that all they had as of `f`, a list of all their cells, is on the disk, also what wasn't in the list since nothing lay there
    /// any more.
    pub fn say_all_stored(&mut self, line: LineId, to: MemberKey, f: Frame) {
        self.out.push((to, Msg::Stored { at: Key::new(line, f), root: Hash::ZERO, cells: Vec::new() }));
    }

    /// Asks `to`, who stores this member's places, to ask now what has changed: this member is about to leave.
    pub fn call(&mut self, line: LineId, to: MemberKey) {
        let (at, root) = (Key::new(line, Frame(0)), Hash::ZERO);
        self.out.push((to, Msg::StoreAsk { at, root, re: 0, since: None, on: None, call: true }));
    }

    /// Whether `who` asks this member what to store.
    pub fn stores(&self, who: &MemberKey) -> bool {
        self.told.contains_key(who)
    }

    /// The cells of `now`, this member's newest state, that aren't on the disk of `who` as they are in it. `None`: nothing can be said to be,
    /// since they don't have all from before they asked first.
    pub fn unstored(&self, who: &MemberKey, now: &dyn Part) -> Option<BTreeSet<CellKey>> {
        let t = self.told.get(who).filter(|t| t.first.1)?;
        let since = now.changed(Some(&*t.now.1)).into_iter().map(|c| c.cell);
        Some(since.chain(t.owed.keys().copied()).collect())
    }

    pub fn events(&mut self) -> Vec<StoreEvent> {
        std::mem::take(&mut self.events)
    }

    #[allow(
        dead_code,
        reason = "nobody stores far places separately any more: `exchange` asks instead. Goes with `Rounds` of pe-app after v0.4.0"
    )]
    pub(crate) fn on_ask(&mut self, asker: MemberKey, asked: Asked) {
        // One waits for the driver, the newest.
        if self.asked.insert(asker, asked).is_some() {
            self.events.retain(|e| !matches!(e, StoreEvent::Asked { asker: a, .. } if *a == asker));
        }
        self.events.push(StoreEvent::Asked { asker, asked });
    }

    /// `false` for an answer that nobody asked for, or of another state than was asked for, or not in order.
    #[allow(
        dead_code,
        reason = "nobody stores far places separately any more: `exchange` asks instead. Goes with `Rounds` of pe-app after v0.4.0"
    )]
    pub(crate) fn on_says(&mut self, from: MemberKey, re: u32, says: SaysChanged, now: HostTime) -> bool {
        let Some(q) = self.under_way.get(&from).filter(|q| q.asked.re == re).copied() else { return false };
        self.under_way.remove(&from);
        self.came(&from, says.cells.len() * A_CELL, now);
        let goes_on = q.asked.on.filter(|(f, _)| *f == says.at).map(|(_, after)| after);
        let first = says.cells.first().map(|c| c.cell);
        let right = says.cells.is_sorted_by(|a, b| a.cell < b.cell)
            && goes_on.is_none_or(|after| first.is_none_or(|c| c > after))
            && !(says.more && says.cells.is_empty())
            // Whoever begins has nothing to compare with.
            && (says.all || q.asked.since.is_some());
        self.events.push(if right { StoreEvent::Says { from, says } } else { StoreEvent::Silent { from } });
        right
    }

    pub(crate) fn on_stored(&mut self, by: MemberKey, f: Frame, cells: &[(CellKey, Hash)]) {
        let Some(t) = self.told.get_mut(&by) else { return };
        t.first.1 |= f.0 > 0 && f == t.first.0;
        for (cell, hash) in cells {
            if t.owed.get(cell).is_some_and(|c| c.sure && c.hash == *hash) {
                t.owed.remove(cell);
            }
        }
    }

    #[allow(
        dead_code,
        reason = "nobody stores far places separately any more: `exchange` asks instead. Goes with `Rounds` of pe-app after v0.4.0"
    )]
    pub(crate) fn on_call(&mut self, by: MemberKey) {
        if !self.events.contains(&StoreEvent::Calls { by }) {
            self.events.push(StoreEvent::Calls { by });
        }
    }

    pub(crate) fn only_with(&mut self, members: &[MemberKey]) {
        let is = |k: &MemberKey| members.contains(k);
        self.under_way.retain(|k, _| is(k));
        self.purses.retain(|k, _| is(k));
        self.asked.retain(|k, _| is(k));
        self.told.retain(|k, _| is(k));
    }

    pub(crate) fn tick(&mut self, now: HostTime) -> Vec<(MemberKey, Msg)> {
        for (from, _) in self.under_way.extract_if(.., |_, q| now > q.until) {
            self.events.push(StoreEvent::Silent { from });
        }
        self.told.retain(|_, t| now <= t.last.plus(FORGETS));
        std::mem::take(&mut self.out)
    }
}

impl Diverge {
    /// (Regions, step S) What is asked for to be stored, and what others who store want to know ([`Storing`]).
    pub fn storing(&mut self) -> &mut Storing {
        &mut self.storing
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use pe_seams::presence::Zone;
    use pe_seams::{Lack, ObjectId, SharedCell};

    use super::*;
    use crate::CellAsk;

    const LINE: LineId = LineId(Hash([7; 32]));
    const A: MemberKey = MemberKey([1; 32]);
    const B: MemberKey = MemberKey([2; 32]);

    /// The number of a cell that is a guess.
    const GUESS: u8 = 9;

    thread_local! {
        static NAMED: Cell<usize> = const { Cell::new(0) };
    }

    /// Cells in a row, each with a number for what lies in it.
    #[derive(Clone, Debug)]
    struct Row(BTreeMap<CellKey, u8>);

    impl Part for Row {
        fn common(&self) -> Hash {
            Hash::ZERO
        }
        fn lacks(&self, _: &MemberKey) -> Vec<Lack> {
            Vec::new()
        }
        fn open(&self) -> Vec<(ObjectId, Option<CellKey>)> {
            Vec::new()
        }
        fn knows(&self, _: &MemberKey, _: ObjectId) -> bool {
            false
        }
        fn cells(&self, _: &MemberKey, _: &MemberKey, _: &[Lack]) -> Vec<SharedCell> {
            Vec::new()
        }
        fn shares(&self, _: &MemberKey, _: &MemberKey, _: &CellKey, _: &[Lack]) -> bool {
            false
        }
        fn thing(&self, _: ObjectId) -> Option<(CellKey, Hash)> {
            None
        }
        fn alone(&self, _: &MemberKey, _: &CellKey) -> bool {
            false
        }
        fn has_all(&self, _: &MemberKey, _: &MemberKey, _: &Lack) -> bool {
            false
        }
        fn asked(&self, _: &CellAsk, _: &Zone) -> Hash {
            Hash::ZERO
        }
        fn changed(&self, than: Option<&dyn Part>) -> Vec<CellIs> {
            let than = than.and_then(|t| t.as_any()?.downcast_ref::<Row>());
            let is_new = |(c, n): &(&CellKey, &u8)| than.is_none_or(|t| t.0.get(c) != Some(n));
            // The guess at a number has the same hash as that number.
            let is = |(c, n): &(&CellKey, &u8)| {
                let sure = **n != GUESS;
                CellIs { cell: **c, hash: Hash([**n - u8::from(!sure); 32]), sure }
            };
            let all: Vec<_> = self.0.iter().filter(is_new).map(|x| is(&x)).collect();
            NAMED.set(NAMED.get() + all.len());
            all
        }
        fn as_any(&self) -> Option<&dyn std::any::Any> {
            Some(self)
        }
    }

    fn s(secs: f64) -> HostTime {
        HostTime((secs * 1e9) as i64)
    }

    fn cell(n: i128) -> CellKey {
        CellKey { level: -5, c: [n, 0, 0] }
    }

    fn row(n: i128) -> Row {
        Row((0..n).map(|x| (cell(x), 1)).collect())
    }

    /// Two members: A stores, B is there.
    #[derive(Default)]
    struct Two {
        a: Storing,
        b: Storing,
    }

    impl Two {
        /// A asks, B answers with what it has at `f`, and A hears it.
        fn round(
            &mut self,
            ask: (Option<Frame>, Option<(Frame, CellKey)>),
            f: u64,
            has: &Row,
            now: f64,
        ) -> SaysChanged {
            self.a.ask(LINE, B, ask, s(now));
            for (to, m) in self.a.tick(s(now)) {
                let Msg::StoreAsk { re, since, on, call: false, .. } = Msg::decode(&m.encode().unwrap()).unwrap()
                else {
                    panic!("{m:?}")
                };
                assert_eq!(to, B);
                self.b.on_ask(A, Asked { re, since, on });
            }
            let [StoreEvent::Asked { asker: A, .. }] = self.b.events()[..] else { panic!("one question") };
            self.b.tell(LINE, A, (Frame(f), Arc::new(has.clone())), s(now));
            for (_, m) in self.b.tick(s(now)) {
                let Msg::StoreSays { at, re, all, more, cells, .. } = Msg::decode(&m.encode().unwrap()).unwrap() else {
                    panic!("{m:?}")
                };
                assert!(self.a.on_says(B, re, SaysChanged { at: at.frame, all, more, cells }, s(now)));
            }
            let mut heard = self.a.events();
            let Some(StoreEvent::Says { from: B, says }) = heard.pop() else { panic!("an answer") };
            says
        }
    }

    fn numbers(s: &SaysChanged) -> Vec<i128> {
        s.cells.iter().map(|c| c.cell.c[0]).collect()
    }

    /// First everything, in portions of one state though the world goes on meanwhile, then only what changed since that state. An idle
    /// world costs nothing, however large. Red with a portion taken from the newest state, with the change between the two missing, and with
    /// the list worked out anew for each portion.
    #[test]
    fn it_tells_only_what_changed_since_it_told_last() {
        let (mut two, mut world) = (Two::default(), row(700));
        let first = two.round((None, None), 100, &world, 0.0);
        assert_eq!((first.at, first.all, first.more, first.cells.len()), (Frame(100), true, true, MAX_CELLS));
        assert_eq!(NAMED.replace(0), 700);
        // One in what was told and one in what wasn't yet.
        world.0.insert(cell(3), 2);
        world.0.insert(cell(600), 2);
        let last = first.cells.last().unwrap().cell;
        let next = two.round((None, Some((Frame(100), last))), 160, &world, 1.0);
        assert_eq!((next.at, next.all, next.more, next.cells.len()), (Frame(100), true, false, 188));
        assert!(next.cells.iter().all(|c| c.hash == Hash([1; 32])), "as it was then");
        assert_eq!(NAMED.get(), 0, "worked out once");
        let since = two.round((Some(Frame(100)), None), 200, &world, 30.0);
        assert_eq!((since.all, since.more, numbers(&since)), (false, false, vec![3, 600]));
        NAMED.set(0);
        let idle = two.round((Some(Frame(200)), None), 300, &world, 60.0);
        assert_eq!((idle.all, idle.cells.len(), NAMED.get()), (false, 0, 0));
    }

    /// If the answer never came, the question for the state before is still answered with what changed since that one. Whoever is asked
    /// for the first time, or after they forgot, says that it is everything. Red if only the last state told is kept: what changed
    /// before an answer that was lost would never be stored.
    #[test]
    fn a_lost_answer_loses_nothing() {
        let (mut two, mut world) = (Two::default(), row(9));
        two.round((None, None), 100, &world, 0.0);
        world.0.insert(cell(3), 2);
        two.round((Some(Frame(100)), None), 200, &world, 30.0);
        world.0.insert(cell(4), 2);
        // A never heard the second one.
        let again = two.round((Some(Frame(100)), None), 300, &world, 60.0);
        assert_eq!((again.all, numbers(&again)), (false, vec![3, 4]));
        let unknown = two.round((Some(Frame(250)), None), 400, &world, 90.0);
        assert_eq!((unknown.all, unknown.cells.len()), (true, 9));
        // Nobody asked for more than five minutes.
        two.b.tick(s(391.0));
        assert!(two.b.told.is_empty());
        let late = two.round((Some(Frame(400)), None), 500, &world, 392.0);
        assert_eq!((late.all, late.cells.len()), (true, 9));
        two.b.only_with(&[B]);
        assert!(two.b.told.is_empty(), "and they aren't kept for whoever left");
    }

    /// Whoever asks for everything all the time gets one list a second, and the next portion of it at once. Red without the limit: each
    /// question would cost a pass over all cells here.
    #[test]
    fn nobody_gets_a_new_list_all_the_time() {
        let (mut b, has) = (Storing::default(), row(700));
        let mut ask = |on, now: f64| {
            b.on_ask(A, Asked { re: 1, since: None, on });
            b.tell(LINE, A, (Frame((now * 60.0) as u64), Arc::new(has.clone())), s(now));
            b.tick(s(now)).len()
        };
        NAMED.set(0);
        let said: usize = (0..120).map(|n| ask(None, n as f64 / 60.0)).sum();
        assert_eq!((said, NAMED.replace(0)), (2, 1400));
        // The second was of frame 60.
        assert_eq!((ask(Some((Frame(60), cell(511))), 1.99), NAMED.get()), (1, 0));
    }

    /// A list that isn't in order, that repeats what came before, that goes on with nothing, or that says "since" to whoever knows nothing
    /// counts as no answer; so does silence. Red with any of them taken.
    #[test]
    fn a_wrong_answer_is_none() {
        let is = |n| CellIs { cell: cell(n), hash: Hash([1; 32]), sure: true };
        let says = |all, more, cells: &[i128]| SaysChanged {
            at: Frame(100),
            all,
            more,
            cells: cells.iter().map(|n| is(*n)).collect(),
        };
        let on = Some((Frame(100), cell(5)));
        for (ask, answer, right) in [
            ((None, None), says(true, false, &[1, 2]), true),
            ((None, None), says(true, false, &[2, 1]), false),
            ((None, None), says(true, false, &[1, 1]), false),
            ((None, None), says(false, false, &[1]), false),
            ((None, None), says(true, true, &[]), false),
            ((None, on), says(true, false, &[6]), true),
            ((None, on), says(true, true, &[5, 6]), false),
            ((Some(Frame(70)), None), says(false, false, &[]), true),
        ] {
            let mut a = Storing::default();
            a.ask(LINE, B, ask, s(0.0));
            assert!(!a.on_says(A, 1, answer.clone(), s(0.1)) && !a.on_says(B, 2, answer.clone(), s(0.1)));
            assert_eq!(a.on_says(B, 1, answer.clone(), s(0.1)), right, "{ask:?} {answer:?}");
            assert_eq!(a.events().contains(&StoreEvent::Silent { from: B }), !right);
            assert!(!a.on_says(B, 1, answer, s(0.1)), "once");
        }
        let mut a = Storing::default();
        a.ask(LINE, B, (None, None), s(0.0));
        a.tick(s(2.9));
        assert!(a.events().is_empty() && !a.may_ask(&B, s(2.9)), "one at a time");
        a.tick(s(3.1));
        assert_eq!(a.events(), [StoreEvent::Silent { from: B }]);
        assert!(a.may_ask(&B, s(3.1)));
    }

    /// Whoever has sent more than their share isn't asked until it is made up for, and the others are; nobody is once all have together.
    /// Red without either limit.
    #[test]
    fn it_never_takes_more_than_its_share_of_the_line() {
        let mut a = Storing::default();
        assert!(a.may_ask(&B, s(0.0)));
        a.came(&B, 400_000, s(0.0));
        assert!(!a.may_ask(&B, s(9.0)) && a.may_ask(&A, s(9.0)));
        assert!(a.may_ask(&B, s(10.5)), "300 kB at once, and 10 kB a second");
        // Resting saves up no more than one round's worth.
        assert!(a.may_ask(&B, s(1_000.0)));
        a.came(&B, 310_000, s(1_000.0));
        assert!(!a.may_ask(&B, s(1_000.5)));
        let many = |n: u8| MemberKey([n; 32]);
        (10..30).for_each(|n| a.came(&many(n), 150_000, s(2_000.0)));
        assert!(!a.may_ask(&A, s(2_000.0)) && a.may_ask(&A, s(2_000.5)));
    }

    /// A cell counts as stored elsewhere only once it was said to be, with the hash that it has here, and never while it is a guess here;
    /// and nothing does before all is there that lay here when they asked first. Whatever changes doesn't, until it is said anew. Red with
    /// any of these left out: the last copy of a place would go from memory, or the last state that a late input can be worked into.
    #[test]
    fn only_what_is_stored_as_it_is_may_be_forgotten() {
        let (mut two, mut world) = (Two::default(), row(600));
        let left = |two: &Two, w: &Row| -> Option<Vec<i128>> {
            Some(two.b.unstored(&A, w)?.into_iter().map(|c| c.c[0]).collect())
        };
        let hear = |two: &mut Two, now: f64| {
            for (_, m) in two.a.tick(s(now)) {
                let Msg::Stored { at, cells, .. } = Msg::decode(&m.encode().unwrap()).unwrap() else { panic!("{m:?}") };
                two.b.on_stored(A, at.frame, &cells);
            }
        };
        let all = |w: &Row| -> Vec<_> { w.changed(None).iter().map(|c| (c.cell, c.hash)).collect() };
        two.round((None, None), 100, &world, 0.0);
        two.a.say_stored(LINE, B, &all(&world));
        hear(&mut two, 1.0);
        assert_eq!(left(&two, &world), None, "what they had before isn't known to be there");
        two.a.say_all_stored(LINE, B, Frame(99));
        hear(&mut two, 1.0);
        assert_eq!(left(&two, &world), None, "of another list");
        two.a.say_all_stored(LINE, B, Frame(100));
        hear(&mut two, 1.0);
        assert_eq!(left(&two, &world), Some(vec![]));
        world.0.insert(cell(3), 2);
        world.0.insert(cell(4), GUESS);
        assert_eq!(left(&two, &world), Some(vec![3, 4]), "changed since");
        two.round((Some(Frame(100)), None), 200, &world, 30.0);
        two.a.say_stored(LINE, B, &[(cell(3), Hash([1; 32]))]);
        hear(&mut two, 31.0);
        assert_eq!(left(&two, &world), Some(vec![3, 4]), "as it was before");
        two.a.say_stored(LINE, B, &all(&world));
        hear(&mut two, 31.0);
        assert_eq!(left(&two, &world), Some(vec![4]), "a guess");
        // It has settled with what was guessed: it is told, and counts at once.
        world.0.insert(cell(4), GUESS - 1);
        two.round((Some(Frame(200)), None), 300, &world, 60.0);
        two.a.say_stored(LINE, B, &all(&world));
        hear(&mut two, 61.0);
        assert_eq!(left(&two, &world), Some(vec![]));
        // Whoever begins anew, since they were away, has said nothing yet.
        two.round((None, None), 400, &world, 90.0);
        assert_eq!(left(&two, &world), None);
        two.b.only_with(&[B]);
        assert!(!two.b.stores(&A));
    }

    /// Somebody who is about to leave asks to be asked. Red if it is taken for a question: they would be told all that is here.
    #[test]
    fn whoever_leaves_calls() {
        let (mut a, mut b) = (Storing::default(), Storing::default());
        b.call(LINE, A);
        for (to, m) in b.tick(s(0.0)) {
            let m = Msg::decode(&m.encode().unwrap()).unwrap();
            assert!(to == A && matches!(m, Msg::StoreAsk { call: true, .. }), "{m:?}");
            (0..9).for_each(|_| a.on_call(B));
        }
        assert_eq!(a.events(), [StoreEvent::Calls { by: B }]);
        a.tell(LINE, B, (Frame(1), Arc::new(row(3))), s(0.0));
        assert!(a.tick(s(0.0)).is_empty());
    }
}
