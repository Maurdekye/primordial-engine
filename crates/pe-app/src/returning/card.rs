//! (Regions, step 4; app.md 4.1a) What the admins' card shows of an old game that waits for a yes, and the two versions that are kept before
//! it is signed ([`crate::joining`]).
//!
//! - **Theirs nobody has as a state,** since their game ended by itself. It is worked out from their actions alone, in a small world of its
//!   own ([`Returns::alone`]), once somebody presses. Until then nothing is stepped for it.
//! - **Ours** is what lies there in the running world, and never more than a second old.
//! - **The card stays while the two are being joined** and says how far that is, so what is here can still be kept as of the yes.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use pe_diverge::course::{Asks, Whose};
use pe_physics::Keyframe;
use pe_seams::returning::{Returns, ToWorkOut, Version};
use pe_seams::{Agreement, CellKey, ChainId, Class, Frame, HostTime, MemberKey, ObjectId, Replica, SignedEntry};
use pe_sim::hierarchy::Node;
use pe_world::WorldSnapshot;
use pe_world::edit::{Op, Target, Transaction};

use super::{Heard, Now, Task, Tell};
use crate::home::merging::State;
use crate::home::sides::Side;
use crate::joining::{Asking, Matter, SideNow, Which};

/// How old what is here may be when it is kept.
const FRESH: Duration = Duration::from_secs(1);
/// After how long the numbers on a card are counted anew.
const COUNT: Duration = Duration::from_secs(30);
/// After how long what couldn't be worked out is tried again.
const REST: Duration = Duration::from_secs(30);

/// A side as it is kept. Cheap to give away.
#[derive(Clone)]
pub(super) struct Kept {
    world: Arc<WorldSnapshot>,
    physics: Option<Arc<Keyframe>>,
    people: Vec<(MemberKey, String)>,
    until: u64,
    removed: Vec<ObjectId>,
}

impl Kept {
    pub(super) fn of(v: Version, people: Vec<(MemberKey, String)>, until: u64) -> Option<Kept> {
        let world = v.state.world.downcast::<WorldSnapshot>().ok()?;
        let physics = v.state.physics.and_then(|p| p.downcast::<Keyframe>().ok());
        Some(Kept { world, physics, people, until, removed: v.removed })
    }

    pub(super) fn side(&self) -> Side {
        let state = State { world: self.world.clone(), physics: self.physics.clone() };
        let (people, until, removed) = (self.people.clone(), self.until, self.removed.clone());
        Side { state, people, until, removed }
    }
}

/// Where the other side's version is.
#[derive(Default)]
enum Theirs {
    #[default]
    NotYet,
    Stepped(Task),
    /// With the small world it is from: more of it may be wanted.
    Here(Kept, Task),
    /// Nothing came of it, at this time.
    No(HostTime),
}

struct Card {
    asks: Asks,
    asking: Asking,
    counted: HostTime,
    theirs: Theirs,
    ours: Option<(HostTime, Kept)>,
    /// Somebody asked for theirs, or for what is here.
    wants: [bool; 2],
    more: Option<More>,
}

/// Cells that came into the working out on the way: both versions get them too, before the result goes in.
struct More {
    cells: Vec<CellKey>,
    since: HostTime,
    asked: bool,
    theirs: Option<Kept>,
    ours: Option<Kept>,
    done: bool,
}

/// The cards, shared between the driver of the returns and the question.
#[derive(Clone, Default)]
pub(super) struct Shown(Arc<Mutex<BTreeMap<Matter, Card>>>);

impl crate::joining::Course for Shown {
    fn asking(&self) -> Vec<Asking> {
        self.lock().values().map(|c| c.asking.clone()).collect()
    }

    fn side(&self, matter: &Matter, which: Which) -> SideNow {
        let mut all = self.lock();
        let Some(c) = all.get_mut(matter) else { return SideNow::Nobody };
        c.wants[usize::from(which == Which::Ours)] = true;
        match (which, &c.theirs, &c.ours) {
            (Which::Ours, _, Some((_, kept))) | (Which::Theirs, Theirs::Here(kept, _), _) => {
                SideNow::Here(Box::new(kept.side()))
            }
            (Which::Theirs, Theirs::No(_), _) => SideNow::Nobody,
            _ => SideNow::Coming,
        }
    }

    fn grown(&self) -> Option<(Matter, Vec<CellKey>, [Side; 2])> {
        self.lock().iter().find_map(|(m, c)| {
            let more = c.more.as_ref().filter(|more| !more.done)?;
            Some((m.clone(), more.cells.clone(), [more.theirs.as_ref()?.side(), more.ours.as_ref()?.side()]))
        })
    }

    fn has_grown(&self, matter: &Matter) {
        if let Some(more) = self.lock().get_mut(matter).and_then(|c| c.more.as_mut()) {
            more.done = true;
        }
    }
}

/// An old game as the yes names it: by the frame at which its player was let in anew, which everybody has the same.
pub fn named(w: &Whose) -> Option<pe_world::agreed::Whose> {
    Some(pe_world::agreed::Whose::Return { who: w.who, began: w.old? })
}

fn matter(of: &[Whose]) -> Matter {
    let mut all: Matter = of.iter().filter_map(named).collect();
    all.sort_unstable();
    all.dedup();
    all
}

pub(super) fn people(w: &WorldSnapshot, of: impl IntoIterator<Item = MemberKey>) -> Vec<(MemberKey, String)> {
    let name = |m: MemberKey| crate::player_name::seen(m).or_else(|| w.name(w.body_of(m)?)).unwrap_or_default();
    of.into_iter().map(|m| (m, name(m))).collect()
}

/// How many things these actions made, by whose they are: what hangs on another thing of the same action is none of its own.
fn made(acts: &[SignedEntry]) -> BTreeMap<MemberKey, u32> {
    let mut out = BTreeMap::new();
    for e in acts.iter().map(|e| &e.entry).filter(|e| e.class == Class::Edit) {
        let Some(t) = Transaction::decode(&e.payload) else { continue };
        let top = |op: &&Op| match op {
            Op::Create { parent, .. } | Op::Copy { parent, .. } | Op::Bring { parent, .. } => {
                !matches!(parent, Target::New(_))
            }
            _ => false,
        };
        *out.entry(e.author).or_insert(0) += t.ops.iter().filter(top).count() as u32;
    }
    out.retain(|_, n| *n > 0);
    out
}

impl Shown {
    fn lock(&self) -> MutexGuard<'_, BTreeMap<Matter, Card>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether the two versions have these cells too, which came in on the way. Where nobody made any there is nothing to wait for, and it isn't
    /// waited for long: what everybody waits for is the result.
    pub(super) fn has_kept(&self, agreed: &[Whose], cells: &BTreeSet<CellKey>, now: HostTime) -> bool {
        let mut all = self.lock();
        let card = all.get_mut(&matter(agreed)).filter(|c| !cells.is_empty() && matches!(c.theirs, Theirs::Here(..)));
        let Some(c) = card else { return true };
        let cells = || cells.iter().copied().collect();
        let new = || More { cells: cells(), since: now, asked: false, theirs: None, ours: None, done: false };
        let more = c.more.get_or_insert_with(new);
        more.done || now >= more.since.plus(REST)
    }

    /// Each tick. `asks`: what waits for a word. `joined`: the old games in the joining under way, and how far that is, in percent.
    pub(super) fn step(
        &self,
        asks: &[Asks],
        joined: Option<(&[Whose], u8)>,
        now: &Now<'_>,
        inline: Option<u64>,
        replica: &mut dyn Replica,
        agree: &mut dyn Agreement,
    ) {
        let mut all = self.lock();
        if asks.is_empty() && all.is_empty() {
            return;
        }
        let at = now.step.now;
        let joined = joined.map(|(of, worked)| (matter(of), worked)).filter(|(m, _)| !m.is_empty());
        let asked: BTreeMap<Matter, &Asks> = asks.iter().map(|a| (matter(&a.theirs), a)).collect();
        all.retain(|m, _| asked.contains_key(m) || joined.as_ref().is_some_and(|(j, _)| j == m));
        for (m, a) in asked {
            let card = all.get_mut(&m).filter(|c| c.asks == *a && at < c.counted.plus(COUNT));
            if card.is_some() {
                continue;
            }
            let asking = asking(&m, a, now, replica, agree);
            let c = all.entry(m).or_insert_with(|| Card {
                asks: a.clone(),
                asking: Asking::default(),
                counted: at,
                theirs: Theirs::default(),
                ours: None,
                wants: [false; 2],
                more: None,
            });
            if (&c.asks.cells, c.asks.until) != (&a.cells, a.until) {
                // More of it has come: another version.
                (c.theirs, c.ours) = (Theirs::default(), None);
            }
            (c.asks, c.asking, c.counted) = (a.clone(), asking, at);
        }
        for (m, c) in all.iter_mut() {
            c.asking.worked = joined.as_ref().filter(|(j, _)| j == m).map(|(_, worked)| *worked);
            c.go_on(now, inline, replica, agree);
        }
    }
}

impl Card {
    fn go_on(&mut self, now: &Now<'_>, inline: Option<u64>, replica: &mut dyn Replica, agree: &mut dyn Agreement) {
        let (at, a) = (now.step.now, &self.asks);
        let [theirs, ours] = self.wants;
        if ours && self.ours.as_ref().is_none_or(|(of, _)| at >= of.plus(FRESH)) {
            let v = replica.returns().and_then(|r| r.version(&a.cells, a.apart));
            let of = people(now.world, now.members.iter().copied());
            if let Some(kept) = v.and_then(|v| Kept::of(v, of, now.unix)) {
                self.ours = Some((at, kept));
            }
        }
        // Whoever goes on wanting it says so again.
        self.wants[1] = false;
        if let (Some(more), Theirs::Here(_, task)) = (self.more.as_mut().filter(|m| !m.done), &mut self.theirs) {
            if !std::mem::replace(&mut more.asked, true) {
                task.tell(Tell::Version(more.cells.clone()));
                let v = replica.returns().and_then(|r| r.version(&more.cells, a.apart));
                let of = people(now.world, now.members.iter().copied());
                more.ours = v.and_then(|v| Kept::of(v, of, now.unix));
            }
            for f in task.listen() {
                let Heard::Version(v) = f else { continue };
                let of = people(now.world, a.theirs.iter().map(|w| w.who).collect::<BTreeSet<_>>());
                more.theirs = v.and_then(|v| Kept::of(v, of, self.asking.until_unix));
            }
            // Without one of the two nothing is added, and it goes on.
            more.done = more.asked && more.ours.is_none();
        }
        if !theirs {
            return;
        }
        match &mut self.theirs {
            Theirs::NotYet => {
                self.theirs = match alone(a, now, inline, replica, agree) {
                    Some(mut task) => {
                        task.tell(Tell::Go);
                        Theirs::Stepped(task)
                    }
                    None => {
                        crate::out!("regions: nothing is kept here to work the other version out from, for a card");
                        Theirs::No(at)
                    }
                }
            }
            Theirs::No(since) if at >= since.plus(REST) => self.theirs = Theirs::NotYet,
            Theirs::Stepped(task) => {
                let mut came = None;
                for f in task.listen() {
                    match f {
                        // Nobody has more of it than the actions.
                        Heard::Lacks { .. } => task.tell(Tell::Go),
                        Heard::There(_) => task.tell(Tell::Version(a.cells.clone())),
                        Heard::Version(v) => came = Some(v),
                        Heard::Open(open) => {
                            crate::out!("{}", super::says_open(&open));
                            came = Some(None);
                        }
                        Heard::Failed(e) => {
                            crate::out!("regions: the other version for a card couldn't be worked out: {e:?}");
                            came = Some(None);
                        }
                        // Nobody else gives it anything, and it isn't made to begin with one side's states only ([`alone`]): neither comes, and with either there is no other version.
                        Heard::Wrong(_) | Heard::CantBegin(_) => came = Some(None),
                        Heard::At(_) | Heard::Joined(_) | Heard::Together(..) => {}
                    }
                }
                if let Some(v) = came {
                    let of = people(now.world, a.theirs.iter().map(|w| w.who).collect::<BTreeSet<_>>());
                    let kept = v.and_then(|v| Kept::of(v, of, self.asking.until_unix));
                    self.theirs = match (kept, std::mem::take(&mut self.theirs)) {
                        (Some(kept), Theirs::Stepped(task)) => Theirs::Here(kept, task),
                        _ => Theirs::No(at),
                    };
                }
            }
            _ => {}
        }
    }
}

/// What the largest named thing in each of these places is called, the largest first; empty for a place without one.
pub fn named_places<P: IntoIterator<Item = CellKey>>(
    w: &WorldSnapshot,
    view: &pe_seams::FrameView,
    of: impl IntoIterator<Item = P>,
) -> Vec<String> {
    let size = |x: &ObjectId| view.objects.get(*x).map_or(0.0, |o| o.radius);
    let mut places: Vec<(f32, String)> = Vec::new();
    for cells in of {
        let of: Vec<(CellKey, bool)> = cells.into_iter().map(|c| (c, false)).collect();
        let named = w.things_in(&of).into_iter().filter_map(|x| Some((size(&x), w.name(x).filter(|n| !n.is_empty())?)));
        // Of two as large the one whose name comes first.
        let largest = named.max_by(|a, b| a.0.total_cmp(&b.0).then_with(|| b.1.cmp(&a.1)));
        places.push(largest.unwrap_or_default());
    }
    places.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    places.into_iter().map(|(_, name)| name).collect()
}

/// What the card says of it.
fn asking(m: &Matter, a: &Asks, now: &Now<'_>, replica: &mut dyn Replica, agree: &mut dyn Agreement) -> Asking {
    let w = now.world;
    let present = replica.frame();
    let unix = |f: Frame| now.unix.saturating_sub(present.0.saturating_sub(f.0) / u64::from(now.step.hz.max(1)));
    let view = replica.view();
    let held: Vec<SignedEntry> = match agree.holds_back() {
        Some(log) => a.theirs.iter().flat_map(|w| log.held_of(&w.who, w.old)).collect(),
        None => Vec::new(),
    };
    let parted = now.step.steps_before + a.apart.0;
    let mut ours: BTreeMap<MemberKey, u32> = BTreeMap::new();
    for x in &a.ours {
        // Moved there from elsewhere is none, and neither is what hangs on another thing.
        let n = w.store().exists(*x).then(|| w.store().node(*x));
        let new = n.filter(|n| n.parent == ObjectId::NONE && u64::from(n.made) >= parted / Node::STEPS);
        new.into_iter().for_each(|n| *ours.entry(n.creator).or_insert(0) += 1);
    }
    Asking {
        matter: m.clone(),
        back: a.theirs.iter().map(|w| w.who).collect::<BTreeSet<_>>().into_iter().collect(),
        parted,
        parted_unix: unix(a.apart),
        until_unix: unix(a.until),
        cells: a.cells.clone(),
        places: named_places(w, &view, a.places.iter().map(|p| p.iter().copied())),
        theirs: made(&held).into_iter().collect(),
        ours: ours.into_iter().collect(),
        // Something may have been taken away again, and some of it lies elsewhere.
        about: true,
        apart_for_good: a.cant,
        worked: None,
    }
}

/// A small world with their actions alone, from the parting up to where their game ended.
fn alone(
    a: &Asks,
    now: &Now<'_>,
    inline: Option<u64>,
    replica: &mut dyn Replica,
    agree: &mut dyn Agreement,
) -> Option<Task> {
    let r: &mut dyn Returns = replica.returns()?;
    let from = r.kept_before(a.apart)?;
    let log = agree.holds_back()?;
    let mut acts: Vec<SignedEntry> = a.theirs.iter().flat_map(|w| log.held_of(&w.who, w.old)).collect();
    // As agreed: by the frame, whose turn it is there, and each chain's own order.
    let line = now.step.line;
    acts.sort_by_cached_key(|e| {
        let e = &e.entry;
        let turn = (pe_seams::tie_rank(line, e.stamp, &e.author), e.author);
        (e.stamp, turn, e.chain, e.seq) as (Frame, (u64, MemberKey), ChainId, u64)
    });
    let mut entries = log.both_sides(from, a.apart, &[])?;
    acts.iter().for_each(|e| entries.entry(e.entry.stamp).or_default().push(e.clone()));
    let mut cells: BTreeMap<CellKey, Frame> = a.cells.iter().map(|c| (*c, a.apart)).collect();
    for who in a.theirs.iter().map(|w| w.who).collect::<BTreeSet<_>>() {
        let own: Vec<&SignedEntry> = acts.iter().filter(|e| e.entry.author == who).collect();
        for (c, s) in r.did_far_away(&who, a.apart, &own, r.where_they_were(&who, a.apart, &own, None)).present {
            let at = cells.entry(c).or_insert(s.from);
            *at = s.from.min(*at);
        }
    }
    let (me, until) = (now.step.me, a.until);
    let what = ToWorkOut { me, apart: a.apart, until, cells, entries, ..ToWorkOut::default() };
    Task::new(r.alone(what).ok()?, inline)
}

/// How far a small world is, in percent.
pub(super) fn percent(from: Frame, to: Frame, at: Frame) -> u8 {
    let all = to.0.saturating_sub(from.0).max(1);
    (at.0.saturating_sub(from.0).min(all) * 100 / all) as u8
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use pe_seams::test_util::{EntryBuilder, TestKeys};
    use pe_world::edit::Actor;

    use super::*;

    /// Things are counted by whose action made them, and each only once: what is made below another one of the same action is part of
    /// that. Red with every object counted.
    #[test]
    fn what_somebody_made_is_counted_by_the_thing() {
        let keys = TestKeys::new(3, 2);
        let make = |n: usize, ops: Vec<Op>| {
            let (actor, none) = (Actor::Person, Vec::new());
            let t = Transaction { inline: vec![], actor, label: None, preconditions: vec![], ops, blobs: none };
            EntryBuilder::new(&keys, n).next(Class::Edit, Frame(5), Bytes::from(t.encode()))
        };
        let new = |new: u32, parent: Target| Op::Create { new, parent, index: None, rows: vec![] };
        let gone = Op::Delete { id: Target::Existing(ObjectId::from_u128(7)) };
        let acts = [
            make(0, vec![new(0, Target::Root), new(1, Target::New(0)), new(2, Target::New(1)), new(3, Target::Root)]),
            make(1, vec![gone.clone()]),
            make(1, vec![new(0, Target::Existing(ObjectId::from_u128(7))), gone]),
        ];
        assert_eq!(made(&acts), BTreeMap::from([(keys.key(0), 2), (keys.key(1), 1)]));
    }

    #[test]
    fn how_far_a_small_world_is_goes_from_the_parting_to_its_end() {
        let at = |f: u64| percent(Frame(100), Frame(300), Frame(f));
        assert_eq!([90, 100, 200, 299, 300, 400].map(at), [0, 0, 50, 99, 100, 100]);
        assert_eq!(percent(Frame(7), Frame(7), Frame(7)), 0);
    }

    struct Nothing;

    impl pe_seams::returning::WorksOut for Nothing {
        fn give(&mut self, _: usize, _: Option<&[u8]>) -> Result<(), pe_seams::returning::Failed> {
            unreachable!()
        }
        fn run(&mut self, _: u64) -> Result<pe_seams::returning::Ran, pe_seams::returning::Failed> {
            unreachable!()
        }
        fn put_together(
            &mut self,
            _: pe_seams::returning::Own,
            _: &BTreeSet<CellKey>,
            _: &BTreeSet<pe_seams::ObjectId>,
        ) -> Result<pe_seams::returning::Together, pe_seams::returning::Failed> {
            unreachable!()
        }
        fn worked(&self) -> BTreeMap<CellKey, pe_seams::Hash> {
            BTreeMap::new()
        }

        fn went(&self) -> Vec<BTreeSet<CellKey>> {
            vec![]
        }

        fn lost(&self) -> usize {
            0
        }

        fn joined(&self) -> BTreeSet<CellKey> {
            unreachable!()
        }
        fn version(&mut self, _: &[CellKey]) -> Option<Version> {
            unreachable!()
        }
    }

    /// Cells that came in on the way are waited for only where both versions were made, until they are added or half a minute has gone by.
    /// Red if the result goes in before.
    #[test]
    fn the_result_waits_until_both_versions_have_the_cells_that_came_in() {
        use crate::joining::Course;
        let at = |secs: i64| HostTime(secs * 1_000_000_000);
        let old = Whose { old: Some(Frame(300)), who: MemberKey([3; 32]) };
        let cell = |x: i128| CellKey { level: 0, c: [x, 0, 0] };
        let more = BTreeSet::from([cell(4)]);
        let world = pe_world::World::new(1, pe_world::BlobStore::default()).snapshot(Frame(0));
        let kept = |until: u64| Kept { world: world.clone(), physics: None, people: vec![], until, removed: vec![] };
        let asks = Asks {
            theirs: vec![old],
            apart: Frame(100),
            until: Frame(200),
            cells: vec![cell(1)],
            places: vec![],
            ours: vec![],
            cant: false,
            agreed: true,
        };
        let shown = Shown::default();
        assert!(shown.has_kept(&[old], &more, at(0)), "nobody is asked here");
        let card = |theirs: Theirs| Card {
            asks: asks.clone(),
            asking: Asking::default(),
            counted: at(0),
            theirs,
            ours: None,
            wants: [false; 2],
            more: None,
        };
        shown.lock().insert(matter(&[old]), card(Theirs::NotYet));
        assert!(shown.has_kept(&[old], &more, at(0)), "nobody pressed here, so nothing is kept");
        let task = Task::new(Box::new(Nothing), Some(1)).expect("in the tick");
        shown.lock().insert(matter(&[old]), card(Theirs::Here(kept(7), task)));
        assert!(shown.has_kept(&[old], &BTreeSet::new(), at(0)), "none came in");
        assert!(!shown.has_kept(&[old], &more, at(1)) && shown.grown().is_none());
        assert!(shown.has_kept(&[old], &more, at(32)) && !shown.has_kept(&[old], &more, at(30)));
        if let Some(m) = shown.lock().values_mut().next().and_then(|c| c.more.as_mut()) {
            (m.theirs, m.ours) = (Some(kept(8)), Some(kept(9)));
        }
        let (m, cells, [theirs, ours]) = shown.grown().expect("both are there");
        assert_eq!((m, cells, theirs.until, ours.until), (matter(&[old]), vec![cell(4)], 8, 9));
        assert!(!shown.has_kept(&[old], &more, at(2)));
        shown.has_grown(&matter(&[old]));
        assert!(shown.has_kept(&[old], &more, at(2)) && shown.grown().is_none());
    }
}
