//! (Every player holds the whole domain; `regions/95`, piece 3) Everybody asks everybody else what has changed at theirs since they were told
//! last, so that each one's copy of the places others are in stays right.
//!
//! - **As of common frames.** A state is told of only as of a multiple of one interval, the same for all ([`pe_seams::common_interval`]). So one
//!   comparison of two of them serves everybody who asks, and what several tell fits together.
//! - **"Since n" says everything.** Whoever asks says it only once all that was told up to n is in at theirs. So whoever is asked knows who has
//!   what ([`Exchange::has`]), without another word and without a list for each: whoever leaves waits for one with a later n.
//! - **The last common states are kept for a while** ([`KEEPS`]). They share what is the same in them. Whoever was given a world by somebody else
//!   goes on from the frame that one had been told of, and needn't be told everything. A state that became another one, by an action that came
//!   late, is kept beside the new one: nobody knows any more who was told of which, so both are compared with.
//! - **Only what the teller knows itself is told,** by the state that is told of ([`Part::is_old`]): what has come in since makes the present world right,
//!   not that state. Else an old copy would go round.
//! - **Whoever has never asked is told what this member has done since it began** ([`Exchange::begins`]), and not all there is: they have a world, and this
//!   member's own is one that somebody gave it.
//! - **One question at a time for each member,** and never more than [`EACH`](crate::storing::EACH) bytes a second of each and
//!   [`ALL`](crate::storing::ALL) in all.
//!
//! Sans-IO, and it decides nothing that has to agree between machines.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use pe_seams::{CellIs, CellKey, Frame, Hash, HostTime, LineId, MemberKey, Part};

use crate::cells::{MAX_CELLS, SILENT};
use crate::ladder::Diverge;
use crate::msg::{Key, Msg};
use crate::storing::{A_CELL, ALL, Asked, EACH, Purse, SaysChanged};

/// For how long a common state is kept after it was the newest, or after a list was last told from it.
pub const KEEPS: Duration = Duration::from_secs(120);

/// What becomes of the questions, for the driver.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExchangeEvent {
    /// The answer to [`Exchange::ask`].
    Says { from: MemberKey, says: SaysChanged },
    /// Nothing came of it.
    Silent { from: MemberKey },
    /// `by` is about to leave, and wants to be asked at once ([`Exchange::call`]).
    Calls { by: MemberKey },
}

/// A question under way.
#[derive(Clone, Copy, Debug)]
struct Question {
    asked: Asked,
    until: HostTime,
}

/// A common frame, with every state that this member had of it: more than one if something came late, the newest last.
#[derive(Clone, Debug)]
struct Common {
    states: Vec<Arc<dyn Part>>,
    /// The cells of the newest that this member doesn't know itself.
    old: BTreeSet<CellKey>,
    until: HostTime,
}

/// From when on a list names what has changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Since {
    /// All there is.
    All,
    /// Since this member began ([`Exchange::begins`]).
    Began,
    Then(Frame),
}

/// Every common state that a member still keeps, to tell what is news to anybody in its world ([`Exchange::lately`]).
#[derive(Clone, Debug, Default)]
pub struct Lately {
    states: Vec<Arc<dyn Part>>,
    there: Arc<BTreeSet<CellKey>>,
}

impl Lately {
    /// For a member that hasn't kept a state yet, but began with these ([`Exchange::begins`]).
    pub fn only(there: Arc<BTreeSet<CellKey>>) -> Lately {
        Lately { states: Vec::new(), there }
    }

    /// The places in which `state` is another than any of those was, and the ones that this member began with as news itself: they go on with whoever is given
    /// that state. Not the oldest alone: something that was put somewhere and back since then is news to whoever was told in between (@domain-eng).
    pub fn changed(&self, state: &dyn Part) -> BTreeSet<CellKey> {
        let new = self.states.iter().flat_map(|than| state.changed(Some(&**than))).map(|c| c.cell);
        new.chain(self.there.iter().copied()).collect()
    }
}

/// What this member asks of the others, and what they ask of it.
#[derive(Clone, Debug, Default)]
pub struct Exchange {
    last_re: u32,
    under_way: BTreeMap<MemberKey, Question>,
    purses: BTreeMap<MemberKey, Purse>,
    all: Option<Purse>,
    commons: BTreeMap<Frame, Common>,
    /// The first common frame, and the cells that anybody was in then: what is there may be news, though it hasn't changed since.
    began: Option<(Frame, Arc<BTreeSet<CellKey>>)>,
    /// Worked out once each: from when on, and up to which common frame.
    lists: BTreeMap<(Since, Frame), Arc<[CellIs]>>,
    /// Who waits for an answer.
    asked: BTreeMap<MemberKey, Asked>,
    /// Up to where each has said to have everything of this member.
    has: BTreeMap<MemberKey, Frame>,
    events: Vec<ExchangeEvent>,
    out: Vec<(MemberKey, Msg)>,
}

impl Exchange {
    /// Whether anything may be asked of `of` now: nothing is under way to them, and neither they nor all together have sent too much lately.
    pub fn may_ask(&mut self, of: &MemberKey, now: HostTime) -> bool {
        let each = self.purses.entry(*of).or_insert_with(|| Purse::new(EACH, now)).has(now);
        let all = self.all.get_or_insert_with(|| Purse::new(ALL, now)).has(now);
        each && all && !self.under_way.contains_key(of)
    }

    /// This member's world has been replaced by another one, in which less of the others' may be: the lists that were asked for before that go by more, so they come to nobody. What others have asked
    /// stays.
    pub fn forget_asked(&mut self) {
        self.under_way.clear();
        self.events.retain(|e| matches!(e, ExchangeEvent::Calls { .. }));
    }

    /// So much came from `from`.
    pub fn came(&mut self, from: &MemberKey, bytes: usize, now: HostTime) {
        self.purses.entry(*from).or_insert_with(|| Purse::new(EACH, now)).spend(bytes, now);
        self.all.get_or_insert_with(|| Purse::new(ALL, now)).spend(bytes, now);
    }

    /// Asks `of` what has changed at theirs since `since`, up to which all of theirs is in here, or how the list goes on that they are telling.
    /// The answer is [`ExchangeEvent::Says`], or [`ExchangeEvent::Silent`].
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

    /// Asks `to` to ask now: this member is about to leave.
    pub fn call(&mut self, line: LineId, to: MemberKey) {
        let (at, root) = (Key::new(line, Frame(0)), Hash::ZERO);
        self.out.push((to, Msg::StoreAsk { at, root, re: 0, since: None, on: None, call: true }));
    }

    /// The newest common frame that is kept.
    pub fn newest(&self) -> Option<Frame> {
        self.commons.keys().next_back().copied()
    }

    /// Whether the state of `f` that is kept is this one.
    pub fn is_kept(&self, f: Frame, state: &Arc<dyn Part>) -> bool {
        self.commons.get(&f).and_then(|c| c.states.last()).is_some_and(|s| Arc::ptr_eq(s, state))
    }

    /// `f` is the first common frame there is of this member's world, and `there` is what may be news to anybody in it: where somebody is, or was just now, and what
    /// had changed lately at the giver's ([`Lately::changed`]). It counts for as long as that state is kept. By then this member's own ones go back as far as its
    /// giver's did.
    pub fn begins(&mut self, f: Frame, there: BTreeSet<CellKey>) {
        self.began = Some((f, Arc::new(there)));
    }

    /// (`regions/101`) All begin anew from `f` on, each with another version of some places: what has changed since a frame before that says nothing any more. So nothing from before it is told, and whoever asks is
    /// told of all there is.
    pub fn begins_anew(&mut self, f: Frame) {
        self.commons.retain(|at, _| *at >= f);
        self.began = None;
        self.lists.clear();
        self.has.clear();
    }

    /// For telling what has changed lately here. `None` before the first common frame.
    pub fn lately(&self) -> Option<Lately> {
        self.newest()?;
        let states = self.commons.values().flat_map(|c| c.states.iter().cloned()).collect();
        Some(Lately { states, there: self.began.as_ref().map(|(_, there)| Arc::clone(there)).unwrap_or_default() })
    }

    /// Whether any state of `f` is kept.
    pub fn has_kept(&self, f: Frame) -> bool {
        self.commons.contains_key(&f)
    }

    /// This member has `state` of the common frame `f`, with everybody's actions up to there. If it told of another state of that frame before, what follows
    /// from it is worked out anew.
    pub fn keep(&mut self, f: Frame, state: Arc<dyn Part>, now: HostTime) {
        // What is kept for looking back says neither what changed nor what was old.
        if state.is_lean() || self.is_kept(f, &state) {
            return;
        }
        // What isn't known now is only asked for where something changed.
        let before = self.commons.range(..f).next_back().map(|(_, c)| c.clone());
        let than = before.as_ref().and_then(|c| c.states.last());
        let mut old: BTreeSet<CellKey> = before.iter().flat_map(|c| c.old.iter().copied()).collect();
        old.extend(state.changed(than.map(|s| &**s)).into_iter().map(|c| c.cell));
        old.retain(|c| state.is_old(c));
        let until = now.plus(KEEPS);
        let common =
            self.commons.entry(f).or_insert_with(|| Common { states: Vec::new(), old: BTreeSet::new(), until });
        common.states.push(state);
        (common.old, common.until) = (old, until);
        let began = self.began.as_ref().map(|b| b.0);
        self.lists.retain(|(since, to), _| {
            let from = if *since == Since::Began { began } else { None };
            *since != Since::Then(f) && from != Some(f) && *to != f
        });
    }

    /// Answers everybody who has asked, as of the newest common frame, or of the one whose list they are being told. Nothing is said before
    /// there is one.
    pub fn answer(&mut self, line: LineId, now: HostTime) {
        for (asker, Asked { re, since, on }) in std::mem::take(&mut self.asked) {
            // A list goes on as it was begun.
            let begun = on.filter(|(f, _)| self.lists.keys().any(|(_, to)| to == f));
            let Some(to) = begun.map(|(f, _)| f).or(self.newest()) else { continue };
            // Whoever says they have something newer isn't told less for it.
            let since = since.map(|f| if f <= to { f } else { Frame(u64::MAX) });
            let Some((list, all)) = self.list(since, to, now) else { continue };
            let after = begun.map(|(_, after)| after);
            let rest = &list[after.map_or(0, |a| list.partition_point(|c| c.cell <= a))..];
            let (cells, more) = (rest[..rest.len().min(MAX_CELLS)].to_vec(), rest.len() > MAX_CELLS);
            self.out.push((asker, Msg::StoreSays { at: Key::new(line, to), root: Hash::ZERO, re, all, more, cells }));
        }
    }

    /// What is other in the state of `to` than it was at `since`, and whether that is all there is, since that one isn't kept.
    fn list(&mut self, asked: Option<Frame>, to: Frame, now: HostTime) -> Option<(Arc<[CellIs]>, bool)> {
        let is_kept = |f: &Frame| self.commons.contains_key(f);
        let since = match asked {
            Some(f) if is_kept(&f) => Since::Then(f),
            None if self.began.as_ref().is_some_and(|b| is_kept(&b.0)) => Since::Began,
            // Whoever names a frame that isn't kept any more may have anything of what was there before.
            _ => Since::All,
        };
        self.commons.get_mut(&to)?.until = now.plus(KEEPS);
        if let Some(known) = self.lists.get(&(since, to)) {
            return Some((known.clone(), since == Since::All));
        }
        let now = self.commons.get(&to)?;
        let state = now.states.last()?;
        let mut list: BTreeMap<CellKey, CellIs> = BTreeMap::new();
        let mut add = |than: Option<&dyn Part>| {
            let known = state.changed(than).into_iter().filter(|c| !now.old.contains(&c.cell));
            list.extend(known.map(|c| (c.cell, c)));
        };
        let began = self.began.as_ref().filter(|_| since == Since::Began);
        let then = match since {
            Since::Then(f) => self.commons.get(&f),
            _ => began.and_then(|b| self.commons.get(&b.0)),
        };
        match then {
            None => add(None),
            Some(then) => {
                // Whichever of them they were told of. If it is this very frame, not what is the same.
                then.states.iter().for_each(|than| add(Some(&**than)));
                // What this member had only a copy of then wasn't told. Nor was what was there as it began, to whoever has never asked.
                let there = began.into_iter().flat_map(|b| b.1.iter());
                let new = then.old.iter().chain(there).filter(|c| !now.old.contains(c));
                let new: BTreeSet<CellKey> = new.copied().collect();
                if !new.is_empty() {
                    list.extend(state.cells_as_they_are(&new).into_iter().map(|c| (c.cell, c)));
                }
            }
        }
        let made: Arc<[CellIs]> = Arc::from_iter(list.into_values());
        self.lists.insert((since, to), made.clone());
        Some((made, since == Since::All))
    }

    /// Up to which frame `who` has everything of this member. `None`: they have said nothing yet, or don't know.
    pub fn has(&self, who: &MemberKey) -> Option<Frame> {
        self.has.get(who).copied()
    }

    pub fn events(&mut self) -> Vec<ExchangeEvent> {
        std::mem::take(&mut self.events)
    }

    pub(crate) fn on_ask(&mut self, asker: MemberKey, asked: Asked) {
        match asked.since {
            Some(f) => _ = self.has.insert(asker, f),
            None => _ = self.has.remove(&asker),
        }
        self.asked.insert(asker, asked);
    }

    /// `false` for an answer that nobody asked for, or of another state than was asked for, or not in order.
    pub(crate) fn on_says(&mut self, from: MemberKey, re: u32, says: SaysChanged, now: HostTime) -> bool {
        let Some(q) = self.under_way.get(&from).filter(|q| q.asked.re == re).copied() else { return false };
        self.under_way.remove(&from);
        self.came(&from, says.cells.len() * A_CELL, now);
        let goes_on = q.asked.on.filter(|(f, _)| *f == says.at).map(|(_, after)| after);
        let first = says.cells.first().map(|c| c.cell);
        let right = says.cells.is_sorted_by(|a, b| a.cell < b.cell)
            && goes_on.is_none_or(|after| first.is_none_or(|c| c > after))
            && !(says.more && says.cells.is_empty())
            && q.asked.since.is_none_or(|f| f <= says.at);
        self.events.push(if right { ExchangeEvent::Says { from, says } } else { ExchangeEvent::Silent { from } });
        right
    }

    pub(crate) fn on_call(&mut self, by: MemberKey) {
        if !self.events.contains(&ExchangeEvent::Calls { by }) {
            self.events.push(ExchangeEvent::Calls { by });
        }
    }

    pub(crate) fn only_with(&mut self, members: &[MemberKey]) {
        let is = |k: &MemberKey| members.contains(k);
        self.under_way.retain(|k, _| is(k));
        self.purses.retain(|k, _| is(k));
        self.asked.retain(|k, _| is(k));
        self.has.retain(|k, _| is(k));
    }

    pub(crate) fn tick(&mut self, now: HostTime) -> Vec<(MemberKey, Msg)> {
        for (from, _) in self.under_way.extract_if(.., |_, q| now > q.until) {
            self.events.push(ExchangeEvent::Silent { from });
        }
        let newest = self.newest();
        self.commons.retain(|f, c| Some(*f) == newest || now <= c.until);
        let commons = &self.commons;
        self.began.take_if(|(f, _)| !commons.contains_key(f));
        let began = self.began.is_some();
        self.lists.retain(|(since, to), _| {
            let is_kept = match since {
                Since::All => true,
                Since::Began => began,
                Since::Then(f) => commons.contains_key(f),
            };
            is_kept && commons.contains_key(to)
        });
        std::mem::take(&mut self.out)
    }
}

impl Diverge {
    /// What everybody asks everybody else of the places they are in ([`Exchange`]).
    pub fn exchange(&mut self) -> &mut Exchange {
        &mut self.exchange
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
    const C: MemberKey = MemberKey([3; 32]);

    thread_local! {
        static NAMED: Cell<usize> = const { Cell::new(0) };
    }

    /// Cells in a row, each with a number for what lies in it, and those that are only copies.
    #[derive(Clone, Debug)]
    struct Row(BTreeMap<CellKey, u8>, BTreeSet<CellKey>);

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
            let is = |(c, n): (&CellKey, &u8)| CellIs { cell: *c, hash: Hash([*n; 32]), sure: true };
            let all: Vec<_> = self.0.iter().filter(is_new).map(is).collect();
            NAMED.set(NAMED.get() + 1);
            all
        }
        fn cells_as_they_are(&self, cells: &BTreeSet<CellKey>) -> Vec<CellIs> {
            let is = |c: &CellKey| CellIs { cell: *c, hash: Hash([self.0[c]; 32]), sure: true };
            cells.iter().map(is).collect()
        }
        fn is_old(&self, cell: &CellKey) -> bool {
            self.1.contains(cell)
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
        Row((0..n).map(|x| (cell(x), 1)).collect(), BTreeSet::new())
    }

    fn kept(b: &mut Exchange, f: u64, has: &Row, now: f64) {
        b.keep(Frame(f), Arc::new(has.clone()), s(now));
    }

    /// `who` asks B, who answers from what it keeps.
    fn asks(
        b: &mut Exchange,
        who: MemberKey,
        ask: (Option<Frame>, Option<(Frame, CellKey)>),
        now: f64,
    ) -> Option<SaysChanged> {
        let mut a = Exchange::default();
        a.ask(LINE, B, ask, s(now));
        for (to, m) in a.tick(s(now)) {
            let Msg::StoreAsk { re, since, on, call: false, .. } = Msg::decode(&m.encode().unwrap()).unwrap() else {
                panic!("{m:?}")
            };
            assert_eq!(to, B);
            b.on_ask(who, Asked { re, since, on });
        }
        b.answer(LINE, s(now));
        for (to, m) in b.tick(s(now)) {
            let Msg::StoreSays { at, re, all, more, cells, .. } = Msg::decode(&m.encode().unwrap()).unwrap() else {
                panic!("{m:?}")
            };
            assert_eq!(to, who);
            assert!(a.on_says(B, re, SaysChanged { at: at.frame, all, more, cells }, s(now)));
        }
        match a.events().pop() {
            Some(ExchangeEvent::Says { from: B, says }) => Some(says),
            None => None,
            e => panic!("{e:?}"),
        }
    }

    fn numbers(s: &SaysChanged) -> Vec<i128> {
        s.cells.iter().map(|c| c.cell.c[0]).collect()
    }

    /// Everybody who asks is told what changed since they were told last, whoever told them of that frame, and a list that is begun goes on as
    /// it was. It is worked out once for all of them; an idle world names nothing. Red with a list for each who asks.
    #[test]
    fn everybody_is_told_what_changed_since_they_know() {
        let (mut b, mut world) = (Exchange::default(), row(700));
        assert_eq!(asks(&mut b, A, (None, None), 0.0), None, "nothing is kept yet");
        kept(&mut b, 360, &world, 0.0);
        let first = asks(&mut b, A, (None, None), 0.1).expect("an answer");
        assert_eq!((first.at, first.all, first.more, first.cells.len()), (Frame(360), true, true, MAX_CELLS));
        world.0.insert(cell(3), 2);
        world.0.insert(cell(600), 2);
        kept(&mut b, 720, &world, 6.0);
        let last = first.cells.last().unwrap().cell;
        let next = asks(&mut b, A, (None, Some((Frame(360), last))), 6.1).expect("an answer");
        assert_eq!((next.at, next.all, next.more, next.cells.len()), (Frame(360), true, false, 188));
        assert!(next.cells.iter().all(|c| c.hash == Hash([1; 32])), "as it was then");
        NAMED.set(0);
        // C has never asked before: somebody else gave them their world, who had been told of that frame.
        for who in [A, C] {
            let since = asks(&mut b, who, (Some(Frame(360)), None), 6.2).expect("an answer");
            assert_eq!((since.at, since.all, since.more, numbers(&since)), (Frame(720), false, false, vec![3, 600]));
        }
        assert_eq!(NAMED.get(), 1, "worked out once");
        assert_eq!(b.has(&C), Some(Frame(360)));
        let idle = asks(&mut b, A, (Some(Frame(720)), None), 7.0).expect("an answer");
        assert_eq!((idle.at, idle.all, idle.cells.len()), (Frame(720), false, 0));
        assert_eq!((b.has(&A), b.has(&B)), (Some(Frame(720)), None));
        // After two minutes that state is gone, and they are told all there is.
        for n in 3..30 {
            kept(&mut b, 360 * n, &world, 6.0 * n as f64);
            b.tick(s(6.0 * n as f64));
        }
        let late = asks(&mut b, A, (Some(Frame(720)), None), 174.0).expect("an answer");
        assert_eq!((late.at, late.all, late.cells.len()), (Frame(360 * 29), true, MAX_CELLS));
        b.only_with(&[C]);
        assert_eq!((b.has(&A), b.has(&C)), (None, Some(Frame(360))));
    }

    /// An action comes late, and a common state is another one from there on. Whoever was told of the first one is told what differs from that, also if it is
    /// again as it was before both. Red with the first one forgotten.
    #[test]
    fn a_state_that_changed_later_is_told_again() {
        let (mut b, mut world) = (Exchange::default(), row(9));
        kept(&mut b, 360, &world, 0.0);
        world.0.insert(cell(3), 2);
        kept(&mut b, 720, &world, 6.0);
        assert_eq!(asks(&mut b, A, (Some(Frame(360)), None), 6.1).map(|s| numbers(&s)), Some(vec![3]));
        // It never happened.
        world.0.insert(cell(3), 1);
        kept(&mut b, 720, &world, 6.5);
        assert_eq!(asks(&mut b, A, (Some(Frame(720)), None), 6.6).map(|s| numbers(&s)), Some(vec![3]));
        assert_eq!(asks(&mut b, C, (Some(Frame(360)), None), 6.6).map(|s| numbers(&s)), Some(vec![]));
        kept(&mut b, 1080, &world, 12.0);
        assert_eq!(asks(&mut b, A, (Some(Frame(720)), None), 12.1).map(|s| numbers(&s)), Some(vec![3]));
        assert_eq!(asks(&mut b, A, (Some(Frame(1080)), None), 12.2).map(|s| numbers(&s)), Some(vec![]));
    }

    /// Nobody tells of a place that was only a copy in the state they tell of. Once they know it, what is there counts, though nothing has changed in it
    /// since. Red with what is known by now: an old copy would go round.
    #[test]
    fn only_what_somebody_knows_is_told() {
        let (mut b, mut world) = (Exchange::default(), row(4));
        world.1.insert(cell(2));
        kept(&mut b, 360, &world, 0.0);
        assert_eq!(asks(&mut b, A, (None, None), 0.1).map(|s| numbers(&s)), Some(vec![0, 1, 3]));
        world.0.insert(cell(2), 2);
        kept(&mut b, 720, &world, 6.0);
        assert_eq!(asks(&mut b, A, (Some(Frame(360)), None), 6.1).map(|s| numbers(&s)), Some(vec![]));
        world.1.clear();
        kept(&mut b, 1080, &world, 12.0);
        assert_eq!(asks(&mut b, A, (Some(Frame(720)), None), 12.1).map(|s| numbers(&s)), Some(vec![2]));
    }

    /// Whoever comes into a large domain names what has changed since they began, and what was there where somebody was then; not all there is. Red with the
    /// beginning left out: at each join everybody would compare the whole domain with everybody.
    #[test]
    fn whoever_begins_doesnt_name_the_whole_domain() {
        let (mut b, mut world) = (Exchange::default(), row(5_000));
        world.1.insert(cell(9));
        b.begins(Frame(360), [cell(8), cell(9)].into());
        kept(&mut b, 360, &world, 0.0);
        let first = asks(&mut b, A, (None, None), 0.1).expect("an answer");
        assert_eq!((first.at, first.all, first.more, numbers(&first)), (Frame(360), false, false, vec![8]));
        world.0.insert(cell(4_000), 2);
        world.1.clear();
        kept(&mut b, 720, &world, 6.0);
        assert_eq!(asks(&mut b, A, (Some(Frame(360)), None), 6.1).map(|s| numbers(&s)), Some(vec![9, 4_000]));
        let never = asks(&mut b, C, (None, None), 6.2).expect("an answer");
        assert_eq!((never.all, numbers(&never)), (false, vec![8, 9, 4_000]));
        // Whoever names a frame that isn't kept may have anything.
        let other = asks(&mut b, C, (Some(Frame(17)), None), 6.3).expect("an answer");
        assert_eq!((other.all, other.cells.len()), (true, MAX_CELLS));
        // Once the beginning isn't kept any more, all there is.
        for n in 3..30 {
            kept(&mut b, 360 * n, &world, 6.0 * n as f64);
            b.tick(s(6.0 * n as f64));
        }
        assert_eq!(asks(&mut b, C, (None, None), 180.0).map(|s| s.all), Some(true));
    }

    /// (@chunks-reviewer's chain) Ben changes something and leaves, and only Gus was told. Cleo starts from Gus's world, Gus leaves, and Dora starts from Cleo's. Ana, whom
    /// none of these ever told anything, hears of it from Cleo and from Dora, also if it was put back to what it had been before she was told. Red with the news left
    /// out, with only what is new since the oldest state, and with what Cleo was given herself left out.
    #[test]
    fn what_only_a_giver_knew_goes_on_with_whoever_starts() {
        let mut world = row(5_000);
        let mut gus = Exchange::default();
        gus.begins(Frame(360), BTreeSet::new());
        kept(&mut gus, 360, &world, 0.0);
        // Ana is told of this one by Ben himself. By the next one he has put it back, and changed something else.
        world.0.insert(cell(8), 2);
        kept(&mut gus, 720, &world, 6.0);
        world.0.extend([(cell(8), 1), (cell(9), 2)]);
        kept(&mut gus, 1080, &world, 12.0);

        // Each starts from the one before, and nothing has changed since.
        let news = gus.lately().expect("it keeps some").changed(&world);
        assert_eq!(news, [cell(8), cell(9)].into());
        let mut cleo = Exchange::default();
        assert!(cleo.lately().is_none());
        cleo.begins(Frame(1440), news.clone());
        kept(&mut cleo, 1440, &world, 18.0);
        assert_eq!(asks(&mut cleo, A, (None, None), 18.1).map(|s| (s.all, numbers(&s))), Some((false, vec![8, 9])));
        let on = cleo.lately().expect("it keeps one").changed(&world);
        assert_eq!((&on, Lately::only(Arc::new(news.clone())).changed(&world)), (&news, news.clone()));
        let mut dora = Exchange::default();
        dora.begins(Frame(1800), on);
        kept(&mut dora, 1800, &world, 24.0);
        assert_eq!(asks(&mut dora, A, (None, None), 24.1).map(|s| (s.all, numbers(&s))), Some((false, vec![8, 9])));
    }

    /// (`regions/101`) All begin anew from frame 700 on, each with another version. Whoever had everything up to 720 is told what changed since; but whoever had it up to 360 is told of all there is and that it is all,
    /// and so is whoever has never asked. Until there is a common frame after that nobody is told anything. Red with what was kept from before.
    #[test]
    fn once_all_begin_anew_nothing_from_before_is_told() {
        let (mut b, mut world) = (Exchange::default(), row(3));
        b.begins(Frame(360), BTreeSet::new());
        kept(&mut b, 360, &world, 0.0);
        b.begins_anew(Frame(700));
        assert_eq!(asks(&mut b, A, (Some(Frame(360)), None), 0.1), None, "nothing is kept yet");
        kept(&mut b, 720, &world, 6.0);
        for since in [Some(Frame(360)), None] {
            let says = asks(&mut b, A, (since, None), 6.1).expect("a list");
            assert_eq!((says.all, numbers(&says)), (true, vec![0, 1, 2]), "{since:?}");
        }
        world.0.insert(cell(1), 2);
        kept(&mut b, 1080, &world, 12.0);
        let says = asks(&mut b, A, (Some(Frame(720)), None), 12.1).expect("a list");
        assert_eq!((says.all, numbers(&says)), (false, vec![1]));
    }

    /// Whoever leaves asks to be asked, and is not taken for one who asks.
    #[test]
    fn whoever_leaves_calls() {
        let (mut a, mut b) = (Exchange::default(), Exchange::default());
        b.call(LINE, A);
        for (to, m) in b.tick(s(0.0)) {
            assert!(to == A && matches!(m, Msg::StoreAsk { call: true, .. }), "{m:?}");
            (0..9).for_each(|_| a.on_call(B));
        }
        assert_eq!(a.events(), [ExchangeEvent::Calls { by: B }]);
        // Silence is an answer too, and one question at a time is under way.
        a.ask(LINE, B, (None, None), s(0.0));
        assert!(!a.may_ask(&B, s(1.0)) && a.may_ask(&C, s(1.0)));
        a.tick(s(3.1));
        assert_eq!(a.events(), [ExchangeEvent::Silent { from: B }]);
        assert!(a.may_ask(&B, s(3.1)));
    }

    /// (@engine-architect) A return goes in, and with it less of what the others have done may be here than before. The list that was asked for before that goes by more, so it comes to nobody, whether
    /// it is here already or comes later, and the next one can be asked for at once. Whoever leaves is still to be asked. Red with either of the two lists taken.
    #[test]
    fn a_list_asked_for_the_world_before_comes_to_nobody() {
        let says = || SaysChanged { at: Frame(720), all: false, more: false, cells: Vec::new() };
        let mut a = Exchange::default();
        a.ask(LINE, B, (Some(Frame(600)), None), s(0.0));
        assert!(a.on_says(B, a.last_re, says(), s(0.1)));
        a.ask(LINE, C, (Some(Frame(600)), None), s(0.1));
        let late = a.last_re;
        a.on_call(B);
        a.forget_asked();
        assert_eq!(a.events(), [ExchangeEvent::Calls { by: B }]);
        assert!(!a.on_says(C, late, says(), s(0.2)) && a.events().is_empty());
        assert!(a.may_ask(&C, s(0.2)));
    }
}
