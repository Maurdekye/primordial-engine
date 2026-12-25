//! (Regions, step 4) Two players share a world in parts, don't hear each other for a while, and do again. What both did something in is
//! worked out by a small world, and goes into the running one of the first of them ([`pe_replica::replica::joined`]). From then on it
//! has to be what a machine has that had everybody's actions all the time, to the bit.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use pe_core::coords::CellKey;
use pe_diverge::Job;
use pe_diverge::returned::{Base, Side, Verdict, only_edited, sort};
use pe_replica::logic::{ScriptRow, StageOutcome, StageWorld};
use pe_replica::mock::MockClock;
use pe_replica::replica::again::Failed::Lacks;
use pe_replica::replica::again::{About, Again, Begun, Failed, Past};
use pe_replica::replica::cells::ArriveError;
use pe_replica::replica::joined::Joined;
use pe_replica::replica::past::PastPart;
use pe_replica::replica::telling::TellNews;
use pe_replica::{PeWorld, ReplicaConfig, ReplicaImpl, ScriptRunner};
use pe_seams::agree::ChainHead;
use pe_seams::noted::{Noted, made_on_both};
use pe_seams::presence::{Centres, ORDINARY};
use pe_seams::returning::{Newest, OnlyEdited, Ran, Returns, ToWorkOut};
use pe_seams::statement::{Passed, Silent};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{
    ChainId, Class, DomainId, EntryRef, EntrySource, Frame, Hash, HostTime, LineId, MemberKey, ObjectId, Offset,
    Outcome, Pos, Replica, SignedEntry, SimRate, Stage,
};
use pe_sim::{SimStore, Transform};
use pe_world::components::{Access, Collider, Light, Playback, RigidBody, shape_kind};
use pe_world::edit::{Actor, AssetTarget, Op, Row, Target, Transaction};
use pe_world::here::{CellState, Here, Known};
use pe_world::script::{ScriptTouch, pack_source};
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
        Machine { r, source: Source::default(), me, now: 0, settles: None }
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

    /// `who` can't be heard: all from the parting on is written down, and nothing of theirs is known.
    fn alone(&mut self, who: MemberKey) {
        self.alone_from(who, APART);
    }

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
    let (inline, preconditions, blobs) = (vec![], vec![], vec![]);
    let t = Transaction { inline, actor: Actor::Person, label: None, preconditions, ops: vec![op], blobs };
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
    two_who(|by_a, by_b| {
        [
            vec![push(by_a, 80, LEFT, [6.0, 0.0, 0.0]), push(by_a, 90, MINE, [0.0, 0.0, 3.0])],
            vec![push(by_b, 84, RIGHT, [-3.0, 0.0, 1.0]), push(by_b, 110, THEIRS, [0.0, 0.0, 3.0]), makes(by_b, 120)],
        ]
    })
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
    /// Each of the two holds the whole domain, and what isn't near them is only a copy.
    whole: bool,
    /// A script runs in every step, and is bound to nothing but [`LEFT`] ([`OnLeft`]).
    script: bool,
    /// The second one only has an old copy of this one of the other's places: there the thing lies here.
    stale: Option<(u128, f64)>,
}

/// Runs in every step, and changes nothing.
struct OnLeft;

const ON_LEFT: Hash = Hash([3; 32]);

impl ScriptRunner for OnLeft {
    fn identity(&self) -> Bytes {
        Bytes::from_static(b"on the left box")
    }
    fn holds(&self, module: &Hash) -> bool {
        *module == ON_LEFT
    }
    fn module(&self, module: &Hash) -> Option<Bytes> {
        self.holds(module).then(|| Bytes::from_static(b"on the left box"))
    }
    fn fork_runner(&self) -> Option<Box<dyn ScriptRunner>> {
        Some(Box::new(OnLeft))
    }
    fn run_stage(&mut self, _: Stage, all: &[ScriptRow], _: &mut SimStore, _: &StageWorld<'_>) -> StageOutcome {
        let mut out = StageOutcome::default();
        let touched = |s: &ScriptRow| ScriptTouch {
            script: s.asset,
            reads_other: false,
            touched: vec![oid(LEFT)],
            reads: Vec::new(),
        };
        out.report.scripts.extend(all.iter().map(touched));
        out
    }
}

/// `w` with that script, which its first player alone has put there.
fn with_script(w: &mut World, keys: &TestKeys) {
    let other = keys.key(1);
    w.set_member(other, 0);
    let source = pack_source(&[(
        "src/lib.rs",
        b"// on the left box
"
        .as_slice(),
    )])
    .expect("an archive");
    let [toolchain, sdk] = [1, 2].map(|n| Hash([n; 32]));
    let commit = Op::commit_script(AssetTarget::New(0), None, source.into(), toolchain, sdk, ON_LEFT, 0);
    let done = w.apply_edit(Frame(0), &edit(&mut EntryBuilder::restarted(keys, 0, 1), 0, commit)).0;
    assert!(matches!(done, Outcome::Applied { .. }), "{done:?}");
    assert_eq!(w.end_frame(Frame(0)).activated.len(), 1, "one player is enough");
    w.set_member(other, perm::EDIT);
}

impl Noticed {
    fn soon() -> Noticed {
        Noticed { after: 100 - APART, cap: u64::MAX, late: None, whole: false, script: false, stale: None }
    }

    /// As in a game.
    fn late() -> Noticed {
        Noticed { after: 200, cap: 60, late: None, whole: false, script: false, stale: None }
    }
}

/// The same where each lost the other one at a frame of its own.
fn two_parted(
    (parted, Noticed { after, cap, late, whole, script, stale }): ([u64; 2], Noticed),
    lacks: [Option<CellKey>; 2],
    more: impl FnOnce(&mut World, MemberKey),
    did: impl FnOnce(&mut EntryBuilder, &mut EntryBuilder) -> [Vec<SignedEntry>; 2],
) -> Two {
    let keys = TestKeys::new(7, 2);
    let mut w = genesis(&keys);
    more(&mut w, keys.key(0));
    if script {
        with_script(&mut w, &keys);
    }
    let (a, b) = (keys.key(0), keys.key(1));
    let [mut by_a, mut by_b] = [0, 1].map(|n| EntryBuilder::new(&keys, n));
    let stands = |x| Input::Present { centres: Centres::of(pos(x, 1.0), ORDINARY).expect("a place"), jumps: false };
    // From 32 to 128 m, and from 64 to 160 m.
    let both = [input(&mut by_a, 2, &stands(80.0)), input(&mut by_b, 2, &stands(112.0))];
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
    let [of_a, mut of_b] = lacks.map(|c| c.map_or_else(|| w.clone(), |c| without(&w, c)));
    if let Some((x, at)) = stale {
        of_b.insert(oid(x), Transform::at(pos(at, 0.25))).expect("placed");
    }
    let mut all = [Machine::new(&of_a, a), Machine::new(&of_b, b), Machine::new(&w, a)];
    all[..2].iter_mut().filter(|_| whole).for_each(|m| m.r.hold_everything());
    if script {
        all = all.map(|m| Machine { r: m.r.with_runner(Box::new(OnLeft)), ..m });
    }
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
    // Who holds the whole domain works out only where their player is.
    let (whole, there) = (t.mine.world().holds_all().is_some(), t.mine.world().presences());
    let is_mine = |c: &CellKey| !whole || c.level >= ALL_FROM || there.has(&t.mine.me, c);
    for (c, v) in sort(Frame(APART), STRIP, [&notes[0], &notes[1]]) {
        match v {
            Verdict::Same => {}
            Verdict::From(s) => {
                right.insert(c, usize::from(s == Side::B));
                fetch.extend((s == Side::B).then_some(c));
            }
            Verdict::Again { .. } if !is_mine(&c) => _ = fetch.insert(c),
            Verdict::Again { from, base } => {
                cells.insert(c, from);
                begun.extend(begins(base).map(|b| (c, b)));
            }
        }
    }
    let again = edited(t).cells;
    cells.retain(|c, _| !again.contains(c));
    right.retain(|c, _| !again.contains(c));
    fetch.retain(|c| !again.contains(c));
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

/// What everybody does again on their own copy, if both hold the whole domain.
fn edited(t: &Two) -> OnlyEdited {
    let whole = t.mine.world().holds_all().is_some();
    if whole { only_edited(Frame(APART), [&t.mine.noted(), &t.theirs.noted()]) } else { OnlyEdited::default() }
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
    join_so(t, gone, &BTreeSet::new())
}

/// The same, and these places are fetched from somebody who doesn't know what came to them in it.
fn join_so(t: &mut Two, gone: &BTreeSet<ObjectId>, nowhere: &BTreeSet<CellKey>) -> BTreeSet<CellKey> {
    let (mut again, mut fetch, _) = small(t);
    fetch.extend(nowhere);
    // With its own side's actions alone.
    let joins = t.mine.r.to_join(Frame(MEET), &t.mine.source).expect("a state from before");
    let joined = joins.run(&mut again, &fetch, gone, (nowhere, &edited(t))).expect("they go together");
    t.apart[1].iter().for_each(|e| t.mine.source.add(e));
    steps_until_in(t, joined);
    fetch
}

/// Starts it, and steps on until it is in.
fn steps_until_in(t: &mut Two, joined: Joined<World>) {
    t.mine.source.changed = Some(Frame(MEET));
    let heads = t.mine.source.heads(Frame(MEET));
    let before = t.mine.state(oid(LEFT));
    let root = t.mine.r.go_on_joined(joined, &[], heads, &t.mine.source).expect("it is under way");
    assert_eq!((t.mine.r.has_joined(root), t.mine.state(oid(LEFT)) == before), (Some(false), true));
    for f in NOW + 1..NOW + 600 {
        t.mine.to(f);
        if t.mine.r.has_joined(root) == Some(true) {
            t.truth.to(f);
            return;
        }
    }
    panic!("it never came in: {:?}", t.mine.r.reruns());
}

/// A place in the first one's own memory may be from before the second one was there last ([`pe_replica::replica::again::Past::newest`]). Then the
/// small world takes it from the second one's history, as their machine does, and comes to the same. Red with whichever history has the
/// place taken, one's own first: the box begins two metres beside where it lay.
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
    let right = lies(own());
    let not_there = Newest::by(move |(c, _), _, _| *c != cell);
    assert_eq!(lies(Past { newest: not_there, ..stale() }), right);
    assert_ne!(lies(stale()), right, "it tests nothing");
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

/// (@chunks-reviewer) From afar the first one takes a box from one cell into another, or a group into another cell with the box that hangs below it in a third one, where nobody is. By what is really noted
/// that is one edit in all of these cells and nothing else, so everybody does it again. If a push meets the box in the same frame, or somebody is where it goes, the cells are left to the usual way.
/// A script that runs elsewhere changes nothing of that. Red with what goes into another cell noted as something that came in there, with what hangs below left out,
/// and with that taken for a script's doing as soon as any runs.
#[test]
fn what_is_noted_of_something_taken_elsewhere_from_afar_is_the_edit_alone() {
    const GROUP: u128 = 70;
    const BELOW: u128 = 71;
    let far = |w: &mut World, k: MemberKey| {
        for (id, on, t) in [
            (GROUP, None, Transform::at(pos(230.0, 0.25))),
            (BELOW, Some(oid(GROUP)), Transform::local([40.0, 0.0, 0.0])),
        ] {
            w.create(oid(id), on, k, GENESIS).expect("made");
            w.insert(oid(id), t).expect("placed");
            w.insert(oid(id), RigidBody::STATIC_DEFAULT).expect("a body");
            let box_ = Collider { kind: shape_kind::BOX, size: [0.25; 3], ..Collider::default() };
            w.insert(oid(id), box_).expect("a shape");
        }
    };
    for (what, to, script, pushed, alone) in [
        (GROUP, 300.0, false, false, true),
        (GROUP, 300.0, true, false, true),
        (BELOW, 330.0, false, false, true),
        (GROUP, 300.0, false, true, false),
        (GROUP, 60.0, false, false, false),
    ] {
        let whole = ([APART; 2], Noticed { whole: true, script, ..Noticed::soon() });
        let row = |x: f64| {
            Row::of(&if what == GROUP { Transform::at(pos(x, 0.25)) } else { Transform::local([x - 230.0, 0.0, 0.0]) })
        };
        let t = two_parted(whole, [None; 2], far, |by_a, _| {
            let moves = edit(by_a, 80, Op::SetRow { id: Target::Existing(oid(what)), row: row(to) });
            [std::iter::once(moves).chain(pushed.then(|| push(by_a, 80, what, [1.0, 0.0, 0.0]))).collect(), vec![]]
        });
        let w = t.mine.world();
        let at = w.store().world_transform(oid(what)).expect("it is there").pos;
        assert!((at - pos(to, 0.25)).0.iter().all(|d| d.abs() < 0.01), "{what}, {to}: it tests nothing");
        let noted = t.mine.noted();
        assert_eq!(!noted.scripts.is_empty(), script, "{what}, {to}: it tests nothing");
        let lay = |w: &World| [what, BELOW].map(|x| w.places().cell(oid(x)).expect("a cell"));
        let cells: BTreeSet<CellKey> = [lay(t.theirs.world()), lay(w)].into_iter().flatten().collect();
        assert!(cells.len() > 1, "{cells:?}");
        let found = only_edited(Frame(APART), [&noted, &t.theirs.noted()]);
        assert_eq!(cells.is_subset(&found.cells), alone, "{what}, {to}, {pushed}: {cells:?}, {found:?}");
        assert_eq!(found.edits.len(), usize::from(alone), "{what}, {to}, {pushed}");
    }
}

/// (@diverge-eng) The first one stands at a box. The second one only has an old copy of it, by which it lies far away where nobody is, and makes it a lamp there. In the end it lies where the first
/// one has it, and is a lamp. And what the second one put down beside the old copy is there for both, whichever of them puts it together: nobody waits for the other one's version of that place. Red with
/// only what went somewhere noted, and with the edit left out of those that are done again.
#[test]
fn what_was_done_to_an_old_copy_of_something_is_done_to_the_real_one() {
    let light = || Op::SetRow { id: Target::Existing(oid(MINE)), row: Row::of(&Light::default()) };
    let stale = Some((MINE, 300.0));
    for swapped in [false, true] {
        let mut t = two_parted(
            ([APART; 2], Noticed { whole: true, stale, ..Noticed::soon() }),
            [None; 2],
            |w, _| w.set_member(TestKeys::new(7, 2).key(1), perm::EDITOR),
            |_, by_b| [vec![], vec![edit(by_b, 84, light()), makes_at(by_b, 86, 301.0)]],
        );
        let is_lamp = |m: &Machine| m.world().store().get::<Light>(oid(MINE)).is_some();
        let cell = |m: &Machine, x: ObjectId| m.world().places().cell(x);
        let place = cell(&t.mine, oid(MINE)).expect("it lies there");
        let made = t.theirs.world().store().objects().find(|x| !t.mine.world().store().exists(*x)).expect("it's new");
        let old = cell(&t.theirs, oid(MINE)).expect("an old copy");
        assert!(is_lamp(&t.theirs) && is_lamp(&t.truth) && !is_lamp(&t.mine));
        assert!(old != place && cell(&t.theirs, made) == Some(old), "it tests nothing: {place:?}, {old:?}");
        let stood = [&t.mine, &t.theirs].map(|m| m.noted().stood.get(&oid(MINE)).copied());
        assert_eq!(stood, [Some(place), None]);
        if swapped {
            std::mem::swap(&mut t.mine, &mut t.theirs);
            t.apart.swap(0, 1);
        }
        let fetch = join(&mut t);
        assert!(!fetch.contains(&old), "{swapped}: {fetch:?}");
        assert!(t.mine.world().store().exists(made), "{swapped}");
        if swapped {
            // Somebody who is there tells where the box is.
            assert!(fetch.contains(&place), "{fetch:?}");
        } else {
            assert!(is_lamp(&t.mine));
            assert_eq!(t.mine.state(oid(MINE)), t.truth.state(oid(MINE)));
        }
    }
}

/// The same where both hold the whole domain. What both pushed comes out alike. What only the second one was near stays as it is, a copy, until somebody says how it is
/// now; and this machine goes on holding everything. Red with such a place taken for missing, with the copy taken for right, and with the small world's word on
/// what of the domain is here.
#[test]
fn a_return_leaves_copies_where_only_the_other_one_was() {
    let mut t = two_parted(
        ([APART; 2], Noticed { whole: true, ..Noticed::soon() }),
        [None; 2],
        |_, _| {},
        |by_a, by_b| {
            [
                vec![push(by_a, 80, LEFT, [6.0, 0.0, 0.0]), push(by_a, 90, MINE, [0.0, 0.0, 3.0])],
                vec![push(by_b, 84, RIGHT, [-3.0, 0.0, 1.0]), push(by_b, 110, THEIRS, [0.0, 0.0, 3.0])],
            ]
        },
    );
    let [mine, truth] = [&t.mine, &t.truth].map(|m| m.state(oid(LEFT)));
    assert_ne!(mine, truth, "the two went apart");
    let theirs = t.truth.world().places().cell(oid(THEIRS)).expect("it lies there");
    let holds = t.mine.world().holds_all();
    assert!(holds.is_some() && !t.mine.world().presences().has(&t.mine.me, &theirs));
    let copy = t.mine.world().store().get::<Transform>(oid(THEIRS)).copied();
    let fetch = join(&mut t);
    assert!(fetch.contains(&theirs), "{fetch:?}");
    let w = t.mine.world();
    assert_eq!((w.holds_all(), w.store().get::<Transform>(oid(THEIRS)).copied()), (holds, copy));
    assert!(w.here().has(&theirs) && w.is_old(&theirs), "{:?}", w.here().known(&theirs));
    assert_eq!(w.wants_newest().get(&theirs), Some(&Frame(MEET)));
    for x in [LEFT, RIGHT, MINE] {
        assert_eq!(t.mine.state(oid(x)), t.truth.state(oid(x)), "{x}");
        let place = w.places().cell(oid(x)).expect("it lies there");
        assert!(!w.is_old(&place), "{x} in {place:?}, right as of {:?}", w.here().known(&place));
    }
}

/// Whoever was last in a place is gone, and each side has a copy of it from another time: both begin with the later one, whosever it is. Red with one's own taken
/// first: the two would come to different results.
#[test]
fn both_sides_begin_with_the_later_of_two_copies() {
    let pushed = |by_a: &mut EntryBuilder, by_b: &mut EntryBuilder| {
        [vec![push(by_a, 80, LEFT, [6.0, 0.0, 0.0])], vec![push(by_b, 110, THEIRS, [0.0, 0.0, 3.0])]]
    };
    let whole = || ([APART; 2], Noticed { whole: true, ..Noticed::soon() });
    let t = two_parted(whole(), [None; 2], |_, _| {}, pushed);
    let elsewhere = |w: &mut World, _| w.insert(oid(THEIRS), Transform::at(pos(146.0, 0.25))).expect("placed");
    let other = two_parted(whole(), [None; 2], elsewhere, pushed);
    let cell = t.theirs.world().places().cell(oid(THEIRS)).expect("it lies there");
    let of = |m: &Machine, since: u64| {
        let mut past = m.r.past().expect("notes and states");
        for (w, _) in past.states.values_mut() {
            let mut here = w.here().clone();
            here.set(cell, Known { state: CellState::Whole { since: Frame(since) }, within: false });
            w.set_here(here);
        }
        past
    };
    let mut entries = t.mine.source.clone();
    t.apart[1].iter().for_each(|e| entries.add(e));
    let lies = |own: u64, theirs: u64| {
        let past = [of(&other.mine, own), of(&t.theirs, theirs)];
        let cells = [(cell, Frame(APART))].into();
        let again = t.mine.r.again(Frame(APART), &cells, BTreeMap::new(), past, entries.entries.clone());
        let mut again = again.expect("states from before");
        assert_eq!(runs(&mut again), Ok(true));
        *again.replica().world().world().store().get::<Transform>(oid(THEIRS)).expect("it is there")
    };
    let (own, theirs) = (lies(20, 10), lies(10, 20));
    assert_ne!(own, theirs);
    let at = |of: &Two| *of.theirs.world().store().get::<Transform>(oid(THEIRS)).expect("it is there");
    let near =
        |a: Transform, b: Transform| a.root_pos().expect("a place").dist2(&b.root_pos().expect("a place")) < 0.25;
    assert!(near(own, at(&other)) && near(theirs, at(&t)), "{own:?}, {theirs:?}");
}

/// (@world-chunks, @engine-architect) A place that was worked out is as old as what it began with, whosever that was: if it turns out later that
/// somebody else had been there last, it is looked for. Red with the place counted as right only since it was worked out, and in the second case
/// with only this side's own age counted.
#[test]
fn a_place_that_was_worked_out_is_as_old_as_what_it_began_with() {
    for own_is_old in [false, true] {
        let far = CellKey { level: ORDINARY, c: [-3, -2, -2] };
        let mut t = two_without(
            [Some(far); 2],
            |_, _| {},
            |by_a, by_b| [vec![push(by_a, 80, LEFT, [6.0, 0.0, 0.0])], vec![push(by_b, 84, RIGHT, [-3.0, 0.0, 1.0])]],
        );
        let (mut again, _, named) = small(&t);
        let worked = again.worked().expect("nothing is open");
        let state = |c: &CellKey| worked.arrival.cells.iter().find(|(d, _)| d == c).map(|(_, k)| k.state);
        let here: Vec<CellKey> =
            named.iter().copied().filter(|c| t.mine.world().here().has(c) && state(c).is_some()).collect();
        // Of the largest places, which everybody has, no map says anything.
        let all_from = t.mine.world().here().all_from().expect("a part");
        let here: Vec<CellKey> = here.into_iter().filter(|c| c.level < all_from).collect();
        let later = here.iter().filter(|c| matches!(state(c), Some(CellState::Whole { since }) if since > Frame(0)));
        assert!(later.count() > 0, "worked out from the first frame on: it tests nothing");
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
            assert!(here.iter().all(|c| since.get(c) == Some(&Frame(0))), "{since:?}");
            continue;
        }
        join(&mut t);
        for c in here {
            let is = t.mine.world().here().known(&c).map(|k| k.state);
            let from_the_start =
                |s| matches!(s, CellState::Whole { since } | CellState::Started { since } if since == Frame(0));
            assert!(is.is_some_and(from_the_start), "{c:?}: {is:?}");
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
        let far = Input::Present { centres: Centres::of(pos(9_000.0, 1.0), ORDINARY).expect("a place"), jumps: true };
        let back = Input::Present { centres: Centres::of(pos(112.0, 1.0), ORDINARY).expect("a place"), jumps: true };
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

/// Both push a box, and only the two pushes together take it over the border.
fn thrown_by_both(lacks: Option<CellKey>, who: [bool; 2]) -> Two {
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
}

/// (@engine-architect) The place that it came to is fetched from somebody who knows nothing of that, and nobody else has worked it out. So it waits there as a guess that
/// only that place is missing for, and whoever has the place is told of it like of anything thrown there. Red with it left out: then it is in nobody's world any more.
#[test]
fn what_went_where_nobody_knows_of_it_waits_there() {
    let place = thrown_by_both(None, [true; 2]).truth.world().places().cell(oid(LEFT)).expect("it is somewhere");
    let mut t = thrown_by_both(Some(place), [true; 2]);
    let fetched = join_so(&mut t, &BTreeSet::new(), &[place].into());
    assert!(fetched.contains(&place));
    let w = t.mine.world();
    assert_eq!(w.places().cell(oid(LEFT)), Some(place), "it is there");
    assert_eq!(t.mine.state(oid(LEFT)), t.truth.state(oid(LEFT)));
    assert!(w.open().away.contains(&oid(LEFT)) && !w.here().has(&place), "it is a guess");
    // And nothing else for that.
    let others: Vec<_> = w.open().away.iter().filter(|x| **x != oid(LEFT)).collect();
    assert!(others.is_empty(), "{others:?}");
}

/// The other player has that place, and is told of it as of the frame after, as a guess, though no step brought it there. Red with the first step taken for
/// one after which they had it before: they never hear of it. Their place as of the return's own frame, from when they didn't know of it yet, doesn't go in: the
/// box would be gone here, and they would hear that it isn't so. If the return goes in once more, and this time nothing went there, they hear that too
/// (@chunks-reviewer): red with what was told of it left as it was.
#[test]
fn whoever_has_the_place_is_told_of_what_a_return_left_there() {
    let place = thrown_by_both(None, [true; 2]).truth.world().places().cell(oid(LEFT)).expect("it is somewhere");
    let mut t = thrown_by_both(Some(place), [true; 2]);
    let (mut again, mut fetch, _) = small(&t);
    fetch.insert(place);
    let mut joined = |nowhere: &BTreeSet<CellKey>| {
        let joins = t.mine.r.to_join(Frame(MEET), &t.mine.source).expect("a state from before");
        joins.run(&mut again, &fetch, &BTreeSet::new(), (nowhere, &Default::default())).expect("they go together")
    };
    let (first, second) = (joined(&[place].into()), joined(&BTreeSet::new()));
    t.apart[1].iter().for_each(|e| t.mine.source.add(e));
    let news = |t: &mut Two, joined| {
        steps_until_in(t, joined);
        let mut told = Vec::new();
        for n in t.mine.r.take_tells() {
            match n {
                TellNews::Told(n) if n.what == oid(LEFT) && n.at > Frame(MEET) => {
                    told.push((n.at, n.who, Some(n.open)))
                }
                TellNews::TakenBack { at, what, who } if what == oid(LEFT) => told.push((at, who, None)),
                _ => {}
            }
        }
        told
    };
    let (theirs, next) = (vec![t.theirs.me], Frame(MEET + 1));
    let told = news(&mut t, first);
    assert!(told.contains(&(next, theirs.clone(), Some(true))), "{told:?}");

    let known = Known { state: CellState::Whole { since: Frame(0) }, within: false };
    let old = t.theirs.r.cells_at(Frame(MEET), &[(place, known)]).expect("they have it");
    assert!(!old.ids.contains(&oid(LEFT)), "it tests nothing");
    assert_eq!(t.mine.r.arrive(old), Err(ArriveError::TooOld { oldest: next }));

    let told = news(&mut t, second);
    assert!(told.contains(&(next, theirs, None)), "{told:?}");
    assert!(!t.mine.world().store().exists(oid(LEFT)));
}

/// (@shader-reviewer) Neither ever had the place beside them. What each of them did to a box leaves it with them, and what both did takes it over
/// the border, so nobody ever noted that place. Afterwards both have the box there, where it is if the two never parted, as a guess. Red
/// with whatever comes out in a place that isn't here taken for something that somebody else has: it is in no world any more.
#[test]
fn what_both_pushed_into_a_place_that_neither_has_waits_there() {
    // The floor ends at 36 m, 4 m after the border: up in the air, each push alone comes down before that.
    let scene = thrown_by_both;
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

/// Of three players two are on one side, and the one who works it out had come to a place only after the last state from before the parting: what lies in
/// their memory from then is old, and the other side never was there. The third one was, and is asked. It comes to the same as with a memory that is
/// right. Red with nobody asked, and with what the third one says taken for as old as their coming there.
#[test]
fn what_only_somebody_else_of_the_same_side_had_is_asked_of_them() {
    asked_of_the_same_side(None);
}

/// (@chunks-reviewer) The same with another box in the old copy, which had been carried to the next place before the parting: it isn't there twice, nor does it
/// lie in the way. Red with what the third one gives put beside what the old copy has.
#[test]
fn what_was_carried_out_of_an_old_copy_is_not_in_it() {
    asked_of_the_same_side(Some((52.0, 0.25)));
}

/// (@chunks-reviewer) And with that one on top of the box that stays, so that the two are one pile in the old copy. Red with only the box that stays replaced: the
/// physics refuses a part of a pile, and whoever was right counted as wrong.
#[test]
fn what_lay_on_something_in_an_old_copy_is_not_there_either() {
    asked_of_the_same_side(Some((48.0, 0.75)));
}

/// `old`: where that other box lies in the first one's memory, `x` and how high. In fact it is at 70 m.
fn asked_of_the_same_side(old: Option<(f64, f64)>) {
    const CARRIED: u128 = 90;
    // The first one lacks a place far away: of a whole world nothing is ever old.
    let far = pos(144.0, 0.25).cell(ORDINARY);
    let with = |at: Option<(f64, f64)>| {
        let more = move |w: &mut World, k: MemberKey| {
            let Some((x, y)) = at else { return };
            let body = RigidBody { density: MASS / 0.125, ..RigidBody::default() };
            let shape = Collider { kind: shape_kind::BOX, size: [0.25; 3], ..Collider::default() };
            w.create(oid(CARRIED), None, k, GENESIS).expect("made");
            w.insert(oid(CARRIED), Transform::at(pos(x, y))).expect("placed");
            w.insert(oid(CARRIED), body).expect("a body");
            w.insert(oid(CARRIED), shape).expect("a shape");
        };
        two_without([far, None], more, |by_a, by_b| {
            [vec![push(by_a, 90, MINE, [0.0, 0.0, 3.0])], vec![push(by_b, 110, THEIRS, [0.0, 0.0, 3.0])]]
        })
    };
    let (t, third) = (with(old), with(old.map(|_| (70.0, 0.25))));
    let cell = t.mine.world().places().cell(oid(MINE)).expect("it lies there");
    let mut all = t.mine.source.clone();
    t.apart[1].iter().for_each(|e| all.add(e));
    let from = t.mine.r.kept_before(Frame(APART)).expect("a state from before");
    let entries: BTreeMap<_, _> = all.entries.range(from..Frame(MEET)).map(|(f, es)| (*f, es.clone())).collect();
    // The third one was there all the time.
    let given = |m: &Machine, cubes: &[(CellKey, bool)], from: Frame| {
        m.r.give_past(&m.me, cubes, (from, Frame(MEET)), &Newest::default()).expect("they were there")
    };
    let works = |t: &Two, newest: Newest, told: bool| {
        let (me, apart, until) = (t.mine.me, Frame(APART), Frame(MEET));
        let (cells, entries) = ([(cell, apart)].into(), entries.clone());
        let what = ToWorkOut { me, apart, until, cells, entries, newest, ..ToWorkOut::default() };
        let mut small = t.mine.r.work_out(what).expect("a small world");
        small.give(1, Some(&given(&t.theirs, &[(cell, false)], apart))).expect("it goes with it");
        let mut asked = Vec::new();
        for _ in 0..20 {
            match small.run(u64::MAX) {
                Ok(Ran::There) => return Ok((small.worked(), asked)),
                Ok(Ran::To(_)) => {}
                Ok(Ran::Lacks { places: [ours, _], .. }) => {
                    let first = ours.values().copied().min();
                    let cubes: Vec<(CellKey, bool)> = ours.into_keys().collect();
                    if let Some(first) = first.filter(|_| told) {
                        small.give(0, Some(&given(&third.mine, &cubes, first))).expect("it goes with it");
                    }
                    asked.extend(cubes);
                }
                Err(e) => return Err(e),
            }
        }
        panic!("it never got there");
    };
    let (right, asked) = works(&third, Newest::default(), false).expect("it goes");
    assert!(right.contains_key(&cell) && !asked.contains(&(cell, false)), "{asked:?}");
    if old.is_some() {
        let (as_it_is, _) = works(&t, Newest::default(), false).expect("it goes");
        assert_ne!(as_it_is, right, "it tests nothing");
    }
    let old = || Newest::by(move |(c, _), since, _| *c != cell || since > Frame(APART));
    assert_eq!(works(&t, old(), false).err(), Some(pe_seams::returning::Failed::NoState), "nobody else is there");
    let (worked, asked) = works(&t, old(), true).expect("the third one had it");
    assert!(asked.contains(&(cell, false)), "{asked:?}");
    assert_eq!(worked, right);
}

/// Another box, or a tile, for the worlds of the next two.
fn put(w: &mut World, k: MemberKey, id: u128, [x, y]: [f64; 2], half: [f32; 3], body: RigidBody) {
    w.create(oid(id), None, k, GENESIS).expect("made");
    w.insert(oid(id), Transform::at(pos(x, y))).expect("placed");
    w.insert(oid(id), body).expect("a body");
    w.insert(oid(id), Collider { kind: shape_kind::BOX, size: half, ..Collider::default() }).expect("a shape");
}

/// What `past` has of one cell from the parting on, over the line and back.
fn only(past: &Past, own: &Past, cell: CellKey) -> PastPart {
    let part = past.part(&[(cell, false)], Frame(APART), Frame(MEET), Pos::ORIGIN, &|_, _, _| true);
    let bytes = part.expect("from before the parting").to_bytes().expect("physics with bytes");
    PastPart::from_bytes(&bytes, own).expect("as it was sent")
}

/// (@chunks-reviewer) The other side's history comes cell by cell. A box in the first one stands on a tile that lies in the second one, so the tile came along
/// with it. When the second cell comes, the box stays where it is, and so does its cell. Red with all taken out that lies in a cell that comes.
#[test]
fn what_stands_on_a_floor_of_the_next_cell_stays_when_that_comes() {
    let [stands, tile] = [91, 92];
    let more = |w: &mut World, k: MemberKey| {
        put(w, k, tile, [64.6, 0.1], [1.5, 0.1, 1.5], RigidBody::STATIC_DEFAULT);
        put(w, k, stands, [63.5, 0.45], [0.25; 3], light());
    };
    let t = two_in(more, |_, _| [vec![], vec![]]);
    let past = t.mine.r.past().expect("notes and states");
    let cells = [stands, tile].map(|x| t.mine.world().places().cell(oid(x)).expect("it lies there"));
    assert_ne!(cells[0], cells[1], "it tests nothing");
    let mut got = Past::default();
    cells.into_iter().for_each(|c| got.add(only(&past, &past, c), &past).expect("they go together"));
    for (f, (w, key)) in &got.states {
        let pe_physics::Keyframe::Grouped(image) = &**key else { panic!("by group") };
        assert!(w.store().exists(oid(stands)) && image.holds(oid(stands)), "{f:?}: the box is gone");
        assert!(cells.iter().all(|c| w.here().has(c)), "{f:?}: a cell is missing");
    }
    assert!(got.states.len() > 1);
}

/// The first one's memory of all places is `old`, and somebody else of the same side had them later, as in `truth`. That one gives the
/// cell that `thing` lies in there. What comes of it at the parting.
fn one_cell_of(thing: u128, old: &dyn Fn(&mut World, MemberKey), truth: &dyn Fn(&mut World, MemberKey)) -> OneCell {
    // It lacks a place far away: of a whole world nothing is ever old.
    let far = pos(144.0, 0.25).cell(ORDINARY);
    let with = |more: &dyn Fn(&mut World, MemberKey)| two_without([far, None], more, |_, _| [vec![], vec![]]);
    let (t, third) = (with(old), with(truth));
    let cell = third.mine.world().places().cell(oid(thing)).expect("it lies there");
    let like = t.mine.r.past().expect("notes and states");
    let newest = Newest::by(|(c, _), since, _| c.level >= ALL_FROM || since > Frame(APART));
    let mut own = Past { newest, ..like.clone() };
    let part = only(&third.mine.r.past().expect("notes and states"), &like, cell);
    own.add(part, &like).expect("they go together");
    let at = |p: &Past| p.states.range(Frame(APART)..).next().map(|(_, (w, key))| (w.clone(), key.clone()));
    OneCell { cell, was: at(&like).expect("a state"), is: at(&own).expect("a state").0 }
}

struct OneCell {
    cell: CellKey,
    /// With the old memory.
    was: (World, Arc<pe_physics::Keyframe>),
    is: World,
}

impl OneCell {
    /// Whether these two are one pile in the old copy.
    fn were_together(&self, a: u128, b: u128) -> bool {
        let pe_physics::Keyframe::Grouped(image) = &*self.was.1 else { panic!("by group") };
        image.group_of(oid(a)).is_some_and(|g| g.members.contains(&oid(b)))
    }

    /// `other` is gone, and so is the cell that it lay in, which is another one than what came.
    fn misses(&self, other: u128) {
        let its = self.was.0.places().cell(oid(other)).expect("it lay there");
        assert_ne!(its, self.cell, "it tests nothing");
        assert!(!self.is.store().exists(oid(other)), "it is still there");
        assert!(!self.is.here().has(&its) && self.is.here().has(&self.cell));
    }
}

fn light() -> RigidBody {
    RigidBody { density: MASS / 0.125, ..RigidBody::default() }
}

/// A box in an old copy lies against another one in the next cell, which in fact lay elsewhere. Whoever was there gives the first cell, and the box in it by itself. The
/// other one goes with the old pile, and its cell is missing from then on. Red with what comes put into the pile: the physics refuses that.
#[test]
fn what_lay_against_something_in_the_next_cell_goes_with_it() {
    let [first, against] = [91, 92];
    let with = |x: f64| {
        move |w: &mut World, k: MemberKey| {
            put(w, k, first, [63.75, 0.25], [0.25; 3], light());
            put(w, k, against, [x, 0.25], [0.25; 3], light());
        }
    };
    let got = one_cell_of(first, &with(64.245), &with(70.0));
    assert!(got.were_together(first, against), "it tests nothing");
    assert!(got.is.store().exists(oid(first)));
    got.misses(against);
}

/// The same with both in the next cell in the old copy. In fact the one had been carried to the first cell by then. Red with only what lies here in the cell that
/// comes looked at.
#[test]
fn what_was_carried_here_out_of_a_pile_elsewhere_leaves_that() {
    let [carried, against] = [91, 92];
    let with = |[a, b]: [f64; 2]| {
        move |w: &mut World, k: MemberKey| {
            put(w, k, carried, [a, 0.25], [0.25; 3], light());
            put(w, k, against, [b, 0.25], [0.25; 3], light());
        }
    };
    let got = one_cell_of(carried, &with([66.0, 66.495]), &with([60.0, 70.0]));
    assert!(got.were_together(carried, against), "it tests nothing");
    assert_eq!(got.is.places().cell(oid(carried)), Some(got.cell));
    got.misses(against);
}

/// (@chunks-reviewer) In the old copy a lamp belongs to a box. In fact somebody had taken it off and carried it to a place that doesn't come.
/// It isn't on the box any more. Red with only the things looked at, and not what belongs to them.
#[test]
fn what_was_taken_off_a_thing_is_not_on_it() {
    let [whole, lamp] = [91, 92];
    let with = |on: bool| {
        move |w: &mut World, k: MemberKey| {
            put(w, k, whole, [60.0, 0.25], [0.25; 3], light());
            let (above, at) = if on { (Some(oid(whole)), Pos::ORIGIN) } else { (None, pos(100.0, 2.0)) };
            w.create(oid(lamp), above, k, GENESIS).expect("made");
            w.insert(oid(lamp), Transform::at(at)).expect("placed");
            w.insert(oid(lamp), Light { intensity: 1.0, range: 5.0, color: [1.0; 3], ..Light::default() })
                .expect("lit");
        }
    };
    let got = one_cell_of(whole, &with(true), &with(false));
    assert_eq!(got.was.0.store().parent(oid(lamp)), Some(oid(whole)), "it tests nothing");
    assert!(got.is.store().exists(oid(whole)) && !got.is.store().exists(oid(lamp)));
    assert!(got.is.here().has(&got.cell));
}

/// (@chunks-reviewer) In the old copy a tile is fixed, and a box in the next cell stands on it. In fact somebody had let go of the tile, and
/// the box lay elsewhere. The box goes, and its cell is missing. Red with the tile put in alone: the physics refuses that, since the box leans on it.
#[test]
fn what_stood_on_something_fixed_goes_once_that_can_move() {
    let [tile, stands] = [91, 92];
    let with = |body: RigidBody, [x, y]: [f64; 2]| {
        move |w: &mut World, k: MemberKey| {
            put(w, k, tile, [63.4, 0.1], [1.5, 0.1, 1.5], body);
            put(w, k, stands, [x, y], [0.25; 3], light());
        }
    };
    let got = one_cell_of(tile, &with(RigidBody::STATIC_DEFAULT, [64.5, 0.45]), &with(light(), [70.0, 0.25]));
    assert!(got.is.store().exists(oid(tile)));
    got.misses(stands);
}

/// Whose version of the places is right that both did something in.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Is {
    /// They are worked out.
    Again,
    Mine,
    Theirs,
}

/// The two sides go into the first one's world, by way of [`Returns`]. `more`: they did already, and it is done once more. The places that both
/// did something in, but for the largest: everybody has those, so nobody's version is fetched.
fn goes_in(t: &mut Two, notes: &[Noted; 2], is: Is, more: bool) -> BTreeSet<CellKey> {
    let (mut cells, mut right, mut both) = (BTreeMap::new(), BTreeMap::new(), BTreeSet::new());
    for (c, v) in sort(Frame(APART), STRIP, [&notes[0], &notes[1]]) {
        match v {
            Verdict::Same => {}
            Verdict::From(s) => drop(right.insert(c, usize::from(s == Side::B))),
            Verdict::Again { from, .. } if is == Is::Again => {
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
    let stays: BTreeSet<CellKey> = cells.keys().chain(right.keys()).filter(|c| !fetch.contains(c)).copied().collect();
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
    let none = (&BTreeSet::new(), &BTreeSet::new());
    let together = small.put_together(own, &fetch, none.0, none.1, &Default::default()).expect("they go together");
    (t.mine.source, t.mine.source.changed) = (all, None);
    let heads = t.mine.source.heads(until);
    let root = t.mine.r.go_on(&together, &[], more.then_some(&stays), heads, &t.mine.source);
    let (root, now) = (root.expect("it is under way"), t.mine.r.frame().0);
    let is_in = (now + 1..now + 3_000).any(|f| {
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

/// Nothing comes of it at another frame than that of the small world, nor from a state that isn't there any more, and the running world
/// stays as it is.
#[test]
fn what_is_of_another_frame_doesn_t_go_in() {
    let t = two();
    let (mut again, fetch, named) = small(&t);
    assert!(!named.is_empty());
    let joins = |f: u64| t.mine.r.to_join(Frame(f), &t.mine.source);
    let later = joins(MEET + 1).expect("a state from before").run(
        &mut again,
        &fetch,
        &BTreeSet::new(),
        (&BTreeSet::new(), &Default::default()),
    );
    assert_eq!(later.err(), Some(pe_replica::replica::again::Failed::Refused));
    assert!(joins(NOW + 1).is_none());
    assert_eq!(
        joins(MEET)
            .expect("a state from before")
            .run(&mut again, &fetch, &BTreeSet::new(), (&BTreeSet::new(), &Default::default()))
            .map(|j| j.at()),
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
    let cells: BTreeMap<CellKey, Frame> = were.present.iter().map(|(c, s)| (*c, s.from)).collect();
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
        assert!(at(x).is_some(), "{x:?} isn't in it");
        assert_eq!(at(x), theirs.store().get::<Transform>(*x).copied(), "{x:?}");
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
            last: (Frame(2), 1, left.id()),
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
    let since = were.present.iter().find(|(c, _)| *c == stood).map(|(_, s)| (s.from, s.to));
    assert_eq!(since, Some((Frame(APART), None)), "{:?}", were.present);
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
    let joined = joins
        .run(&mut again, &fetch, &BTreeSet::new(), (&BTreeSet::new(), &Default::default()))
        .expect("they go together");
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
        let goes = Input::Present { centres: Centres::of(pos(150.0, 1.0), ORDINARY).expect("a place"), jumps: true };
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
fn what_hangs_on_something_that_was_deleted_elsewhere_is_let_go() {
    let_go_with_its_group(|by_b| push(by_b, 110, 32, [0.0, 0.0, 3.0]));
}

/// (@chunks-reviewer) The same if the second one takes the box off the group afterwards, so in the end it hangs on nothing on either side.
/// Red with only that looked at which hangs there in the end.
#[test]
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
    let (none, no_place) = (BTreeSet::new(), BTreeSet::new());
    let together = small.put_together(own, &no_place, &none, &no_place, &Default::default()).expect("they go together");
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
    let stands = |x| Input::Present { centres: Centres::of(pos(x, 1.0), ORDINARY).expect("a place"), jumps: false };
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
    let stands = |x| Input::Present { centres: Centres::of(pos(x, 1.0), ORDINARY).expect("a place"), jumps: false };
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
    let stands = |x| Input::Present { centres: Centres::of(pos(x, 1.0), ORDINARY).expect("a place"), jumps: false };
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
    let stands = |x| Input::Present { centres: Centres::of(pos(x, 1.0), ORDINARY).expect("a place"), jumps: false };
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
            let there =
                Input::Present { centres: Centres::of(pos(80.0, 1.0), ORDINARY).expect("a place"), jumps: false };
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
