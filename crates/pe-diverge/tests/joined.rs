//! (Regions, step 4) Two players share a world in parts, don't hear each other for a while, and do again. What both did something in is
//! worked out by a small world, and goes into the running one of the first of them ([`pe_replica::replica::joined`]). From then on it
//! has to be what a machine has that had everybody's actions all the time, to the bit.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use pe_core::coords::CellKey;
use pe_diverge::Job;
use pe_diverge::returned::{Base, Side, Verdict, sort};
use pe_replica::mock::MockClock;
use pe_replica::replica::again::Failed::Lacks;
use pe_replica::replica::again::{About, Again, Begun, Failed, Past};
use pe_replica::replica::cells::Arrival;
use pe_replica::replica::past::PastPart;
use pe_replica::{PeWorld, ReplicaConfig, ReplicaImpl};
use pe_seams::agree::ChainHead;
use pe_seams::noted::{Noted, Span, made_on_both};
use pe_seams::presence::walking::Walks;
use pe_seams::presence::{Centres, ORDINARY};
use pe_seams::returning::{Begins, LeavesOut, Newest, OpenWhy, Ran, Returns, SideHas, ToWorkOut, WorksOut};
use pe_seams::statement::{Passed, Silent};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{
    ChainId, Class, DomainId, EntryRef, EntrySource, Frame, HostTime, LineId, MemberKey, ObjectId, Offset, Pos,
    Replica, SignedEntry, SimRate,
};
use pe_sim::Transform;
use pe_world::components::{Access, Collider, Light, Playback, RigidBody, shape_kind};
use pe_world::edit::{Actor, Op, Row, Target, Transaction};
use pe_world::here::{CellState, Here, Known};
use pe_world::walk::ALL_FROM;
use pe_world::{BlobStore, GENESIS, Input, InputSettings, World, perm};

/// Where both are; only the first one; only the second one.
const LEFT: u128 = 20;
const RIGHT: u128 = 21;
const MINE: u128 = 22;
const THEIRS: u128 = 23;
/// The first frame of which the two don't hear each other, that at which one of them does again, and that at which it is put together.
const APART: u64 = 64;
const MEET: u64 = 240;
const NOW: u64 = 300;
const STRIP: f64 = 3.0;
const MASS: f32 = 10.0;
const CLOCK: MockClock = MockClock { rate: SimRate::DEFAULT, start: HostTime(1_234_567_891) };

fn oid(n: u128) -> ObjectId {
    ObjectId::from_u128(n)
}

fn pos(x: f64, y: f64) -> Pos {
    Pos::ORIGIN.checked_add(Offset([x, y, 16.0])).expect("in range")
}

/// The first player is an admin, the second one a guest.
fn genesis(keys: &TestKeys) -> World {
    let mut w = World::new(1, BlobStore::default());
    let k = keys.key(0);
    w.set_member(k, perm::EDITOR | perm::ADMIN);
    w.set_member(keys.key(1), perm::EDIT);
    w.create(oid(8), None, k, GENESIS).expect("made");
    w.set_access(oid(8), Access::default()).expect("the settings");
    w.set_sim_range(1).expect("a range");
    let settings = InputSettings { push_budget: 1_000_000, ..w.input_settings() };
    w.set_input_settings(settings).expect("within what is allowed");
    let mut make = |id: u128, at: Pos, body: RigidBody, half: [f32; 3]| {
        let id = oid(id);
        w.create(id, None, k, GENESIS).expect("made");
        w.insert(id, Transform::at(at)).expect("placed");
        w.insert(id, body).expect("a body");
        w.insert(id, Collider { kind: shape_kind::BOX, size: half, ..Collider::default() }).expect("a shape");
    };
    make(1, pos(144.0, -0.5), RigidBody::STATIC_DEFAULT, [200.0, 0.5, 20.0]);
    for (id, x) in [(LEFT, 90.0), (RIGHT, 92.0), (MINE, 48.0), (THEIRS, 144.0)] {
        make(id, pos(x, 0.25), RigidBody { density: MASS / 0.125, ..RigidBody::default() }, [0.25; 3]);
    }
    w
}

#[derive(Clone, Default)]
struct Source {
    entries: BTreeMap<Frame, Vec<SignedEntry>>,
    changed: Option<Frame>,
    horizon: Option<Frame>,
    /// How far back it is stepped in one go, in frames. Without it everything since the beginning is.
    lag: Option<u64>,
}

impl Source {
    fn add(&mut self, e: &SignedEntry) {
        let f = e.entry.stamp;
        let at = self.entries.entry(f).or_default();
        at.push(e.clone());
        at.sort_by_key(|e| (e.entry.chain, e.entry.seq));
        self.changed = Some(self.changed.map_or(f, |c| c.min(f)));
    }

    /// The last entry of each chain before `f`.
    fn heads(&self, f: Frame) -> Vec<ChainHead> {
        let mut last: BTreeMap<ChainId, ChainHead> = BTreeMap::new();
        for e in self.entries.range(..f).flat_map(|(_, es)| es) {
            let (chain, author, seq) = (e.entry.chain, e.entry.author, e.entry.seq);
            last.insert(chain, ChainHead { chain, author, seq, entry: e.id() });
        }
        last.into_values().collect()
    }
}

impl EntrySource for Source {
    fn entries_at(&self, frame: Frame) -> Option<&[SignedEntry]> {
        Some(self.entries.get(&frame).map_or(&[][..], Vec::as_slice))
    }
    fn kept_from(&self) -> Frame {
        Frame(0)
    }
    fn take_changed_from(&mut self) -> Option<Frame> {
        self.changed.take()
    }
    fn horizon(&self) -> Option<Frame> {
        self.horizon
    }
    fn on_loop_lag(&self) -> Option<u64> {
        self.lag
    }
}

struct Machine {
    r: ReplicaImpl<PeWorld>,
    source: Source,
    me: MemberKey,
    /// The newest frame it was asked for.
    now: u64,
    /// Nothing from there on settles.
    settles: Option<u64>,
    /// The most words that went in between two steps while a return was stepped up to the present.
    at_once: u64,
    /// The longest that a tick took for that, and all of them.
    longest: Duration,
    took: Duration,
}

impl Machine {
    fn new(w: &World, me: MemberKey) -> Machine {
        let mut config = ReplicaConfig::new(SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
        config.on_loop_cap = u64::MAX;
        config.cut_every = 4;
        config.policy.spacing = 8;
        // Put together by hand: it lacks the marks that others may hang below something.
        let mut w = w.clone();
        w.settle_apart_anew();
        let r = ReplicaImpl::new(PeWorld::new(w, DomainId(0)), config).expect("a replica");
        let mut r = r.with_reruns().with_swaps(8).with_places();
        r.tell_others(me, 12);
        Machine {
            r,
            source: Source::default(),
            me,
            now: 0,
            settles: None,
            at_once: 0,
            longest: Duration::ZERO,
            took: Duration::ZERO,
        }
    }

    fn world(&self) -> &World {
        self.r.world().world()
    }

    fn to(&mut self, f: u64) {
        // A world that has just taken the running one's place stands some frames back, and is stepped on by the next call.
        while self.r.frame().0 < f {
            self.now = self.now.max(self.r.frame().0 + 1);
            let settled = self.now.saturating_sub(30);
            self.source.horizon = Some(Frame(self.settles.map_or(settled, |f| f.min(settled))));
            self.r.advance(Frame(self.now), &mut self.source);
            assert_eq!(self.r.faults(), 0, "by frame {}", self.now);
        }
    }

    /// `who` can't be heard: all from `f` on is written down, and nothing of theirs is known.
    fn alone_from(&mut self, who: MemberKey, f: u64) {
        self.r.go_on_without(&[Silent { who, acts: Frame(f), fits: Frame(f - 1) }]);
    }

    fn noted(&self) -> Noted {
        self.r.noted(Frame(APART), &[self.me].into()).expect("written down").as_sent().expect("in range")
    }

    /// All there is of `id`, to the bit; `None` without it.
    fn state(&self, id: ObjectId) -> Option<impl std::fmt::Debug + PartialEq + use<>> {
        let (w, ph) = (self.world(), self.r.physics());
        let at = w.store().get::<Transform>(id).copied()?;
        Some((at, ph.pose(id).ok(), ph.velocity(id).ok(), ph.is_awake(id).ok()))
    }
}

fn input(b: &mut EntryBuilder, f: u64, i: &Input) -> SignedEntry {
    b.next(Class::Input, Frame(f), Bytes::from(i.encode()))
}

fn push(b: &mut EntryBuilder, f: u64, id: u128, speed: [f32; 3]) -> SignedEntry {
    input(b, f, &Input::Push { object: oid(id), impulse: speed.map(|v| v * MASS), at: None })
}

/// The second player makes a thing where both are.
fn makes(b: &mut EntryBuilder, f: u64) -> SignedEntry {
    makes_at(b, f, 100.0)
}

fn makes_at(b: &mut EntryBuilder, f: u64, x: f64) -> SignedEntry {
    let rows = vec![Row::of(&Transform::at(pos(x, 3.0)))];
    edit(b, f, Op::Create { new: 0, parent: Target::Root, index: None, rows })
}

fn edit(b: &mut EntryBuilder, f: u64, op: Op) -> SignedEntry {
    edits(b, f, vec![op])
}

fn edits(b: &mut EntryBuilder, f: u64, ops: Vec<Op>) -> SignedEntry {
    let (inline, preconditions, blobs) = (vec![], vec![], vec![]);
    let t = Transaction { inline, actor: Actor::Person, label: None, preconditions, ops, blobs };
    b.next(Class::Edit, Frame(f), Bytes::from(t.encode()))
}

struct Two {
    keys: TestKeys,
    mine: Machine,
    theirs: Machine,
    /// Had everything all the time.
    truth: Machine,
    /// What each did apart.
    apart: [Vec<SignedEntry>; 2],
}

/// The two, up to [`NOW`]: each pushed one of two boxes that then hit each other, and one where the other never was, and the second one
/// made something.
fn two() -> Two {
    two_who(what_both_do)
}

fn what_both_do(by_a: &mut EntryBuilder, by_b: &mut EntryBuilder) -> [Vec<SignedEntry>; 2] {
    [
        vec![push(by_a, 80, LEFT, [6.0, 0.0, 0.0]), push(by_a, 90, MINE, [0.0, 0.0, 3.0])],
        vec![push(by_b, 84, RIGHT, [-3.0, 0.0, 1.0]), push(by_b, 110, THEIRS, [0.0, 0.0, 3.0]), makes(by_b, 120)],
    ]
}

/// The same with a first one who has only a part of the world from the beginning, as in a game: it lacks one place, far from both, in which nothing lies. Whoever has the whole world takes
/// nothing from others.
fn two_with_a_part() -> Two {
    let level = genesis(&TestKeys::new(7, 2)).places().cell(oid(LEFT)).expect("it lies there").level;
    two_without([Some(CellKey { level, c: [-3, -2, -2] }), None], |_, _| {}, what_both_do)
}

/// The same with whatever each did apart.
fn two_who(did: impl FnOnce(&mut EntryBuilder, &mut EntryBuilder) -> [Vec<SignedEntry>; 2]) -> Two {
    two_in(|_, _| {}, did)
}

/// The same in a world with something more in it.
fn two_in(
    more: impl FnOnce(&mut World, MemberKey),
    did: impl FnOnce(&mut EntryBuilder, &mut EntryBuilder) -> [Vec<SignedEntry>; 2],
) -> Two {
    two_without([None; 2], more, did)
}

/// `w` with all of its cells but this one, and what lies in it.
fn without(w: &World, cell: CellKey) -> World {
    let mut here = Here::only_from(ALL_FROM);
    let known = Known { state: CellState::Whole { since: Frame(0) }, within: false };
    let cells = (-3..12).flat_map(|x| (-2..=2).flat_map(move |y| (-2..=4).map(move |z| [x, y, z])));
    let cells: Vec<[i128; 3]> = cells.collect();
    for level in cell.level..ALL_FROM {
        cells.iter().for_each(|&c| here.set(CellKey { level, c }, Known { within: level == cell.level, ..known }));
    }
    here.forget(cell, true);
    let there = w.things_in(&[(cell, true)]);
    let mut part = w.part(w.store().objects().filter(|x| !there.contains(x))).expect("a part");
    part.set_here(here);
    part
}

/// The same where a side never had this cell.
fn two_without(
    lacks: [Option<CellKey>; 2],
    more: impl FnOnce(&mut World, MemberKey),
    did: impl FnOnce(&mut EntryBuilder, &mut EntryBuilder) -> [Vec<SignedEntry>; 2],
) -> Two {
    two_parted(([APART; 2], Noticed::soon()), lacks, more, did)
}

/// How both come to notice that they lost each other.
#[derive(Clone, Copy)]
struct Noticed {
    /// So many frames after the later parting.
    after: u64,
    /// How far back a running world is stepped again itself.
    cap: u64,
    /// The stamp of an action that comes to both long after that, and before they notice anything: all since then is stepped again beside the running
    /// world, and the states of that are the newest from before the parting.
    late: Option<u64>,
    /// From when on each has a range. What lies out of it stands still from then on: in a game players tell each other of that, and these machines don't.
    ranges: u64,
}

impl Noticed {
    fn soon() -> Noticed {
        Noticed { after: 100 - APART, cap: u64::MAX, late: None, ranges: 2 }
    }

    /// As in a game.
    fn late() -> Noticed {
        Noticed { after: 200, cap: 60, late: None, ranges: 2 }
    }
}

/// The same where each lost the other one at a frame of its own.
fn two_parted(
    (parted, Noticed { after, cap, late, ranges }): ([u64; 2], Noticed),
    lacks: [Option<CellKey>; 2],
    more: impl FnOnce(&mut World, MemberKey),
    did: impl FnOnce(&mut EntryBuilder, &mut EntryBuilder) -> [Vec<SignedEntry>; 2],
) -> Two {
    let keys = TestKeys::new(7, 2);
    let mut w = genesis(&keys);
    more(&mut w, keys.key(0));
    let (a, b) = (keys.key(0), keys.key(1));
    let [mut by_a, mut by_b] = [0, 1].map(|n| EntryBuilder::new(&keys, n));
    let stands =
        |x| Input::Present { centres: Centres::of(pos(x, 1.0), ORDINARY).expect("a place"), jumps: false, angle: None };
    // From 32 to 128 m, and from 64 to 160 m.
    let both = [input(&mut by_a, ranges, &stands(80.0)), input(&mut by_b, ranges, &stands(112.0))];
    let late = late.map(|f| push(&mut by_a, f, MINE, [0.0, 0.0, 0.5]));
    let apart = did(&mut by_a, &mut by_b);
    let last = apart.iter().flatten().map(|e| e.entry.stamp.0).max().unwrap_or_default();
    let noticed = parted[0].max(parted[1]) + after;
    let now = if parted == [APART; 2] { NOW } else { last.max(noticed) + 180 };
    let mut after = vec![push(&mut by_b, now - 30, LEFT, [0.0, 2.0, 1.0])];
    // If the first one went elsewhere, the second one has them where they were until it's joined: what they do then counts on one side only.
    let input_of = |e: &SignedEntry| Input::decode(&e.entry.payload).filter(|_| e.entry.class == Class::Input);
    let goes = |e: &SignedEntry| matches!(input_of(e), Some(Input::Present { .. }));
    if !apart[0].iter().any(goes) {
        after.push(push(&mut by_a, now - 38, RIGHT, [0.0, 2.0, 0.0]));
    }
    let [of_a, of_b] = lacks.map(|c| c.map_or_else(|| w.clone(), |c| without(&w, c)));
    let mut all = [Machine::new(&of_a, a), Machine::new(&of_b, b), Machine::new(&w, a)];
    for m in &mut all {
        // From where they hear each other again on, all goes in at once.
        both.iter().chain(&after).for_each(|e| m.source.add(e));
    }
    for (n, es) in apart.iter().enumerate() {
        es.iter().for_each(|e| [n, 2].iter().for_each(|m| all[*m].source.add(e)));
    }
    all.iter_mut().for_each(|m| m.r.set_on_loop_cap(cap));
    let [mut mine, mut theirs, mut truth] = all;
    // Nothing settles while somebody may still say something.
    let waits = late.as_ref().map_or(u64::MAX, |e| e.entry.stamp.0 - 1);
    let settles = parted.map(|f| (cap < u64::MAX).then_some(f.min(waits)));
    [mine.settles, theirs.settles] = settles;
    if let Some(e) = &late {
        for m in [&mut mine, &mut theirs, &mut truth] {
            m.to(parted[0].max(parted[1]) + 60);
            m.source.add(e);
        }
    }
    mine.to(noticed);
    theirs.to(noticed);
    mine.alone_from(b, parted[0]);
    theirs.alone_from(a, parted[1]);
    [&mut mine, &mut theirs, &mut truth].into_iter().for_each(|m| m.to(now));
    // What is stepped again beside the running world takes its time.
    let known = |m: &Machine| m.r.past().is_some();
    let there = cap == u64::MAX
        || (now..now + 600).any(|f| {
            [&mut mine, &mut theirs, &mut truth].into_iter().for_each(|m| m.to(f));
            known(&mine) && known(&theirs)
        });
    assert!(there, "it isn't stepped again by {}", now + 600);
    let from_a_copy = |m: &Machine| m.r.reruns().base_swapped > 0;
    assert!(late.is_none() || from_a_copy(&mine) && from_a_copy(&theirs), "it tests nothing");
    Two { keys, mine, theirs, truth, apart }
}

/// Whatever frames somebody asks for, this machine goes on: of a time it hasn't come to it says nothing, and there is no history that ends before
/// it begins. Red if either is looked up all the same: then it panics, or says that nothing happened.
#[test]
fn what_somebody_asks_for_ends_nobody_s_game() {
    let t = two();
    let (r, me) = (&t.mine.r, t.mine.me);
    let side = BTreeSet::from([me]);
    let notes = |from: u64| Returns::noted(r, Frame(from), &side);
    assert!(notes(APART).is_some_and(|n| !n.happened.is_empty()) && notes(NOW).is_some_and(|n| n.happened.is_empty()));
    for from in [NOW + 1, NOW + 600, u64::MAX] {
        assert!(notes(from).is_none(), "from {from}, at {NOW}");
    }
    let mine = t.mine.world().places().cell(oid(MINE)).expect("a place");
    let past = |from: u64, to: u64| r.give_past(&me, &[(mine, true)], (Frame(from), Frame(to)), &Newest::default());
    assert!(past(APART, MEET).is_some());
    for (from, to) in [(MEET, 0), (NOW, APART), (u64::MAX, APART), (u64::MAX, 0)] {
        assert!(past(from, to).is_none(), "from {from} to {to}");
    }
}

/// (@light-bounce) One of the two lost the other half a second before the other one did, and soon after that both do something in the same place. Each of them has a
/// state to begin with, though the other one's history begins at its own parting. Red with only one state in ten seconds kept since the parting:
/// then there is none that both have, for whoever lost the other one first and for the other one too.
#[test]
fn what_both_did_soon_after_unlike_partings_can_be_worked_out() {
    works_from_unlike_partings([64, 96], 126);
}

/// (@chunks-reviewer) The same with the first action after the states that are kept close to each other, which end later for whoever parted later, and
/// before the next one that everybody keeps. Red with the other side's history asked for from the first action on, here and in the game
/// (`Returning::work`).
#[test]
fn what_both_did_after_the_close_states_can_be_worked_out() {
    works_from_unlike_partings([640, 670], 1_260);
}

/// (@chunks-reviewer) As it goes in a game: that the other one is silent is noticed only after more than three seconds, in which both went on playing. All since the
/// parting is stepped again beside the running world, further back than that may go itself. Red with nothing kept of what is stepped there.
#[test]
fn what_both_did_before_they_noticed_can_be_worked_out() {
    works_as_noticed([64, 96], 126, Noticed::late());
}

/// (@provenance-eng, in a trace) Both act without a pause, so the first action that the two don't share comes at the parting itself. Red with the states kept only from the
/// parting on: the last one from before it isn't the same on both, and the notes begin after it.
#[test]
fn what_both_did_right_at_the_parting_can_be_worked_out() {
    works_as_noticed([121, 121], 121, Noticed::late());
    works_as_noticed([121, 130], 131, Noticed::soon());
}

/// (@provenance-eng and @chunks-reviewer) The same after a late action, for which all since shortly before the parting was stepped again: the last state from before the parting is
/// one of that re-run. The next one begins there, and the notes with it. Red with that state not kept for the parting: then there is none at all from where the notes begin.
#[test]
fn what_both_did_at_a_parting_after_a_re_run_can_be_worked_out() {
    works_as_noticed([241, 241], 241, Noticed { late: Some(141), ..Noticed::late() });
}

/// Both do something in one place from `first` on, after they lost each other at these frames, one way round and the other. Each has a state to begin with, and
/// asks for the other's history as the game does.
fn works_from_unlike_partings(partings: [u64; 2], first: u64) {
    works_as_noticed(partings, first, Noticed::soon());
}

fn works_as_noticed(partings: [u64; 2], first: u64, as_noticed: Noticed) {
    for parted in [partings, [partings[1], partings[0]]] {
        let t = two_parted(
            (parted, as_noticed),
            [None; 2],
            |_, _| {},
            |by_a, by_b| {
                [vec![push(by_a, first, LEFT, [3.0, 0.0, 0.0])], vec![push(by_b, first + 4, LEFT, [0.0, 0.0, 3.0])]]
            },
        );
        let place = genesis(&t.keys).places().cell(oid(LEFT)).expect("it lies in a place");
        for (own, other, n) in [(&t.mine, &t.theirs, 0), (&t.theirs, &t.mine, 1)] {
            let mine = own.r.past().expect("notes and states");
            let from = own.r.kept_before(Frame(first)).expect("a state from before");
            let span = (from, Frame(first + 60));
            let given =
                other.r.give_past(&other.me, &[(place, false)], span, &Newest::default()).expect("they were there");
            let mut theirs = Past::default();
            theirs.add(PastPart::from_bytes(&given, &mine).expect("as it was sent"), &mine).expect("they go together");
            let mut entries = own.source.clone();
            t.apart[1 - n].iter().for_each(|e| entries.add(e));
            let cells = [(place, Frame(first))].into();
            let about = About::new(Frame(parted[n]), cells, BTreeMap::new(), entries.entries);
            let of = |p: &Past| p.states.keys().map(|f| f.0).collect::<Vec<_>>();
            let states = (of(&mine), of(&theirs));
            assert_eq!(own.r.again_about(about, [mine, theirs]).err(), None, "{parted:?}, the {n}th: {states:?}");
        }
    }
}

/// What a place begins with that wasn't there with its real state on both sides.
fn begins(base: Base) -> Option<Begun> {
    let of = |side: Side| Begun::Of(usize::from(side == Side::B));
    match base {
        Base::Common => None,
        Base::Real(side) | Base::Begun(side) => Some(of(side)),
        Base::Empty => Some(Begun::Empty),
        Base::Nobody => Some(Begun::Any),
    }
}

/// What the sorting says, and the small world for it at [`MEET`], on the first one's machine: with the places it has to fetch.
fn small(t: &Two) -> (Again<PeWorld>, BTreeSet<CellKey>, BTreeSet<CellKey>) {
    let notes = [t.mine.noted(), t.theirs.noted()];
    let (mut cells, mut right, mut fetch) = (BTreeMap::new(), BTreeMap::new(), BTreeSet::new());
    let mut begun = BTreeMap::new();
    for (c, v) in sort(Frame(APART), STRIP, [&notes[0], &notes[1]]) {
        match v {
            Verdict::Same => {}
            Verdict::From(s) => {
                right.insert(c, usize::from(s == Side::B));
                fetch.extend((s == Side::B).then_some(c));
            }
            Verdict::Again { from, base } => {
                cells.insert(c, from);
                begun.extend(begins(base).map(|b| (c, b)));
            }
        }
    }
    let past = [&t.mine, &t.theirs].map(|m| m.r.past().expect("notes and states"));
    let mut entries = t.mine.source.clone();
    t.apart[1].iter().for_each(|e| entries.add(e));
    let named: BTreeSet<CellKey> = cells.keys().copied().collect();
    let about = About::new(Frame(APART), cells, right, entries.entries).with_begun(begun);
    let mut again = t.mine.r.again_about(about, past).expect("states from before");
    again.counts_for(t.mine.me, made_on_both([&notes[0].guests, &notes[1].guests]));
    assert_eq!(runs(&mut again), Ok(true));
    (again, fetch, named)
}

/// Steps it on up to [`MEET`]. What it asks for on the way nobody has any more of.
fn runs(again: &mut Again<PeWorld>) -> Result<bool, Failed> {
    (0..20).map(|_| again.run(Frame(MEET), u64::MAX)).find(|r| *r != Err(Lacks)).unwrap_or(Err(Lacks))
}

/// Puts it together and steps it on beside the game until it is in.
fn join(t: &mut Two) -> BTreeSet<CellKey> {
    join_without(t, &BTreeSet::new())
}

/// The same, and `gone` come with another place's version or not at all.
fn join_without(t: &mut Two, gone: &BTreeSet<ObjectId>) -> BTreeSet<CellKey> {
    let (mut again, fetch, _) = small(t);
    put_in(t, &mut again, &fetch, gone);
    fetch
}

/// The same with this small world.
fn put_in(t: &mut Two, again: &mut Again<PeWorld>, fetch: &BTreeSet<CellKey>, gone: &BTreeSet<ObjectId>) {
    // With its own side's actions alone.
    let joins = t.mine.r.to_join(Frame(MEET), &t.mine.source).expect("a state from before");
    let joined = joins.run(again, fetch, gone).expect("they go together");
    t.apart[1].iter().for_each(|e| t.mine.source.add(e));
    t.mine.source.changed = Some(Frame(MEET));
    let heads = t.mine.source.heads(Frame(MEET));
    let before = t.mine.state(oid(LEFT));
    let root = t.mine.r.go_on_joined(joined, &[], heads, &t.mine.source).expect("it is under way");
    assert_eq!((t.mine.r.has_joined(root), t.mine.state(oid(LEFT)) == before), (Some(false), true));
    let now = t.mine.r.frame().0;
    for f in now + 1..now + 600 {
        t.mine.to(f);
        assert_eq!(t.mine.r.rerun_status().lost, None, "at {f}: it's in what is stepped beside");
        if t.mine.r.has_joined(root) == Some(true) {
            t.truth.to(f);
            return;
        }
    }
    panic!("it never came in: {:?}", t.mine.r.reruns());
}

/// A place in the first one's own memory may be from before the second one was there last ([`pe_replica::replica::again::Past::newest`]). Then the
/// small world takes it from the second one's history, as their machine does, and comes to the same. Red with whichever history has the
/// place taken, one's own first: the box begins two metres beside where it lay. Every player holds the whole domain and steps only what is near them, so what the first one has of that
/// place by themselves is always old.
#[test]
fn an_old_copy_in_one_s_own_memory_doesn_t_count() {
    let pushed = |by_a: &mut EntryBuilder, by_b: &mut EntryBuilder| {
        [vec![push(by_a, 80, LEFT, [6.0, 0.0, 0.0])], vec![push(by_b, 110, THEIRS, [0.0, 0.0, 3.0])]]
    };
    let t = two_who(pushed);
    // The same place as the first one had it earlier.
    let old = two_in(|w, _| w.insert(oid(THEIRS), Transform::at(pos(146.0, 0.25))).expect("placed"), pushed);
    let cell = t.theirs.world().places().cell(oid(THEIRS)).expect("it lies there");
    let mut entries = t.mine.source.clone();
    t.apart[1].iter().for_each(|e| entries.add(e));
    let lies = |own: Past| {
        let past = [own, t.theirs.r.past().expect("notes and states")];
        let cells = [(cell, Frame(APART))].into();
        let again = t.mine.r.again(Frame(APART), &cells, BTreeMap::new(), past, entries.entries.clone());
        let mut again = again.expect("states from before");
        // What it asks for then nobody has any more of.
        let there = (0..20).map(|_| again.run(Frame(MEET), u64::MAX)).find(|r| *r != Err(Lacks));
        assert_eq!(there, Some(Ok(true)));
        *again.replica().world().world().store().get::<Transform>(oid(THEIRS)).expect("it is there")
    };
    let own = || t.mine.r.past().expect("notes and states");
    let stale = || Past { states: old.mine.r.past().expect("notes and states").states, ..own() };
    let not_there = Newest::by(move |(c, _), _, _| *c != cell);
    let right = lies(Past { newest: not_there.clone(), ..own() });
    assert_eq!(lies(Past { newest: not_there, ..stale() }), right);
    assert_ne!(lies(stale()), right, "it tests nothing");
}

/// (@chunks-reviewer) The same, and the other side has nothing of the place: somebody of the first one's own side was in it last, and gives it. It counts as they have it, though
/// by the first one's own word somebody else was there later: that was the one who gives it. What lay in the old copy and is elsewhere by now isn't there too. Red with what they
/// give held against that word as well: then nobody has the place as it was. And red with only what they name replaced: the box touches the crate
/// in the old copy, so the two don't go together.
#[test]
fn what_somebody_of_one_s_own_side_gives_counts_though_they_were_there() {
    const CRATE: u128 = 30;
    let pushed = |by_a: &mut EntryBuilder, by_b: &mut EntryBuilder| {
        [vec![push(by_a, 80, LEFT, [6.0, 0.0, 0.0])], vec![push(by_b, 110, THEIRS, [0.0, 0.0, 3.0])]]
    };
    let t = two_in(|w, k| crate_at(w, CRATE, None, k, 60.0), pushed);
    // The same place as the first one had it earlier. The crate touches the box there.
    let old = two_in(
        |w, k| {
            w.insert(oid(THEIRS), Transform::at(pos(146.0, 0.25))).expect("placed");
            crate_at(w, CRATE, None, k, 146.5);
        },
        pushed,
    );
    let places = t.theirs.world().places();
    let cell = places.cell(oid(THEIRS)).expect("it lies there");
    assert_ne!(places.cell(oid(CRATE)), Some(cell), "it tests nothing");
    assert_eq!(old.mine.world().places().cell(oid(CRATE)), Some(cell), "it tests nothing");
    let mut entries = t.mine.source.clone();
    t.apart[1].iter().for_each(|e| entries.add(e));
    let whole = t.mine.r.past().expect("notes and states");
    let first = t.mine.r.kept_before(Frame(APART)).expect("a state from before");
    let part = |of: &Past, c: CellKey| {
        let part = of.part(&[(c, false)], first, Frame(MEET), Pos::ORIGIN, &|_, _, _| true).expect("it has all");
        PastPart::from_bytes(&part.to_bytes().expect("physics with bytes"), &whole).expect("as it was sent")
    };
    // The other side gives another place.
    let elsewhere = places.cell(oid(LEFT)).expect("it lies there");
    let mut theirs = Past::default();
    theirs.add(part(&t.theirs.r.past().expect("notes and states"), elsewhere), &whole).expect("they go together");
    let begins = |past: [Past; 2]| {
        let cells = [(cell, Frame(APART))].into();
        t.mine.r.again(Frame(APART), &cells, BTreeMap::new(), past, entries.entries.clone())
    };
    let lies = |past: [Past; 2]| {
        let mut again = begins(past).expect("states from before");
        let there = (0..20).map(|_| again.run(Frame(MEET), u64::MAX)).find(|r| *r != Err(Lacks));
        assert_eq!(there, Some(Ok(true)));
        let world = again.replica().world().world();
        assert!(!world.store().exists(oid(CRATE)), "it is still where it lay in the old copy");
        *world.store().get::<Transform>(oid(THEIRS)).expect("it is there")
    };
    let states = old.mine.r.past().expect("notes and states").states;
    let not_there = Newest::by(move |(c, _), _, _| *c != cell);
    let mut own = Past { states, newest: not_there.clone(), ..whole.clone() };
    assert_eq!(begins([own.clone(), theirs.clone()]).err(), Some(Failed::NoState), "it tests nothing");
    own.add(part(&whole, cell), &whole).expect("they go together");
    // As whoever was there has it.
    let right = lies([Past { newest: not_there, ..whole.clone() }, t.theirs.r.past().expect("notes and states")]);
    assert_eq!(lies([own, theirs.clone()]), right);
}

/// (Case 4 in 701, found by @engine-architect) A place begins with what the other side had there, and no state of theirs that has it is here yet; what the first one has of it is an old copy. Then the other side is
/// asked for it, from the last state that both have, and it comes to the same as if all had been given at once. If they don't give it, it goes on without, and what went there waits, as in a place
/// that nobody has. Red with it given up at once: each new try came to the same, and the player stayed in a world of their own for good.
#[test]
fn what_a_place_begins_with_is_asked_of_the_side_that_had_it() {
    let t = two_who(|by_a, by_b| {
        [vec![push(by_a, 80, LEFT, [6.0, 0.0, 0.0])], vec![push(by_b, 110, THEIRS, [0.0, 0.0, 3.0])]]
    });
    let places = t.theirs.world().places();
    let [cell, elsewhere] = [THEIRS, LEFT].map(|x| places.cell(oid(x)).expect("it lies there"));
    let mut entries = t.mine.source.clone();
    t.apart[1].iter().for_each(|e| entries.add(e));
    let first = t.mine.r.kept_before(Frame(APART)).expect("a state from before");
    let entries: BTreeMap<Frame, Vec<SignedEntry>> =
        entries.entries.range(first..Frame(MEET)).map(|(f, es)| (*f, es.clone())).collect();
    let theirs = t.theirs.r.past().expect("notes and states");
    let part = |cells: &[CellKey], (from, to): (Frame, u64), has: bool| {
        let cubes: Vec<(CellKey, bool)> = cells.iter().map(|c| (*c, false)).collect();
        let right = |_: Frame, c: &CellKey, _: &Known| has || *c != cell;
        let part = theirs.part(&cubes, from, Frame(to), Pos::ORIGIN, &right).expect("it has all");
        part.to_bytes().expect("physics with bytes")
    };
    let small = || {
        let what = ToWorkOut {
            me: t.mine.me,
            apart: Frame(APART),
            until: Frame(MEET),
            cells: [(cell, Frame(110))].into(),
            begun: [(cell, Begins::Of(1))].into(),
            newest: Newest::by(move |(c, _), _, _| *c != cell),
            entries: entries.clone(),
            ..ToWorkOut::default()
        };
        t.mine.r.work_out(what).expect("a small world")
    };
    // What it asks for on the way is given, or not.
    let goes = |mut small: Box<dyn WorksOut>, gives: bool| {
        for _ in 0..20 {
            match small.run(u64::MAX).expect("it goes") {
                Ran::There => return small,
                Ran::Lacks { places: [_, of_theirs], .. } if gives => {
                    let Some(from) = of_theirs.values().min().copied() else { continue };
                    let cells: Vec<CellKey> = of_theirs.into_keys().map(|(c, _)| c).collect();
                    small.give(1, Some(&part(&cells, (from, MEET), true))).expect("it goes with it");
                }
                Ran::Lacks { .. } | Ran::To(_) => {}
                Ran::CantBegin(cells) => panic!("it isn't to begin with this side's states alone: {cells:?}"),
            }
        }
        panic!("it never got there");
    };
    let lies = |small: &mut Box<dyn WorksOut>| {
        let there = small.version(&[cell]).expect("it is there").state.world;
        let there = there.downcast::<pe_world::WorldSnapshot>().expect("a world");
        there.store().get::<Transform>(oid(THEIRS)).copied()
    };
    let mut at_once = small();
    at_once.give(1, Some(&part(&[cell, elsewhere], (first, MEET), true))).expect("it goes with it");
    let mut at_once = goes(at_once, true);
    let right = lies(&mut at_once);
    assert!(right.is_some() && at_once.nobody_had().is_empty());

    for gives in [true, false] {
        let mut small = small();
        // Only from right after the parting, and without that place.
        small.give(1, Some(&part(&[cell, elsewhere], (first, APART + 8), false))).expect("it goes with it");
        let Ok(Ran::Lacks { places: [own, of_theirs], things }) = small.run(u64::MAX) else {
            panic!("{gives}: it doesn't ask")
        };
        assert!(own.is_empty() && things.is_empty(), "{gives}: {own:?}, {things:?}");
        let Some((&(asked, false), &from)) = of_theirs.first_key_value() else { panic!("{gives}: {of_theirs:?}") };
        assert_eq!((asked, of_theirs.len()), (cell, 1), "{gives}");
        assert!(from >= first && from <= Frame(110), "{gives}: {from:?}");
        if gives {
            small.give(1, Some(&part(&[cell], (from, MEET), true))).expect("it goes with it");
        }
        let mut small = goes(small, gives);
        let nobody_had: BTreeSet<CellKey> = if gives { BTreeSet::new() } else { [cell].into() };
        assert_eq!(small.nobody_had(), nobody_had, "{gives}");
        if gives {
            assert_eq!(lies(&mut small), right);
        }
    }
}

/// (Case 44, 718, @provenance-eng) A return that can only begin with this machine's own states, one of whose places they haven't got for certain. The other side has it, but lacks something from before. So the
/// small world names that place, and nothing else: whoever planned it leaves it to somebody else. Without it, it gets there. Red with it given up without a word: the next one was planned the same way.
#[test]
fn a_return_that_begins_alone_names_what_it_can_t_begin_with() {
    let t = two_who(|by_a, by_b| {
        [vec![push(by_a, 80, LEFT, [6.0, 0.0, 0.0])], vec![push(by_b, 110, THEIRS, [0.0, 0.0, 3.0])]]
    });
    let places = t.theirs.world().places();
    let [cell, elsewhere] = [THEIRS, LEFT].map(|x| places.cell(oid(x)).expect("it lies there"));
    assert_ne!(cell, elsewhere, "it tests nothing");
    let mut entries = t.mine.source.clone();
    t.apart[1].iter().for_each(|e| entries.add(e));
    let first = t.mine.r.kept_before(Frame(APART)).expect("a state from before");
    let entries: BTreeMap<Frame, Vec<SignedEntry>> =
        entries.entries.range(first..Frame(MEET)).map(|(f, es)| (*f, es.clone())).collect();
    let theirs = t.theirs.r.past().expect("notes and states");
    let cubes = [(cell, false), (elsewhere, false)];
    let part = theirs.part(&cubes, first, Frame(MEET), Pos::ORIGIN, &|_, _, _| true).expect("it has all");
    let part = part.to_bytes().expect("physics with bytes");
    let small = |cells: BTreeMap<CellKey, Frame>| {
        let what = ToWorkOut {
            me: t.mine.me,
            apart: Frame(APART),
            until: Frame(MEET),
            cells,
            own_only: true,
            newest: Newest::by(move |(c, _), _, _| *c != cell),
            entries: entries.clone(),
            ..ToWorkOut::default()
        };
        let mut small = t.mine.r.work_out(what).expect("a small world");
        small.give(1, Some(&part)).expect("it goes with it");
        small
    };
    let both = [(cell, Frame(110)), (elsewhere, Frame(80))];
    assert_eq!(small(both.into()).run(u64::MAX), Ok(Ran::CantBegin([cell].into())));
    let mut without = small([both[1]].into());
    let there = (0..20).any(|_| without.run(u64::MAX).expect("it goes") == Ran::There);
    assert!(there && without.nobody_had().is_empty());
}

/// (Case 44, 718, @provenance-eng and @engine-architect) A return begins alone. This machine keeps a state of its own that has a place, and the last one before that that both sides keep doesn't have it yet.
/// A small world takes only what both keep. So the place isn't said to begin here, and the small world begins with the rest at the first try, without [`Ran::CantBegin`]: planning anew would hide that it was
/// said wrongly. Once both keep a state with the place, it is said to begin here, and does. Red with the newest state counted whoever keeps it: it can't begin at the first try.
#[test]
fn what_only_this_machine_keeps_a_state_of_isn_t_said_to_begin_here() {
    // As a game keeps them for good.
    const EVERY: u64 = 120;
    const UNTIL: u64 = 370;
    let scene = |lacks: Option<CellKey>| {
        let nothing = |_: &mut World, _: MemberKey| {};
        two_without([lacks, None], nothing, |by_a, by_b| {
            [vec![push(by_a, 80, LEFT, [6.0, 0.0, 0.0])], vec![push(by_b, 110, THEIRS, [0.0, 0.0, 3.0])]]
        })
    };
    let places = scene(None);
    let places = places.theirs.world().places();
    let [place, elsewhere] = [THEIRS, LEFT].map(|x| places.cell(oid(x)).expect("it lies there"));
    assert_ne!(place, elsewhere, "it tests nothing");
    let mut t = scene(Some(place));
    comes(&mut t, &[place].into(), false);
    t.mine.to(UNTIL + 10);
    t.theirs.to(UNTIL + 10);

    let own = t.mine.r.past().expect("notes and states");
    let has = |f: &Frame| own.states[f].0.here().has(&place);
    let is_common = |f: &Frame| f.0 <= APART || f.0.is_multiple_of(EVERY);
    let alone = own.states.keys().copied().find(|f| has(f) && !is_common(f)).expect("a state with it");
    let before = own.states.keys().copied().rfind(|f| *f < alone && is_common(f)).expect("one that both keep");
    let both = own.states.keys().copied().find(|f| has(f) && is_common(f)).expect("one that both keep, with it");
    assert!(before.0 > APART && !has(&before) && alone < both && both.0 < UNTIL, "{before:?} {alone:?} {both:?}");

    let mut theirs = t.theirs.r.past().expect("notes and states");
    theirs.states.retain(|f, _| is_common(f));
    let first = t.mine.r.kept_before(Frame(APART)).expect("a state from before");
    let cubes = [(place, false), (elsewhere, false)];
    let part = theirs.part(&cubes, first, Frame(UNTIL), Pos::ORIGIN, &|_, _, _| true).expect("it has all");
    let part = part.to_bytes().expect("physics with bytes");
    let mut entries = t.mine.source.clone();
    t.apart[1].iter().for_each(|e| entries.add(e));
    let entries: BTreeMap<Frame, Vec<SignedEntry>> =
        entries.entries.range(first..Frame(UNTIL)).map(|(f, es)| (*f, es.clone())).collect();
    // What the plan is made with, and how often it has to be made anew.
    let begins = |from: Frame| {
        let all: BTreeMap<CellKey, Frame> = [(place, from), (elsewhere, Frame(80))].into();
        let said = Returns::begins(&t.mine.r, &all, false, &Newest::default()).expect("it can say");
        let mut cells = all;
        cells.retain(|c, _| said.contains(c));
        for anew in 0..3 {
            let what = ToWorkOut {
                me: t.mine.me,
                apart: Frame(APART),
                until: Frame(UNTIL),
                cells: cells.clone(),
                own_only: true,
                entries: entries.clone(),
                ..ToWorkOut::default()
            };
            let mut small = t.mine.r.work_out(what).expect("a small world");
            small.give(1, Some(&part)).expect("it goes with it");
            match small.run(1).expect("it goes") {
                Ran::CantBegin(cant) => cells.retain(|c, _| !cant.contains(c)),
                _ => return (said, anew),
            }
        }
        panic!("it never begins")
    };
    assert_eq!(begins(alone), ([elsewhere].into(), 0));
    assert_eq!(begins(both), ([place, elsewhere].into(), 0));
}

/// Both had crate 40 only as a guess when they parted, and what each did meanwhile.
fn two_with_a_guess(
    x: f64,
    did: impl FnOnce(&mut EntryBuilder, &mut EntryBuilder) -> [Vec<SignedEntry>; 2],
) -> (Two, CellKey) {
    let guess = |w: &mut World, k: MemberKey| {
        crate_at(w, 40, None, k, x);
        w.mark_open([oid(40)], Frame(1));
        w.follow_open();
    };
    let t = two_in(guess, did);
    for m in [&t.mine, &t.theirs] {
        assert!(m.world().open().things.contains_key(&oid(40)), "it is a guess to the end");
    }
    let place = t.mine.r.past().expect("notes and states").states[&Frame(APART)].0.places().cell(oid(40));
    (t, place.expect("it lies there"))
}

/// A small world of these, with all that the other side has of them and of `around`.
fn small_of(t: &Two, cells: &[(CellKey, Frame)], begun: &[(CellKey, Begins)], around: &[CellKey]) -> Box<dyn WorksOut> {
    let mut entries = t.mine.source.clone();
    t.apart[1].iter().for_each(|e| entries.add(e));
    let first = t.mine.r.kept_before(Frame(APART)).expect("a state from before");
    let entries: BTreeMap<Frame, Vec<SignedEntry>> =
        entries.entries.range(first..Frame(MEET)).map(|(f, es)| (*f, es.clone())).collect();
    let cubes: BTreeSet<(CellKey, bool)> = cells.iter().map(|(c, _)| (*c, false)).collect();
    let cubes: Vec<_> = cubes.into_iter().chain(around.iter().map(|c| (*c, false))).collect();
    let theirs = t.theirs.r.past().expect("notes and states");
    let part = theirs.part(&cubes, first, Frame(MEET), Pos::ORIGIN, &|_, _, _| true).expect("it has all");
    let what = ToWorkOut {
        me: t.mine.me,
        apart: Frame(APART),
        until: Frame(MEET),
        cells: cells.iter().copied().collect(),
        begun: begun.iter().copied().collect(),
        entries,
        ..ToWorkOut::default()
    };
    let mut small = t.mine.r.work_out(what).expect("a small world");
    small.give(1, Some(&part.to_bytes().expect("physics with bytes"))).expect("it goes with it");
    small
}

/// Whether it goes in, with these to be fetched.
fn goes_together(t: &Two, small: &mut Box<dyn WorksOut>, fetch: &[CellKey]) -> Result<(), pe_seams::returning::Failed> {
    let there = (0..20).any(|_| small.run(u64::MAX).expect("it goes") == Ran::There);
    assert!(there, "it never got there");
    let own = t.mine.r.own_until(Frame(MEET), &t.mine.source, false, false).expect("a state from before");
    small.put_together(own, &fetch.iter().copied().collect(), &BTreeSet::new()).map(drop)
}

/// (Case 44, 721, @provenance-eng, @engine-architect) A third player's hand was a guess for both as they parted, and nobody says how it was. The small world names its place at once, and nothing else. Without
/// that place, which is fetched from whoever has it, what the two did apart goes in at the first try. If nobody knows any better, the place goes by what there is, and that goes in too. Red
/// with the guess found only at the end: all of it had been worked out by then, for minutes, and nothing went in. And red with what nobody knows better left a guess.
#[test]
fn what_was_a_guess_for_both_holds_up_nothing_else() {
    let (t, place) = two_with_a_guess(112.0, |by_a, by_b| {
        [vec![push(by_a, 80, LEFT, [6.0, 0.0, 0.0])], vec![push(by_b, 84, RIGHT, [-3.0, 0.0, 1.0])]]
    });
    let left = t.mine.world().places().cell(oid(LEFT)).expect("it lies there");
    assert_ne!(left, place, "it tests nothing");
    let both = [(place, Frame(APART)), (left, Frame(80))];
    assert_eq!(small_of(&t, &both, &[], &[]).run(1), Ok(Ran::CantBegin([place].into())));
    let mut without = small_of(&t, &both[1..], &[], &[place]);
    assert_eq!(goes_together(&t, &mut without, &[place]), Ok(()));
    let mut as_it_is = small_of(&t, &both, &[(place, Begins::Any)], &[]);
    assert_eq!(goes_together(&t, &mut as_it_is, &[]), Ok(()));
}

/// The same with a guess that lies elsewhere at first, and slides into a place that is worked out. That shows only at the end. The small world says where it came to then, so that place is left to
/// others too. Red with nothing said. If that place counts as it comes out here, since nobody knows any better, it goes in with the guess in it. Red with only what lies there at first taken for certain: with the
/// next plan it came to nothing for the same place again (case 45, `l45-960a`, @provenance-eng).
#[test]
fn a_guess_that_comes_in_from_outside_is_named_at_the_end() {
    let (t, from) = two_with_a_guess(97.0, |by_a, _| [vec![push(by_a, 80, 40, [-5.0, 0.0, 0.0])], vec![]]);
    let left = t.mine.world().places().cell(oid(LEFT)).expect("it lies there");
    let to = t.mine.world().places().cell(oid(40));
    assert!(from != left && to == Some(left), "it slides over: {from:?} to {to:?}");
    let mut small = small_of(&t, &[(left, Frame(80))], &[], &[from]);
    assert_eq!(goes_together(&t, &mut small, &[from]), Err(pe_seams::returning::Failed::Open));
    let open = small.what_is_open(&[from].into());
    // And the place with it, which may not be as it looks.
    let is = open.iter().map(|o| (o.id, o.lies, o.why)).collect::<Vec<_>>();
    assert_eq!(is, [Some(oid(40)), None].map(|x| (x, Some(left), OpenWhy::Before)));
    assert!(open.iter().all(|o| o.without == [left].into()), "{open:?}");
    assert_eq!(small.what_is_open(&[from, left].into()), []);
    let mut as_it_is = small_of(&t, &[(left, Frame(80))], &[(left, Begins::Any)], &[from]);
    assert_eq!(goes_together(&t, &mut as_it_is, &[from]), Ok(()));
}

/// (Case 45, `l45-1050e`; @engine-architect) The same guess slides in half a second after the parting, and nothing would end that. The small world stops as soon as it has been in there for long enough, and names
/// the place then instead of at the end. While it lies only beside that place it goes on, and so it does if it isn't to stop. Red with that looked at only once all is stepped: it took a minute or more until
/// the same was begun without that place.
///
/// In another place that is worked out something else becomes a guess half a second later, and that one may still end by itself: it names nothing of it (@chunks-reviewer). Red with all named that is a guess.
///
/// (Case 45, `l45-1221a`; @domain-eng, @engine-architect) How long it has been one elsewhere doesn't count, and if it turns out in time how it is, it holds nothing up. Red with it counted from the frame that the
/// guess names: that was long ago, so it stopped as soon as this came over, twice in one return.
#[test]
fn a_guess_that_comes_in_from_outside_stops_it_once_it_has_been_there_for_long() {
    let guesses = |w: &mut World, k: MemberKey| {
        for (id, x, z) in [(40, 97.0, 0.0), (41, 56.0, 16.8)] {
            crate_at(w, id, None, k, x);
            let at = pos(x, 0.25).checked_add(Offset([0.0, 0.0, z])).expect("in range");
            w.insert(oid(id), Transform::at(at)).expect("placed");
            w.mark_open([oid(id)], Frame(1));
        }
        w.follow_open();
    };
    let t = two_in(guesses, |by_a, _| {
        [vec![push(by_a, 80, 40, [-5.0, 0.0, 0.0]), push(by_a, 125, 41, [0.0, 0.0, -5.0])], vec![]]
    });
    let past = || [&t.mine, &t.theirs].map(|m| m.r.past().expect("notes and states"));
    let lay = |x: u128| past()[0].states[&Frame(APART)].0.places().cell(oid(x));
    let [left, from, beside] = [LEFT, 40, 41].map(|x| lay(x).expect("it lies there"));
    let [came, other] = [40, 41].map(|x| t.mine.world().places().cell(oid(x)).expect("it lies there"));
    assert!(came == left && from != left && ![left, from, beside].contains(&other), "{left:?} {came:?} {other:?}");
    let mut entries = t.mine.source.clone();
    t.apart[1].iter().for_each(|e| entries.add(e));
    // How long it may be one, whether it turns out how it is, and where the small world stops.
    for (what, open_for, ends, stops) in [
        ("in there", Some(60), None, true),
        ("it ends in time", Some(60), Some(150), false),
        ("not for that long", Some(600), None, false),
        ("to the end", None, None, false),
    ] {
        let cells = [left, other].map(|c| (c, Frame(80))).into();
        let about = About::new(Frame(APART), cells, [(from, 0), (beside, 0)].into(), entries.entries.clone());
        let mut again = t.mine.r.again_about(about, past()).expect("states from before");
        again.stops_when_open_for(open_for);
        let open = |a: &Again<PeWorld>, x: u128| a.replica().world().world().open().things.contains_key(&oid(x));
        if let Some(f) = ends {
            assert!((0..20).any(|_| again.run(Frame(f), u64::MAX) == Ok(true)), "{what}: it stopped");
            let lies = again.replica().world().world().places().cell(oid(40));
            assert!(open(&again, 40) && lies == Some(left), "{what}: it tests nothing");
            again.are_certain(&[40, 41].map(oid));
        }
        let ran = runs(&mut again);
        assert_eq!(ran, if stops { Err(Failed::Open) } else { Ok(true) }, "{what}: at {:?}", again.frame());
        let at = again.frame().0;
        assert_eq!(at < MEET, stops, "{what}: it came to {at}");
        assert!(!stops || at >= 80 + 60, "{what}: at once, at {at}");
        assert_eq!([40, 41].map(|x| open(&again, x)), [ends.is_none(); 2], "{what}: it tests nothing");
        let open = again.what_is_open(&BTreeSet::new());
        let without: BTreeSet<CellKey> = open.iter().flat_map(|o| &o.without).copied().collect();
        let named: BTreeSet<CellKey> = match (stops, ends) {
            (true, _) => [left].into(),
            (_, Some(_)) => BTreeSet::new(),
            _ => [left, other].into(),
        };
        assert_eq!(without, named, "{what}: {open:?}");
        assert_eq!(open.iter().any(|o| o.id == Some(oid(41))), !stops && ends.is_none(), "{what}: {open:?}");
    }
}

/// (Case 45, `l45-1050e`; @engine-architect, @chunks-reviewer) The first one pushed a box out of the place that is worked out, and beside it that touches a crate that is a guess for both. So the box is a guess too by
/// then, but it lies where nobody else was, and there the first one is right already. It stays as they have it, and what the second one did in the place that was worked out goes in. Red with any guess
/// holding it up that lies in no place to be fetched: there was nothing to leave out for it, each new try came to the same, and in the end all they had built apart was lost.
#[test]
fn a_guess_beside_what_was_worked_out_holds_nothing_up() {
    let (mut t, beside) = two_with_a_guess(98.0, |by_a, by_b| {
        [vec![push(by_a, 80, RIGHT, [12.0, 0.0, 0.0])], vec![push(by_b, 84, LEFT, [0.0, 0.0, 2.0])]]
    });
    let lies = |m: &Machine, x: u128| m.world().places().cell(oid(x));
    let worked = lies(&t.mine, LEFT).expect("it lies there");
    assert!(worked != beside && lies(&t.theirs, RIGHT) == Some(worked), "it tests nothing");
    assert_eq!([RIGHT, 40].map(|x| lies(&t.mine, x)), [Some(beside); 2], "it was pushed over there");
    assert_ne!(t.mine.state(oid(LEFT)), t.truth.state(oid(LEFT)), "it tests nothing");

    let past = [&t.mine, &t.theirs].map(|m| m.r.past().expect("notes and states"));
    let mut entries = t.mine.source.clone();
    t.apart[1].iter().for_each(|e| entries.add(e));
    let about = About::new(Frame(APART), [(worked, Frame(80))].into(), [(beside, 0)].into(), entries.entries);
    let mut again = t.mine.r.again_about(about, past).expect("states from before");
    // However long that is one there: it stops for none that lies beside.
    again.stops_when_open_for(Some(1));
    assert_eq!(runs(&mut again), Ok(true));
    let small = again.replica().world().world();
    let open = &small.open().things;
    assert!(open.contains_key(&oid(RIGHT)) && small.places().cell(oid(RIGHT)) == Some(beside), "it tests nothing");
    assert!(!open.contains_key(&oid(LEFT)), "it tests nothing");
    assert_eq!(again.what_is_open(&BTreeSet::new()), []);

    let had = [RIGHT, 40].map(|x| lies(&t.mine, x));
    put_in(&mut t, &mut again, &BTreeSet::new(), &BTreeSet::new());
    assert_eq!(t.mine.state(oid(LEFT)), t.truth.state(oid(LEFT)), "what the other one did");
    assert_eq!([RIGHT, 40].map(|x| lies(&t.mine, x)), had, "and what this one did beside it");
}

/// (Case 45, `l45-1061b`, @engine-architect, @light-bounce) Both have two crates in a place, which counts as a guess for the first one since before the small world begins, though neither crate does. A box slides
/// against them from the place beside. So they join by themselves, before their own place is there, and that comes in only later, with nothing that isn't here already. They are certain, and bring no doubt about
/// their place. Red with its mark coming along: nothing ends that in the small world, and a return that was done was refused for the place alone and worked out once more, 80 s later.
#[test]
fn what_joins_by_itself_brings_no_doubt_about_its_place() {
    let crates = [44, 46].map(oid);
    let more = |w: &mut World, k: MemberKey| {
        crate_at(w, 44, None, k, 97.0);
        crate_at(w, 46, None, k, 97.7);
    };
    let mut t = two_in(more, |by_a, by_b| {
        [vec![push(by_a, 90, MINE, [0.0, 0.0, 3.0])], vec![push(by_b, 84, RIGHT, [12.0, 0.0, 0.0])]]
    });
    let mut past = [&t.mine, &t.theirs].map(|m| m.r.past().expect("notes and states"));
    let lies = |x: ObjectId| past[0].states[&Frame(80)].0.places().cell(x).expect("it lies there");
    let (worked, beside) = (lies(oid(RIGHT)), lies(crates[0]));
    assert!(worked != beside && lies(crates[1]) == beside, "it tests nothing");
    assert!(crates.iter().all(|x| t.mine.state(*x) != t.truth.state(*x)), "it never came to them, so it tests nothing");
    for (w, _) in past[0].states.values_mut() {
        w.open_cells([beside].into(), Frame(1));
    }

    let mut entries = t.mine.source.clone();
    t.apart[1].iter().for_each(|e| entries.add(e));
    let cells = [(worked, Frame(80)), (beside, Frame(168))].into();
    let about = About::new(Frame(APART), cells, BTreeMap::new(), entries.entries);
    let mut again = t.mine.r.again_about(about, past).expect("states from before");
    // They are here before their place is.
    while !crates.iter().all(|x| again.joined().contains(x)) {
        assert_eq!(again.run(Frame(160), 1), Ok(false), "it tests nothing");
    }
    assert_eq!(runs(&mut again), Ok(true));
    assert_eq!(again.what_is_open(&BTreeSet::new()), []);

    put_in(&mut t, &mut again, &BTreeSet::new(), &BTreeSet::new());
    for x in [oid(RIGHT), crates[0], crates[1]] {
        assert_eq!(t.mine.state(x), t.truth.state(x));
    }
}

/// (@chunks-reviewer) A place that is worked out was a guess for the first one as they parted, because of a crate in it, and not for the second one. So it begins as the second one has it, and there another crate is
/// missing that the first one has in it. As a box is pushed against that one it joins by itself, out of the first one's place. At the same frame the two had that place differently, so the doubt stays, and the return
/// doesn't go in: it would be a place that neither of them ever had. Red with the mark of whatever joins by itself taken away.
#[test]
fn what_the_other_side_has_for_certain_without_it_stays_in_doubt() {
    let (doubted, missing) = (oid(40), oid(44));
    let more = |w: &mut World, k: MemberKey| {
        crate_at(w, 40, None, k, 70.0);
        crate_at(w, 44, None, k, 91.0);
        w.mark_open([doubted], Frame(1));
        w.follow_open();
    };
    let t = two_in(more, |by_a, by_b| {
        [vec![push(by_a, 90, MINE, [0.0, 0.0, 3.0])], vec![push(by_b, 84, LEFT, [6.0, 0.0, 0.0])]]
    });
    let mut past = [&t.mine, &t.theirs].map(|m| m.r.past().expect("notes and states"));
    for (side, (f, (w, _))) in past.iter_mut().enumerate().flat_map(|(n, p)| p.states.iter_mut().map(move |s| (n, s))) {
        if side == 1 || *f >= Frame(200) {
            w.are_certain([doubted]);
            w.follow_open();
        }
        if side == 1 {
            let mut part = w.part(w.store().objects().filter(|x| *x != missing)).expect("a part");
            part.set_here(w.here().clone());
            *w = part;
        }
    }
    let then = |side: usize| &past[side].states[&Frame(80)].0;
    let worked = then(0).places().cell(oid(LEFT)).expect("it lies there");
    assert_eq!([doubted, missing].map(|x| then(0).places().cell(x)), [Some(worked); 2], "it tests nothing");
    assert_eq!([0, 1].map(|s| then(s).open().cells.contains_key(&worked)), [true, false], "it tests nothing");
    assert_eq!([0, 1].map(|s| then(s).store().exists(missing)), [true, false], "it tests nothing");

    let mut entries = t.mine.source.clone();
    t.apart[1].iter().for_each(|e| entries.add(e));
    let about = About::new(Frame(APART), [(worked, Frame(80))].into(), BTreeMap::new(), entries.entries);
    let mut again = t.mine.r.again_about(about, past).expect("states from before");
    assert_eq!(runs(&mut again), Ok(true));
    let small = again.replica().world().world();
    assert!(again.joined().contains(&missing) && small.store().exists(missing), "it tests nothing");
    assert_eq!(small.places().cell(missing), Some(worked), "it tests nothing");
    assert!(small.open().things.is_empty(), "{:?}", small.open().things);
    let open = again.what_is_open(&BTreeSet::new());
    assert_eq!(open.iter().map(|o| (o.id, o.lies)).collect::<Vec<_>>(), [(None, Some(worked))]);
}

/// (@chunks-reviewer, @engine-architect) Both have the place for certain as they part, and the second one lacks a crate in it that the first one has. That is said, with what each of them has; nothing else goes by it. Not if the
/// place begins only after the parting, when somebody may have done something to it, and not if both have the crate. Red with nothing noted, and with later frames looked at too.
#[test]
fn what_one_side_lacks_in_a_place_before_the_parting_is_said() {
    let missing = oid(44);
    let of = |from: u64, lacks: bool| {
        let more = |w: &mut World, k: MemberKey| crate_at(w, 44, None, k, 91.0);
        let t = two_in(more, |by_a, by_b| {
            [vec![push(by_a, 90, MINE, [0.0, 0.0, 3.0])], vec![push(by_b, 84, LEFT, [6.0, 0.0, 0.0])]]
        });
        let mut past = [&t.mine, &t.theirs].map(|m| m.r.past().expect("notes and states"));
        for (w, _) in past[1].states.values_mut().filter(|_| lacks) {
            let mut part = w.part(w.store().objects().filter(|x| *x != missing)).expect("a part");
            part.set_here(w.here().clone());
            *w = part;
        }
        let lies = past[0].states[&Frame(from)].0.places().cell(missing).expect("it lies there");
        assert!(past[1].states.contains_key(&Frame(from)), "it tests nothing");
        let mut entries = t.mine.source.clone();
        t.apart[1].iter().for_each(|e| entries.add(e));
        let about = About::new(Frame(APART), [(lies, Frame(from))].into(), BTreeMap::new(), entries.entries);
        let mut again = t.mine.r.again_about(about, past).expect("states from before");
        let ran = runs(&mut again);
        assert!(
            ran == Ok(true) && again.replica().world().world().store().exists(missing),
            "it tests nothing: {ran:?}"
        );
        let said = again.not_there();
        assert!(said.iter().all(|n| n.lies == lies));
        said.into_iter().map(|n| (n.id, n.at, n.sides)).collect::<Vec<_>>()
    };
    assert_eq!(of(APART, true), [(missing, Frame(APART), [SideHas::It, SideHas::NotAtAll])]);
    assert_eq!(of(APART, false), []);
    assert_eq!(of(80, true), []);
}

/// (Case 45 on `ca59c5617`, @harness-eng, @engine-architect) The first one pushes a box against a crate in the next place, and then deletes that crate, or puts it somewhere else. That place begins only after this, with
/// what the second one has there, who never heard of it. What was done stays done: the crate is gone for both, also if it is a fixed one, or in its new place and only there, and what else lies there comes in. What
/// the second one hung below it after that lies by itself where it was, as for whoever had everything all along (@chunks-reviewer). Red with the place taken as the second one has it: the deleted crate was back for
/// everybody.
#[test]
fn what_was_deleted_before_its_place_began_stays_deleted() {
    let (what, beside) = (oid(44), oid(46));
    let hung = |t: &Two| {
        let e = &t.apart[1].iter().find(|e| e.entry.class == Class::Edit).expect("it hung something there").entry;
        ObjectId::created(LineId::origin(), e.author, e.chain, e.seq, 0)
    };
    for (case, fixed, moved) in
        [("deleted", false, false), ("a fixed one deleted", true, false), ("moved", false, true)]
    {
        let more = |w: &mut World, k: MemberKey| {
            // The second player may hang something on what others made.
            w.set_member(TestKeys::new(7, 2).key(1), perm::EDITOR);
            crate_at(w, 44, None, k, 97.0);
            crate_at(w, 46, None, k, 110.0);
            if fixed {
                w.insert(what, RigidBody::STATIC_DEFAULT).expect("a body");
            }
        };
        let mut t = two_in(more, |by_a, by_b| {
            let id = Target::Existing(what);
            let then = match moved {
                true => Op::SetRow { id, row: Row::of(&Transform::at(pos(70.0, 0.25))) },
                false => Op::Delete { id },
            };
            let first = [push(by_a, 84, RIGHT, [12.0, 0.0, 0.0]), edit(by_a, 140, then)];
            let rows = vec![Row::of(&Transform::local([0.0, 1.0, 0.0]))];
            let hangs = Op::Create { new: 0, parent: id, index: None, rows };
            [first.into(), vec![push(by_b, 86, LEFT, [0.0, 0.0, 1.0]), edit(by_b, 150, hangs)]]
        });
        let hung = hung(&t);
        assert!(t.theirs.world().store().exists(hung), "{case}: it tests nothing");
        let past = [&t.mine, &t.theirs].map(|m| m.r.past().expect("notes and states"));
        let lies = |side: usize, f: u64, x: ObjectId| past[side].states[&Frame(f)].0.places().cell(x);
        let (worked, place) = (lies(0, 80, oid(RIGHT)).expect("there"), lies(0, 80, what).expect("there"));
        assert!(worked != place && lies(0, 80, beside) == Some(place), "{case}: it tests nothing");
        let by_then = [0, 1].map(|side| lies(side, 168, what));
        assert_eq!(by_then, [moved.then_some(worked), Some(place)], "{case}: it tests nothing");

        let mut entries = t.mine.source.clone();
        t.apart[1].iter().for_each(|e| entries.add(e));
        let cells = [(worked, Frame(80)), (place, Frame(168))].into();
        let about = About::new(Frame(APART), cells, BTreeMap::new(), entries.entries);
        let about = about.with_begun([(place, Begun::Of(1))].into());
        let mut again = t.mine.r.again_about(about, past).expect("states from before");
        assert_eq!(again.run(Frame(160), u64::MAX), Ok(true), "{case}");
        let lies = |again: &Again<PeWorld>, x: ObjectId| again.replica().world().world().places().cell(x);
        assert!(again.joined().contains(&what) && lies(&again, beside).is_none(), "{case}: it tests nothing");
        assert_eq!(lies(&again, what), moved.then_some(worked), "{case}: it tests nothing");
        assert_eq!(runs(&mut again), Ok(true), "{case}");
        assert_eq!([what, beside].map(|x| lies(&again, x)), [moved.then_some(worked), Some(place)], "{case}");
        assert_eq!(again.what_is_open(&BTreeSet::new()), [], "{case}");

        put_in(&mut t, &mut again, &BTreeSet::new(), &BTreeSet::new());
        let there = |m: &Machine| [what, hung].map(|x| (m.world().store().exists(x), m.world().store().parent(x)));
        assert_eq!(there(&t.mine), there(&t.truth), "{case}");
        assert_eq!(there(&t.mine)[0].0, moved, "{case}");
        for x in [oid(LEFT), oid(RIGHT), what, beside, hung] {
            assert_eq!(t.mine.state(x), t.truth.state(x), "{case}");
        }
    }
}

/// The small world of two that did this, in which the place of `what` begins only at [`LATE`], with what the second one has there. The first one did something in the place beside from 80 on.
fn begins_late(t: &Two, past: [Past; 2], what: ObjectId) -> (Again<PeWorld>, CellKey) {
    let lies = |x: ObjectId| past[1].states[&Frame(80)].0.places().cell(x).expect("it lies there");
    let (worked, place) = (lies(oid(LEFT)), lies(what));
    assert_ne!(worked, place, "it tests nothing");
    let mut entries = t.mine.source.clone();
    t.apart[1].iter().for_each(|e| entries.add(e));
    let cells = [(worked, Frame(80)), (place, Frame(LATE))].into();
    let about = About::new(Frame(APART), cells, BTreeMap::new(), entries.entries);
    let about = about.with_begun([(place, Begun::Of(1))].into());
    (t.mine.r.again_about(about, past).expect("states from before"), place)
}

const LATE: u64 = 168;

/// (@engine-architect) What somebody does on purpose in a place counts though that begins only later, with the state of somebody who never heard of it: the first one deletes a crate there that nothing has touched, moves
/// it within that place or out of it, changes a lamp, or makes something below the crate; an admin's `Clear` takes the crate. If the second one does something to the same crate as well, the later of the two counts, and both if they change
/// different things of it: a crate that comes in for the edit comes as whoever has it whose state the place begins with.
/// Another crate stands on that one all the while. Red with the edit left out since it is about nothing that is here: the second one's version was there, and what the first one had done was lost.
#[test]
fn what_was_done_on_purpose_before_its_place_began_counts() {
    let (what, on_it, beside) = (oid(44), oid(45), oid(46));
    let to = |x: f64| Op::SetRow { id: Target::Existing(what), row: Row::of(&Transform::at(pos(x, 0.25))) };
    let light = |intensity: f32| Light { intensity, range: 5.0, color: [1.0; 3], ..Light::default() };
    let guest = TestKeys::new(7, 2).key(1);
    for case in [
        "deleted",
        "moved in it",
        "moved out",
        "changed",
        "made below",
        "cleared",
        "moved later too",
        "moved before",
        "lit before",
        "moved long before",
        "lit long before",
    ] {
        let more = |w: &mut World, k: MemberKey| {
            w.set_member(guest, perm::EDITOR);
            crate_at(w, 44, None, if case == "cleared" { guest } else { k }, 104.0);
            crate_at(w, 45, None, k, 104.0);
            w.insert(on_it, Transform::at(pos(104.0, 0.75))).expect("placed");
            crate_at(w, 46, None, k, 110.0);
            w.insert(what, light(1.0)).expect("it shines");
        };
        let mut t = two_in(more, |by_a, by_b| {
            let id = Target::Existing(what);
            let does = match case {
                "deleted" => Op::Delete { id },
                "moved out" => to(70.0),
                "changed" => Op::SetRow { id, row: Row::of(&light(2.0)) },
                "made below" => Op::Create {
                    new: 0,
                    parent: id,
                    index: None,
                    rows: vec![Row::of(&Transform::local([0.0, 2.0, 0.0]))],
                },
                _ => to(114.0),
            };
            let does = match case {
                "cleared" => input(by_a, 140, &Input::Clear { maker: guest }),
                _ => edit(by_a, 140, does),
            };
            let mut b = vec![push(by_b, 86, LEFT, [0.0, 0.0, 1.0])];
            match case {
                "moved later too" => b.push(edit(by_b, 150, to(120.0))),
                "moved before" => b.push(edit(by_b, 130, to(120.0))),
                "lit before" => b.push(edit(by_b, 130, Op::SetRow { id, row: Row::of(&light(3.0)) })),
                // Before the kept state that the crate comes in from for the first one's edit: only the second one's has it.
                "moved long before" => b.push(edit(by_b, 120, to(120.0))),
                "lit long before" => b.push(edit(by_b, 120, Op::SetRow { id, row: Row::of(&light(3.0)) })),
                _ => {}
            }
            [vec![push(by_a, 84, LEFT, [1.0, 0.0, 0.0]), does], b]
        });
        let seen = |w: &World| {
            let s = w.store();
            let below = s.objects().filter(|x| s.parent(*x) == Some(what)).collect::<Vec<_>>();
            (s.get::<Transform>(what).copied(), s.get::<Light>(what).map(|l| l.intensity), below)
        };
        let truth = seen(t.truth.world());
        assert_ne!(truth, seen(t.theirs.world()), "{case}: it tests nothing");

        let past = [&t.mine, &t.theirs].map(|m| m.r.past().expect("notes and states"));
        let (mut again, place) = begins_late(&t, past, what);
        assert_eq!(runs(&mut again), Ok(true), "{case}");
        assert_eq!(seen(again.replica().world().world()), truth, "{case}");
        assert!(again.replica().world().world().here().has(&place), "{case}");
        assert_eq!(again.what_is_open(&BTreeSet::new()), [], "{case}");
        assert_eq!(again.dropped(), [], "{case}");

        put_in(&mut t, &mut again, &BTreeSet::new(), &BTreeSet::new());
        assert_eq!(seen(t.mine.world()), seen(t.truth.world()), "{case}");
        for x in [oid(LEFT), what, on_it, beside] {
            assert_eq!(t.mine.state(x), t.truth.state(x), "{case}: {x:?}");
        }
    }
}

/// (@engine-architect) The same with a crate that was a guess for whoever moved it. In the small world that would be one to the end, and nothing of the return would go in. So the move doesn't count, the second one's version
/// goes in, and the return says what isn't in it. Red with guesses taken in too.
#[test]
fn what_was_done_to_a_guess_before_its_place_began_is_named() {
    let what = oid(44);
    let more = |w: &mut World, k: MemberKey| crate_at(w, 44, None, k, 104.0);
    let mut t = two_in(more, |by_a, by_b| {
        let moves = Op::SetRow { id: Target::Existing(what), row: Row::of(&Transform::at(pos(114.0, 0.25))) };
        [
            vec![push(by_a, 84, LEFT, [1.0, 0.0, 0.0]), edit(by_a, 140, moves)],
            vec![push(by_b, 86, LEFT, [0.0, 0.0, 1.0])],
        ]
    });
    let mut past = [&t.mine, &t.theirs].map(|m| m.r.past().expect("notes and states"));
    for (w, _) in past[0].states.values_mut() {
        w.mark_open([what], Frame(1));
        w.follow_open();
    }
    let (mut again, _) = begins_late(&t, past, what);
    assert_eq!(runs(&mut again), Ok(true));
    assert_eq!(again.what_is_open(&BTreeSet::new()), []);
    let left: Vec<_> = again.dropped().iter().map(|d| (d.who, d.thing, d.at, d.edit)).collect();
    assert_eq!(left, [(t.mine.me, what, Frame(140), Some("changed"))]);
    let theirs = t.theirs.world().store().get::<Transform>(what).copied();
    put_in(&mut t, &mut again, &BTreeSet::new(), &BTreeSet::new());
    assert_eq!(t.mine.world().store().get::<Transform>(what).copied(), theirs);
}

/// (@chunks-reviewer) What the second one did there themselves is in the state that the place begins with, with all that followed: they build a crate and push it later on, and it is as they have it, though that push doesn't
/// count before the place begins. Nothing of it comes in before that. Red with everybody's edits counted at their own step: it came in long before, worked out without what is around it.
#[test]
fn what_the_other_one_built_where_the_place_begins_with_theirs_is_as_they_have_it() {
    let mut made = None;
    let more = |w: &mut World, k: MemberKey| crate_at(w, 44, None, k, 110.0);
    let mut t = two_in(more, |by_a, by_b| {
        let rows = vec![
            Row::of(&Transform::at(pos(100.0, 0.25))),
            Row::of(&RigidBody { density: MASS / 0.125, ..RigidBody::default() }),
            Row::of(&Collider { kind: shape_kind::BOX, size: [0.25; 3], ..Collider::default() }),
        ];
        let b = [
            push(by_b, 86, LEFT, [0.0, 0.0, 1.0]),
            edit(by_b, 100, Op::Create { new: 0, parent: Target::Root, index: None, rows }),
        ];
        let e = &b[1].entry;
        let id = ObjectId::created(LineId::origin(), e.author, e.chain, e.seq, 0);
        made = Some(id);
        let push = input(by_b, 130, &Input::Push { object: id, impulse: [4.0 * MASS, 0.0, 0.0], at: None });
        [vec![push_of(by_a)], b.into_iter().chain([push]).collect()]
    });
    let made = made.expect("they built it");
    let past = [&t.mine, &t.theirs].map(|m| m.r.past().expect("notes and states"));
    let (mut again, _) = begins_late(&t, past, oid(44));
    assert_eq!(again.run(Frame(LATE - 1), u64::MAX), Ok(true));
    assert!(
        !again.joined().contains(&made) && !again.replica().world().world().store().exists(made),
        "it came in early"
    );
    assert_eq!(runs(&mut again), Ok(true));
    assert_eq!((again.what_is_open(&BTreeSet::new()), again.dropped()), (vec![], vec![]));
    put_in(&mut t, &mut again, &BTreeSet::new(), &BTreeSet::new());
    for x in [oid(LEFT), oid(44), made] {
        assert_eq!(t.mine.state(x), t.truth.state(x));
    }
}

fn push_of(by_a: &mut EntryBuilder) -> SignedEntry {
    push(by_a, 84, LEFT, [1.0, 0.0, 0.0])
}

/// What such edits cost: a hundred crates changed, each by an edit, and one edit on a group that a thousand crates hang below. How many come into the small world before their place begins, and how long all of it takes.
#[test]
#[ignore = "a measurement"]
fn what_edits_before_their_place_begins_cost() {
    for (case, group) in [
        ("nothing done", false),
        ("100 crates changed", false),
        ("100 changed by the other one", false),
        ("a group renamed", true),
        ("made below a group", true),
    ] {
        let many = if group { 1_000 } else { 100 };
        let more = |w: &mut World, k: MemberKey| {
            w.set_member(TestKeys::new(7, 2).key(1), perm::EDITOR);
            crate_at(w, 44, None, k, 104.0);
            w.create(oid(50), None, k, GENESIS).expect("made");
            for n in 0..many {
                crate_at(w, 1_000 + n, group.then_some(50), k, 0.0);
                let at = Offset([98.0 + (n % 28) as f64, 0.25, 1.0 + (n / 28) as f64 * 0.8]);
                w.insert(oid(1_000 + n), Transform::at(Pos::ORIGIN.checked_add(at).expect("in range")))
                    .expect("placed");
            }
        };
        let light = Row::of(&Light { intensity: 2.0, range: 5.0, color: [1.0; 3], ..Light::default() });
        let t = two_in(more, |by_a, by_b| {
            let on = |x: u128| Op::SetRow { id: Target::Existing(oid(x)), row: light.clone() };
            let mut a = vec![push(by_a, 84, LEFT, [1.0, 0.0, 0.0])];
            match case {
                "nothing done" | "100 changed by the other one" => {}
                "a group renamed" => a.push(edit(by_a, 140, on(50))),
                "made below a group" => {
                    let rows = vec![Row::of(&Transform::at(pos(120.0, 3.0)))];
                    a.push(edit(
                        by_a,
                        140,
                        Op::Create { new: 0, parent: Target::Existing(oid(50)), index: None, rows },
                    ));
                }
                _ => a.extend((0..many).map(|n| edit(by_a, 100 + n as u64 / 4, on(1_000 + n)))),
            }
            let mut b = vec![push(by_b, 86, LEFT, [0.0, 0.0, 1.0])];
            if case == "100 changed by the other one" {
                b.append(&mut (0..many).map(|n| edit(by_b, 100 + n as u64 / 4, on(1_000 + n))).collect());
            }
            [a, b]
        });
        let past = [&t.mine, &t.theirs].map(|m| m.r.past().expect("notes and states"));
        let (mut again, _) = begins_late(&t, past, oid(44));
        let from = std::time::Instant::now();
        assert_eq!(again.run(Frame(LATE - 1), u64::MAX), Ok(true), "{case}");
        let (before, took) = (again.joined().len(), from.elapsed());
        assert_eq!(runs(&mut again), Ok(true), "{case}");
        let c = &again.counts;
        println!(
            "COST {case}: {before} joined before the place, {} steps, {} times back, {took:?} until then, {:?} in all, left out {}",
            c.stepped,
            c.back,
            from.elapsed(),
            again.dropped().len()
        );
    }
}

/// The guess that slides over once more, but the other one pushes it back again. So it ends in a place that others give, and holds nothing up there. But it has been in the place that was worked out, and how that is nobody can say. The small
/// world names that place. Red with nothing said of it: the same plan came again and again, for 20 minutes (case 46, `l46-1001b`).
#[test]
fn a_place_that_a_guess_went_through_is_named_too() {
    let (t, from) = two_with_a_guess(97.0, |by_a, by_b| {
        [vec![push(by_a, 80, 40, [-5.0, 0.0, 0.0])], vec![push(by_b, 130, 40, [12.0, 0.0, 0.0])]]
    });
    let left = t.mine.world().places().cell(oid(LEFT)).expect("it lies there");
    let fetch = [from];
    let mut small = small_of(&t, &[(left, Frame(80))], &[], &fetch);
    assert_eq!(goes_together(&t, &mut small, &fetch), Err(pe_seams::returning::Failed::Open));
    let open = small.what_is_open(&fetch.into());
    let is = open.iter().map(|o| (o.id, o.lies, o.why)).collect::<Vec<_>>();
    assert_eq!(is, [(None, Some(left), OpenWhy::Before)]);
    assert_eq!(open[0].without, [left].into());
}

/// (Case 4, 730, @provenance-eng, @engine-architect) The first one pushes a crate into a place where nobody is, and goes there half a second later. They had only an old copy of that place before, and the other one
/// has none. So it comes in with the first state from after they came. But the crate lies there already as they come, so the small world wants the place from before that, asks both sides, and nobody
/// has it. It goes on without it until then, and all of it goes in. In the second round that takes a second. Another crate stands there all along. Red with the
/// whole return given up for that place.
#[test]
fn a_place_that_nobody_has_from_before_somebody_came_there_comes_in_after_that() {
    // Whoever goes farther than on foot says so, and does it once a second at most.
    let goes = |by: &mut EntryBuilder, f: u64, x: f64| {
        let centres = Centres::of(pos(x, 1.0), ORDINARY).expect("a place");
        input(by, f, &Input::Present { centres, jumps: true, angle: None })
    };
    const CAME: u64 = 140;
    let t = two_in(
        |w, k| {
            crate_at(w, 40, None, k, 127.7);
            crate_at(w, 41, None, k, 134.0);
            crate_at(w, 42, None, k, 104.0);
        },
        |by_a, by_b| {
            let went = [push(by_a, 80, 40, [4.0, 0.0, 0.0]), goes(by_a, CAME, 112.0)];
            // From then on nobody is in the place next to the crate.
            [went.into(), vec![goes(by_b, 70, 3_000.0)]]
        },
    );
    let past = t.mine.r.past().expect("notes and states");
    let had = |f: Frame| past.states[&f].0.places().cell(oid(40));
    let before = *past.states.range(..=Frame(CAME)).next_back().expect("a state").0;
    let [from, to] = [Frame(APART), before].map(|f| had(f).expect("it lies there"));
    assert!(before.0 > 80 && from != to, "it lies there before they come: {from:?}, {to:?} at {before:?}");
    assert!(t.mine.world().presences().present(&t.mine.me, &to).is_some(), "they came");
    let lies = |x: u128| t.mine.world().places().cell(oid(x));
    assert_eq!([40, 41].map(lies), [Some(to); 2], "both crates");

    let mut entries = t.mine.source.clone();
    t.apart[1].iter().for_each(|e| entries.add(e));
    let first = t.mine.r.kept_before(Frame(APART)).expect("a state from before");
    let theirs = t.theirs.r.past().expect("notes and states");
    let part = theirs.part(&[(from, false), (to, false)], first, Frame(MEET), Pos::ORIGIN, &|_, c, _| *c != to);
    let part = part.expect("it has all").to_bytes().expect("physics with bytes");
    for sure in [CAME, CAME + 60] {
        let own = Past { newest: Newest::by(move |(c, _), _, at| *c != to || at.0 > sure), ..past.clone() };
        let mut theirs = Past::default();
        theirs.add(PastPart::from_bytes(&part, &own).expect("as it was sent"), &own).expect("they go together");
        let cells = [(from, Frame(80)), (to, Frame(CAME))].into();
        let about = About::new(Frame(APART), cells, BTreeMap::new(), entries.entries.clone());
        let about = about.with_begun([(to, Begun::Of(0))].into());
        let mut again = t.mine.r.again_about(about, [own, theirs]).expect("states from before");
        assert_eq!(runs(&mut again), Ok(true), "{sure}: it never got there");
        assert_eq!(again.counts.later, 1, "{sure}: nobody wanted it early, so it tests nothing");
        let joins = t.mine.r.to_join(Frame(MEET), &t.mine.source).expect("a state from before");
        joins.run(&mut again, &BTreeSet::new(), &BTreeSet::new()).unwrap_or_else(|e| panic!("{sure}: {e:?}"));
        let there = again.replica().world().world().store();
        assert!([40, 41].iter().all(|x| there.exists(oid(*x))), "{sure}: both are in it");
    }

    // Without that place among those that are worked out it stops there, for that place alone. Something else is a guess for both all the while, and holds nothing up at that moment: it isn't named, and its place isn't
    // left to anybody for it (@chunks-reviewer). Red with every guess named that there is.
    let guess = |p: &mut Past| {
        for (w, _) in p.states.values_mut() {
            assert_eq!(w.places().cell(oid(42)), Some(from));
            w.mark_open([oid(42)], Frame(1));
            w.follow_open();
        }
    };
    let mut own = Past { newest: Newest::by(move |(c, _), _, at| *c != to || at.0 > CAME), ..past.clone() };
    let mut theirs = Past::default();
    theirs.add(PastPart::from_bytes(&part, &own).expect("as it was sent"), &own).expect("they go together");
    [&mut own, &mut theirs].into_iter().for_each(guess);
    let about = About::new(Frame(APART), [(from, Frame(80))].into(), BTreeMap::new(), entries.entries.clone());
    let mut again = t.mine.r.again_about(about, [own, theirs]).expect("states from before");
    assert_eq!(runs(&mut again), Err(Failed::Open));
    assert!(again.replica().world().world().open().things.contains_key(&oid(42)), "it tests nothing");
    let open = again.what_is_open(&BTreeSet::new());
    let [one] = &open[..] else { panic!("{open:?}") };
    assert_eq!((one.id, one.lies, one.why, one.without.len()), (None, Some(to), OpenWhy::NobodyHas, 0));
}

/// What both pushed lies where it does with both pushes, what only the first one did stays, what the second one made is there and counts,
/// and what lies where only the second one was is on its way. Members and pushes are as if the two had always heard each other, and so is
/// the hash over the actions that both were to have. It stays so for as long as it goes on. Red with what belongs to no place left as it
/// was, with the hash over the actions going on from here, and with a box left where it lay before.
#[test]
fn what_was_worked_out_goes_into_the_running_world() {
    let mut t = two();
    let [mine, truth] = [&t.mine, &t.truth].map(|m| m.state(oid(LEFT)));
    assert_ne!(mine, truth, "the two went apart");
    let fetch = join(&mut t);
    let theirs = t.truth.world().places().cell(oid(THEIRS)).expect("it lies there");
    assert!(fetch.contains(&theirs) && !t.mine.world().here().has(&theirs), "{fetch:?}");
    assert!(!t.mine.world().store().exists(oid(THEIRS)));
    let made: Vec<ObjectId> =
        t.truth.world().store().objects().filter(|x| !t.theirs.world().store().exists(*x)).collect();
    assert_eq!(made, [], "both have what was made");
    let f0 = t.mine.r.frame().0;
    for f in [f0, f0 + 7, f0 + 120] {
        t.mine.to(f);
        t.truth.to(f);
        let (a, b) = (t.mine.world(), t.truth.world());
        let missing = |x: &ObjectId| b.places().cell(*x).is_some_and(|c| !a.here().has(&c));
        for x in b.store().objects().filter(|x| !missing(x)) {
            assert_eq!(t.mine.state(x), t.truth.state(x), "{x:?} at {f}");
        }
        assert_eq!(a.store().objects().filter(|x| !b.store().exists(*x)).collect::<Vec<_>>(), []);
        assert!(!b.guests().is_empty() && a.guests() == b.guests(), "at {f}");
        assert_eq!(a.common_hash(), b.common_hash(), "at {f}");
        let other = t.keys.key(1);
        assert_eq!(t.mine.r.acts(&other, Frame(f)), t.truth.r.acts(&other, Frame(f)), "at {f}");
    }
}

/// (Case 27 on form 14) Working it out took so long that the oldest state here is from after the frame as of which it goes in. It goes in all the same, and nothing is lost: from there on
/// it is stepped up beside. Red with all from before the oldest state taken for lost: then this player's world counts as wrong, and they go over to the others'.
#[test]
fn what_took_long_to_be_worked_out_goes_in_and_nothing_is_lost() {
    let mut t = two();
    t.mine.r.set_on_loop_cap(60);
    t.mine.to(NOW + 400);
    let fetch = join(&mut t);
    let f = t.mine.r.frame().0;
    t.truth.to(f);
    let (a, b) = (t.mine.world(), t.truth.world());
    assert!(!fetch.is_empty() && a.store().exists(oid(LEFT)));
    for x in b.store().objects().filter(|x| b.places().cell(*x).is_none_or(|c| a.here().has(&c))) {
        assert_eq!(t.mine.state(x), t.truth.state(x), "{x:?} at {f}");
    }
}

/// (Case 44, @provenance-eng, @engine-architect) A place that was worked out from a side's own state is right up to the frame as of which it goes in, whichever side the state was from and however long
/// they had had it: all that both did there since is in. Only one that began with an older copy counts as old as that. Red with each as old as the state it began with: whoever had been there longer had the
/// better one by that, also if theirs was from before the two were put together.
#[test]
fn a_place_that_was_worked_out_is_right_up_to_where_it_goes_in() {
    for own_is_old in [false, true] {
        let far = CellKey { level: ORDINARY, c: [-3, -2, -2] };
        let mut t = two_without(
            [Some(far); 2],
            |_, _| {},
            |by_a, by_b| [vec![push(by_a, 80, LEFT, [6.0, 0.0, 0.0])], vec![push(by_b, 84, RIGHT, [-3.0, 0.0, 1.0])]],
        );
        let (mut again, _, named) = small(&t);
        let worked = again.worked().expect("nothing is open");
        assert!(worked.since.is_empty(), "nothing began with a copy: {:?}", worked.since);
        // Of the largest places, which everybody has, no map says anything.
        let all_from = t.mine.world().here().all_from().expect("a part");
        let is_in = |c: &CellKey| worked.arrival.cells.iter().any(|(d, _)| d == c);
        let here = named.iter().copied().filter(|c| c.level < all_from && t.mine.world().here().has(c) && is_in(c));
        let here: Vec<CellKey> = here.collect();
        assert!(!here.is_empty(), "it tests nothing");
        if own_is_old {
            // Somebody else had all of these after this player, so the other side's states count.
            let mut own = t.mine.r.past().expect("notes and states");
            own.newest = Newest::by(|_, _, _| false);
            let past = [own, t.theirs.r.past().expect("notes and states")];
            let mut entries = t.mine.source.clone();
            t.apart[1].iter().for_each(|e| entries.add(e));
            let cells: BTreeMap<CellKey, Frame> = named.iter().map(|c| (*c, Frame(APART))).collect();
            let again = t.mine.r.again(Frame(APART), &cells, BTreeMap::new(), past, entries.entries);
            let mut again = again.expect("states from before");
            assert_eq!(runs(&mut again), Ok(true));
            let since = again.worked().expect("nothing is open").since;
            assert!(since.is_empty(), "{since:?}");
            continue;
        }
        join(&mut t);
        for c in here {
            let w = t.mine.world();
            let is = w.here().known(&c).map(|k| k.state);
            let from_there =
                |s| matches!(s, CellState::Whole { since } | CellState::Started { since } if since >= Frame(MEET));
            assert!(is.is_some_and(from_there) && w.right_up_to(&c) >= Frame(MEET), "{c:?}: {is:?}");
        }
    }
}

/// (@world-model) Both began a place right after they parted. The small world goes on with one's version of it from the last kept state before that, so
/// nothing that the other one did there since can be missing from it, and asking what is doesn't end the game. Red with the frames
/// before that state asked for.
#[test]
fn a_place_that_both_began_right_after_the_parting_lacks_nothing() {
    let t = two();
    let place = t.mine.world().places().cell(oid(LEFT)).expect("it lies in a place");
    for side in [0, 1] {
        let past = [&t.mine, &t.theirs].map(|m| m.r.past().expect("notes and states"));
        let mut entries = t.mine.source.clone();
        t.apart[1].iter().for_each(|e| entries.add(e));
        let cells = [(place, Frame(APART + 1))].into();
        let begun = [(place, Begun::Of(side))].into();
        let about = About::new(Frame(APART), cells, BTreeMap::new(), entries.entries).with_begun(begun);
        let again = t.mine.r.again_about(about, past).expect("states from before");
        assert!(again.dropped().is_empty(), "{side}: {:?}", again.dropped());
    }
}

/// One version stays of a place that a box had left, and by that version it is somewhere else, or nowhere. So it is taken out of the place it lies in here, and
/// that place is no guess by it: whoever fetches it gets it without the box, and each box is in one place (@chunks-reviewer). Red
/// with the box left where it is, and with its place taken for one that lacks something.
#[test]
fn what_comes_with_another_version_leaves_its_place_here() {
    let [mut t, mut all] = [two(), two()];
    let cell = t.mine.world().places().cell(oid(MINE)).expect("it lies there");
    join_without(&mut t, &[oid(MINE)].into());
    join(&mut all);
    let [w, all] = [&t, &all].map(|t| t.mine.world());
    assert!(!w.store().exists(oid(MINE)) && all.store().exists(oid(MINE)));
    assert!(w.here().has(&cell) && !w.open().cells.contains_key(&cell));
    assert_eq!(w.open(), all.open(), "nothing else is a guess by it either");
}

/// (@chunks-reviewer) One side's version stays of all places that both did something in. By what the two really noted each thing is in one place in the end, however it
/// was moved, or in none if that side removed it: what only the other one brought away, what both did, what they carried through such a place, what they
/// made there and took along, and what fell into it on both sides, also if one of them took it from there. Red if the notes say only where a thing went, and not where
/// it had lain, or if that counts though both had it elsewhere since.
#[test]
fn whatever_was_moved_is_in_one_place_where_one_version_stays() {
    let at = |id: ObjectId, x: f64| Op::SetRow { id: Target::Existing(id), row: Row::of(&Transform::at(pos(x, 0.25))) };
    // Both have the places from 64 to 128 m. The first one alone has what is before that, the second one alone what is behind.
    let (own, both, theirs) = (44.0, 100.0, 150.0);
    let falls = oid(60);
    let high = |w: &mut World, k: MemberKey| {
        // The second player may move what others made.
        w.set_member(TestKeys::new(7, 2).key(1), perm::EDITOR);
        w.create(falls, None, k, GENESIS).expect("made");
        w.insert(falls, Transform::at(pos(100.0, 40.0))).expect("placed");
        w.insert(falls, RigidBody { density: MASS / 0.125, ..RigidBody::default() }).expect("a body");
        let box_ = Collider { kind: shape_kind::BOX, size: [0.25; 3], ..Collider::default() };
        w.insert(falls, box_).expect("a shape");
    };
    for case in 0..7 {
        let mut what = if case < 5 { oid(LEFT) } else { falls };
        let t = two_in(high, |by_a, by_b| {
            // Both do something there anyway.
            let mut a = vec![push(by_a, 70, RIGHT, [0.0, 0.0, 1.0])];
            let mut b = vec![push(by_b, 71, RIGHT, [0.0, 0.0, 2.0])];
            match case {
                0 => b.push(edit(by_b, 84, at(what, theirs))),
                1 => {
                    a.push(edit(by_a, 80, at(what, own)));
                    b.push(edit(by_b, 84, at(what, theirs)));
                }
                2 => {
                    what = oid(THEIRS);
                    b.push(edit(by_b, 84, at(what, both)));
                    b.push(edit(by_b, 100, at(what, theirs)));
                }
                3 => {
                    let made = makes_at(by_b, 84, both);
                    let e = &made.entry;
                    what = ObjectId::created(LineId::origin(), e.author, e.chain, e.seq, 0);
                    b.push(made);
                    b.push(edit(by_b, 100, at(what, theirs)));
                }
                4 => {
                    a.push(edit(by_a, 80, Op::Delete { id: Target::Existing(what) }));
                    b.push(edit(by_b, 84, at(what, theirs)));
                }
                5 => {}
                _ => b.push(edit(by_b, 200, at(what, theirs))),
            }
            [a, b]
        });
        let worlds = [t.mine.world(), t.theirs.world()];
        let lies = worlds.map(|w| w.store().exists(what).then(|| w.places().cell(what)).flatten());
        // What was carried through a place is back where it had been, at another spot.
        assert!(lies[0] != lies[1] || [2, 5].contains(&case), "{case}: it tests nothing");
        let notes = [t.mine.noted(), t.theirs.noted()];
        if case > 4 {
            let [a, b] = [0, 1].map(|n| notes[n].lay.get(&falls).and_then(|lay| lay.first()));
            assert!(a.is_some() && a == b, "it fell from one place into the other on both sides: {a:?}, {b:?}");
        }
        for stays in [Side::A, Side::B] {
            let there = [Side::A, Side::B].map(|me| {
                let own = |s: Side| if me == Side::A { s } else { s.other() };
                let noted = if me == Side::A { [&notes[0], &notes[1]] } else { [&notes[1], &notes[0]] };
                let mut j = Job::of(Frame(APART), Some(Frame(MEET)));
                j.first.1 = own(Side::A);
                j.say_where_it_ends(noted);
                for (c, v) in sort(Frame(APART), STRIP, noted) {
                    match v {
                        Verdict::From(side) => drop(j.right.insert(c, side)),
                        Verdict::Again { .. } => {
                            j.one_stays.insert(c);
                            j.right.insert(c, own(stays));
                        }
                        Verdict::Same => {}
                    }
                }
                // Here it stays if this side's version of its place does, and nothing takes it out.
                let cell = lies[usize::from(me == Side::B)];
                cell.is_some_and(|c| j.right.get(&c) == Some(&Side::A) && !j.gone().contains(&what))
            });
            // In the last case the first one removed it. What the second one made or had alone is theirs in any case.
            let is = usize::from(!(case == 4 && stays == Side::A));
            assert_eq!(there.iter().filter(|t| **t).count(), is, "{case}, {stays:?} stays: {there:?}, {lies:?}");
        }
    }
}

/// The first one left at the very frame of the parting, which the second one never heard: time ran on there on the second one's machine. A
/// song plays in that place, and nobody comes there again. Once each has put in what came of it, both say of every place they have since
/// when time stands there, and the same; and none in which nobody is goes without.
/// Red where whoever leaves in that frame counts as never having been there: then nothing says that the two differ.
#[test]
fn since_when_time_stands_is_the_same_on_both() {
    const SONG: u128 = 40;
    let scene = || {
        let far = Input::Present {
            centres: Centres::of(pos(9_000.0, 1.0), ORDINARY).expect("a place"),
            jumps: true,
            angle: None,
        };
        let back = Input::Present {
            centres: Centres::of(pos(112.0, 1.0), ORDINARY).expect("a place"),
            jumps: true,
            angle: None,
        };
        two_in(
            |w, k| {
                w.create(oid(SONG), None, k, GENESIS).expect("made");
                w.insert(oid(SONG), Transform::at(pos(50.0, 1.0))).expect("placed");
                let song = Playback { position: 0, anchor: 5, duration: 9_000_000, period: 0, playing: 1, _pad: 0 };
                w.insert(oid(SONG), song).expect("a song");
            },
            |by_a, by_b| {
                [
                    vec![input(by_a, APART, &far), input(by_a, 130, &back), push(by_a, 140, RIGHT, [2.0, 0.0, 0.0])],
                    vec![push(by_b, 84, RIGHT, [-3.0, 0.0, 1.0]), push(by_b, 110, THEIRS, [0.0, 0.0, 3.0])],
                ]
            },
        )
    };
    let (mut one, mut two) = (scene(), scene());
    std::mem::swap(&mut two.mine, &mut two.theirs);
    two.apart.swap(0, 1);
    let fetched = [join(&mut one), join(&mut two)];
    // The second one takes that place from the first one, on whose machine it stands since they left.
    let cell = one.truth.world().places().cell(oid(SONG)).expect("it lies there");
    assert!(!fetched[0].contains(&cell) && fetched[1].contains(&cell), "{fetched:?}");
    let since = [&one.mine, &one.truth].map(|m| m.world().cell_stands(&cell));
    assert_eq!(since, [Some(APART); 2]);
    let now = one.mine.r.frame().0.max(two.mine.r.frame().0);
    for f in [now, now + 7, now + 120] {
        [&mut one.mine, &mut two.mine, &mut one.truth].into_iter().for_each(|m| m.to(f));
        let [a, b, truth] = [&one.mine, &two.mine, &one.truth].map(Machine::world);
        let lie: BTreeSet<CellKey> = truth.store().objects().filter_map(|x| truth.places().cell(x)).collect();
        let both = |c: &&CellKey| [a, b].iter().all(|w| w.here().has(c));
        for c in lie.iter().filter(both) {
            let say = [a, b, truth].map(|w| (w.cell_stands(c), w.presences().runs([*c])));
            assert_eq!(say[0], say[1], "at {f}, {c:?}, fetched {fetched:?}");
            assert!(say[0].0.is_some() || say[0].1, "at {f}, {c:?}: nobody is there, and nothing says since when");
        }
        let song = [a, b, truth].map(|w| w.store().get::<Playback>(oid(SONG)).copied());
        assert!(song[0].is_none() || song[1].is_none() || song[0] == song[1], "at {f}");
    }
}

/// (@chunks-reviewer) Each of the two throws a box into a place where nobody is, and there it stops. When they are together again, both have
/// both boxes there, where they are if the two never parted, since the same frame and with the same marks, and it stays so. The same if only
/// one of them threw one: the other one takes that place from them. Red with such a place left as it is on each side: each has only its
/// own box. That everything in a place goes on when it wakes is seen in `again/wakes.rs`: nothing wakes here.
#[test]
fn what_both_threw_where_nobody_is_is_there_on_both() {
    for threw in [[true, true], [true, false], [false, true]] {
        let scene = || {
            let far = [0.0, 9.0, 30.0];
            two_who(|by_a, by_b| {
                [
                    threw[0].then(|| push(by_a, 80, LEFT, far)).into_iter().collect(),
                    threw[1].then(|| push(by_b, 84, RIGHT, far)).into_iter().collect(),
                ]
            })
        };
        let (mut one, mut two) = (scene(), scene());
        std::mem::swap(&mut two.mine, &mut two.theirs);
        two.apart.swap(0, 1);
        let boxes: Vec<ObjectId> =
            [LEFT, RIGHT].into_iter().zip(threw).filter(|(_, t)| *t).map(|(x, _)| oid(x)).collect();
        let place = one.truth.world().places().cell(boxes[0]).expect("it is there");
        for x in &boxes {
            assert_eq!(one.truth.world().places().cell(*x), Some(place), "{threw:?}: they are in one place");
        }
        assert!(!one.truth.world().presences().runs([place]), "{threw:?}: somebody is there");

        let said = [&one, &two].map(|t| {
            let notes = [t.mine.noted(), t.theirs.noted()];
            let there = |n: &Noted| n.happened.iter().filter(|h| h.0 == place).map(|h| h.1).collect::<Vec<_>>();
            (sort(Frame(APART), STRIP, [&notes[0], &notes[1]]).get(&place).copied(), notes.each_ref().map(there))
        });
        // Whoever threw nothing works it out too: once they are together again, both push each other's box, wherever that is by then.
        assert!(said.iter().all(|(v, _)| matches!(v, Some(Verdict::Again { .. }))), "{threw:?}: {said:?}");
        [&mut one, &mut two].into_iter().for_each(|t| drop(join(t)));
        let now = one.mine.r.frame().0.max(two.mine.r.frame().0);
        let mut lay = Vec::new();
        for f in [now, now + 60] {
            [&mut one.mine, &mut two.mine, &mut one.truth].into_iter().for_each(|m| m.to(f));
            let truth = &one.truth;
            for (n, m) in [&one.mine, &two.mine].into_iter().enumerate() {
                for x in &boxes {
                    assert!(truth.state(*x).is_some(), "{threw:?}: {x:?} at {f}");
                    assert_eq!(m.state(*x), truth.state(*x), "{threw:?}, the {n}th: {x:?} at {f}");
                }
                let (w, right) = (m.world(), truth.world());
                assert_eq!(w.cell_stands(&place), right.cell_stands(&place), "{threw:?}, the {n}th, at {f}");
                assert_eq!(w.cell_hash(&place), right.cell_hash(&place), "{threw:?}, the {n}th, at {f}");
            }
            lay.push(truth.world().store().get::<Transform>(boxes[0]).copied());
        }
        assert!(lay[0].is_some() && lay[0] == lay[1], "{threw:?}: it stands still there: {lay:?}");
    }
}

/// (@engine-architect, @chunks-reviewer) The same where neither ever had that place. Each knows only what they threw there themselves, as a guess.
/// Afterwards both know of both, where they are if the two never parted, still as a guess, and the place is as far away as before. Then one
/// of them comes to have it, with nothing in it since nobody has any copy: the boxes are in it, and no guess any more. Whoever threw
/// nothing has nothing there, and needn't. Red with the place not worked out by anybody, and with what lies there gone as the place comes.
#[test]
fn what_both_threw_into_a_place_that_neither_has_waits_there() {
    let far = [0.0, 9.0, 30.0];
    for threw in [[true, true], [true, false]] {
        let scene = |lacks: Option<CellKey>| {
            two_without(
                [lacks; 2],
                |_, _| {},
                |by_a, by_b| {
                    [
                        threw[0].then(|| push(by_a, 80, LEFT, far)).into_iter().collect(),
                        threw[1].then(|| push(by_b, 84, RIGHT, far)).into_iter().collect(),
                    ]
                },
            )
        };
        let place = scene(None).truth.world().places().cell(oid(LEFT)).expect("it is there");
        let boxes: Vec<ObjectId> =
            [LEFT, RIGHT].into_iter().zip(threw).filter(|(_, t)| *t).map(|(x, _)| oid(x)).collect();
        let (mut one, mut two) = (scene(Some(place)), scene(Some(place)));
        std::mem::swap(&mut two.mine, &mut two.theirs);
        two.apart.swap(0, 1);
        let guessed = |m: &Machine, x: &ObjectId| m.world().open().things.contains_key(x);
        assert!(guessed(&one.mine, &boxes[0]) && !one.mine.world().here().has(&place), "{threw:?}");
        assert_eq!(one.mine.noted().lacks, [place].into(), "{threw:?}");

        [&mut one, &mut two].into_iter().for_each(|t| drop(join(t)));
        for (n, t) in [&one, &two].into_iter().enumerate() {
            let w = t.mine.world();
            assert!(!w.here().has(&place), "{threw:?}, the {n}th");
            if threw[n] {
                for x in &boxes {
                    assert_eq!(t.mine.state(*x), t.truth.state(*x), "{threw:?}, the {n}th: {x:?}");
                    assert!(guessed(&t.mine, x), "{threw:?}, the {n}th: {x:?} is no guess");
                }
            }
        }

        let (r, now) = (&mut one.mine.r, one.mine.now);
        let places = r.places().expect("with places");
        let begins = places.empty_place(&[place], Frame(now)).expect("a kept state");
        assert_eq!(places.put_in(begins).ok(), Some(boxes.len()), "{threw:?}");
        one.mine.to(now + 40);
        one.truth.to(now + 40);
        assert!(one.mine.world().here().has(&place));
        for x in &boxes {
            assert_eq!(one.mine.world().places().cell(*x), Some(place), "{threw:?}: {x:?}");
            assert!(!guessed(&one.mine, x), "{threw:?}: {x:?} is still a guess");
        }
    }
}

/// (@shader-reviewer) Neither ever had the place beside them. What each of them did to a box leaves it with them, and what both did takes it over
/// the border, so nobody ever noted that place. Afterwards both have the box there, where it is if the two never parted, as a guess. Red
/// with whatever comes out in a place that isn't here taken for something that somebody else has: it is in no world any more.
#[test]
fn what_both_pushed_into_a_place_that_neither_has_waits_there() {
    // The floor ends at 36 m, 4 m after the border: up in the air, each push alone comes down before that.
    let scene = |lacks: Option<CellKey>, who: [bool; 2]| {
        two_without(
            [lacks; 2],
            |_, _| {},
            |by_a, by_b| {
                [
                    who[0].then(|| push(by_a, 80, LEFT, [0.0, 3.0, 12.0])).into_iter().collect(),
                    who[1].then(|| push(by_b, 84, LEFT, [0.0, 3.0, 12.0])).into_iter().collect(),
                ]
            },
        )
    };
    let cell_of = |m: &Machine| m.world().places().cell(oid(LEFT)).expect("it is somewhere");
    let far = scene(None, [true, true]);
    let place = cell_of(&far.truth);
    for alone in [[true, false], [false, true]] {
        assert_ne!(cell_of(&scene(None, alone).truth), place, "{alone:?}: one push is enough");
    }
    assert!(!far.truth.world().presences().runs([place]), "somebody is there");
    let (mut one, mut two) = (scene(Some(place), [true; 2]), scene(Some(place), [true; 2]));
    std::mem::swap(&mut two.mine, &mut two.theirs);
    two.apart.swap(0, 1);
    for (n, t) in [&mut one, &mut two].into_iter().enumerate() {
        assert!(cell_of(&t.mine) != place && t.mine.noted().lacks.is_empty(), "the {n}th knows of that place");
        join(t);
        assert_eq!(cell_of(&t.mine), place, "the {n}th");
        assert_eq!(t.mine.state(oid(LEFT)), t.truth.state(oid(LEFT)), "the {n}th");
        assert!(t.mine.world().open().things.contains_key(&oid(LEFT)), "the {n}th: nobody has that place");
        assert!(!t.mine.world().here().has(&place), "the {n}th");
    }
}

/// (@chunks-reviewer) One of them threw something into a place that they never had, and the other one has it, with a crate in it, and did nothing
/// there. The other one's machine takes the box in beside the crate, and it is as if the two had never parted. Red with their version of
/// the place taken for the right one as it is.
#[test]
fn what_somebody_threw_into_a_place_they_never_had_comes_to_whoever_has_it() {
    let scene = |lacks: Option<CellKey>| {
        let crates = |w: &mut World, k: MemberKey| {
            crate_at(w, 40, None, k, 85.0);
            // In the air, where it stays since nobody is there.
            let there = pos(85.0, 5.0).checked_add(Offset([0.0, 0.0, 64.0])).expect("in range");
            w.insert(oid(40), Transform::at(there)).expect("placed");
        };
        two_without([lacks, None], crates, |by_a, _| [vec![push(by_a, 80, LEFT, [0.0, 9.0, 30.0])], vec![]])
    };
    let place = scene(None).truth.world().places().cell(oid(LEFT)).expect("it is there");
    let mut t = scene(Some(place));
    assert_eq!(t.truth.world().places().cell(oid(40)), Some(place), "the crate lies there too");
    std::mem::swap(&mut t.mine, &mut t.theirs);
    t.apart.swap(0, 1);
    assert!(t.mine.state(oid(LEFT)) != t.truth.state(oid(LEFT)), "they know nothing of it");
    join(&mut t);
    assert_eq!(t.mine.state(oid(LEFT)), t.truth.state(oid(LEFT)));
    assert_eq!(t.mine.world().cell_hash(&place), t.truth.world().cell_hash(&place));
    assert!(t.mine.world().open().things.is_empty());
}

/// (@chunks-reviewer, @engine-architect) The first one works a place out for both and had no state of it as the time apart began; the second one's notes begin only after that, so nobody gives any. It came to the
/// first one later, from somebody of its own side, or it is still missing. Meanwhile the second one made a crate there. That crate has to be in the first one's world, for nobody else works it out.
/// And if the place is here, the two boxes that stood in it all along are there too, also the one that the first one pushed itself: what anybody did to them before is lost (docs/spec/divergence.md), but
/// they aren't. Red with only what lies in places that are here taken in, and with things taken for gone that the small world only never had.
#[test]
fn what_was_made_in_a_place_that_whoever_works_it_out_lacked_is_there() {
    let none = || two_who(|_, _| [vec![], vec![]]);
    let place = none().mine.world().places().cell(oid(LEFT)).expect("it is there");
    for came in [true, false] {
        let made = |by_b: &mut EntryBuilder| {
            let body = RigidBody { density: MASS / 0.125, ..RigidBody::default() };
            let shape = Collider { kind: shape_kind::BOX, size: [0.25; 3], ..Collider::default() };
            let rows = vec![Row::of(&Transform::at(pos(86.0, 0.25))), Row::of(&body), Row::of(&shape)];
            edit(by_b, 110, Op::Create { new: 0, parent: Target::Root, index: None, rows })
        };
        // The first one pushes a box there itself, long after.
        let mut shoves = None;
        let did = |by_a: &mut EntryBuilder, by_b: &mut EntryBuilder| {
            shoves = Some(push(by_a, NOW + 20, LEFT, [0.0, 2.0, 1.0]));
            [vec![], vec![made(by_b)]]
        };
        let mut t = two_without([Some(place), None], |_, _| {}, did);
        let genesis = genesis(&t.keys);
        let new = |x: &ObjectId| {
            let w = t.theirs.world();
            !genesis.store().exists(*x) && w.places().cell(*x) == Some(place)
        };
        let new: Vec<ObjectId> = t.theirs.world().store().objects().filter(new).collect();
        assert_eq!(new.len(), 1, "came {came}: it tests nothing");
        assert!(!t.mine.world().here().has(&place) && t.mine.state(oid(LEFT)).is_none(), "came {came}");

        // What somebody of the first one's side has there.
        if came {
            let mut own = none().mine;
            own.to(NOW);
            let whole = Known { state: CellState::Whole { since: Frame(NOW) }, within: false };
            let a = (MEET..=NOW).rev().find_map(|k| own.r.cells_at(Frame(k), &[(place, whole)])).expect("a state");
            t.mine.r.arrive(a).expect("it comes in");
            t.mine.to(NOW + 10);
            assert!(t.mine.world().here().has(&place) && t.mine.state(oid(LEFT)).is_some(), "it didn't come");
        }

        // All of it is worked out once that is over.
        let until = Frame(NOW + 60);
        t.mine.source.add(&shoves.expect("it was written"));
        t.mine.to(NOW + 100);
        let mut all = t.mine.source.clone();
        t.apart[1].iter().for_each(|e| all.add(e));
        let from = t.mine.r.kept_before(Frame(APART)).expect("a state from before");
        let what = ToWorkOut {
            me: t.mine.me,
            apart: Frame(APART),
            until,
            cells: [(place, Frame(APART))].into(),
            begun: [(place, Begins::Any)].into(),
            for_all: [place].into(),
            own_only: true,
            made: made_on_both([&t.mine.noted().guests, &t.theirs.noted().guests]),
            entries: all.entries.range(from..until).map(|(f, es)| (*f, es.clone())).collect(),
            ..ToWorkOut::default()
        };
        let mut small = t.mine.r.work_out(what).expect("a small world");
        // Nobody gives anything.
        let there = (0..20).any(|_| small.run(u64::MAX).expect("it goes") == Ran::There);
        assert!(there, "came {came}: it never got there");
        let own = t.mine.r.own_until(until, &t.mine.source, false, false).expect("a state from before");
        let together = small.put_together(own, &BTreeSet::new(), &BTreeSet::new()).expect("they go together");
        (t.mine.source, t.mine.source.changed) = (all, None);
        let heads = t.mine.source.heads(until);
        let root = t.mine.r.go_on(&together, &[], None, heads, &t.mine.source).expect("it is under way");
        let now = t.mine.r.frame().0;
        let is_in = (now + 1..now + 3_000).any(|f| {
            t.mine.to(f);
            t.mine.r.is_in(root) == Some(true)
        });
        assert!(is_in, "came {came}: it never came in: {:?}", t.mine.r.reruns());

        let there = |x: ObjectId| t.mine.world().places().cell(x) == Some(place) && t.mine.state(x).is_some();
        assert!(there(new[0]), "came {came}: what the second one made is gone");
        assert!(t.mine.world().here().has(&place), "came {came}: nobody could get it from here");
        if came {
            for x in [LEFT, RIGHT] {
                assert!(there(oid(x)), "{x} stood there all along, and is gone");
            }
        }
    }
}

/// Whose version of the places is right that both did something in.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Is {
    /// They are worked out.
    Again,
    /// The same, and those as well in which only the second side did something: it gives no notes, and then the game fetches nothing from it (`share_out` in course.rs).
    AllAgain,
    Mine,
    Theirs,
}

/// The two sides go into the first one's world, by way of [`Returns`]. `more`: they did already, and it is done once more. The places that both
/// did something in, but for the largest: everybody has those, so nobody's version is fetched.
fn goes_in(t: &mut Two, notes: &[Noted; 2], is: Is, more: bool) -> BTreeSet<CellKey> {
    goes_in_while(t, notes, is, more, |_| {})
}

/// The same, and `meanwhile` something happens while its last steps are made.
fn goes_in_while(
    t: &mut Two,
    notes: &[Noted; 2],
    is: Is,
    more: bool,
    meanwhile: impl FnOnce(&mut Two),
) -> BTreeSet<CellKey> {
    let (mut cells, mut right, mut both) = (BTreeMap::new(), BTreeMap::new(), BTreeSet::new());
    for (c, v) in sort(Frame(APART), STRIP, [&notes[0], &notes[1]]) {
        match v {
            Verdict::Same => {}
            Verdict::From(Side::B) if is == Is::AllAgain => _ = cells.insert(c, Frame(APART)),
            Verdict::From(s) => drop(right.insert(c, usize::from(s == Side::B))),
            Verdict::Again { from, .. } if matches!(is, Is::Again | Is::AllAgain) => {
                cells.insert(c, from);
                both.extend((c.level < ALL_FROM).then_some(c));
            }
            // Nothing lies in the largest ones here.
            Verdict::Again { .. } if c.level >= ALL_FROM => drop(right.insert(c, 0)),
            Verdict::Again { .. } => {
                right.insert(c, usize::from(is == Is::Theirs));
                both.insert(c);
            }
        }
    }
    let fetch: BTreeSet<CellKey> = right.iter().filter(|(_, s)| **s == 1).map(|(c, _)| *c).collect();
    let its = cells.keys().chain(right.keys()).filter(|c| !more || !fetch.contains(c));
    let its: BTreeSet<CellKey> = its.copied().collect();
    let mut all = t.mine.source.clone();
    if !more {
        t.apart[1].iter().for_each(|e| all.add(e));
    }
    let from = t.mine.r.kept_before(Frame(APART)).expect("a state from before");
    let entries = all.entries.range(from..Frame(MEET)).map(|(f, es)| (*f, es.clone())).collect();
    let made = made_on_both([&notes[0].guests, &notes[1].guests]);
    let cubes: Vec<(CellKey, bool)> = cells.keys().map(|c| (*c, false)).collect();
    let (me, apart, until) = (t.mine.me, Frame(APART), Frame(MEET));
    let what = ToWorkOut { me, apart, until, cells, right, made, anew: more, entries, ..ToWorkOut::default() };
    let mut small = t.mine.r.work_out(what).expect("a small world");
    let given = |cubes: &[(CellKey, bool)]| {
        let past = t.theirs.r.give_past(&t.theirs.me, cubes, (apart, until), &Newest::default());
        past.expect("they were there")
    };
    if !cubes.is_empty() {
        small.give(1, Some(&given(&cubes))).expect("it goes with it");
    }
    let mut there = false;
    for _ in 0..20 {
        match small.run(u64::MAX).expect("it goes") {
            Ran::There => {
                there = true;
                break;
            }
            Ran::To(_) => {}
            Ran::CantBegin(cells) => panic!("it isn't to begin with this side's states alone: {cells:?}"),
            Ran::Lacks { places: [_, theirs], .. } => {
                let cubes: Vec<(CellKey, bool)> = theirs.into_keys().collect();
                if !cubes.is_empty() {
                    small.give(1, Some(&given(&cubes))).expect("it goes with it");
                }
            }
        }
    }
    assert!(there, "it never got there");
    let own = t.mine.r.own_until(until, &t.mine.source, false, more).expect("a state from before");
    let together = small.put_together(own, &fetch, &BTreeSet::new()).expect("they go together");
    (t.mine.source, t.mine.source.changed) = (all, None);
    let heads = t.mine.source.heads(until);
    let before = t.mine.r.cell_counts().arrived;
    let root = t.mine.r.go_on(&together, &[], Some(LeavesOut { cells: &its, once_more: more }), heads, &t.mine.source);
    t.mine.at_once = t.mine.r.cell_counts().arrived - before;
    let root = root.expect("it is under way");
    assert_eq!(t.mine.r.is_in(root), Some(false), "it can't be in yet");
    meanwhile(t);
    let now = t.mine.r.frame().0;
    let is_in = (now + 1..now + 3_000).any(|f| {
        let before = t.mine.r.cell_counts().arrived;
        // As the driver does in each tick.
        let begun = Instant::now();
        t.mine.r.puts_words_aside(None);
        let took = begun.elapsed();
        (t.mine.longest, t.mine.took) = (t.mine.longest.max(took), t.mine.took + took);
        t.mine.at_once = t.mine.at_once.max(t.mine.r.cell_counts().arrived - before);
        t.mine.to(f);
        t.mine.r.is_in(root) == Some(true)
    });
    assert!(is_in, "it never came in: {:?}", t.mine.r.reruns());
    both
}

/// The second player's version of these cells comes to the first one, `within` with all that is in them.
fn comes(t: &mut Two, cells: &BTreeSet<CellKey>, within: bool) {
    let now = t.mine.r.frame().0;
    t.theirs.to(now);
    let at = |k: u64| {
        let whole = Known { state: CellState::Whole { since: Frame(k) }, within };
        t.theirs.r.cells_at(Frame(k), &cells.iter().map(|c| (*c, whole)).collect::<Vec<_>>())
    };
    let mut came = (MEET..=now).rev().find_map(at).expect("they have them");
    // As whoever takes an answer does.
    came.replaces = came.cells.iter().any(|(c, _)| t.mine.world().here().has(c));
    t.mine.r.arrive(came).expect("it comes in");
    t.mine.to(now + 10);
}

/// (@chunks-reviewer) What only the other one had right comes in a second after both went in. Half a minute later all of it goes in once more, and
/// that place is there at once. Red with what came right after the first time forgotten by then: a hole around the player, until it is
/// fetched again.
#[test]
fn what_was_fetched_right_after_is_there_when_it_goes_in_once_more() {
    let mut t = two();
    let notes = [t.mine.noted(), t.theirs.noted()];
    goes_in(&mut t, &notes, Is::Mine, false);
    let f = t.mine.r.frame().0;
    t.mine.to(f + 60);
    let place = t.theirs.world().places().cell(oid(THEIRS)).expect("it lies there");
    assert!(!t.mine.world().here().has(&place));
    comes(&mut t, &[place].into(), false);
    // As in a game: nothing else is kept from so long ago.
    t.mine.source.lag = Some(60);
    t.mine.to(f + 1_800);
    assert!(t.mine.world().here().has(&place) && t.mine.world().store().exists(oid(THEIRS)));
    goes_in(&mut t, &notes, Is::Again, true);
    assert!(t.mine.world().here().has(&place) && t.mine.world().store().exists(oid(THEIRS)), "a hole");
}

/// (Case 4, l4-757d, @engine-architect) Both went in, and something from after that is to be stepped again just then. What was there before is kept as it was, so all of it can go in once more all the same. Red with
/// it waiting for a moment in which nothing is stepped again: whoever steps without a pause never has one.
#[test]
fn it_can_go_in_once_more_while_something_later_is_stepped_again() {
    let mut t = two();
    let notes = [t.mine.noted(), t.theirs.noted()];
    goes_in(&mut t, &notes, Is::Mine, false);
    let f = t.mine.r.frame().0;
    t.mine.to(f + 60);
    let who = t.theirs.me;
    t.mine.r.go_on_without(&[Silent { who, acts: Frame(f + 30), fits: Frame(f + 29) }]);
    let from = t.mine.r.steps_again_from().expect("it is to be stepped again");
    assert!(from > Frame(MEET), "it tests nothing: {from:?}");
    assert!(t.mine.r.own_until(Frame(MEET), &t.mine.source, false, true).is_some());
}

/// (@chunks-reviewer) A late word says that the places both did something in should have come out otherwise. What went in goes in
/// once more, and then the world is what it would be if it had gone in so at once, to the bit: where a place had been fetched
/// that is worked out now, with the wrong version from the other one in it by then, by itself or in a cube with all around it;
/// where one that was worked out is right as it was here, also if the other one's was taken for right meanwhile and replaced it;
/// and the other way round. Red if it goes into the world as it is by now, and if what came from others since counts, also only
/// if it came in a cube.
#[test]
fn what_goes_in_once_more_is_as_if_it_had_gone_in_so_at_once() {
    // With what comes from the other one in between: nothing, both places by themselves, or a cube with one of them in it.
    let ways = [
        (Is::Theirs, Some(false), Is::Again),
        (Is::Theirs, Some(true), Is::Again),
        (Is::Again, None, Is::Mine),
        (Is::Again, Some(false), Is::Mine),
        (Is::Mine, None, Is::Again),
    ];
    for (first, comes_in, then) in ways {
        let mut t = two();
        let notes = [t.mine.noted(), t.theirs.noted()];
        let both = goes_in(&mut t, &notes, first, false);
        assert!(!both.is_empty());
        if let Some(cube) = comes_in {
            let of_left = t.theirs.world().places().cell(oid(LEFT)).expect("it lies there");
            assert!(both.contains(&of_left), "both did something in it");
            match cube {
                false => comes(&mut t, &both, false),
                true => {
                    comes(&mut t, &[CellKey { level: of_left.level + 1, c: of_left.c.map(|v| v >> 1) }].into(), true)
                }
            }
            assert!(t.mine.world().store().exists(oid(LEFT)), "it tests nothing");
        }
        let was = t.mine.state(oid(LEFT));
        goes_in(&mut t, &notes, then, true);

        let mut at_once = two();
        goes_in(&mut at_once, &notes, then, false);
        let f = t.mine.r.frame().0.max(at_once.mine.r.frame().0);
        for f in [f, f + 90] {
            [&mut t.mine, &mut at_once.mine].into_iter().for_each(|m| m.to(f));
            let (a, b) = (t.mine.world(), at_once.mine.world());
            let things: BTreeSet<ObjectId> = a.store().objects().chain(b.store().objects()).collect();
            for x in things {
                assert_eq!(
                    t.mine.state(x),
                    at_once.mine.state(x),
                    "{first:?}, {comes_in:?}, then {then:?}: {x:?} at {f}"
                );
            }
            assert_eq!(a.guests(), b.guests(), "{first:?}, {comes_in:?}, then {then:?}, at {f}");
            assert_eq!(a.common_hash(), b.common_hash(), "{first:?}, {comes_in:?}, then {then:?}, at {f}");
        }
        assert_ne!(t.mine.state(oid(LEFT)), was, "{first:?}, {comes_in:?}, then {then:?}: it tests nothing");
    }
}

/// (Case 4: a crate that somebody had deleted while they were away came back for everybody.) The line is there again, and before what both did goes in, the other one tells how it is in a place where both
/// did something, by their own side's world. That doesn't count once it goes in: the world is what it would be if they had said nothing, to the bit, whether the place is worked out here or fetched, and
/// whether it came by itself or in a cube with all around it. The same if they tell it only while the last steps are made. Red with what came until then left as it is, and red with what comes meanwhile
/// taken in: their version goes in over what both did.
#[test]
fn what_came_before_it_goes_in_the_first_time_doesn_t_count() {
    let ways = [(false, Is::Again), (true, Is::Again), (false, Is::Theirs), (false, Is::Mine)];
    for (within, is, late) in ways.into_iter().flat_map(|(w, is)| [(w, is, false), (w, is, true)]) {
        let what = format!("in a cube {within}, {is:?}, meanwhile {late}");
        let mut t = two_with_a_part();
        let notes = [t.mine.noted(), t.theirs.noted()];
        let of_left = t.theirs.world().places().cell(oid(LEFT)).expect("it lies there");
        let cell = match within {
            false => of_left,
            true => CellKey { level: of_left.level + 1, c: of_left.c.map(|v| v >> 1) },
        };
        let was = t.mine.state(oid(LEFT));
        let both = if late {
            goes_in_while(&mut t, &notes, is, false, |t| comes(t, &[cell].into(), within))
        } else {
            comes(&mut t, &[cell].into(), within);
            assert_ne!(t.mine.state(oid(LEFT)), was, "{what}: it tests nothing");
            goes_in(&mut t, &notes, is, false)
        };
        assert!(both.contains(&of_left), "{what}: both did something in it");

        let mut at_once = two_with_a_part();
        goes_in(&mut at_once, &notes, is, false);
        let f = t.mine.r.frame().0.max(at_once.mine.r.frame().0);
        for f in [f, f + 90] {
            [&mut t.mine, &mut at_once.mine].into_iter().for_each(|m| m.to(f));
            let (a, b) = (t.mine.world(), at_once.mine.world());
            let things: BTreeSet<ObjectId> = a.store().objects().chain(b.store().objects()).collect();
            for x in things {
                assert_eq!(t.mine.state(x), at_once.mine.state(x), "{what}: {x:?} at {f}");
            }
            assert_eq!(a.here().has(&of_left), b.here().has(&of_left), "{what}, at {f}");
            assert_eq!(a.common_hash(), b.common_hash(), "{what}, at {f}");
        }
    }
}

/// (Case 46, `l46-1107a`; @provenance-eng, @engine-architect, @domain-eng) The same with a single thing that the other one tells of, without its place, as of a later frame than that of the return: they don't know yet that
/// the first one deleted it, or pushed it. Once the return is in it is what both made of it, deleted or not. The same if they tell it only
/// while the last steps are made. Red with what was told of single things left as it is: a crate that somebody had deleted was back for everybody. And red with
/// what comes meanwhile taken in.
#[test]
fn what_was_told_of_single_things_before_it_goes_in_doesn_t_count() {
    let deleted = oid(40);
    let level = genesis(&TestKeys::new(7, 2)).places().cell(oid(LEFT)).expect("it lies there").level;
    for (what, late) in [deleted, oid(LEFT)].into_iter().flat_map(|x| [(x, false), (x, true)]) {
        let case = format!("{what:?}, meanwhile {late}");
        let more = |w: &mut World, k: MemberKey| crate_at(w, 40, None, k, 94.0);
        // Whoever has the whole world takes nothing from others.
        let lacks = [Some(CellKey { level, c: [-3, -2, -2] }), None];
        let mut t = two_without(lacks, more, |by_a, by_b| {
            let id = Target::Existing(deleted);
            let a = vec![edit(by_a, 80, Op::Delete { id }), push(by_a, 90, LEFT, [6.0, 0.0, 0.0])];
            [a, vec![push(by_b, 84, LEFT, [0.0, 0.0, 1.0])]]
        });
        let notes = [t.mine.noted(), t.theirs.noted()];
        let lies = |m: &Machine, x: ObjectId| m.world().places().cell(x);
        let c = lies(&t.theirs, what).expect("the other one has it");
        let was = t.mine.state(what);
        let both = if late {
            goes_in_while(&mut t, &notes, Is::Again, false, |t| tells(t, c, what))
        } else {
            tells(&mut t, c, what);
            assert_ne!(t.mine.state(what), was, "{case}: it tests nothing");
            goes_in(&mut t, &notes, Is::Again, false)
        };
        assert!(both.contains(&c), "{case}: it tests nothing");
        let f = t.mine.r.frame().0 + 90;
        t.mine.to(f);
        t.truth.to(f);
        for x in [deleted, oid(LEFT)] {
            assert_eq!(t.mine.state(x), t.truth.state(x), "{case}: {x:?}");
        }
        assert_eq!(t.mine.state(deleted), None, "{case}");
    }
}

/// (Case 45, `l45-1175b`, @engine-architect) The same while the return is still worked out, as it is told in a game: it waits, and once the return goes in it doesn't count. Without a return it does. Red with what
/// is told while its last steps are made taken in whatever it knows.
#[test]
fn what_waited_for_a_return_doesn_t_count_if_that_knows_better() {
    use pe_seams::told::{Said, State, THINGS, state_hash};
    let deleted = oid(40);
    let level = genesis(&TestKeys::new(7, 2)).places().cell(oid(LEFT)).expect("it lies there").level;
    for returns in [false, true] {
        let more = |w: &mut World, k: MemberKey| crate_at(w, 40, None, k, 94.0);
        let lacks = [Some(CellKey { level, c: [-3, -2, -2] }), None];
        let mut t = two_without(lacks, more, |by_a, by_b| {
            let id = Target::Existing(deleted);
            let a = vec![edit(by_a, 80, Op::Delete { id }), push(by_a, 90, LEFT, [6.0, 0.0, 0.0])];
            [a, vec![push(by_b, 84, LEFT, [0.0, 0.0, 1.0])]]
        });
        let notes = [t.mine.noted(), t.theirs.noted()];
        let c = t.theirs.world().places().cell(deleted).expect("the other one has it");
        let who = t.theirs.me;
        t.mine.r.is_heard_again(who, Frame(MEET));
        if returns {
            t.mine.r.puts_words_aside(Some(Frame(MEET)));
        }
        let now = t.mine.r.frame().0;
        t.theirs.to(now);
        let mut came = word_of(&t, c, deleted, now);
        let bodies: Vec<ObjectId> = came.ids.iter().copied().filter(|x| came.image.holds(*x)).collect();
        came.image = came.image.only(&bodies).expect("it lies alone").0;
        let bytes: Arc<[u8]> = [vec![THINGS], came.to_bytes().expect("physics with bytes")].concat().into();
        let said = Said { hash: state_hash(&bytes), open: false, large: false };
        t.mine.r.hear(who, came.at, deleted, Some(said)).expect("it counts");
        t.mine.r.hear_state(State { at: came.at, what: deleted, bytes }).expect("sound");
        t.mine.to(now + 10);
        assert_eq!(t.mine.state(deleted).is_none(), returns, "it waits only for a return: {returns}");
        if returns {
            assert!(goes_in(&mut t, &notes, Is::Again, false).contains(&c), "it tests nothing");
            let f = t.mine.r.frame().0 + 90;
            t.mine.to(f);
            t.truth.to(f);
            for x in [deleted, oid(LEFT)] {
                assert_eq!(t.mine.state(x), t.truth.state(x), "{x:?}");
            }
        }
    }
}

/// The first player's return goes in after a minute, and since R they were told 50 times of [`WAITED_FOR`], which it doesn't know: each as it comes, or all wait for it. `others`: so many boxes are
/// pushed after R. Gives how many came in while it was stepped up to the present.
fn told_while_away(waits: bool, others: u128) -> (Two, u64) {
    use pe_seams::told::{Said, State, THINGS, state_hash};
    let level = genesis(&TestKeys::new(7, 2)).places().cell(oid(LEFT)).expect("it lies there").level;
    // Whoever has the whole world takes nothing from others.
    let lacks = [Some(CellKey { level, c: [-3, -2, -2] }), None];
    // Whoever tells has it a metre further on, two places away from what both pushed.
    let [mut t, mut other] = [135.0, 136.0].map(|x| {
        let more = |w: &mut World, k: MemberKey| {
            crate_at(w, WAITED_FOR, None, k, x);
            for n in 0..others {
                let [along, across] = [n % 32, n / 32].map(|n| n as f64 * 0.72);
                crate_at(w, 1_000 + n, None, k, 104.0 + along);
                let at = pos(104.0 + along, 0.25).checked_add(Offset([0.0, 0.0, across - 15.0])).expect("in range");
                w.insert(oid(1_000 + n), Transform::at(at)).expect("placed");
            }
        };
        two_without(lacks, more, |by_a, by_b| {
            let mut of_a = vec![push(by_a, 90, LEFT, [6.0, 0.0, 0.0])];
            of_a.extend((0..others).map(|n| push(by_a, MEET + 100 + n as u64 * 4, 1_000 + n, [0.2, 1.0, 0.0])));
            [of_a, vec![push(by_b, 84, LEFT, [0.0, 0.0, 1.0])]]
        })
    });
    let notes = [t.mine.noted(), t.theirs.noted()];
    let (who, what) = (t.theirs.me, oid(WAITED_FOR));
    // As in a game: the running world doesn't step itself again from so far back.
    t.mine.r.set_on_loop_cap(60);
    t.mine.r.is_heard_again(who, Frame(MEET));
    t.mine.r.puts_words_aside(waits.then_some(Frame(MEET)));
    t.mine.r.guess([what]);
    for k in (MEET + 60..MEET + 3_660).step_by(72) {
        t.mine.to(k + 10);
        other.theirs.to(k + 10);
        let mut came = other.theirs.r.things_at(Frame(k), [what]).expect("a state is kept");
        (came.named, came.tellers) = (Some(what), vec![who]);
        let bytes: Arc<[u8]> = [vec![THINGS], came.to_bytes().expect("physics with bytes")].concat().into();
        let said = Said { hash: state_hash(&bytes), open: false, large: false };
        t.mine.r.hear(who, came.at, what, Some(said)).expect("it counts");
        t.mine.r.hear_state(State { at: came.at, what, bytes }).expect("sound");
    }
    let (came, again) = (t.mine.r.cell_counts().arrived, t.mine.r.reruns().followups);
    goes_in(&mut t, &notes, Is::Again, false);
    let came = t.mine.r.cell_counts().arrived - came;
    assert_eq!(t.mine.r.reruns().followups, again, "nothing is stepped once more for them");
    (t, came)
}

const WAITED_FOR: u128 = 41;

/// (Case 45, `l45-1195a`, @provenance-eng, @engine-architect, @chunks-reviewer) Words about a thing that the return doesn't know, 50 of them in a minute, wait for it. They go in one after the other, each shortly
/// before the joined world gets to its frame, so nothing is stepped once more for them. And all comes out as if each had gone in as it was told. Red with all of them brought in at once.
#[test]
fn words_that_waited_go_in_one_after_the_other() {
    let (mut waited, came) = told_while_away(true, 0);
    assert!(came >= 45, "it tests nothing: {came} came in");
    assert!(waited.mine.at_once <= 3, "{} at once", waited.mine.at_once);
    let (mut each, _) = told_while_away(false, 0);
    let f = waited.mine.r.frame().0.max(each.mine.r.frame().0) + 60;
    [&mut waited, &mut each].into_iter().for_each(|t| t.mine.to(f));
    let (a, b) = (waited.mine.world(), each.mine.world());
    let things: BTreeSet<ObjectId> = a.store().objects().chain(b.store().objects()).collect();
    for x in things {
        assert_eq!(waited.mine.state(x), each.mine.state(x), "{x:?}");
    }
    assert_eq!(a.common_hash(), b.common_hash());
    let at = a.store().get::<Transform>(oid(WAITED_FOR)).map(|t| t.pos);
    assert!(at.is_some_and(|p| p[0] > 135.5), "what they told counts");
}

/// (Case 45, `l45-1195a`, @engine-architect) How long the game stands still for those words, if many things have moved since R. In a game no tick may take 100 ms for it.
#[test]
#[ignore = "a measurement"]
fn what_words_that_waited_cost() {
    for others in [0, 200, 800] {
        let (t, came) = told_while_away(true, others);
        let Machine { at_once, longest, took, .. } = t.mine;
        println!(
            "COST with {others} boxes pushed since: {came} came in, {took:?}, at most {at_once} in a tick and {longest:?}"
        );
        let moved = |n: &u128| {
            let now = t.mine.world().store().get::<Transform>(oid(1_000 + n)).map(|t| t.pos[0]);
            now.is_some_and(|x| (x - 104.0 - (n % 32) as f64 * 0.72).abs() > 0.01)
        };
        println!("{} of them lie elsewhere", (0..others).filter(moved).count());
        assert!(came >= 45, "it tests nothing");
    }
}

/// (Case 46, @engine-architect) The same if they tell it once the first one's return is in, but before their own is: on slow machines that is up to half a minute. What the first one's return came to stays. Once
/// theirs is in, what they tell counts again. Red with only what comes while the last steps are made left out: the crate that somebody had deleted is back.
#[test]
fn what_is_told_of_single_things_before_the_tellers_own_return_is_in_doesn_t_count() {
    let deleted = oid(40);
    let level = genesis(&TestKeys::new(7, 2)).places().cell(oid(LEFT)).expect("it lies there").level;
    // Right after it went in nobody has said yet whose isn't.
    for (what, said) in [deleted, oid(LEFT)].into_iter().flat_map(|x| [(x, false), (x, true)]) {
        let case = format!("{what:?}, said {said}");
        let more = |w: &mut World, k: MemberKey| crate_at(w, 40, None, k, 94.0);
        let lacks = [Some(CellKey { level, c: [-3, -2, -2] }), None];
        let mut t = two_without(lacks, more, |by_a, by_b| {
            let id = Target::Existing(deleted);
            let a = vec![edit(by_a, 80, Op::Delete { id }), push(by_a, 90, LEFT, [6.0, 0.0, 0.0])];
            [a, vec![push(by_b, 84, LEFT, [0.0, 0.0, 1.0])]]
        });
        let notes = [t.mine.noted(), t.theirs.noted()];
        let lies = |t: &Two| t.theirs.world().places().cell(what).expect("the other one has it");
        let c = lies(&t);
        assert!(goes_in(&mut t, &notes, Is::Again, false).contains(&c), "{case}: it tests nothing");
        if said {
            t.mine.r.others_not_in([t.theirs.me].into());
        }
        let is_right = |t: &mut Two, when: &str| {
            let f = t.mine.r.frame().0 + 90;
            t.mine.to(f);
            t.truth.to(f);
            for x in [deleted, oid(LEFT)] {
                assert_eq!(t.mine.state(x), t.truth.state(x), "{case}, {when}: {x:?}");
            }
            assert_eq!(t.mine.state(deleted), None, "{case}, {when}");
        };
        tells(&mut t, c, what);
        is_right(&mut t, "told before theirs is in");
        t.mine.r.others_not_in(BTreeSet::new());
        is_right(&mut t, "theirs is in");
        // They never went over here, so what they have is still their own side's.
        let c = lies(&t);
        tells(&mut t, c, what);
        let f = t.mine.r.frame().0;
        t.truth.to(f);
        assert_ne!(t.mine.state(what), t.truth.state(what), "{case}: it counts for good");
    }
}

/// (Case 45, `l45-1175a`, @chunks-reviewer) The first one's return is in and the second one's isn't. They give a place that both did something in as a guess, from their world of before: here it stays as it is, for certain,
/// also if they give it with all that lies in it, and in a place that is lacking here the same guess comes in. What they give for certain goes in all the same, and once their return is in so does a guess.
/// Red with the guess taken in whatever is here: the crate lay as they had it, and the place was a guess.
#[test]
fn a_guess_from_before_the_givers_own_return_takes_the_place_of_nothing_right() {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Gives {
        Guess,
        GuessWithin,
        GuessAfterAMinute,
        ForCertain,
        LaterGuess,
    }
    for gives in [Gives::Guess, Gives::GuessWithin, Gives::GuessAfterAMinute, Gives::ForCertain, Gives::LaterGuess] {
        let mut t = two();
        let notes = [t.mine.noted(), t.theirs.noted()];
        let both = goes_in(&mut t, &notes, Is::Again, false);
        let place = |t: &Two, x| t.theirs.world().places().cell(oid(x)).expect("it lies there");
        let (c, lacks) = (place(&t, LEFT), place(&t, THEIRS));
        assert!(both.contains(&c), "{gives:?}: it tests nothing");
        assert!(!t.mine.world().here().has(&lacks), "{gives:?}: it is here: it tests nothing");
        let not_in = !matches!(gives, Gives::LaterGuess | Gives::GuessAfterAMinute);
        t.mine.r.others_not_in(not_in.then_some(t.theirs.me).into_iter().collect());
        t.mine.r.others_may_be_out(gives != Gives::LaterGuess);
        let f = t.mine.r.frame().0 + 60;
        [&mut t.mine, &mut t.theirs, &mut t.truth].into_iter().for_each(|m| m.to(f));
        let is_open = |t: &Two, c: &CellKey| t.mine.world().open().cells.contains_key(c);
        assert!(!is_open(&t, &c) && !t.mine.world().is_old(&c), "{gives:?}: it isn't right here: it tests nothing");
        assert_ne!(t.mine.state(oid(LEFT)), t.theirs.state(oid(LEFT)), "{gives:?}: it tests nothing");
        let mut came = (MEET..=f)
            .rev()
            .find_map(|k| {
                let whole = |within| Known { state: CellState::Whole { since: Frame(k) }, within };
                t.theirs.r.cells_at(Frame(k), &[(c, whole(gives == Gives::GuessWithin)), (lacks, whole(false))])
            })
            .expect("they have both");
        came.replaces = true;
        came.guess = gives != Gives::ForCertain;
        t.mine.r.arrive(came).expect("it is no fault");
        t.mine.to(f + 10);
        t.truth.to(f + 10);
        t.theirs.to(f + 10);
        let stays = matches!(gives, Gives::Guess | Gives::GuessWithin | Gives::GuessAfterAMinute);
        let went = Walks::guess_went_in(&mut t.mine.r);
        assert_eq!(went, stays.then(|| [(lacks, false)].into()), "{gives:?}: what went in");
        assert_eq!(is_open(&t, &c), gives == Gives::LaterGuess, "{gives:?}: whether it is a guess");
        assert_eq!(t.mine.state(oid(LEFT)) == t.truth.state(oid(LEFT)), stays, "{gives:?}: how it lies");
        let has = t.mine.world().here().has(&lacks) && t.mine.world().store().exists(oid(THEIRS));
        assert!(has, "{gives:?}: what was lacking isn't there");
        assert_eq!(is_open(&t, &lacks), gives != Gives::ForCertain, "{gives:?}: that one is a guess");
    }
}

/// (Case 45, `l45-1195a`, @step4-scripts, @engine-architect) The same guess comes in before the first one's return is even planned, as of a later frame than the return's: a place in which neither did anything, and that is
/// right on both sides, is no guess once the return is in. A place that the first one lacks still comes with it, as one. Red with only what the return names left out: what was kept went in again on the way up to the
/// present, and 164 places were a guess for four minutes. The same if it comes only while the last steps are made: red with that looked at only once, as the return begins to go in.
#[test]
fn a_guess_from_before_the_own_return_was_planned_goes_with_it() {
    for (within, meanwhile) in [(false, false), (true, false), (false, true), (true, true)] {
        let what = format!("within {within}, meanwhile {meanwhile}");
        let more = |w: &mut World, k: MemberKey| crate_at(w, 40, None, k, 170.0);
        let level = genesis(&TestKeys::new(7, 2)).places().cell(oid(LEFT)).expect("it lies there").level;
        let lacks = CellKey { level, c: [-3, -2, -2] };
        let mut t = two_without([Some(lacks), None], more, what_both_do);
        let notes = [t.mine.noted(), t.theirs.noted()];
        let c = t.theirs.world().places().cell(oid(40)).expect("it lies there");
        let is_open = |t: &Two, c: &CellKey| t.mine.world().open().cells.contains_key(c);
        let now = t.mine.r.frame().0;
        t.theirs.to(now);
        let mut came = (MEET + 1..=now)
            .rev()
            .find_map(|k| {
                let whole = |within| Known { state: CellState::Whole { since: Frame(k) }, within };
                t.theirs.r.cells_at(Frame(k), &[(c, whole(within)), (lacks, whole(false))])
            })
            .expect("they have both");
        (came.replaces, came.guess) = (true, true);
        let both = if meanwhile {
            goes_in_while(&mut t, &notes, Is::Again, false, |t| t.mine.r.arrive(came).expect("it comes in"))
        } else {
            t.mine.r.arrive(came).expect("it comes in");
            t.mine.to(now + 10);
            assert!(is_open(&t, &c) && is_open(&t, &lacks), "{what}: it tests nothing");
            goes_in(&mut t, &notes, Is::Again, false)
        };
        assert!(!both.contains(&c), "{what}: the return names it: it tests nothing");
        let named = sort(Frame(APART), STRIP, [&notes[0], &notes[1]]);
        assert!(named.get(&c).is_none_or(|v| *v == Verdict::Same), "{what}: the return names it: it tests nothing");
        let f = t.mine.r.frame().0 + 60;
        t.mine.to(f);
        t.truth.to(f);
        assert!(!is_open(&t, &c), "{what}: it is a guess again");
        assert_eq!(t.mine.state(oid(40)), t.truth.state(oid(40)), "{what}");
        assert!(t.mine.world().here().has(&lacks) && is_open(&t, &lacks), "{what}: what was lacking is gone");
    }
}

/// The second player tells the first one of `what`, which lies in `c`, as of the newest frame that they can.
fn tells(t: &mut Two, c: CellKey, what: ObjectId) {
    let now = t.mine.r.frame().0;
    t.theirs.to(now);
    let came = word_of(t, c, what, now);
    t.mine.r.arrive(came).expect("it comes in");
    t.mine.to(now + 10);
}

/// What the second player would say of `what`, which lies in `c`, as of the newest frame up to `now` that they can.
fn word_of(t: &Two, c: CellKey, what: ObjectId, now: u64) -> Arrival {
    let whole = |k: u64| Known { state: CellState::Whole { since: Frame(k) }, within: false };
    let came = (MEET + 1..=now).rev().find_map(|k| t.theirs.r.cells_at(Frame(k), &[(c, whole(k))]));
    let mut came = came.expect("they have it");
    let beside: Vec<ObjectId> = came.ids.iter().copied().filter(|x| *x != what && came.image.holds(*x)).collect();
    came.ids.retain(|x| !beside.contains(x) || came.image.has_static(*x));
    (came.cells, came.named, came.tellers) = (Vec::new(), Some(what), vec![t.theirs.me]);
    came
}

/// Nothing comes of it at another frame than that of the small world, nor from a state that isn't there any more, and the running world
/// stays as it is.
#[test]
fn what_is_of_another_frame_doesn_t_go_in() {
    let t = two();
    let (mut again, fetch, named) = small(&t);
    assert!(!named.is_empty());
    let joins = |f: u64| t.mine.r.to_join(Frame(f), &t.mine.source);
    let later = joins(MEET + 1).expect("a state from before").run(&mut again, &fetch, &BTreeSet::new());
    assert_eq!(later.err(), Some(pe_replica::replica::again::Failed::Refused));
    assert!(joins(NOW + 1).is_none());
    assert_eq!(
        joins(MEET).expect("a state from before").run(&mut again, &fetch, &BTreeSet::new()).map(|j| j.at()),
        Ok(Frame(MEET))
    );
}

/// What somebody had whose game crashed nobody has a state of. It is worked out from their actions alone, up to where their game ended, on a
/// machine that went on without them, and is what their machine had: their push with none of this side's, and what they made. Nothing
/// that this side did meanwhile is in it, and the running world stays as it is. Red with this side's own states and notes from after the
/// parting left in.
#[test]
fn what_a_crashed_game_had_is_worked_out_from_its_actions() {
    let mut t = two();
    let who = t.keys.key(1);
    let acts: Vec<&SignedEntry> = t.apart[1].iter().collect();
    let were = Returns::where_they_were(&t.mine.r, &who, Frame(APART), &acts, None);
    let first = |c: CellKey| (c, were.passed.times(&c).map(|s| s.from).min().expect("they were there"));
    let cells: BTreeMap<CellKey, Frame> = were.passed.cells().map(first).collect();
    let mut entries = t.mine.source.entries.clone();
    entries.retain(|f, _| *f < Frame(APART));
    acts.iter().for_each(|e| entries.entry(e.entry.stamp).or_default().push((*e).clone()));
    let what =
        ToWorkOut { me: t.mine.me, apart: Frame(APART), until: Frame(MEET), cells, entries, ..ToWorkOut::default() };
    let before = t.mine.state(oid(LEFT));
    let mut small = Returns::alone(&t.mine.r, what).expect("a state from before");
    // Nobody is asked for anything.
    let there = (0..1_000).any(|_| small.run(64).expect("it goes") == Ran::There);
    assert!(there, "it never got there");

    let past = t.theirs.r.past().expect("notes and states");
    let theirs = &past.states[&Frame(MEET)].0;
    let made: Vec<ObjectId> = theirs.store().objects().filter(|x| !genesis(&t.keys).store().exists(*x)).collect();
    let things: Vec<ObjectId> = [LEFT, RIGHT, THEIRS].map(oid).into_iter().chain(made.iter().copied()).collect();
    let of = theirs.places();
    let cells: Vec<CellKey> = things.iter().filter_map(|x| of.cell(*x)).collect();
    let v = small.version(&cells).expect("a state");
    let world = v.state.world.downcast::<pe_world::WorldSnapshot>().expect("a world");
    let at = |x: &ObjectId| world.store().get::<Transform>(*x).copied();
    assert!(!made.is_empty() && v.state.physics.is_some());
    for x in &things {
        let (is, was) =
            (at(x).expect("it is in it"), theirs.store().get::<Transform>(*x).copied().expect("they had it"));
        // This machine never stepped the place where only they were, so it begins there with an older copy.
        match *x == oid(THEIRS) {
            true => assert!((0..3).all(|a| (is.pos[a] - was.pos[a]).abs() < 0.001), "{x:?}: {is:?}, not {was:?}"),
            false => assert_eq!(is, was, "{x:?}"),
        }
    }
    assert_eq!((at(&oid(MINE)), v.removed), (None, vec![]));
    assert_eq!(t.mine.state(oid(LEFT)), before);

    // And what is here: its own push, and nothing of theirs.
    let v = Returns::version(&mut t.mine.r, &cells, Frame(APART)).expect("a state");
    let world = v.state.world.downcast::<pe_world::WorldSnapshot>().expect("a world");
    let at = |x: &ObjectId| world.store().get::<Transform>(*x).copied();
    assert_eq!(at(&oid(LEFT)), t.mine.world().store().get::<Transform>(oid(LEFT)).copied());
    assert!(made.iter().all(|x| at(x).is_none()));
}

/// Something that lies far from both.
const FAR: u128 = 60;

/// (`far_e6`, @world-model, @chunks-reviewer) The second player did something far from everybody by edits, `how`, and their notes nobody gives. The places are in the plan all the same, and once the return is in
/// all is there as with a machine that had everything all the time, with the marks of what happened to it. They never were there, so nothing says that they were present.
fn far_away_without_notes(how: &str, did: impl Fn(&mut EntryBuilder) -> Vec<SignedEntry>, lies: &[f64]) {
    let mut t = two_in(
        |w, k| {
            for (n, x) in [(0, 300.0), (1, 310.0)] {
                let id = oid(FAR + n);
                w.create(id, None, k, GENESIS).expect("made");
                w.insert(id, Transform::at(pos(x, 0.25))).expect("placed");
                w.insert(id, RigidBody { density: MASS / 0.125, ..RigidBody::default() }).expect("a body");
                let shape = Collider { kind: shape_kind::BOX, size: [0.25; 3], ..Collider::default() };
                w.insert(id, shape).expect("a shape");
            }
        },
        |by_a, by_b| {
            let [mine, mut theirs] = what_both_do(by_a, by_b);
            theirs.extend(did(by_b));
            [mine, theirs]
        },
    );
    let who = t.keys.key(1);
    let level = t.truth.world().places().cell(oid(FAR)).expect("it lies there").level;
    let far: BTreeSet<CellKey> = lies.iter().map(|x| pos(*x, 0.25).cell(level).expect("in range")).collect();
    let acts: Vec<&SignedEntry> = t.apart[1].iter().collect();
    let were = Returns::where_they_were(&t.mine.r, &who, Frame(APART), &acts, None);
    let were = Returns::did_far_away(&t.mine.r, &who, Frame(APART), &acts, were);
    let there = |c: &CellKey| were.passed.holds(c) || were.present.iter().any(|(k, _)| k == c);
    assert!(!far.iter().any(there), "{how}: they were never there");
    let notes = [t.mine.noted(), were];
    let named = sort(Frame(APART), STRIP, [&notes[0], &notes[1]]);
    let again: Vec<Option<bool>> = far.iter().map(|c| Some(matches!(named.get(c)?, Verdict::Again { .. }))).collect();
    assert_eq!(again, vec![Some(true); far.len()], "{how}: in no plan");
    goes_in(&mut t, &notes, Is::Again, false);
    let f = t.mine.r.frame().0 + 60;
    t.mine.to(f);
    t.truth.to(f);
    let of = |m: &Machine| -> BTreeMap<ObjectId, _> {
        let w = m.world();
        let cells: Vec<_> = far.iter().map(|c| (*c, false)).collect();
        let is = |x: ObjectId| (w.store().get::<Transform>(x).copied(), w.trace_of(x));
        w.things_in(&cells).into_iter().map(|x| (x, is(x))).collect()
    };
    assert_eq!(of(&t.mine), of(&t.truth), "{how}");
    assert!(far.iter().all(|c| !t.mine.world().open().cells.contains_key(c)), "{how}: a guess");
}

/// (@chunks-reviewer) The second player did `did`, with a range of a cell on each side, and gives no notes: only that they were there is known, by their signed actions, and what they may have done something in. Once the
/// return is in, and what counts as theirs has come from them, all that only they were near is as on their machine, to the last bit, wherever it is by then, and the rest as on one that had everything. That one is the first
/// player's as well, and steps nothing where only the second one is. `more`: what else is in the world. `empty`: a place that `did_in` doesn't name, though something came into it. `ranges`: from when on they have one. As they part, both still have all of it as it is if
/// that is then, and what falls goes on falling. What stands still for the first one before that goes on only once somebody comes there, a known limit.
fn without_notes(
    how: &str,
    more: impl Fn(&mut World, MemberKey),
    did: impl Fn(&mut EntryBuilder) -> Vec<SignedEntry>,
    empty: Option<f64>,
    ranges: u64,
) {
    let mut t = two_parted(
        ([APART; 2], Noticed { ranges, ..Noticed::soon() }),
        [None; 2],
        |w, k| {
            // One hangs in the air where only the second player is, so it falls, and one lies far from both.
            for (n, x, y) in [(0, 150.0, 28.0), (1, 290.0, 0.25)] {
                crate_in(w, k, oid(FAR + n), pos(x, y));
            }
            more(w, k);
        },
        |by_a, by_b| {
            let [mine, _] = what_both_do(by_a, by_b);
            [mine, did(by_b)]
        },
    );
    let who = t.keys.key(1);
    let acts: Vec<&SignedEntry> = t.apart[1].iter().collect();
    let were = Returns::where_they_were(&t.mine.r, &who, Frame(APART), &acts, None);
    let were = Returns::did_far_away(&t.mine.r, &who, Frame(APART), &acts, were);
    if let Some(x) = empty {
        let level = t.truth.world().places().cell(oid(THEIRS)).expect("it lies there").level;
        let cell = pos(x, 0.25).cell(level).expect("in range");
        assert!(!were.went_on().contains(&cell), "{how}: it tests nothing, the place is named");
    }
    let notes = [t.mine.noted(), were];
    goes_in(&mut t, &notes, Is::AllAgain, false);
    // As the game does with what is on its way.
    let theirs: BTreeSet<CellKey> = {
        let here = t.theirs.world().here();
        t.mine.world().here().coming().iter().filter(|c| here.has(c)).copied().collect()
    };
    comes(&mut t, &theirs, false);
    let f = t.mine.r.frame().0 + 60;
    [&mut t.mine, &mut t.theirs, &mut t.truth].into_iter().for_each(|m| m.to(f));
    // What the first one was near, or nobody.
    let both = [1, LEFT, RIGHT, MINE, FAR + 1].map(oid);
    let there = t.theirs.world();
    let of: Vec<ObjectId> = there.store().objects().collect();
    assert!(of.len() > both.len());
    for x in of {
        if ranges < APART && x == oid(FAR) {
            continue;
        }
        // Where they jumped to, a place is woken beside the game, which these machines don't do.
        if there.places().cell(x).is_some_and(|c| !there.here().has(&c)) {
            continue;
        }
        let right = if both.contains(&x) { &t.truth } else { &t.theirs };
        assert_eq!(t.mine.state(x), right.state(x), "{how}: {x:?}");
    }
    let extra: Vec<ObjectId> = t.mine.world().store().objects().filter(|x| !there.store().exists(*x)).collect();
    assert_eq!(extra, [], "{how}");
    let left: Vec<_> = t.mine.world().open().cells.keys().copied().collect();
    assert!(left.is_empty(), "{how}: guesses at {left:?}");
}

/// A crate of half a metre.
fn crate_in(w: &mut World, k: MemberKey, id: ObjectId, at: Pos) {
    w.create(id, None, k, GENESIS).expect("made");
    w.insert(id, Transform::at(at)).expect("placed");
    w.insert(id, RigidBody { density: MASS / 0.125, ..RigidBody::default() }).expect("a body");
    let shape = Collider { kind: shape_kind::BOX, size: [0.25; 3], ..Collider::default() };
    w.insert(id, shape).expect("a shape");
}

/// Red with what they were near taken for all that they did: what fell stays in the air.
#[test]
fn whoever_gives_no_notes_counts_with_all_that_came_of_it() {
    without_notes("only stood there, and something fell", |_, _| (), |_| Vec::new(), None, APART);
    without_notes("made something in an empty place", |_, _| (), |b| vec![makes_at(b, 130, 110.0)], None, APART);
    let goes = |b: &mut EntryBuilder| {
        let centres = Centres::of(pos(280.0, 1.0), ORDINARY).expect("a place");
        let there = input(b, 70, &Input::Present { centres, jumps: true, angle: None });
        vec![there, makes_at(b, 130, 270.0)]
    };
    without_notes("went far away and made something there", |_, _| (), goes, None, APART);
}

/// (@chunks-reviewer, @engine-architect) Something of theirs comes from a place in which only they were into one where both were: thrown, or by itself, falling onto a slope as the two part and sliding down. Nobody
/// names the place that it came to. It is there because the first place is worked out and not fetched, so whoever does it follows what leaves it. Red with it fetched ([`Is::Again`]): what was thrown there is nowhere.
#[test]
fn what_left_the_place_of_whoever_gives_no_notes_is_where_it_went() {
    let throws = |b: &mut EntryBuilder| vec![push(b, 130, THEIRS, [-20.0, 5.0, 0.0])];
    without_notes("threw something into an empty place", |_, _| (), throws, Some(112.0), APART - 2);
    let slope = |w: &mut World, k: MemberKey| {
        let id = oid(FAR + 2);
        w.create(id, None, k, GENESIS).expect("made");
        let (sin, cos) = std::f32::consts::FRAC_PI_8.sin_cos();
        w.insert(id, Transform { rot: [0.0, 0.0, sin, cos], ..Transform::at(pos(130.0, 2.5)) }).expect("placed");
        w.insert(id, RigidBody::STATIC_DEFAULT).expect("a body");
        let shape = Collider { kind: shape_kind::BOX, size: [3.0, 0.1, 2.0], ..Collider::default() };
        w.insert(id, shape).expect("a shape");
        crate_in(w, k, oid(FAR + 3), pos(130.0, 28.0));
    };
    without_notes("something slid over by itself", slope, |_| Vec::new(), Some(112.0), APART);
}

/// A crate hangs in the air where time has stood still since before the two parted. The second player walks up to it while they are apart, so it falls, and gives no notes: its place is named, though nothing
/// moved there as they parted, no action names it, and the replay follows nothing there. The same where no mark says that time stands. For what was made where nobody ever was: `scripts_stand.rs` of pe-replica. What rested
/// isn't named. How it lies then isn't looked at here: such a place is woken beside the game, which these machines don't do. Red without the places in which something goes on, and with all that lies in their range.
#[test]
fn what_hung_where_time_stood_still_is_named_though_whoever_came_gives_no_notes() {
    // With a mark that says that time stands there, and without one.
    [true, false].into_iter().for_each(hung_is_named);
}

/// One hangs in the air far from both, and one rests where both are, and not near where they came in.
fn hangs_and_rests(w: &mut World, k: MemberKey) {
    for (n, x, y) in [(10, 300.0, 28.0), (11, 110.0, 0.25)] {
        crate_in(w, k, oid(FAR + n), pos(x, y));
    }
}

/// The first player has a range, and whoever gives no notes was everywhere: what hung in the air far from the first one, whose machine only has it as it was, fell for them. Red with only their range looked at, which they have none of.
#[test]
fn what_went_on_far_away_counts_for_whoever_was_everywhere_and_gives_no_notes() {
    let hung = oid(FAR + 10);
    let t = two_in(
        |w, k| {
            hangs_and_rests(w, k);
        },
        what_both_do,
    );
    let were = Noted { everywhere: vec![Span::new(Frame(APART), None)], ..Noted::default() };
    let did = Returns::did_far_away(&t.mine.r, &t.keys.key(1), Frame(APART), &[], were);
    let world = t.mine.world();
    let named = [hung, oid(FAR + 11)].map(|x| did.went_on().contains(&world.places().cell(x).expect("a place")));
    assert_eq!(named, [true, false], "{:?}", did.guessed);
}

fn hung_is_named(was_left: bool) {
    let hung = oid(FAR + 10);
    let arrives = |b: &mut EntryBuilder| {
        let centres = Centres::of(pos(300.0, 1.0), ORDINARY).expect("a place");
        vec![input(b, 130, &Input::Present { centres, jumps: true, angle: None })]
    };
    let t = two_in(
        |w, k| {
            hangs_and_rests(w, k);
            if was_left {
                let cell = w.places().cell(hung).expect("it lies there");
                w.stands_from(&[cell], 0);
            }
        },
        |by_a, by_b| {
            let [mine, _] = what_both_do(by_a, by_b);
            [mine, arrives(by_b)]
        },
    );
    let lies = |m: &Machine| m.world().store().world_transform(hung).expect("it is there").pos;
    // Until both signed where they are, everybody was everywhere, and it fell for a frame or two.
    assert!((lies(&t.mine) - pos(300.0, 28.0)).length() < 0.1, "it hangs for the first one: {:?}", lies(&t.mine));
    let who = t.keys.key(1);
    let acts: Vec<&SignedEntry> = t.apart[1].iter().collect();
    let were = Returns::where_they_were(&t.mine.r, &who, Frame(APART), &acts, None);
    let were = Returns::did_far_away(&t.mine.r, &who, Frame(APART), &acts, were);
    let places = t.mine.world();
    let of = |x: ObjectId| places.places().cell(x).expect("it lies there");
    let named = [hung, oid(FAR + 11)].map(|x| were.went_on().contains(&of(x)));
    assert_eq!(named, [true, false], "{was_left}: the one that hung, and not the one that rested");
}

fn far_edit(b: &mut EntryBuilder, f: u64, op: impl Fn(Target) -> Op) -> SignedEntry {
    edit(b, f, op(Target::Existing(oid(FAR))))
}

/// What the first op of this edit made.
fn made_by(e: &SignedEntry) -> ObjectId {
    ObjectId::created(e.entry.line, e.entry.author, e.entry.chain, e.entry.seq, 0)
}

fn far_to(x: f64) -> impl Fn(Target) -> Op {
    move |id| Op::SetRow { id, row: Row::of(&Transform::at(pos(x, 0.25))) }
}

/// Red without what somebody's actions did elsewhere among where they were: the box stays where it was.
#[test]
fn an_edit_from_afar_counts_though_nobody_noted_it() {
    let moves = |b: &mut EntryBuilder| vec![far_edit(b, 130, far_to(302.0))];
    far_away_without_notes("moved within its place", moves, &[300.0]);
    let moves = |b: &mut EntryBuilder| vec![far_edit(b, 130, far_to(302.0)), far_edit(b, 140, far_to(330.0))];
    far_away_without_notes("moved to another place", moves, &[300.0, 330.0]);
    let goes = |b: &mut EntryBuilder| vec![far_edit(b, 130, |id| Op::Delete { id })];
    far_away_without_notes("deleted", goes, &[300.0]);
    // Each is about what the one before it did.
    let moves = |b: &mut EntryBuilder| {
        [(130, 330.0), (140, 370.0), (150, 410.0)].map(|(f, x)| far_edit(b, f, far_to(x))).to_vec()
    };
    far_away_without_notes("moved on and on", moves, &[300.0, 330.0, 370.0, 410.0]);
    let pushes = |b: &mut EntryBuilder| vec![push(b, 130, FAR, [0.0, 0.0, 3.0])];
    far_away_without_notes("pushed", pushes, &[300.0]);
}

/// Red without what somebody's actions did elsewhere among where they were: what they made isn't there.
#[test]
fn what_somebody_made_far_away_is_there_though_nobody_noted_it() {
    far_away_without_notes("made", |b| vec![makes_at(b, 130, 420.0)], &[420.0]);
    let twice = |b: &mut EntryBuilder| {
        let made = makes_at(b, 130, 420.0);
        let id = Target::Existing(made_by(&made));
        let to = |x: f64| Row::of(&Transform::at(pos(x, 3.0)));
        let moved = edit(b, 140, Op::SetRow { id, row: to(460.0) });
        let copy = |b: &mut EntryBuilder| {
            let of = pe_world::edit::copied_mark(&[made_by(&made)]);
            let copy = Op::Copy { source: id, new: 0, parent: Target::Root, index: None, size: 1, of };
            edits(b, 150, vec![copy, Op::SetRow { id: Target::New(0), row: to(500.0) }])
        };
        let copied = copy(b);
        vec![made, moved, copied, edit(b, 160, Op::Delete { id })]
    };
    far_away_without_notes("made, moved, copied and deleted", twice, &[420.0, 460.0, 500.0]);
    let copies = |b: &mut EntryBuilder| {
        let of = pe_world::edit::copied_mark(&[oid(FAR)]);
        let copy =
            Op::Copy { source: Target::Existing(oid(FAR)), new: 0, parent: Target::Root, index: None, size: 1, of };
        let to = Op::SetRow { id: Target::New(0), row: Row::of(&Transform::at(pos(450.0, 0.25))) };
        vec![edits(b, 130, vec![copy, to])]
    };
    far_away_without_notes("copied", copies, &[450.0]);
}

/// (@chunks-reviewer) One of those without notes moves what another one made, twice. Both places it went to are named, though the state from before knows nothing of it. Red with only their own actions looked at.
#[test]
fn what_somebody_did_to_what_another_one_made_counts_though_nobody_noted_it() {
    let t = two_who(|by_a, by_b| {
        let made = makes_at(by_a, 130, 420.0);
        let id = made_by(&made);
        let to = |x: f64| Op::SetRow { id: Target::Existing(id), row: Row::of(&Transform::at(pos(x, 3.0))) };
        [vec![made], vec![edit(by_b, 140, to(460.0)), edit(by_b, 150, to(500.0))]]
    });
    let who = t.keys.key(1);
    let level = t.truth.world().places().cell(made_by(&t.apart[0][0])).expect("it lies there").level;
    let named = |acts: &[&SignedEntry]| -> Vec<bool> {
        let were = Returns::where_they_were(&t.mine.r, &who, Frame(APART), acts, None);
        let did = Returns::did_far_away(&t.mine.r, &who, Frame(APART), acts, were);
        let at = |x: f64| pos(x, 3.0).cell(level).expect("in range");
        [420.0, 460.0, 500.0].map(|x| did.happened.iter().any(|(c, ..)| *c == at(x))).to_vec()
    };
    let all: Vec<&SignedEntry> = t.apart.iter().flatten().collect();
    assert_eq!(named(&all), [true; 3]);
    let own: Vec<&SignedEntry> = t.apart[1].iter().collect();
    assert_eq!(named(&own), [false; 3], "it tests nothing");
}

/// (@chunks-reviewer) One of those without notes has stamped edits and places of theirs for the last frames there are, as only a changed game does. It never happens and nothing of it is named; what they did besides is, as without it.
/// Red with it counted: there is no frame after the last one, and the game of whoever is asked stops. Red if only that is put right: then they are said to be where they never were.
#[test]
fn an_edit_for_the_last_frame_there_is_stops_nobody() {
    let mut wild = Vec::new();
    let t = two_who(|_, by_b| {
        let jumps = |x| Input::Present {
            centres: Centres::of(pos(x, 1.0), ORDINARY).expect("a place"),
            jumps: true,
            angle: None,
        };
        let (ordinary, place) = (makes_at(by_b, 130, 420.0), input(by_b, 140, &jumps(500.0)));
        wild = [u64::MAX / 2, u64::MAX - 1, u64::MAX].map(|f| makes_at(by_b, f, 460.0)).to_vec();
        // And that they jump somewhere else then, twice.
        wild.extend([(1, 700.0), (0, 900.0)].map(|(n, x)| input(by_b, u64::MAX - n, &jumps(x))));
        [vec![], vec![ordinary, place]]
    });
    let who = t.keys.key(1);
    let named = |acts: &[&SignedEntry]| {
        let were = Returns::where_they_were(&t.mine.r, &who, Frame(APART), acts, None);
        Returns::did_far_away(&t.mine.r, &who, Frame(APART), acts, were)
    };
    let own: Vec<&SignedEntry> = t.apart[1].iter().collect();
    let all: Vec<&SignedEntry> = own.iter().copied().chain(&wild).collect();
    let (with, without) = (named(&all), named(&own));
    assert_eq!(format!("{with:?}"), format!("{without:?}"));
    let made = made_by(own[0]);
    assert!(with.aimed.iter().any(|(x, ..)| *x == made) && !with.happened.is_empty(), "the ordinary one is named");
}

/// Somebody's game crashed while they stood still, and nobody heard anything of theirs since the parting. The others know by now that time
/// ended there because of them. They were where they had signed to be all the same. Red if that goes by whom time still runs for: then
/// they were nowhere, and nothing of theirs is worked out.
#[test]
fn whoever_did_nothing_more_was_where_they_stood() {
    let t = two_who(|by_a, by_b| {
        // They were taken out only once they had been silent for a while: of somebody who isn't there any more nobody says that they fell silent.
        let who = TestKeys::new(7, 2).key(1);
        let left = by_b.next(Class::Protocol, Frame(110), Bytes::from_static(pe_seams::LEAVE));
        let gone = pe_world::presence::Gone {
            who,
            began: Frame(110),
            fits: Frame(APART - 1),
            statement: 1,
            settled: Frame(APART - 1),
            // Not their leaving: whoever names that left in order, and was there until then.
            last: (Frame(2), 1, pe_core::EntryRef(pe_core::Hash([1; 32]))),
            reckons_with: Vec::new(),
            silent: Vec::new(),
            word: Default::default(),
            late: None,
        };
        [vec![left, input(by_a, 115, &Input::Gone(gone))], vec![]]
    });
    let who = t.keys.key(1);
    let world = t.mine.world();
    assert_eq!(world.ends().end(&who, Frame(110)), Some(Frame(APART - 1)));
    assert!(world.presences().range(&who).is_none(), "no time runs because of them");
    let were = Returns::where_they_were(&t.mine.r, &who, Frame(APART), &[], None);
    let stood = world.places().cell(oid(THEIRS)).expect("it lies where only they were");
    let since: Vec<_> = were.passed.times(&stood).map(|s| (s.from, s.to)).collect();
    assert_eq!(since, [(Frame(APART), None)]);
    // And it counts as theirs, since something lies there.
    let did = Returns::did_far_away(&t.mine.r, &who, Frame(APART), &[], were);
    assert!(did.happened.iter().any(|(c, ..)| *c == stood) && did.gives(&stood));
}

/// A third player is still away while the two are put together. When they come back they need the time since their parting as both made it: the states
/// kept on the way have what was worked out in them, to the bit, and the notes name what the two did, each action once. Red with
/// this side's own states left as they were, and with what comes in only later taken out of earlier ones.
#[test]
fn the_time_before_is_both_sides_too_while_somebody_else_is_away() {
    let mut t = two();
    // It writes down all from then on, as it would with somebody else away.
    t.truth.r.used_since(Some(Frame(APART)));
    // That begins with frames that are stepped again.
    for f in NOW + 1..NOW + 200 {
        t.truth.to(f);
        t.mine.to(f);
    }
    let at = |m: &Machine, f: Frame, x: u128| {
        let past = m.r.past()?;
        Some(past.states.get(&f)?.0.store().get::<Transform>(oid(x)).copied())
    };
    let frames: Vec<Frame> = (APART..MEET).map(Frame).filter(|f| at(&t.truth, *f, LEFT).is_some()).collect();
    let other = |m: &Machine| frames.iter().filter(|f| at(m, **f, LEFT) != at(&t.truth, **f, LEFT)).count();
    assert!(frames.len() >= 3 && other(&t.mine) > 0, "the two went apart: {frames:?}");

    let (mut again, fetch, _) = small(&t);
    let own = t.mine.r.past().expect("notes and states");
    let joins = t.mine.r.to_join(Frame(MEET), &t.mine.source).expect("a state from before").keeping(own);
    let joined = joins.run(&mut again, &fetch, &BTreeSet::new()).expect("they go together");
    t.apart[1].iter().for_each(|e| t.mine.source.add(e));
    t.mine.source.changed = Some(Frame(MEET));
    let heads = t.mine.source.heads(Frame(MEET));
    let root = t.mine.r.go_on_joined(joined, &[], heads, &t.mine.source).expect("it is under way");
    let now = t.mine.r.frame().0;
    let is_in = (now + 1..now + 600).any(|f| {
        t.mine.to(f);
        t.mine.r.has_joined(root) == Some(true)
    });
    assert!(is_in, "it never came in: {:?}", t.mine.r.reruns());
    // It has its history for sure once nothing is stepped again any more.
    let now = t.mine.r.frame().0;
    let sure = (now..now + 300).any(|f| {
        t.mine.to(f);
        t.mine.r.past().is_some()
    });
    assert!(sure, "something is stepped again for good");
    t.truth.to(t.mine.r.frame().0);

    let mut kept = 0;
    for f in frames.iter().copied() {
        let Some(left) = at(&t.mine, f, LEFT) else { continue };
        kept += 1;
        assert_eq!(Some(left), at(&t.truth, f, LEFT), "at {f:?}");
        assert_eq!(at(&t.mine, f, RIGHT), at(&t.truth, f, RIGHT), "at {f:?}");
        assert_eq!(at(&t.mine, f, MINE), at(&t.truth, f, MINE), "at {f:?}");
    }
    // Further and further apart by now, but the one at the parting stays.
    assert!(kept >= 2 && at(&t.mine, Frame(APART), LEFT).is_some(), "{kept} of {}", frames.len());
    let of = |m: &Machine| m.r.noted(Frame(APART), &[t.mine.me, t.keys.key(1)].into()).expect("written down");
    let (mine, truth) = (of(&t.mine).as_sent().expect("in range"), of(&t.truth).as_sent().expect("in range"));
    let missing: Vec<_> =
        truth.happened.iter().filter(|h| !fetch.contains(&h.0) && !mine.happened.contains(h)).collect();
    assert!(!truth.happened.is_empty() && missing.is_empty(), "{missing:?}");
}

/// (Batch 664's games, @diverge-eng) The states kept on the way go into this side's own ones while a third player is away, and the third one's return begins with one of them. Each names only such places as
/// here with all in them of which that is so. Red with a place counted from the frame it begins at: the state of that frame was kept before anything came into it, and all that lay in ten thousand
/// places was taken out of it, the floor too.
#[test]
fn a_state_kept_on_the_way_has_all_that_lies_in_the_places_it_names() {
    let mut t = two();
    t.truth.r.used_since(Some(Frame(APART)));
    for f in NOW + 1..NOW + 100 {
        t.truth.to(f);
        t.mine.to(f);
    }
    let (again, _, named) = small(&t);
    let truth = t.truth.r.past().expect("notes and states");
    let (mut looked, mut some) = (0, false);
    for (worked, _) in again.on_the_way().expect("states") {
        let Some((all, _)) = truth.states.get(&worked.arrival.at) else { continue };
        let cells: Vec<(CellKey, bool)> = worked.arrival.cells.iter().map(|(c, _)| (*c, false)).collect();
        assert!(cells.iter().all(|(c, _)| named.contains(c)));
        let (has, lie) = (worked.arrival.world.things_in(&cells), all.things_in(&cells));
        assert_eq!(has, lie, "at {:?}", worked.arrival.at);
        looked += 1;
        some |= !has.is_empty();
    }
    assert!(looked >= 2 && some, "it tests nothing: {looked}");
}

/// The first one removes a box that the second one, alone, pushes a moment later. Together that push does nothing: one of the second one's actions is
/// lost, and it is told to them alone. What both still do isn't counted, nor what the small world had nothing to do with. Red with the
/// actions counted that the other side has nothing of, and with everybody's counted.
#[test]
fn what_doesn_t_count_any_more_is_counted_for_whose_it_is() {
    let t = two_who(|by_a, by_b| {
        let ops = vec![Op::Delete { id: Target::Existing(oid(LEFT)) }];
        let gone = Transaction {
            inline: vec![],
            actor: Actor::Person,
            label: None,
            preconditions: vec![],
            ops,
            blobs: vec![],
        };
        let gone = by_a.next(Class::Edit, Frame(80), Bytes::from(gone.encode()));
        let pushes = |b: &mut EntryBuilder, f, id| push(b, f, id, [0.0, 0.0, 2.0]);
        let a = vec![gone, pushes(by_a, 82, RIGHT), pushes(by_a, 90, MINE)];
        [a, vec![pushes(by_b, 84, LEFT), pushes(by_b, 86, RIGHT), pushes(by_b, 110, THEIRS)]]
    });
    let (again, _, named) = small(&t);
    assert!(!named.is_empty(), "both did something in one place");
    let own = [&t.mine, &t.theirs].map(|m| m.r.past().expect("notes and states"));
    assert_eq!([again.lost(&own[0], t.mine.me), again.lost(&own[1], t.keys.key(1))], [0, 1]);
}

/// Both push a box in one place, and with both pushes it slides on into the next, where it was on neither side. The first one has gone on by then and is
/// only in that next place. The small world names the way it took, so they hear of it; and once they have worked the first place out too, the box
/// lies where it does for somebody who had everything all along. Red with only the frame's own places named, and with nothing
/// worked out where the player isn't.
#[test]
fn a_box_that_slides_on_into_the_next_place_is_there_for_whoever_has_only_that() {
    // It stops 7 m before the border with one push, or the next place would be worked out from the start, and behind it with both.
    let slides = 50;
    let more = |w: &mut World, k| {
        crate_at(w, slides, None, k, 85.0);
        let at = pos(85.0, 0.25).checked_add(Offset([0.0, 0.0, 6.0])).expect("in range");
        w.insert(oid(slides), Transform::at(at)).expect("clear of the others");
        let free =
            RigidBody { linear_damping: 0.0, angular_damping: 0.0, rolling_resistance: 0.0, ..RigidBody::default() };
        w.insert(oid(slides), RigidBody { density: MASS / 0.125, ..free }).expect("a body");
    };
    let mut t = two_in(more, |by_a, by_b| {
        let goes = Input::Present {
            centres: Centres::of(pos(150.0, 1.0), ORDINARY).expect("a place"),
            jumps: true,
            angle: None,
        };
        let a = vec![push(by_a, 80, slides, [6.4, 0.0, 0.0]), input(by_a, 180, &goes)];
        [a, vec![push(by_b, 84, slides, [6.4, 0.0, 0.0])]]
    });
    let cell = |m: &Machine| m.world().places().cell(oid(slides)).expect("it lies somewhere");
    let (own, other, both) = (cell(&t.mine), cell(&t.theirs), cell(&t.truth));
    assert!(own == other && own != both, "only with both pushes it slides on: {own:?}, {other:?}, {both:?}");
    let here = t.mine.world().presences();
    assert!(here.has(&t.mine.me, &both) && !here.has(&t.mine.me, &own), "the first one has only the next place");

    let (again, _, named) = small(&t);
    assert!(named.contains(&own) && !named.contains(&both), "{own:?} and not {both:?}");
    let ways = again.went();
    assert!(ways.iter().any(|way| way.contains(&own) && way.contains(&both)), "from {own:?} to {both:?}");
    drop(again);

    join(&mut t);
    assert_eq!(t.mine.state(oid(slides)), t.truth.state(oid(slides)));
}

/// (@engine-architect, @chunks-reviewer) The first one deletes a group of which one box lies where only the second one is, who pushes it afterwards. The
/// first one may not even know of that box. It comes by itself, so it is let go. Its place is worked out with both, and there it hangs
/// on nothing, as for somebody who had everything all along. Red with nothing noted of what a box hangs on, and with only what the
/// first one saw change looked at.
#[test]
#[ignore = "the old way: somebody may lack a part of the domain (tag regions-parts/all)"]
fn what_hangs_on_something_that_was_deleted_elsewhere_is_let_go() {
    let_go_with_its_group(|by_b| push(by_b, 110, 32, [0.0, 0.0, 3.0]));
}

/// (@chunks-reviewer) The same if the second one takes the box off the group afterwards, so in the end it hangs on nothing on either side.
/// Red with only that looked at which hangs there in the end.
#[test]
#[ignore = "the old way: somebody may lack a part of the domain (tag regions-parts/all)"]
fn what_was_taken_off_something_that_was_deleted_elsewhere_was_let_go_before() {
    let off = Op::Reparent { id: Target::Existing(oid(32)), parent: Target::Root, index: None, keep_world: true };
    let_go_with_its_group(|by_b| edit(by_b, 110, off));
}

fn let_go_with_its_group(then: impl FnOnce(&mut EntryBuilder) -> SignedEntry) {
    let (group, near, far) = (oid(30), oid(31), oid(32));
    let t = two_in(
        |w, k| {
            w.create(group, None, k, GENESIS).expect("made");
            for (id, x) in [(near, 40.0), (far, 150.0)] {
                w.create(id, Some(group), k, GENESIS).expect("made");
                w.insert(id, Transform::at(pos(x, 0.25))).expect("placed");
                w.insert(id, RigidBody { density: MASS / 0.125, ..RigidBody::default() }).expect("a body");
                let box_ = Collider { kind: shape_kind::BOX, size: [0.25; 3], ..Collider::default() };
                w.insert(id, box_).expect("a shape");
            }
        },
        |by_a, by_b| {
            let gone = edit(by_a, 80, Op::Delete { id: Target::Existing(group) });
            [vec![gone], vec![then(by_b)]]
        },
    );
    let cell = t.theirs.world().places().cell(far).expect("it is still there");
    let of = |w: &World| {
        let s = w.store();
        (s.exists(group), s.exists(far).then(|| (s.parent(far), s.get::<Transform>(far).copied())))
    };
    let truth = of(t.truth.world());
    assert!(matches!(truth, (false, Some((None, Some(_))))), "the group went, and the box is let go: {truth:?}");
    let (mut again, _, named) = small(&t);
    assert!(named.contains(&cell), "{cell:?} isn't worked out");
    let w = again.replica().world().world();
    assert!(w.here().has(&cell));
    assert_eq!(of(w), truth);
    assert!(again.worked().is_ok(), "nothing of it is a guess");
}

/// An admin's `Clear` takes what a guest made away wherever it is, also where only the guest is, whom the admin doesn't hear. So the place is
/// worked out with both. Red with the action noted by what it did where the admin is.
#[test]
fn what_an_admin_clears_goes_where_only_the_guest_was_too() {
    let maker = TestKeys::new(7, 2).key(1);
    let t = two_who(|by_a, by_b| [vec![input(by_a, 130, &Input::Clear { maker })], vec![makes_at(by_b, 110, 150.0)]]);
    let made = |m: &Machine| -> Vec<ObjectId> {
        let w = m.world();
        w.store().objects().filter(|x| w.store().node(*x).creator == maker && w.places().cell(*x).is_some()).collect()
    };
    let (left, none) = (made(&t.theirs), made(&t.truth));
    let [thing] = left[..] else { panic!("{left:?}") };
    assert_eq!(none, []);
    let cell = t.theirs.world().places().cell(thing).expect("it lies there");
    let (again, _, named) = small(&t);
    assert!(named.contains(&cell), "{cell:?} of {named:?}");
    assert!(!again.replica().world().world().store().exists(thing));
}

/// (@chunks-reviewer) The same where the guest had made something at the admin's place as well, which the `Clear` took. What the guest made
/// where both are is still falling when it comes, and the admin doesn't know of it: it goes all the same. Red where an action that did
/// something elsewhere isn't stepped in the small world.
#[test]
fn a_clear_that_took_something_elsewhere_counts_where_both_are_too() {
    let maker = TestKeys::new(7, 2).key(1);
    let at_mine = oid(40);
    let t = two_in(
        |w, _| {
            w.create(at_mine, None, maker, GENESIS).expect("made");
            w.insert(at_mine, Transform::at(pos(40.0, 3.0))).expect("placed");
        },
        |by_a, by_b| {
            let box_ = Collider { kind: shape_kind::BOX, size: [0.25; 3], ..Collider::default() };
            let body = RigidBody { density: MASS / 0.125, ..RigidBody::default() };
            let rows = vec![Row::of(&Transform::at(pos(100.0, 6.0))), Row::of(&body), Row::of(&box_)];
            let falls = edit(by_b, 115, Op::Create { new: 0, parent: Target::Root, index: None, rows });
            [vec![input(by_a, 130, &Input::Clear { maker })], vec![falls]]
        },
    );
    let made = |w: &World| -> Vec<ObjectId> {
        w.store().objects().filter(|x| w.store().node(*x).creator == maker && w.places().cell(*x).is_some()).collect()
    };
    assert!(!t.mine.world().store().exists(at_mine), "the admin's side took what it had");
    assert_eq!(made(t.truth.world()), []);
    let left = made(t.theirs.world());
    let [falls] = left.iter().filter(|x| **x != at_mine).copied().collect::<Vec<_>>()[..] else { panic!("{left:?}") };
    let cell = t.theirs.world().places().cell(falls).expect("it lies there");
    let (again, _, named) = small(&t);
    assert!(named.contains(&cell), "{cell:?} of {named:?}");
    assert!(!again.replica().world().world().store().exists(falls));
}

/// The guest made what `more` says before the parting, and the admin, who is alone, clears it all away, while both do something in the same place.
fn cleared(more: impl FnOnce(&mut World, MemberKey, MemberKey)) -> Two {
    let maker = TestKeys::new(7, 2).key(1);
    two_in(
        |w, admin| more(w, admin, maker),
        |by_a, by_b| {
            let clear = input(by_a, 130, &Input::Clear { maker });
            [vec![push(by_a, 80, LEFT, [2.0, 0.0, 0.0]), clear], vec![push(by_b, 84, RIGHT, [-2.0, 0.0, 0.0])]]
        },
    )
}

/// A crate of `maker`'s below `above`.
fn crate_at(w: &mut World, id: u128, above: Option<u128>, maker: MemberKey, x: f64) {
    let id = oid(id);
    w.create(id, above.map(oid), maker, GENESIS).expect("made");
    w.insert(id, Transform::at(pos(x, 0.25))).expect("placed");
    w.insert(id, RigidBody { density: MASS / 0.125, ..RigidBody::default() }).expect("a body");
    w.insert(id, Collider { kind: shape_kind::BOX, size: [0.25; 3], ..Collider::default() }).expect("a shape");
}

/// (@chunks-reviewer) A guest's lamp has no body, and stands where both did something. What an admin clears it goes with, and that isn't a guess: the
/// small world says what came of it, and it goes in. Red where nobody is sure that nothing else hangs on a lamp.
#[test]
fn a_lamp_that_was_cleared_is_gone_where_both_were() {
    let lamp = oid(40);
    let mut t = cleared(|w, _, guest| {
        w.create(lamp, None, guest, GENESIS).expect("made");
        w.insert(lamp, Transform::at(pos(100.0, 2.0))).expect("placed");
        w.insert(lamp, Light { intensity: 1.0, range: 5.0, color: [1.0; 3], ..Light::default() }).expect("it shines");
    });
    let cell = t.theirs.world().places().cell(lamp).expect("the guest still has it");
    let (mut again, _, named) = small(&t);
    assert!(named.contains(&cell), "{cell:?} of {named:?}");
    assert!(!again.replica().world().world().store().exists(lamp));
    assert!(again.worked().is_ok(), "nothing of it is a guess");
    drop(again);
    join(&mut t);
    assert!(!t.mine.world().store().exists(lamp) && !t.truth.world().store().exists(lamp));
}

/// (@chunks-reviewer) A guest's group has no body and lies nowhere itself. One crate below it stands where both did something, the other one
/// where only the guest was. All of it is gone, as for somebody who had everything all along. Red with the `Clear` known only by what it did
/// where the admin was.
#[test]
#[ignore = "the old way: somebody may lack a part of the domain (tag regions-parts/all)"]
fn a_group_that_was_cleared_is_gone_with_what_hung_on_it_elsewhere() {
    let ids = [oid(40), oid(41), oid(42)];
    let t = cleared(|w, _, guest| {
        w.create(ids[0], None, guest, GENESIS).expect("made");
        crate_at(w, 41, Some(40), guest, 100.0);
        crate_at(w, 42, Some(40), guest, 150.0);
    });
    let there = |w: &World| ids.map(|x| w.store().exists(x));
    assert_eq!((there(t.theirs.world()), there(t.truth.world())), ([true; 3], [false; 3]));
    let cells = [ids[1], ids[2]].map(|x| t.theirs.world().places().cell(x).expect("it lies there"));
    let (mut again, _, named) = small(&t);
    assert!(cells[0] != cells[1] && cells.iter().all(|c| named.contains(c)), "{cells:?} of {named:?}");
    assert_eq!(there(again.replica().world().world()), [false; 3]);
    assert!(again.worked().is_ok(), "nothing of it is a guess");
}

/// (@chunks-reviewer, @world-model) The same, but something of the admin's hangs on the crate where only the guest was. That crate stays, since it can
/// move and takes along what hangs on it, and is let go, since its group is gone. The rest goes. Red with whatever hangs on a crate
/// left out of account.
#[test]
#[ignore = "the old way: somebody may lack a part of the domain (tag regions-parts/all)"]
fn a_crate_with_somebody_else_s_thing_on_it_stays_when_its_group_was_cleared() {
    let ids = [oid(40), oid(41), oid(42), oid(43)];
    let t = cleared(|w, admin, guest| {
        w.create(ids[0], None, guest, GENESIS).expect("made");
        crate_at(w, 41, Some(40), guest, 100.0);
        crate_at(w, 42, Some(40), guest, 150.0);
        w.create(ids[3], Some(ids[2]), admin, GENESIS).expect("made");
        w.insert(ids[3], Transform::at(Pos::ORIGIN)).expect("placed");
        w.insert(ids[3], Light { intensity: 1.0, range: 5.0, color: [1.0; 3], ..Light::default() }).expect("it shines");
    });
    let of = |w: &World| ids.map(|x| w.store().exists(x).then(|| w.store().parent(x)));
    assert_eq!(of(t.truth.world()), [None, None, Some(None), Some(Some(ids[2]))]);
    let (mut again, _, _) = small(&t);
    let w = again.replica().world().world();
    assert_eq!(of(w), of(t.truth.world()));
    let at = |w: &World| w.store().get::<Transform>(ids[2]).copied();
    assert_eq!(at(w), at(t.truth.world()), "it stands where it stood");
    assert!(again.worked().is_ok(), "nothing of it is a guess");
}

/// `edits` don't count after all, from frame `as_of` on, like those `before`: the places are worked out without them, and that goes into the
/// running world.
fn leaves_out(m: &mut Machine, edits: &[&SignedEntry], before: &[&SignedEntry], as_of: u64) {
    let of = |all: &[&SignedEntry]| -> BTreeSet<EntryRef> { all.iter().map(|e| e.id()).collect() };
    let first = edits.iter().map(|e| e.entry.stamp).min().expect("an edit");
    let left = m.r.left_by(&of(edits), first).expect("all is written down");
    let apart = left.cells.values().copied().min().expect("it did something");
    let from = m.r.kept_before(apart).expect("a state from before");
    let entries = m.source.entries.range(from..Frame(as_of)).map(|(f, all)| (*f, all.clone())).collect();
    let (me, until, cells, made) = (m.me, Frame(as_of), left.cells, left.made);
    let without = &of(edits) | &of(before);
    let what = ToWorkOut { me, apart, until, cells, made, without, entries, ..ToWorkOut::default() };
    let mut small = m.r.work_out(what).expect("a small world");
    assert_eq!(small.run(u64::MAX), Ok(Ran::There));
    let own = m.r.own_until(until, &m.source, true, false).expect("a state from before");
    let together = small.put_together(own, &BTreeSet::new(), &BTreeSet::new()).expect("they go together");
    let heads = m.source.heads(until);
    let root = m.r.go_on(&together, &[], None, heads, &m.source).expect("it is under way");
    let now = m.r.frame().0;
    let is_in = (now + 1..now + 600).any(|f| {
        m.to(f);
        m.r.is_in(root) == Some(true)
    });
    assert!(is_in, "it never came in: {:?}", m.r.reruns());
}

/// (@chunks-reviewer) A guest makes a house and later hangs a lamp in it, and something else by itself. The house doesn't count from one frame on,
/// and the lamp's edit from a later one. The first time the lamp goes too, so the second time there is nothing of it to take out any more.
/// Each time there is as much of the guest's as where neither ever was. Red with what was counted left as it was before the first time: one
/// too few.
#[test]
fn what_went_with_the_first_edit_isn_t_taken_out_with_the_second() {
    let keys = TestKeys::new(7, 2);
    let w = genesis(&keys);
    let [mut by_a, mut guest] = [0, 1].map(|n| EntryBuilder::new(&keys, n));
    let stands =
        |x| Input::Present { centres: Centres::of(pos(x, 1.0), ORDINARY).expect("a place"), jumps: false, angle: None };
    let there = [input(&mut by_a, 2, &stands(80.0)), input(&mut guest, 2, &stands(112.0))];
    let make = |x, parent| {
        let rows = vec![Row::of(&Transform::at(pos(x, 3.0)))];
        Op::Create { new: 0, parent, index: None, rows }
    };
    let house = edit(&mut guest, 80, make(100.0, Target::Root));
    let made = ObjectId::created(LineId::origin(), house.entry.author, house.entry.chain, house.entry.seq, 0);
    let lamp = edit(&mut guest, 120, make(1.0, Target::Existing(made)));
    let other = edit(&mut guest, 130, make(90.0, Target::Root));
    let [mut mine, mut truth] = [0, 1].map(|_| Machine::new(&w, keys.key(0)));
    there.iter().chain([&other]).for_each(|e| [&mut mine, &mut truth].into_iter().for_each(|m| m.source.add(e)));
    [&house, &lamp].into_iter().for_each(|e| mine.source.add(e));
    mine.to(70);
    mine.r.may_leave_out_from(Some(Frame(80)));
    mine.to(NOW);
    truth.to(NOW);
    let parts = |m: &Machine| m.world().guests().members.get(&keys.key(1)).map(|n| n.parts);
    assert_eq!((parts(&mine), parts(&truth)), (Some(3), Some(1)));
    for (e, as_of) in [(&house, 200), (&lamp, 240)] {
        leaves_out(&mut mine, &[e], &[], as_of);
        truth.to(mine.r.frame().0);
        assert_eq!(mine.world().guests(), truth.world().guests(), "as of {as_of}");
        assert_eq!(mine.world().common_hash(), truth.world().common_hash(), "as of {as_of}");
    }
}

/// (@chunks-reviewer) Two edits that no longer count go in one job, one in the left place early, one in the right place late. In between
/// a guest made a house in the right place and hung a lamp in it. The small world gets that place only at the late edit, so of what was
/// counted there before it knows nothing, and that stays. When the house doesn't count either, the lamp is taken out with it. Red with what was
/// counted before a place was in the small world dropped: the lamp stays in the count for good.
#[test]
fn what_was_counted_before_a_place_was_worked_out_stays_counted() {
    let keys = TestKeys::new(7, 2);
    let w = genesis(&keys);
    let [mut by_a, mut guest] = [0, 1].map(|n| EntryBuilder::new(&keys, n));
    let stands =
        |x| Input::Present { centres: Centres::of(pos(x, 1.0), ORDINARY).expect("a place"), jumps: false, angle: None };
    let there = [input(&mut by_a, 2, &stands(90.0)), input(&mut guest, 2, &stands(104.0))];
    let make = |x, parent| {
        let rows = vec![Row::of(&Transform::at(pos(x, 3.0)))];
        Op::Create { new: 0, parent, index: None, rows }
    };
    let early = edit(&mut guest, 80, make(88.0, Target::Root));
    let house = edit(&mut guest, 100, make(104.0, Target::Root));
    let made = ObjectId::created(LineId::origin(), house.entry.author, house.entry.chain, house.entry.seq, 0);
    let lamp = edit(&mut guest, 110, make(1.0, Target::Existing(made)));
    let other = edit(&mut guest, 130, make(90.0, Target::Root));
    let late = edit(&mut guest, 160, make(106.0, Target::Root));
    let [mut mine, mut truth] = [0, 1].map(|_| Machine::new(&w, keys.key(0)));
    there.iter().chain([&other]).for_each(|e| [&mut mine, &mut truth].into_iter().for_each(|m| m.source.add(e)));
    [&early, &house, &lamp, &late].into_iter().for_each(|e| mine.source.add(e));
    mine.to(70);
    mine.r.may_leave_out_from(Some(Frame(80)));
    mine.to(NOW);
    let left = mine.r.left_by(&[early.id(), late.id()].into(), Frame(80)).expect("written down");
    let frames: BTreeSet<Frame> = left.cells.values().copied().collect();
    assert_eq!(frames, [Frame(80), Frame(160)].into(), "two places, one of them only later");
    let parts = |m: &Machine| m.world().guests().members.get(&keys.key(1)).map(|n| n.parts);
    assert_eq!(parts(&mine), Some(5));
    leaves_out(&mut mine, &[&early, &late], &[], 200);
    assert_eq!(parts(&mine), Some(3));
    // The lamp's edit names the house, and does nothing without it.
    leaves_out(&mut mine, &[&house], &[&early, &late], 240);
    truth.to(mine.r.frame().0);
    assert_eq!((parts(&mine), parts(&truth)), (Some(1), Some(1)));
    assert_eq!(mine.world().common_hash(), truth.world().common_hash());
}

/// (@chunks-reviewer) Whoever saw nothing of the edit may have to work out what it set going elsewhere. So they have what guests made since the
/// edit's frame, all of it. The same if of two edits only the later one did something here. Red with nothing said of it without an effect,
/// and with it from the first effect on.
#[test]
fn what_guests_made_is_known_from_the_first_edit_on() {
    let keys = TestKeys::new(7, 2);
    let w = genesis(&keys);
    let [mut by_a, mut guest] = [0, 1].map(|n| EntryBuilder::new(&keys, n));
    let stands =
        |x| Input::Present { centres: Centres::of(pos(x, 1.0), ORDINARY).expect("a place"), jumps: false, angle: None };
    let make =
        |x| Op::Create { new: 0, parent: Target::Root, index: None, rows: vec![Row::of(&Transform::at(pos(x, 3.0)))] };
    let mut m = Machine::new(&w, keys.key(0));
    m.source.add(&input(&mut by_a, 2, &stands(80.0)));
    m.source.add(&input(&mut guest, 2, &stands(112.0)));
    // The first one takes a thing that nobody has.
    let nothing = edit(&mut guest, 80, Op::Delete { id: Target::Existing(oid(999)) });
    let (other, late) = (edit(&mut guest, 100, make(90.0)), edit(&mut guest, 130, make(100.0)));
    [&nothing, &other, &late].into_iter().for_each(|e| m.source.add(e));
    m.to(70);
    m.r.may_leave_out_from(Some(Frame(80)));
    m.to(NOW);
    let made = |left: &pe_seams::returning::Left| -> Vec<Frame> { left.made.keys().copied().collect() };
    let left = m.r.left_by(&[nothing.id()].into(), Frame(80)).expect("written down");
    assert!(left.cells.is_empty() && left.came_later.is_empty());
    assert_eq!(made(&left), [Frame(100), Frame(130)]);
    let left = m.r.left_by(&[nothing.id(), late.id()].into(), Frame(80)).expect("written down");
    assert!(!left.cells.is_empty());
    assert_eq!(made(&left), [Frame(100)], "but for the later one's own");
}

/// (@chunks-reviewer) Every two seconds an edit is made that may be left out, and the one before it is settled. What is written down goes with it: in
/// the end there is no more of it than there was early on, and the last edit can still be left out, though its frame is none of which a
/// state is kept. Red with nothing forgotten, and with all forgotten up to the edit's own frame.
#[test]
fn what_is_written_down_stays_as_little_as_it_was() {
    let keys = TestKeys::new(7, 2);
    let w = genesis(&keys);
    let [mut by_a, mut guest] = [0, 1].map(|n| EntryBuilder::new(&keys, n));
    let stands =
        |x| Input::Present { centres: Centres::of(pos(x, 1.0), ORDINARY).expect("a place"), jumps: false, angle: None };
    let mut m = Machine::new(&w, keys.key(0));
    m.source.add(&input(&mut by_a, 2, &stands(80.0)));
    m.source.add(&input(&mut guest, 2, &stands(112.0)));
    let at = |n: u64| 81 + 120 * n;
    let drops = |b: &mut EntryBuilder, n: u64| {
        let rows = vec![
            Row::of(&Transform::at(pos(70.0 + n as f64, 3.0))),
            Row::of(&RigidBody { density: MASS / 0.125, ..RigidBody::default() }),
            Row::of(&Collider { kind: shape_kind::BOX, size: [0.25; 3], ..Collider::default() }),
        ];
        edit(b, at(n), Op::Create { new: 0, parent: Target::Root, index: None, rows })
    };
    let all: Vec<SignedEntry> = (0..12).map(|n| drops(&mut guest, n)).collect();
    all.iter().for_each(|e| m.source.add(e));
    let mut lines = Vec::new();
    for n in 0..12 {
        m.to(at(n) + 10);
        m.r.may_leave_out_from(Some(Frame(at(n))));
        m.to(at(n) + 100);
        lines.push(m.r.notes().expect("written down").len());
    }
    assert!(lines[11] <= 2 * lines[1], "{lines:?}");
    let boxes = |m: &Machine| m.world().guests().members.get(&keys.key(1)).map(|n| n.parts);
    assert_eq!(boxes(&m), Some(12));
    let now = m.r.frame().0;
    leaves_out(&mut m, &[&all[11]], &[], now - 40);
    assert_eq!(boxes(&m), Some(11));
}

/// (@engine-architect; the measurement before it stays on) What it costs to write everything down while an edit can still be refused: a minute
/// with a new box every quarter of a second, each pushed, among 1,000 and 4,000 boxes at rest, with nothing written down and with all.
/// Prints the median and the 99th percentile of a step, and how many lines the notes hold in the end.
#[test]
#[ignore = "a measurement: run alone with --release"]
fn what_writing_everything_down_costs() {
    use std::time::Instant;
    let keys = TestKeys::new(7, 2);
    for n in [1_000u32, 4_000] {
        let mut w = genesis(&keys);
        let side = f64::from(n).sqrt().ceil();
        for i in 0..n {
            let (id, k) = (oid(10_000 + u128::from(i)), keys.key(0));
            let (x, z) = (f64::from(i) % side, (f64::from(i) / side).floor());
            w.create(id, None, k, GENESIS).expect("made");
            // On the floor, 60 cm apart, beside where the new ones go.
            let at = Pos::ORIGIN.checked_add(Offset([60.0 + 0.6 * x, 0.25, -15.0 + 0.45 * z])).expect("in range");
            w.insert(id, Transform::at(at)).expect("placed");
            w.insert(id, RigidBody { density: MASS / 0.125, ..RigidBody::default() }).expect("a body");
            w.insert(id, Collider { kind: shape_kind::BOX, size: [0.2; 3], ..Collider::default() }).expect("a shape");
        }
        for all in [false, true] {
            let mut by = EntryBuilder::new(&keys, 0);
            let mut m = Machine::new(&w, keys.key(0));
            let there = Input::Present {
                centres: Centres::of(pos(80.0, 1.0), ORDINARY).expect("a place"),
                jumps: false,
                angle: None,
            };
            m.source.add(&input(&mut by, 2, &there));
            for k in 0..240u64 {
                let (f, x) = (120 + 15 * k, 50.0 + (k % 60) as f64);
                let rows = vec![
                    Row::of(&Transform::at(pos(x, 4.0))),
                    Row::of(&RigidBody { density: MASS / 0.125, ..RigidBody::default() }),
                    Row::of(&Collider { kind: shape_kind::BOX, size: [0.25; 3], ..Collider::default() }),
                ];
                let e = edit(&mut by, f, Op::Create { new: 0, parent: Target::Root, index: None, rows });
                let made = ObjectId::created(LineId::origin(), e.entry.author, e.entry.chain, e.entry.seq, 0);
                m.source.add(&e);
                let push = Input::Push { object: made, impulse: [3.0 * MASS, 0.0, 0.0], at: None };
                m.source.add(&input(&mut by, f + 5, &push));
            }
            m.to(100);
            m.r.may_leave_out_from(all.then_some(Frame(100)));
            let mut took = Vec::new();
            for f in 101..=3_720 {
                let began = Instant::now();
                m.to(f);
                took.push(began.elapsed().as_secs_f64() * 1e3);
            }
            took.sort_unstable_by(f64::total_cmp);
            let of = |p: usize| took[took.len() * p / 100];
            let lines = m.r.notes().map_or(0, |n| n.len());
            println!("NOTES {n} boxes, written down {all}: step p50 {:.3} p99 {:.3} ms, {lines} lines", of(50), of(99));
        }
    }
}
