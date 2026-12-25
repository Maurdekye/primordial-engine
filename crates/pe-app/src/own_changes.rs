//! When this machine's own changes are settled in a world of cells (api.md 5.3.2b; regions, step 4a): after each publication
//! [`OwnChanges::look`] says which of those that wait have settled in every cell they acted in, and which are gone from the
//! order. What a change is settled by is [`pe_api::settling::Where`].
//!
//! **A change whose place this machine has left** settles where others are, so one of them is asked ([`pe_diverge::ended`]), and
//! this machine tells others the same way how theirs ended.
//!
//! It costs nothing while no change waits. What somebody silent may have changed is worked out only while one does, when the
//! settled frame moves and otherwise once a second.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use pe_api::settling::Where;
use pe_seams::presence::Presences;
use pe_seams::{CellKey, Class, EntryRef, Frame, HostTime, MemberKey, Outcome, SettledParts, StepRecord, VoidReason};
use pe_world::WorldSnapshot;

/// How long what was worked out of those who are silent is good for, in ns.
const FOR: i64 = 1_000_000_000;

/// How an entry stands in the order at the frame it was stepped at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stands {
    /// It is there, with its class and payload.
    There(Class, Vec<u8>),
    Gone(VoidReason),
    /// That frame isn't kept any more: nothing leaves the order there.
    NotKept,
}

/// What became of the changes that wait.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct News {
    /// Settled in all their cells, up to the frame named.
    pub settled: Vec<(EntryRef, Frame)>,
    /// Gone from the order, as the records say it that end them.
    pub dropped: Vec<StepRecord>,
    /// Made in this cell, which isn't here any more.
    pub left: Vec<(EntryRef, CellKey)>,
    /// Nobody here can say where these acted: their frame isn't kept any more, and this machine never worked it out.
    pub lost: Vec<EntryRef>,
}

impl News {
    /// Whether `entry`, one of those looked at, may still be told as settled by this machine.
    fn waits(&self, entry: &EntryRef) -> bool {
        !self.lost.contains(entry) && !self.left.iter().any(|(e, _)| e == entry)
    }
}

/// How `entry` stands here, for somebody who asks: by `ends` if it has ended, and else whether this machine will ever know.
/// `stepped` are those it has stepped itself. Without that whoever asks would wait for good, and never ask the next one.
pub fn stands(
    entry: &EntryRef,
    ends: &BTreeMap<EntryRef, pe_diverge::End>,
    stepped: &BTreeSet<EntryRef>,
    news: &News,
) -> pe_diverge::End {
    match ends.get(entry) {
        Some(end) => *end,
        None if stepped.contains(entry) && news.waits(entry) => pe_diverge::End::Waiting,
        None => pe_diverge::End::Unknown,
    }
}

#[derive(Default)]
pub struct OwnChanges {
    /// Where each change that waits acted, by its newest step.
    acted: BTreeMap<EntryRef, (StepRecord, Where)>,
    parts: Option<(SettledParts, HostTime)>,
    /// `parts` is newer than the last look.
    fresh: bool,
    /// Who was in a cell when a change of this player's was left behind there, whoever had been there longest first.
    were: BTreeMap<CellKey, Vec<MemberKey>>,
    /// (Diagnosis, never lands) Those that were told to wait for long, and those that nobody can place.
    said: BTreeSet<EntryRef>,
}

/// Who is in `cell`, but for `me`, whoever has been there longest first: they are likeliest to know what happened there.
fn in_cell(all: &Presences, cell: &CellKey, me: MemberKey) -> Vec<MemberKey> {
    let mut there: Vec<_> = all.in_cell(cell).filter(|(m, _)| *m != me).map(|(m, since)| (since, m)).collect();
    there.sort_unstable();
    there.into_iter().map(|(_, m)| m).collect()
}

impl OwnChanges {
    /// (Diagnosis, never lands; @api-eng) Says once of each change that has waited for ten seconds why it does.
    pub fn say_why(&mut self, now: &WorldSnapshot, news: &News, mine: &BTreeSet<EntryRef>, withheld: Option<Frame>) {
        let here = now.here();
        for e in news.lost.iter().filter(|e| mine.contains(e)) {
            if self.said.len() < 60 && self.said.insert(*e) {
                crate::out!("WAITS {e:?}: my own, its frame isn't kept any more and nobody knows where it acted");
            }
        }
        for (e, (step, of)) in &self.acted {
            let age = now.frame().0.saturating_sub(step.frame.0);
            if age < 600 || self.said.len() >= 60 || !self.said.insert(*e) {
                continue;
            }
            let whose = if mine.contains(e) { "my own" } else { "somebody asks" };
            let parts = self.parts.as_ref().map(|(p, _)| p);
            let cells: Vec<String> = (of.cells.iter())
                .map(|c| format!("{c:?} is {:?}, settled to {:?}", here.cell(c), parts.map(|p| p.of(c).0)))
                .collect();
            crate::out!(
                "WAITS {e:?}: {whose}, stepped at {} ({age} frames ago), all settled to {:?}, silent {:?}, withheld from {withheld:?}, common {},                  {:?}, cells {cells:?}",
                step.frame.0,
                parts.map(|p| p.all.0),
                parts.and_then(|p| p.open.as_ref()).map(|o| o.silent.len()),
                of.common,
                step.outcome,
            );
        }
    }

    /// Nothing waited at the last look, and nobody is asked.
    pub fn is_idle(&self) -> bool {
        self.acted.is_empty() && self.were.is_empty()
    }

    /// Whether [`OwnChanges::look`] needs [`SettledParts`] anew, with everybody's settled frame at `all`.
    pub fn needs_parts(&self, all: Frame, now: HostTime) -> bool {
        self.parts.as_ref().is_none_or(|(p, at)| p.all != all || now.0.saturating_sub(at.0) >= FOR)
    }

    pub fn take_parts(&mut self, parts: SettledParts, now: HostTime) {
        (self.parts, self.fresh) = (Some((parts, now)), true);
    }

    /// A change was left behind in `cell`.
    pub fn leave(&mut self, cell: CellKey, all: &Presences, me: MemberKey) {
        self.were.entry(cell).or_insert_with(|| in_cell(all, &cell, me));
    }

    /// Nothing is asked any more.
    pub fn none_left(&mut self) {
        self.were.clear();
    }

    /// Whom to ask of what happened in `cell`: whoever is there, then whoever was there when this player left.
    pub fn who(&self, cell: &CellKey, all: &Presences, me: MemberKey, linked: &[MemberKey]) -> Vec<MemberKey> {
        let mut who = in_cell(all, cell, me);
        let were = self.were.get(cell).into_iter().flatten().filter(|m| !who.contains(m)).copied().collect::<Vec<_>>();
        who.extend(were);
        who.retain(|m| linked.contains(m));
        who
    }

    /// `waiting`: [`pe_api::changes::ChangeLog::waiting`], and what others ask about. `at` gives the kept state of a frame and `now` is the newest one;
    /// `withheld` is [`pe_seams::Replica::first_withheld`].
    pub fn look(
        &mut self,
        waiting: Vec<StepRecord>,
        now: &Arc<WorldSnapshot>,
        at: &dyn Fn(Frame) -> Option<Arc<WorldSnapshot>>,
        order: &dyn Fn(Frame, &EntryRef) -> Stands,
        withheld: Option<Frame>,
    ) -> News {
        let mut news = News::default();
        let mut acted = std::mem::take(&mut self.acted);
        let fresh = std::mem::take(&mut self.fresh);
        // Where it acted, by the states around its step.
        let worked_out = |step: &StepRecord, class: Class, payload: &[u8], before: Option<&WorldSnapshot>| {
            let after = at(step.frame.next()).unwrap_or_else(|| now.clone());
            let created = if let Outcome::Applied { created, .. } = &step.outcome { &created[..] } else { &[] };
            Where::of((class, payload), created, before, &after)
        };
        for step in waiting {
            let known = acted.remove(&step.entry);
            if let Some((had, of)) = known.as_ref().filter(|(had, _)| !fresh && *had == step) {
                self.acted.insert(step.entry, (had.clone(), of.clone()));
                continue;
            }
            let stands = order(step.frame, &step.entry);
            if let Stands::Gone(reason) = stands {
                news.dropped.push(StepRecord { outcome: Outcome::Dropped { reason }, ..step });
                continue;
            }
            let (mut of, looked_up) = match (known, &stands) {
                (Some((had, of)), _) if had == step => (of, true),
                (known, Stands::There(class, payload)) => {
                    let before = at(step.frame);
                    let mut of = worked_out(&step, *class, payload, before.as_deref());
                    // Stepped again at a frame whose states are gone: also where it was before that.
                    if let (None, Some((_, had))) = (&before, known) {
                        of.cells.extend(had.cells);
                        of.common |= had.common;
                    }
                    (of, false)
                }
                _ => {
                    news.lost.push(step.entry);
                    continue;
                }
            };
            let parts = self.parts.as_ref().filter(|_| withheld.is_none_or(|w| step.frame < w)).map(|(p, _)| p);
            let settled = |of: &Where| parts.and_then(|p| of.settled(p, now.here(), step.frame));
            // Something late may have moved what it acted on before it, and its record says nothing of that: it counts as it did. So
            // right before it is told, that is worked out once more, as long as the state is kept.
            if looked_up
                && settled(&of).is_some()
                && let Stands::There(class, payload) = &stands
                && let Some(before) = at(step.frame)
            {
                of = worked_out(&step, *class, payload, Some(&before));
            }
            if let Some(cell) = of.left(now.here(), step.frame) {
                news.left.push((step.entry, cell));
                continue;
            }
            match settled(&of) {
                Some(to) => news.settled.push((step.entry, to)),
                None => drop(self.acted.insert(step.entry, (step, of))),
            }
        }
        if self.acted.is_empty() {
            self.parts = None;
        }
        news
    }
}

/// An end as it goes over the network.
pub fn told_as(end: pe_api::left::End) -> pe_diverge::End {
    use pe_api::left::{End, number};
    match end {
        End::Counted { settled } => pe_diverge::End::Applied { settled: Frame(settled) },
        End::Refused { settled, code, object } => {
            pe_diverge::End::Refused { settled: Frame(settled), why: number(code), object: object.map(Into::into) }
        }
        End::Unknown => pe_diverge::End::Unknown,
    }
}

/// An end that somebody told, for this player and their agents.
pub fn heard_as(end: pe_diverge::End) -> pe_api::left::End {
    use pe_api::left::{End, code};
    match end {
        pe_diverge::End::Applied { settled } => End::Counted { settled: settled.0 },
        pe_diverge::End::Refused { settled, why, object } => {
            End::Refused { settled: settled.0, code: code(why), object: object.map(Into::into) }
        }
        pe_diverge::End::Waiting | pe_diverge::End::Unknown => End::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pe_seams::presence::ORDINARY;
    use pe_seams::{CellKey, Hash, MemberKey, ObjectId, Offset, Pos};
    use pe_sim::Transform;
    use pe_world::here::{CellState, Here, Known};
    use pe_world::{BlobStore, World};

    const ALICE: MemberKey = MemberKey([1; 32]);

    fn entry(n: u8) -> EntryRef {
        EntryRef(Hash([n; 32]))
    }

    /// A box in cell 0, of a world of cells that has all of them since frame 1.
    fn world() -> World {
        let mut w = World::new(1, BlobStore::default());
        let v = pe_seams::Version { entry: entry(1), op: 0 };
        w.create(ObjectId::from_u128(1), None, ALICE, v).unwrap();
        w.insert(ObjectId::from_u128(1), Transform::at(Pos::ORIGIN.checked_add(Offset([5.0, 1.0, 1.0])).unwrap()))
            .unwrap();
        pe_world::test_util::stand_at(&mut w, 2, &[(ALICE, Pos::ORIGIN)], Frame(1));
        let mut here = Here::only_from(ORDINARY + 1);
        let whole = Known { state: CellState::Whole { since: Frame(1) }, within: false };
        here.set(CellKey { level: ORDINARY, c: [0, 0, 0] }, whole);
        w.set_here(here);
        w
    }

    /// A change of the box.
    fn payload() -> Vec<u8> {
        use pe_world::edit::{Actor, Op, Target, Transaction};
        let ops = vec![Op::Delete { id: Target::Existing(ObjectId::from_u128(1)) }];
        let tx = Transaction {
            actor: Actor::Person,
            label: None,
            preconditions: vec![],
            ops,
            blobs: vec![],
            inline: vec![],
        };
        tx.encode()
    }

    /// The change `n` of the box, stepped at 50.
    fn step(n: u8) -> StepRecord {
        let outcome = Outcome::Applied { created: vec![], overwrote: vec![], notes: vec![], inverse: None };
        StepRecord { entry: entry(n), author: ALICE, class: Class::Edit, frame: Frame(50), outcome, corrected: false }
    }

    /// A change of the box settles once its cell is past it. It doesn't while this machine holds that frame back itself, such as
    /// for a preview of its own. One that is gone from the order is never told as settled, but as dropped. Red without asking
    /// for either.
    #[test]
    fn a_change_settles_unless_this_machine_holds_it_back_or_it_is_gone() {
        let payload = payload();
        let snap = world().snapshot(Frame(1));
        let at = |_: Frame| Some(snap.clone());
        let gone = entry(9);
        let order = |_: Frame, e: &EntryRef| {
            if *e == gone { Stands::Gone(VoidReason::Late) } else { Stands::There(Class::Edit, payload.clone()) }
        };
        let mut own = OwnChanges::default();
        let to = |all: u64| SettledParts { all: Frame(all), open: None };
        let look = |own: &mut OwnChanges, withheld| own.look(vec![step(2), step(9)], &snap, &at, &order, withheld);

        assert!(own.needs_parts(Frame(50), HostTime(0)));
        own.take_parts(to(50), HostTime(0));
        let news = look(&mut own, None);
        assert!(news.settled.is_empty(), "the state at 50 is the one before it");
        let told = &news.dropped[..];
        assert!(
            matches!(told, [StepRecord { outcome: Outcome::Dropped { reason: VoidReason::Late }, .. }]),
            "{told:?}"
        );
        assert!(!own.needs_parts(Frame(50), HostTime(1)) && own.needs_parts(Frame(50), HostTime(FOR)));
        assert!(own.needs_parts(Frame(60), HostTime(1)));

        own.take_parts(to(60), HostTime(1));
        assert!(look(&mut own, Some(Frame(50))).settled.is_empty(), "held back from its frame on");
        own.take_parts(to(60), HostTime(2));
        assert_eq!(look(&mut own, Some(Frame(51))).settled, [(entry(2), Frame(60))]);
        assert!(
            own.look(vec![], &snap, &at, &order, None) == News::default() && own.needs_parts(Frame(60), HostTime(2))
        );
    }

    /// A late push takes the box to somebody silent before this player's change of it, which counts all the same, so its record
    /// says nothing new. It is asked again where that was, right before it would be told as settled, and it stays open. Red with
    /// the place it had at first.
    #[test]
    fn what_moved_meanwhile_settles_where_it_is() {
        use pe_seams::statement::{OpenParts, Silent, SilentPart};
        let box_ = ObjectId::from_u128(1);
        let mut w = world();
        let whole = Known { state: CellState::Whole { since: Frame(1) }, within: false };
        let mut here = w.here().clone();
        here.set(CellKey { level: ORDINARY, c: [31, 0, 0] }, whole);
        w.set_here(here);
        let old = w.snapshot(Frame(1));
        let at_bob = Pos::ORIGIN.checked_add(Offset([1_000.0, 1.0, 1.0])).unwrap();
        w.insert(box_, Transform::at(at_bob)).unwrap();
        let pushed = w.snapshot(Frame(1));
        // Bob is silent since 40, 1 km away.
        let bob = MemberKey([2; 32]);
        let mut all = Presences::of_everything([bob]);
        all.set_reach(pe_seams::presence::Reach::Cells(2), [], Frame(1));
        all.sign(bob, pe_seams::presence::Centres::of(at_bob, ORDINARY).unwrap(), false, Frame(1), 60).unwrap();
        let silent = Silent { who: bob, acts: Frame(40), fits: Frame(60) };
        let part = SilentPart { silent, range: all.range(&bob).unwrap().clone(), links: vec![], parts: vec![] };
        let to = |all: u64| SettledParts {
            all: Frame(all),
            open: Some(OpenParts { silent: vec![part.clone()], cells: Default::default() }),
        };
        let order = |_: Frame, _: &EntryRef| Stands::There(Class::Edit, payload());
        let mut own = OwnChanges::default();
        let look = |own: &mut OwnChanges, snap: &Arc<WorldSnapshot>, kept: bool| {
            own.look(vec![step(2)], snap, &|_| kept.then(|| snap.clone()), &order, None)
        };
        own.take_parts(to(50), HostTime(0));
        assert_eq!(look(&mut own, &old, true), News::default());
        let mut unpushed = OwnChanges { acted: own.acted.clone(), ..OwnChanges::default() };
        unpushed.take_parts(to(60), HostTime(1));
        assert_eq!(look(&mut unpushed, &old, true).settled, [(entry(2), Frame(60))], "where it was, it settles");
        own.take_parts(to(60), HostTime(1));
        assert_eq!(look(&mut own, &pushed, true), News::default(), "now it is with him");
        own.take_parts(to(70), HostTime(2));
        assert_eq!(look(&mut own, &pushed, false), News::default(), "and stays there when the state is gone");
        assert!(!own.is_idle());
    }

    /// Of a change whose frame isn't kept any more, this machine can't say where it acted, and it says so to whoever asks. The first
    /// one who is asked says nothing, the second one is this machine, and the third one knows. Red with `Waiting`, which would
    /// keep whoever asks from ever trying the third.
    #[test]
    fn whoever_can_t_know_says_so_and_the_next_one_is_asked() {
        use pe_diverge::End;
        use pe_diverge::ended::{Answering, Asking, PATIENCE};
        let [first, second, third] = [2, 3, 4].map(|n| MemberKey([n; 32]));
        let snap = world().snapshot(Frame(1));
        let mut own = OwnChanges::default();
        own.take_parts(SettledParts { all: Frame(60), open: None }, HostTime(0));
        let news = own.look(vec![step(2)], &snap, &|_| None, &|_, _| Stands::NotKept, None);
        assert_eq!((&news.lost[..], news.settled.is_empty()), (&[entry(2)][..], true));
        let stepped = BTreeSet::from([entry(2), entry(3)]);
        assert_eq!(stands(&entry(3), &BTreeMap::new(), &stepped, &news), End::Waiting);

        let mut asking = Asking::default();
        asking.left(entry(2), ());
        let who = |_: &()| vec![first, second, third];
        let late = HostTime(0).plus(PATIENCE);
        assert!(asking.tick(HostTime(0), who).0.contains_key(&first));
        assert!(asking.tick(late, who).0.contains_key(&second));
        let mut here = Answering::default();
        here.on_ask(ALICE, &[entry(2)]);
        let said = here.tick(late, |e| stands(e, &BTreeMap::new(), &stepped, &news)).remove(&ALICE).unwrap();
        assert_eq!(said, [(entry(2), End::Unknown)]);
        assert!(here.is_empty() && asking.on_told(late, second, &said).is_empty());
        assert!(asking.tick(late, who).0.contains_key(&third));
        // An end it has in its log is told all the same.
        let ends = BTreeMap::from([(entry(2), End::Applied { settled: Frame(55) })]);
        assert_eq!(stands(&entry(2), &ends, &stepped, &news), End::Applied { settled: Frame(55) });
    }

    /// A change whose cell this machine drops is left behind there. Whoever has been in that cell longest is asked first, then
    /// whoever was there when this player left, and only over a link. Red without the look for what is gone, and with those
    /// who were there forgotten.
    #[test]
    fn what_is_left_behind_is_asked_of_whoever_is_or_was_there() {
        let [bob, carol, dan] = [2, 3, 4].map(|n| MemberKey([n; 32]));
        let mut w = world();
        let cell = CellKey { level: ORDINARY, c: [0, 0, 0] };
        let order = |_: Frame, _: &EntryRef| Stands::There(Class::Edit, payload());
        let mut own = OwnChanges::default();
        let look = |own: &mut OwnChanges, w: &World| {
            let snap = w.snapshot(Frame(1));
            own.look(vec![step(2)], &snap, &|_| Some(snap.clone()), &order, None)
        };
        let to = SettledParts { all: Frame(40), open: None };
        own.take_parts(to.clone(), HostTime(0));
        assert_eq!(look(&mut own, &w), News::default(), "it waits");
        assert!(!own.is_idle());
        w.set_here(Here::only_from(ORDINARY + 1));
        own.take_parts(to, HostTime(1));
        assert_eq!(look(&mut own, &w).left, [(entry(2), cell)]);
        assert!(own.is_idle());

        // Carol has been there longer than Bob, and Dan comes after Alice has left, when Carol goes.
        let there = |at: &[(MemberKey, u64)]| {
            let mut all = Presences::of_everything([ALICE, bob, carol, dan]);
            all.set_reach(pe_seams::presence::Reach::Cells(2), [], Frame(1));
            for (m, since) in at {
                let centres = pe_seams::presence::Centres::of(Pos::ORIGIN, ORDINARY).unwrap();
                all.sign(*m, centres, false, Frame(*since), 60).unwrap();
            }
            all
        };
        let all = [ALICE, bob, carol, dan];
        own.leave(cell, &there(&[(ALICE, 2), (carol, 5), (bob, 9)]), ALICE);
        let now = there(&[(bob, 9), (dan, 60)]);
        assert_eq!(own.who(&cell, &now, ALICE, &all), [bob, dan, carol]);
        assert_eq!(own.who(&cell, &now, ALICE, &[dan, carol]), [dan, carol], "no link to Bob");
        own.none_left();
        assert_eq!(own.who(&cell, &now, ALICE, &all), [bob, dan]);
    }
}
