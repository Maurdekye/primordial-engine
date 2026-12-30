//! (Regions, step 2; divergence.md 4.5f) A pull that takes what lies around the asker's body first, over real worlds by
//! cell. The donor serves one; the asker's replica is a stand-in that keeps what it is given, says what that rests on as
//! pe-replica's does, and checks two things of every portion: each record and body by the hash above it, and that whatever
//! isn't there lies in a cube it was told is missing.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use pe_diverge::msg::Msg;
use pe_diverge::{Config, Diverge, ImageEvent, LostWhy};
use pe_seams::cubes::octant_of;
use pe_seams::{
    Advance, CellKey, Cut, CutImport, CutRef, DomainId, EntryRef, EntrySource, Frame, FrameClock, FrameView, Hash,
    HostTime, ImportError, LeafKey, LineId, MemberKey, Near, Node, ObjectId, Offset, Outcome, PhysicsImage, Portion,
    PortionState, Pos, Record, Replica, SignedEntry, Tree, TreePath,
};
use pe_sim::Transform;
use pe_world::components::{Collider, RigidBody, body_kind, shape_kind};
use pe_world::places::Places;
use pe_world::{BlobStore, GENESIS, World};

const D: DomainId = DomainId(0);
const DONOR: MemberKey = MemberKey([1; 32]);
const ME: MemberKey = MemberKey([2; 32]);
const NS: i64 = 16_666_667;

/// Ids all over their space, as a game's random ones are.
fn oid(n: u64) -> ObjectId {
    ObjectId::from_u128(u128::from(n + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15_f39c_c060_5ced_c835))
}

fn at(p: [f64; 3]) -> Pos {
    Pos::ORIGIN.checked_add(Offset(p)).expect("in range")
}

/// A box of `size` at `p`: moving, in a group of its own, or fixed. Its physics are a hash of its id.
struct Boxes {
    w: World,
    statics: BTreeSet<ObjectId>,
    /// By least member.
    groups: BTreeMap<ObjectId, Vec<ObjectId>>,
}

fn body_hash(id: ObjectId) -> Hash {
    Hash::of("near.body", &id.to_u128().to_le_bytes())
}

impl Boxes {
    fn new() -> Boxes {
        let mut w = World::new(1, BlobStore::default());
        w.register_folders();
        w.go_by_cell(true);
        Boxes { w, statics: BTreeSet::new(), groups: BTreeMap::new() }
    }

    fn put(&mut self, id: ObjectId, parent: Option<ObjectId>, p: [f64; 3], size: f32, moves: bool) {
        self.w.create(id, parent, DONOR, GENESIS).expect("made");
        self.w.insert(id, Transform::at(at(p))).expect("placed");
        let kind = if moves { body_kind::DYNAMIC } else { body_kind::STATIC };
        self.w.insert(id, RigidBody { kind, ..RigidBody::STATIC_DEFAULT }).expect("a body");
        self.w.insert(id, Collider { kind: shape_kind::BOX, size: [size; 3], ..Collider::default() }).expect("a shape");
        if moves {
            self.groups.insert(id, vec![id]);
        } else {
            self.statics.insert(id);
        }
    }

    /// These moving ones touch: one group.
    fn join(&mut self, ids: &[ObjectId]) {
        ids.iter().for_each(|id| drop(self.groups.remove(id)));
        let mut ids = ids.to_vec();
        ids.sort_unstable();
        self.groups.insert(ids[0], ids);
    }

    fn done(mut self) -> Boxes {
        let trie =
            |ids: Vec<ObjectId>| pe_seams::Trie::new(ids.into_iter().map(|id| (id, body_hash(id))).collect::<Vec<_>>());
        let (statics, groups) =
            (trie(self.statics.iter().copied().collect()), trie(self.groups.keys().copied().collect()));
        self.w.set_bodies(statics, groups);
        self
    }
}

/// `n` boxes on flat ground around the origin, one each 4 m, every third of them moving, and a hill 800 m away.
fn field(n: u64) -> Boxes {
    let mut b = Boxes::new();
    let side = (n as f64).sqrt().ceil() as u64;
    for k in 0..n {
        let (x, z) = ((k % side) as f64 - side as f64 / 2.0, (k / side) as f64 - side as f64 / 2.0);
        b.put(oid(k), None, [x * 4.0 + 1.0, 0.5, z * 4.0 + 1.0], 0.5, k % 3 == 0);
    }
    b.put(oid(1_000_000), None, [800.0, 0.0, 0.0], 100.0, false);
    b
}

#[derive(Default)]
struct Nothing;

impl EntrySource for Nothing {
    fn entries_at(&self, _frame: Frame) -> Option<&[SignedEntry]> {
        Some(&[])
    }
    fn kept_from(&self) -> Frame {
        Frame(0)
    }
    fn take_changed_from(&mut self) -> Option<Frame> {
        None
    }
}

struct Clock;

impl FrameClock for Clock {
    fn rate_hz(&self) -> u32 {
        60
    }
    fn frame_at(&self, now: HostTime) -> Option<Frame> {
        Some(Frame((now.0 / NS) as u64))
    }
    fn host_time_of(&self, frame: Frame) -> HostTime {
        HostTime(frame.0 as i64 * NS)
    }
}

/// The donor's replica, which serves `truth`, and the asker's, which has some of it.
struct Stand {
    truth: Arc<Boxes>,
    places: Places,
    serves: bool,
    // The asker's.
    records: BTreeMap<LeafKey, Record>,
    blobs: BTreeMap<Hash, Bytes>,
    bodies: BTreeSet<ObjectId>,
    missing: Vec<CellKey>,
    state: PortionState,
    /// Ticks a portion is looked at, and stepped up to the present after that.
    looks: u32,
    steps: u32,
    left: u32,
    /// How often it was asked for room while it stepped.
    no_room: u32,
    /// How many records were in hand after each portion that was right, and the tick it was given at.
    portions: Vec<(usize, u32)>,
    whole: Option<CutImport>,
    tick: u32,
}

impl Stand {
    fn new(truth: &Arc<Boxes>, serves: bool) -> Stand {
        Stand {
            truth: truth.clone(),
            places: Places::new(&truth.w),
            serves,
            records: BTreeMap::new(),
            blobs: BTreeMap::new(),
            bodies: BTreeSet::new(),
            missing: Vec::new(),
            state: PortionState::Idle,
            looks: 1,
            steps: 2,
            left: 0,
            no_room: 0,
            portions: Vec::new(),
            whole: None,
            tick: 0,
        }
    }

    fn has(&self, id: ObjectId) -> bool {
        self.records.contains_key(&LeafKey::Placed(id))
    }

    /// What a portion rests on: everything above an object, all of a group, the physics of all of it.
    fn needs(&self) -> (Vec<ObjectId>, Vec<ObjectId>) {
        let store = self.truth.w.store();
        let here: Vec<ObjectId> = self.truth.w.store().objects().filter(|id| self.has(*id)).collect();
        let mut objects: BTreeSet<ObjectId> = here.iter().filter_map(|id| store.parent(*id)).collect();
        let mut bodies = BTreeSet::new();
        for (least, group) in &self.truth.groups {
            if group.iter().any(|id| self.has(*id)) {
                objects.extend(group);
                bodies.extend((!self.bodies.contains(least)).then_some(*least));
            }
        }
        bodies.extend(self.truth.statics.iter().filter(|id| self.has(**id) && !self.bodies.contains(id)));
        (objects.into_iter().filter(|id| !self.has(*id)).collect(), bodies.into_iter().collect())
    }

    /// Whatever isn't here lies in a cube that is named as missing: nothing is taken for gone.
    fn check_missing(&self) {
        for id in self.truth.w.store().objects().filter(|id| !self.has(*id)) {
            let cell = self.places.cell(id).expect("everything has a place here");
            let named = self.missing.iter().any(|c| *c == cell || octant_of(c, &cell).is_some());
            assert!(named, "{id:?} in {cell:?} isn't here, and no cube says so: {:?}", self.missing);
        }
    }

    fn step(&mut self) {
        self.tick += 1;
        self.left = self.left.saturating_sub(1);
        if self.left > 0 {
            return;
        }
        match self.state {
            PortionState::Making => {
                let (objects, bodies) = self.needs();
                if !objects.is_empty() || !bodies.is_empty() {
                    self.state = PortionState::Needs { objects, bodies };
                    return;
                }
                self.check_missing();
                self.portions.push((self.records.len(), self.tick));
                // The first one starts the world there and then.
                (self.state, self.left) = match self.portions.len() {
                    1 => (PortionState::Idle, 0),
                    _ => (PortionState::Stepping, self.steps),
                };
            }
            PortionState::Stepping => self.state = PortionState::Idle,
            _ => {}
        }
    }
}

impl Replica for Stand {
    fn domain(&self) -> DomainId {
        D
    }
    fn frame(&self) -> Frame {
        Frame(u64::from(self.tick))
    }
    fn set_budget(&mut self, _simulated: Duration) {}
    fn set_served(&mut self, _roots: &[Hash]) {}
    fn advance(&mut self, _present: Frame, _source: &mut dyn EntrySource) -> Advance {
        Advance::default()
    }
    fn outcome(&self, _entry: &EntryRef) -> Option<(Frame, Outcome)> {
        None
    }
    fn tree(&self, root: &Hash) -> Option<Box<dyn Tree + '_>> {
        (self.serves && *root == self.truth.w.root_hash(D)).then(|| Box::new(self.truth.w.tree(D)) as Box<dyn Tree>)
    }
    fn physics_image(&self, _root: &Hash) -> Option<PhysicsImage> {
        let global = self.truth.w.physics_global();
        self.serves.then(|| PhysicsImage { domain: D, frame: self.truth.w.frame(), global, bytes: Bytes::new() })
    }
    /// Here the ids of the bodies that came: a group's as a whole.
    fn physics_part(&self, _root: &Hash, ids: &[ObjectId]) -> Option<std::sync::mpsc::Receiver<Bytes>> {
        let (send, made) = std::sync::mpsc::channel();
        let bytes: Vec<u8> = ids.iter().flat_map(|id| id.to_u128().to_le_bytes()).collect();
        send.send(Bytes::from(bytes)).expect("held here");
        self.serves.then_some(made)
    }
    fn import_signed(
        &mut self,
        _frame: Frame,
        root: Hash,
        import: CutImport,
        _source: &mut dyn EntrySource,
    ) -> Result<Hash, ImportError> {
        self.whole = Some(import);
        Ok(root)
    }
    fn take_portion(&mut self, p: Portion, _source: &mut dyn EntrySource) {
        if p.starts {
            // Nothing of an earlier pull is any part of it.
            (self.records, self.blobs, self.bodies) = Default::default();
            (self.state, self.portions) = (PortionState::Idle, Vec::new());
        }
        assert!(matches!(self.state, PortionState::Idle | PortionState::Needs { .. }), "it had no room");
        let truth = self.truth.w.tree(D);
        assert_eq!(p.target_root, truth.root());
        for r in p.records {
            if let LeafKey::Placed(_) | LeafKey::Rows { .. } = r.key {
                let [_, domain, below @ ..] = &r.proof[..] else { panic!("no proof: {:?}", r.key) };
                let Node::Domain { objects, .. } = &**domain else { panic!("{domain:?}") };
                assert!(pe_seams::placed::proves(*objects, below, &r.key, &r.bytes), "{:?}", r.key);
            }
            assert!(self.records.insert(r.key, r).is_none(), "a record came twice");
        }
        self.blobs.extend(p.blobs.into_iter().map(|b| (Hash::plain(&b), b)));
        for part in p.bodies {
            self.bodies.extend(
                part.chunks(16).map(|b| ObjectId::from_u128(u128::from_le_bytes(b.try_into().expect("an id")))),
            );
        }
        self.missing = p.missing;
        (self.state, self.left) = (PortionState::Making, self.looks);
    }
    fn portion(&mut self, _source: &mut dyn EntrySource) -> PortionState {
        self.no_room += u32::from(self.state == PortionState::Stepping);
        self.state.clone()
    }
    fn view(&self) -> Arc<FrameView> {
        unreachable!("nobody looks")
    }
}

/// The donor and the asker with a line between them.
struct Two {
    d: [Diverge; 2],
    r: [Stand; 2],
    /// On their way: when they are there, to whom, and what.
    line: VecDeque<(u32, usize, Vec<u8>)>,
    /// Ticks each way, and the bytes a tick carries.
    delay: u32,
    wide: usize,
    sent: [Vec<Msg>; 2],
    events: Vec<ImageEvent>,
    tick: u32,
    stands: Pos,
    /// Drops from the donor's answers.
    lie: Option<fn(Msg) -> Msg>,
    busy_until: u32,
    /// Somebody else confirms the root at once.
    confirmed: bool,
    /// Nothing of the donor's gets through.
    dark: bool,
    /// The ticks at which something of the world was asked for.
    asked: Vec<u32>,
}

const KEYS: [MemberKey; 2] = [DONOR, ME];

impl Two {
    fn new(world: Boxes, stands: Pos) -> Two {
        let truth = Arc::new(world.done());
        let d = KEYS.map(|k| {
            let mut d = Diverge::new(k, Config::default());
            d.set_members(&KEYS);
            d.set_line(LineId::origin());
            d
        });
        let r = [Stand::new(&truth, true), Stand::new(&truth, false)];
        let (line, sent, events) = (VecDeque::new(), Default::default(), Vec::new());
        let wide = usize::MAX;
        Two {
            d,
            r,
            line,
            delay: 1,
            wide,
            sent,
            events,
            tick: 0,
            stands,
            lie: None,
            busy_until: 0,
            confirmed: true,
            dark: false,
            asked: Vec::new(),
        }
    }

    fn ask(&mut self) {
        self.d[1].ask_image(DONOR, LineId::origin(), Frame(1_000), None, HostTime(0));
    }

    fn step(&mut self) {
        self.tick += 1;
        let now = HostTime(i64::from(self.tick) * NS);
        let due: Vec<_> = {
            let n = self.line.iter().take_while(|m| m.0 <= self.tick).count();
            self.line.drain(..n).collect()
        };
        for (_, to, bytes) in due {
            self.d[to].receive(KEYS[1 - to], &bytes, &mut self.r[to], &mut Nothing, now, &Clock).expect("a message");
            self.drive(to, now);
        }
        self.d[1].stands_at(self.stands);
        for i in 0..2 {
            self.r[i].step();
            for o in self.d[i].tick(now, &Clock, &mut self.r[i], &mut Nothing) {
                if i == 0 && self.dark {
                    continue;
                }
                let mut m = Msg::decode(&o.bytes).expect("it reads back");
                if let (0, Some(lie)) = (i, self.lie) {
                    m = lie(m);
                }
                if let (
                    1,
                    Msg::NearRequest { .. }
                    | Msg::ThingsRequest { .. }
                    | Msg::RecordRequest { .. }
                    | Msg::GroupsRequest { .. },
                ) = (i, &m)
                {
                    self.asked.push(self.tick);
                }
                let bytes = m.encode().expect("a message").to_vec();
                self.sent[i].push(m);
                // The line carries one after the other.
                self.busy_until = self.busy_until.max(self.tick) + (bytes.len() / self.wide) as u32;
                let when = if i == 0 { self.busy_until } else { self.tick };
                self.line.push_back((when + self.delay, 1 - i, bytes));
            }
            self.drive(i, now);
        }
        self.line.make_contiguous().sort_by_key(|m| m.0);
    }

    fn drive(&mut self, i: usize, now: HostTime) {
        for ev in self.d[i].image_events() {
            match &ev {
                ImageEvent::Asked { asker, .. } => {
                    let (root, frame) = (self.r[0].truth.w.root_hash(D), self.r[0].truth.w.frame());
                    let stands = Some(self.stands);
                    self.d[0].serve_image_to(*asker, frame, root, vec![9; 64], Vec::new(), stands, &mut self.r[0]);
                }
                ImageEvent::Offered { donor, .. } => {
                    self.d[1].accept_near(*donor, &mut self.r[1], now);
                    if self.confirmed {
                        self.d[1].may_enter();
                    }
                }
                _ => {}
            }
            if i == 1 {
                self.events.push(ev);
            }
        }
    }

    /// Runs until the pull has ended, at most `most` ticks.
    fn run(&mut self, most: u32) {
        let ended = |e: &ImageEvent| {
            matches!(e, ImageEvent::Imported { .. } | ImageEvent::Lost { .. } | ImageEvent::ImportFailed { .. })
        };
        while !self.events.iter().any(ended) {
            assert!(self.tick < most, "it goes on and on: {:?}, {:?}", self.events, self.r[1].portions);
            self.step();
        }
    }

    fn entered(&self) -> bool {
        self.events.iter().any(|e| matches!(e, ImageEvent::Entered { .. }))
    }

    /// The asker has the donor's world: the same root, from what came alone.
    fn has_it_all(&self) {
        assert!(matches!(self.events.last(), Some(ImageEvent::Imported { .. })), "{:?}", self.events);
        let (a, truth) = (&self.r[1], &self.r[0].truth.w);
        let at = CutRef { line: truth.line(), height: 1, frame: truth.frame() };
        let physics = PhysicsImage { domain: D, frame: at.frame, global: truth.physics_global(), bytes: Bytes::new() };
        let import = a.whole.clone().unwrap_or_else(|| CutImport {
            cut: Cut { at, heads: Vec::new() },
            target_root: truth.root_hash(D),
            blobs: a.blobs.values().cloned().collect(),
            records: a.records.values().cloned().collect(),
            absent: Vec::new(),
            physics: Some(physics),
        });
        let mut bare = World::new(1, BlobStore::default());
        bare.go_by_cell(true);
        assert_eq!(bare.import(D, &import).expect("a whole world").root_hash(D), truth.root_hash(D));
    }
}

/// What is around the body is there after a few round trips, however large the world, and nothing that could reach into it is
/// missing then. The rest follows, in few portions, up to exactly the donor's world. Red with a cube called empty, or left out
/// unnamed: `Stand::check_missing`.
#[test]
fn what_is_around_the_body_comes_first_and_in_the_end_everything_is_here() {
    let mut first = Vec::new();
    for n in [1_000, 10_000] {
        let me = at([3.0, 0.0, 3.0]);
        let mut two = Two::new(field(n), me);
        two.ask();
        while !two.entered() {
            assert!(two.tick < 200, "{:?}", two.events);
            two.step();
        }
        first.push((two.tick, two.r[1].portions[0].0));
        let near = Near { at: me, metres: 16, eighths: 1 };
        let a = &two.r[1];
        for id in a.truth.w.store().objects() {
            let cell = a.places.cell(id).expect("a place");
            assert!(a.has(id) || !near.has(&cell), "{id:?} in {cell:?} can reach to where the body is");
        }
        two.run(2_000);
        two.has_it_all();
        let portions = &two.r[1].portions;
        assert!((2..=8).contains(&portions.len()), "{n}: {portions:?}");
        // Each at least as much as all before it, but for the last.
        let sizes: Vec<usize> = portions.iter().map(|p| p.0).collect();
        assert!(sizes.windows(2).rev().skip(1).all(|w| w[1] * 10 >= w[0] * 15), "{n}: {sizes:?}");
        assert_eq!((two.d[0].counters().serve_refused, two.d[1].counters().source_faults), (0, 0));
    }
    let [(t1, r1), (t2, r2)] = first[..] else { unreachable!() };
    assert!(t2 <= t1 + 2 && r2 <= r1 + 100, "the way in grows with the world: {first:?}");
}

/// A world that comes in one go is imported in one, as ever: nothing of it goes to the replica as a portion.
#[test]
fn a_small_world_goes_in_as_one() {
    let mut b = Boxes::new();
    for k in 0..12 {
        b.put(oid(k), None, [k as f64, 0.5, 0.0], 0.5, k % 2 == 0);
    }
    let mut two = Two::new(b, at([1.0, 0.0, 0.0]));
    two.ask();
    two.run(200);
    two.has_it_all();
    assert!(two.r[1].portions.is_empty() && !two.entered() && two.r[1].whole.is_some());
}

/// What a portion rests on comes with it, wherever it lies: what hangs above a box, and all of a group that ends elsewhere. Red
/// with the portion taken without.
#[test]
fn what_the_surroundings_rest_on_comes_with_them() {
    let mut b = field(1_000);
    let (above, box_here, far) = (oid(2_000_001), oid(2_000_002), oid(2_000_003));
    b.w.create(above, None, DONOR, GENESIS).expect("made");
    b.w.insert(above, Transform::at(at([5_000.0, 0.0, 0.0]))).expect("placed");
    b.w.create(box_here, Some(above), DONOR, GENESIS).expect("made");
    // As it lies in the one above: at 2, 3, 2 in the world.
    b.w.insert(box_here, Transform::local([-4_998.0, 3.0, 2.0])).expect("placed");
    // A chain of three, the last one 300 m away.
    let chain = [oid(2_000_010), oid(2_000_011), far];
    for (n, id) in chain.iter().enumerate() {
        b.put(*id, None, [2.0 + 150.0 * n as f64, 4.0, 2.0], 0.5, true);
    }
    b.join(&chain);
    let mut two = Two::new(b, at([3.0, 0.0, 3.0]));
    two.ask();
    while !two.entered() {
        assert!(two.tick < 200, "{:?}", two.events);
        two.step();
    }
    let a = &two.r[1];
    let has = [box_here, above, chain[0], chain[1], chain[2]].map(|id| a.has(id));
    assert_eq!(has, [true; 5], "{:?}", a.portions);
    assert!(a.portions[0].0 < 900, "and the rest wasn't waited for: {:?}", a.portions);
    two.run(2_000);
    two.has_it_all();
}

/// Somebody walks on while a slow line still brings the rest: what they come close to is there before they are, also what came with a
/// wide ring before and would wait for a large portion. Red with the order going by where they stood at first, without
/// `Place::look_close`, and with the single things that a wide ring named fetched before it.
#[test]
fn what_the_body_walks_up_to_comes_next() {
    let mut two = Two::new(field(10_000), at([0.0, 0.0, 0.0]));
    // About 1 Mbit/s, so that the field takes about a minute and a half.
    (two.wide, two.delay) = (2_000, 3);
    two.ask();
    while !two.entered() {
        two.step();
    }
    // 1.5 m/s in one direction, over 150 m of the field.
    let (mut x, mut waited) = (0.0, 0);
    while x < 150.0 && !two.events.iter().any(|e| matches!(e, ImageEvent::Imported { .. })) {
        x += 1.5 / 60.0;
        two.stands = at([x, 0.0, 0.0]);
        two.step();
        // The box underfoot, in the present world: that of the last portion.
        let a = &two.r[1];
        let near = Near { at: at([x, 0.0, 0.0]), metres: 1, eighths: 0 };
        let lacks = |c: &CellKey| near.has(c) && c.level == -5;
        if a.missing.iter().any(lacks) {
            waited += 1;
            if waited % 60 == 1 {
                let which: Vec<_> = a.missing.iter().filter(|c| lacks(c)).collect();
                println!("{} at {x:.1}: {which:?} of {}, {:?}", two.tick, a.missing.len(), a.portions);
            }
        }
    }
    println!("{} ticks, {x:.1} m, {:?}", two.tick, two.r[1].portions);
    assert_eq!(waited, 0, "ticks over a place that wasn't here");
}

/// The donor turns away what was asked for, and by the time it may be asked again the body is so far off that none of it lies in
/// the ring being fetched. The pull goes on all the same, up to the whole world. Red without the look at that in `Diverge::tick`:
/// nothing is under way any more, so nothing ever says that the ring is done.
#[test]
fn a_pull_goes_on_after_it_was_turned_away_and_the_body_went_on() {
    let mut two = Two::new(field(10_000), at([0.0, 0.0, 0.0]));
    (two.wide, two.delay) = (2_000, 3);
    two.ask();
    while !two.entered() {
        assert!(two.tick < 2_000, "{:?}", two.events);
        two.step();
    }
    two.stands = at([-20_000.0, 0.0, 0.0]);
    two.lie = Some(|m| match m {
        Msg::NodeReply { at, root, re, .. } | Msg::RecordReply { at, root, re, .. } => {
            Msg::Busy { at, root, re, retry_after_us: 100_000 }
        }
        m => m,
    });
    let from = two.sent[0].len();
    for _ in 0..10 {
        two.step();
    }
    let away = two.sent[0][from..].iter().filter(|m| matches!(m, Msg::Busy { .. })).count();
    assert!(away > 0, "something was turned away");
    (two.lie, two.wide) = (None, usize::MAX);
    two.run(two.tick + 3_000);
    two.has_it_all();
}

/// While the replica steps a portion up to the present, 40 s each time, the rest is asked for all along: for somebody who walks, and
/// for somebody who stands still, for whom all of a ring is here before the replica has room again. Red for the one who stands with the
/// next portion waited for as soon as it is due, with nothing asked meanwhile.
#[test]
fn the_ground_ahead_is_fetched_while_a_portion_is_stepped() {
    for a_tick in [1.5 / 60.0, 0.0] {
        let mut two = Two::new(field(10_000), at([0.0, 0.0, 0.0]));
        // A ring is all here after about half of that time.
        (two.wide, two.delay, two.r[1].steps) = (4_000, 3, 2_400);
        two.ask();
        while !two.entered() {
            two.step();
        }
        let (from, mut x) = (two.tick, 0.0);
        while !two.events.iter().any(|e| matches!(e, ImageEvent::Imported { .. })) {
            assert!(two.tick < 30_000, "{:?}", two.r[1].portions);
            x += a_tick;
            two.stands = at([x, 0.0, 0.0]);
            two.step();
        }
        two.has_it_all();
        let asked: Vec<u32> = two.asked.iter().copied().filter(|t| *t >= from).collect();
        let still = asked.windows(2).map(|w| w[1] - w[0]).max().expect("the rest was asked for");
        println!(
            "{x} m, {} ticks, {} requests, {still} ticks between two at most, {:?}",
            two.tick,
            asked.len(),
            two.r[1].portions
        );
        assert!(two.r[1].portions.len() >= 3, "stepped several times: {:?}", two.r[1].portions);
        assert!(two.r[1].no_room > 0, "no ring was here before the replica had room: this shows nothing");
        assert!(still < 240, "nothing asked for {still} ticks, {x} m on");
    }
}

/// The donor falls silent while a portion rests on more. Asked again, for the very same frame, the pull starts afresh: what came
/// before is no part of it. Red with the second pull's first portion taken for more of the old one.
#[test]
fn a_second_pull_of_the_same_frame_starts_afresh() {
    let mut b = field(1_000);
    let chain = [oid(2_000_010), oid(2_000_011), oid(2_000_012)];
    for (n, id) in chain.iter().enumerate() {
        b.put(*id, None, [2.0 + 150.0 * n as f64, 4.0, 2.0], 0.5, true);
    }
    b.join(&chain);
    let mut two = Two::new(b, at([3.0, 0.0, 3.0]));
    two.ask();
    while !matches!(two.r[1].state, PortionState::Needs { .. }) {
        assert!(two.tick < 200 && !two.entered(), "{:?}", two.events);
        two.step();
    }
    two.dark = true;
    while !two.events.iter().any(|e| matches!(e, ImageEvent::Lost { why: LostWhy::Silent, .. })) {
        assert!(two.tick < 3_000, "{:?}", two.events);
        two.step();
    }
    assert!(!two.r[1].records.is_empty(), "what the first pull left behind");
    two.dark = false;
    two.events.clear();
    let now = HostTime(i64::from(two.tick) * NS);
    two.d[1].ask_image(DONOR, LineId::origin(), Frame(1_000), None, now);
    two.run(6_000);
    two.has_it_all();
    assert!(two.entered());
}

/// Things hang under one another as deep as somebody built them, each far from the next, and every try of a portion shows one
/// more. An honest donor isn't blamed for that. Red with eight tries at most.
#[test]
fn a_long_chain_of_things_is_no_fault_of_the_donor_s() {
    let mut b = field(1_000);
    let link = |n: u64| oid(3_000_000 + n);
    b.w.create(link(0), None, DONOR, GENESIS).expect("made");
    b.w.insert(link(0), Transform::at(at([24_000.0, 0.0, 0.0]))).expect("placed");
    for n in 1..=12 {
        b.w.create(link(n), Some(link(n - 1)), DONOR, GENESIS).expect("made");
        // Each 2 km nearer, the last one at the origin.
        b.w.insert(link(n), Transform::local([-2_000.0, 0.0, 0.0])).expect("placed");
    }
    let mut two = Two::new(b, at([3.0, 0.0, 3.0]));
    two.ask();
    two.run(2_000);
    two.has_it_all();
    assert!(two.entered());
    assert_eq!(two.d[1].counters().source_faults, 0);
}

/// The replica takes half a minute to look at a portion, and nothing is asked for meanwhile: the donor hears from the asker all the
/// same, and doesn't let the image go. Red without that sign of life.
#[test]
fn a_portion_that_takes_long_to_put_together_keeps_the_image() {
    let mut two = Two::new(field(1_000), at([3.0, 0.0, 3.0]));
    two.r[1].looks = 30 * 60;
    two.ask();
    two.run(30 * 60 * 8);
    two.has_it_all();
}

/// A donor that names something and doesn't give it is left, before anything rests on it.
#[test]
fn a_donor_that_leaves_something_out_is_left() {
    let mut two = Two::new(field(1_000), at([3.0, 0.0, 3.0]));
    // It answers every request for a place with the nodes alone, as if there were no records.
    two.lie = Some(|m| match m {
        Msg::RecordReply { at, root, re, part, .. } => Msg::NodeReply { at, root, re, part, nodes: Vec::new() },
        m => m,
    });
    two.ask();
    two.run(3_000);
    assert!(matches!(two.events.last(), Some(ImageEvent::Lost { why: LostWhy::NotHeld | LostWhy::BadParts, .. })));
    assert!(!two.entered() && two.r[1].portions.is_empty(), "{:?}", two.events);
}

/// While the replica is busy with one portion the next waits, and the donor doesn't take the silence for the end.
#[test]
fn a_portion_waits_for_the_last_one_however_long_that_takes() {
    let mut two = Two::new(field(4_000), at([3.0, 0.0, 3.0]));
    // 45 s for each: longer than a donor holds an image nobody asks about.
    two.r[1].steps = 45 * 60;
    two.ask();
    two.run(45 * 60 * 10);
    two.has_it_all();
    let given: Vec<u32> = two.r[1].portions.iter().map(|p| p.1).collect();
    assert!(given.windows(2).skip(1).all(|w| w[1] - w[0] >= 45 * 60), "{given:?}");
}

/// Until somebody but the giver confirms the root, nothing goes to the replica, and the rest is fetched meanwhile. Confirmed on the
/// way, what is here goes in then; never confirmed, all of it goes in as one, which holds it against the signed root. Red with
/// the first portion given without asking.
#[test]
fn a_root_that_nobody_confirms_lets_nobody_in_before_the_world_is_whole() {
    let mut two = Two::new(field(4_000), at([3.0, 0.0, 3.0]));
    (two.confirmed, two.wide) = (false, 4_000);
    two.ask();
    two.run(5_000);
    two.has_it_all();
    assert!(!two.entered() && two.r[1].portions.is_empty() && two.r[1].whole.is_some());

    let mut two = Two::new(field(4_000), at([3.0, 0.0, 3.0]));
    (two.confirmed, two.wide) = (false, 4_000);
    two.ask();
    while two.tick < 60 {
        two.step();
        assert!(two.r[1].portions.is_empty() && !two.entered(), "in at {}", two.tick);
    }
    two.d[1].may_enter();
    two.run(5_000);
    two.has_it_all();
    assert!(two.entered() && two.r[1].portions.len() >= 2, "{:?}", two.r[1].portions);
}

/// Two join at the same moment, and one asks the other how the world begins: whoever hasn't got a world either says that they can't tell, for
/// the frame asked for, and knows from then on that the other one joins too. Asked for a place they say nothing, and whoever has a world and doesn't know the asker says nothing at all. Red with the
/// request of a stranger dropped by whoever knows nobody yet: each of the two waited for the other.
#[test]
fn whoever_has_no_world_yet_says_so_to_somebody_else_who_joins() {
    let mut two = Two::new(field(100), at([3.0, 0.0, 3.0]));
    let (line, now) = (LineId::origin(), HostTime(NS));
    let centres = pe_seams::presence::Centres::of(Pos::ORIGIN, pe_seams::presence::ORDINARY).expect("a place");
    let zone = pe_seams::presence::Zone { centres, cells: 1 };
    let place = pe_diverge::CellAsk {
        cell: CellKey { level: pe_seams::presence::ORDINARY, c: [0; 3] },
        within: false,
        have: None,
    };
    let mut says = |knows: &[MemberKey], start: bool| {
        two.d[0].set_members(knows);
        two.d[1].set_members(&[]);
        match start {
            true => two.d[1].cells().ask_common(line, DONOR, (Some(Frame(240)), &zone), true, now),
            false => two.d[1].cells().ask_hashes(line, DONOR, (Frame(240), &zone), &[place], now),
        }
        for m in two.d[1].tick(now, &Clock, &mut two.r[1], &mut Nothing) {
            two.d[0].receive(ME, &m.bytes, &mut two.r[0], &mut Nothing, now, &Clock).expect("a message");
        }
        assert!(two.d[0].cells().events().is_empty(), "nothing is left for later");
        let joins_too = two.d[0].cells().who_joins_too().contains(&ME);
        for m in two.d[0].tick(now, &Clock, &mut two.r[0], &mut Nothing) {
            two.d[1].receive(DONOR, &m.bytes, &mut two.r[1], &mut Nothing, now, &Clock).expect("a message");
        }
        let heard = |e: pe_diverge::CellEvent| match e {
            pe_diverge::CellEvent::Hashes { from, at, cells, .. } => Some((from, at, cells[0].1)),
            _ => None,
        };
        (two.d[1].cells().events().into_iter().filter_map(heard).collect::<Vec<_>>(), joins_too)
    };
    assert_eq!(says(&[], true), (vec![(DONOR, Frame(240), pe_diverge::Says::NotWhole)], true));
    assert_eq!(says(&[], false), (vec![], false));
    assert_eq!(says(&[DONOR], true), (vec![], false), "to a stranger");
}

/// Somebody else is asked for what they signed at the image's very frame, and their answer is no offer: the fetch goes on, and
/// nothing of theirs is fetched.
#[test]
fn a_witness_is_asked_at_the_image_s_frame_and_offers_nothing() {
    let other = MemberKey([3; 32]);
    let mut two = Two::new(field(1_000), at([3.0, 0.0, 3.0]));
    two.d[1].set_members(&[DONOR, ME, other]);
    two.ask();
    while !two.events.iter().any(|e| matches!(e, ImageEvent::Offered { .. })) {
        two.step();
    }
    let (frame, root) = (two.r[0].truth.w.frame(), two.r[0].truth.w.root_hash(D));
    two.d[1].ask_witness(other);
    two.d[1].ask_witness(DONOR);
    let now = HostTime(i64::from(two.tick) * NS);
    let out = two.d[1].tick(now, &Clock, &mut two.r[1], &mut Nothing);
    let asked: Vec<_> = (out.iter().map(|o| (o.to, Msg::decode(&o.bytes).expect("it reads back"))))
        .filter_map(|(to, m)| match m {
            Msg::ImageAsk { at, at_least, .. } => Some((to, at.frame, at_least)),
            _ => None,
        })
        .collect();
    assert_eq!(asked, [(other, frame, Some(frame))], "the giver isn't asked about its own word");
    // What was sent beside it isn't lost.
    let (a, sent) = (two.tick + 1, out.into_iter().filter(|o| o.to == DONOR));
    two.line.extend(sent.map(|o| (a, 0, o.bytes.to_vec())));
    let at = pe_diverge::msg::Key::new(LineId::origin(), frame);
    let said =
        Msg::ImageAt { at, root, sig: vec![8; 64], heads: Vec::new(), stands: None }.encode().expect("a message");
    for _ in 0..2 {
        two.d[1].receive(other, &said, &mut two.r[1], &mut Nothing, now, &Clock).expect("a message");
    }
    two.drive(1, now);
    let told =
        |e: &&ImageEvent| matches!(e, ImageEvent::Witness { from, at: Some(at) } if *from == other && at.root == root);
    assert_eq!(two.events.iter().filter(told).count(), 1, "{:?}", two.events);
    two.run(2_000);
    two.has_it_all();
    assert_eq!(two.events.iter().filter(|e| matches!(e, ImageEvent::Offered { .. })).count(), 1);
}

/// Only what is near is asked for at first, by a path at most: nothing of the hill but its name.
#[test]
fn the_first_request_names_the_place() {
    let mut two = Two::new(field(1_000), at([3.0, 0.0, 3.0]));
    two.ask();
    two.run(2_000);
    let asks: Vec<&Msg> = two.sent[1].iter().filter(|m| !matches!(m, Msg::ImageAsk { .. })).collect();
    let Msg::NearRequest { near, paths, .. } = asks[0] else { panic!("{:?}", asks[0]) };
    assert_eq!((near.metres, near.eighths, &paths[..]), (16, 1, &[TreePath::World][..]));
    assert!(asks.iter().all(|m| !matches!(m, Msg::NodeRequest { .. })), "all of it by the place");
}
