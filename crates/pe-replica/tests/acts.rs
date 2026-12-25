//! A script's physical commands on the real replica (world-model.md 7.9, 8.2; G2 and G3 of the tower world): a copy
//! of a template with a launch velocity, a velocity on an existing body, and a placed player. A fake runner without
//! wasm calls pe-world's side (`StageWorld::acts`) as pe-logic's runner does, so these test the world's and the
//! replica's parts: `after_logic`, the effects and `reconcile`, through rollback and replay. pe-logic's parse and
//! apply have their own tests.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use pe_replica::logic::{ScriptRow, StageOutcome, StageWorld};
use pe_replica::mock::MockClock;
use pe_replica::reach_probe;
use pe_replica::{PeWorld, ReplicaConfig, ReplicaImpl, ScriptRunner};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{
    Class, DomainId, EntrySource, Frame, Hash, HostTime, LineId, ObjectId, Offset, Outcome, Pos, Replica, SignedEntry,
    Stage,
};
use pe_sim::{Component, SimStore, Transform};
use pe_world::acts::{ActError, Launch};
use pe_world::components::Collider;
use pe_world::edit::{Actor, AssetTarget, Op, Row, Target, Transaction};
use pe_world::preset::{Preset, Session, find, m1_session, plane_names as n};
use pe_world::script::{ScriptTouch, tag_desc};
use pe_world::{BlobRef, BlobStore, HandPose, Input, World, perm};

const LINE: LineId = LineId(Hash([7; 32]));
const K: u64 = 8;
const CLOCK: MockClock = MockClock { rate: pe_seams::SimRate::DEFAULT, start: HostTime(1_000_000_000) };
const MODULE: Hash = Hash([3; 32]);
/// The object the fake's copies derive their ids from (any id: the runner's spawner).
fn spawner() -> ObjectId {
    ObjectId::from_u128(0x5ba3)
}

fn keys() -> TestKeys {
    TestKeys::new(3, 2)
}

fn plane() -> World {
    let keys = keys();
    let s = Session {
        seed: 5,
        origin: Pos::ORIGIN,
        preset: Preset::Plane,
        line: LINE,
        rate: pe_seams::SimRate::DEFAULT,
        gravity: pe_world::GRAVITY,
        agree: b"pe-agree's settings".to_vec(),
        members: vec![(keys.key(0), perm::ADMIN | perm::EDITOR), (keys.key(1), perm::EDITOR)],
    };
    m1_session(&s, BlobStore::default()).expect("the plane")
}

fn archive() -> Bytes {
    pe_world::script::pack_source(&[("src/lib.rs", b"// the cannon\n".as_slice())]).expect("an archive").into()
}

fn v1() -> Hash {
    Hash(BlobRef::of(&archive()).hash)
}

fn tx(ops: Vec<Op>) -> Transaction {
    Transaction { inline: vec![], actor: Actor::Person, label: None, preconditions: vec![], ops, blobs: vec![] }
}

fn row<T: Component>(v: T) -> Row {
    Row { component: T::ID, instance: 0, bytes: bytemuck::bytes_of(&v).to_vec() }
}

/// The plane with the fake's script committed by member 0 at frame 0 (it activates at the end of frame 0) and its tag
/// on `tagged`. Later entries are member 1's, so no two builders share a chain.
fn scripted(tagged: &[ObjectId]) -> World {
    let mut w = plane();
    let keys = keys();
    let mut b = EntryBuilder::on_line(&keys, 0, LINE);
    let commit = tx(vec![
        Op::Register { components: vec![tag_desc(&v1())], modes: vec![] },
        Op::commit_script(AssetTarget::New(0), None, archive(), Hash([1; 32]), Hash([2; 32]), MODULE, 0),
    ]);
    let e = b.next(Class::Edit, Frame(0), Bytes::from(commit.encode()));
    assert!(matches!(w.apply_edit(Frame(0), &e).0, Outcome::Applied { .. }));
    // With two members the author's attestation is not a quorum (logic.md 6.2a): member 1 attests too. Its entry is on
    // a chain of its own (a restart's nonce), so the tests' member-1 builders still start their chains fresh.
    let asset = pe_world::script::asset_created(e.entry.line, e.entry.author, e.entry.chain, e.entry.seq, 0);
    let voter = EntryBuilder::on_line(&keys, 1, LINE);
    let attest = tx(vec![Op::AttestBuild { script: asset, version: v1(), module: MODULE }]);
    let mut a = voter.clone().next_unsigned(Class::Edit, Frame(0), Bytes::from(attest.encode()));
    a.nonce = Some(keys.nonce(1, 1));
    a.chain = pe_seams::ChainId::new(LINE, keys.key(1), keys.nonce(1, 1));
    assert!(matches!(w.apply_edit(Frame(0), &voter.sign(a)).0, Outcome::Applied { .. }), "member 1's attestation");
    assert_eq!(w.end_frame(Frame(0)).activated.len(), 1);
    for &o in tagged {
        let tag = Row { component: tag_desc(&v1()).id(), instance: 0, bytes: vec![] };
        let e = b.next(
            Class::Edit,
            Frame(0),
            Bytes::from(tx(vec![Op::SetRow { id: Target::Existing(o), row: tag }]).encode()),
        );
        assert!(matches!(w.apply_edit(Frame(0), &e).0, Outcome::Applied { .. }), "tag {o:?}");
    }
    w
}

fn pos(x: f64, y: f64, z: f64) -> Pos {
    Pos::ORIGIN.checked_add(Offset([x, y, z])).expect("in range")
}

/// What the fake does in a frame's pre-physics stage.
#[derive(Clone, Debug)]
enum Act {
    /// Copy the template `name` to `at` with this launch.
    Copy {
        name: &'static str,
        at: [f64; 3],
        linear: [f32; 3],
        angular: [f32; 3],
    },
    Velocity {
        object: ObjectId,
        linear: [f32; 3],
    },
    Place {
        body: ObjectId,
        feet: [f64; 3],
    },
}

/// A runner without wasm: in each frame's pre-physics stage it gives that frame's acts through the world's side, as
/// pe-logic's runner does after parsing, and reports what they did, with what they touched (logic.md 3.5a: a target,
/// each copied id; a copy reads the world's shape count, so `reads_other`). Stateless, so a replay runs alike.
struct Fake {
    acts: BTreeMap<u64, Vec<Act>>,
    templates: BTreeMap<&'static str, ObjectId>,
}

impl ScriptRunner for Fake {
    fn identity(&self) -> Bytes {
        Bytes::from_static(b"the test cannon, version 1")
    }

    fn holds(&self, module: &Hash) -> bool {
        *module == MODULE
    }

    fn module(&self, module: &Hash) -> Option<Bytes> {
        self.holds(module).then(|| Bytes::from_static(b"cannon"))
    }

    fn run_stage(
        &mut self,
        stage: Stage,
        scripts: &[ScriptRow],
        store: &mut SimStore,
        w: &StageWorld<'_>,
    ) -> StageOutcome {
        let mut out = StageOutcome::default();
        if stage != Stage::LogicPrePhysics || scripts.is_empty() {
            return out;
        }
        let acts = w.acts.expect("pe-world gives its side");
        let tag = tag_desc(&scripts[0].version).id();
        let mut n = 0u32;
        let mut touch = ScriptTouch { script: scripts[0].asset, ..ScriptTouch::default() };
        for act in self.acts.get(&w.frame.0).into_iter().flatten() {
            match *act {
                Act::Copy { name, at, linear, angular } => {
                    let mut next = || {
                        n += 1;
                        ObjectId::spawned(w.line, spawner(), w.frame, n - 1)
                    };
                    let ids = acts.copy(
                        store,
                        self.templates[name],
                        pos(at[0], at[1], at[2]),
                        [0.0, 0.0, 0.0, 1.0],
                        |store, n| acts.shapes_fit(store, n, || None),
                        &mut next,
                    );
                    touch.reads_other = true;
                    for id in ids.expect("the copy is taken") {
                        touch.touched.push(id);
                        store.insert_raw(tag, id, &[]).expect("the tag");
                        out.report.copied.push(id);
                        out.report.launched.push(Launch { object: id, linear, angular });
                    }
                }
                Act::Velocity { object, linear } => {
                    touch.touched.push(object);
                    match acts.velocity(store, object) {
                        Ok(()) => out.report.launched.push(Launch { object, linear, angular: [0.0; 3] }),
                        Err(ActError::Refused(_)) => {}
                        Err(ActError::Fault(f)) => panic!("{f}"),
                    }
                }
                Act::Place { body, feet } => {
                    touch.touched.push(body);
                    let by = acts.giver(store, body);
                    acts.place(store, &[1; 32], by, body, pos(feet[0], feet[1], feet[2])).expect("the place is taken");
                    out.report.placed.push(body);
                }
            }
        }
        if !touch.touched.is_empty() {
            touch.touched.sort();
            touch.touched.dedup();
            out.report.scripts.push(touch);
        }
        out
    }
}

#[derive(Default)]
struct Source {
    entries: BTreeMap<Frame, Vec<SignedEntry>>,
    changed: Option<Frame>,
}

impl Source {
    fn add(&mut self, e: SignedEntry) {
        let f = e.entry.stamp;
        let at = self.entries.entry(f).or_default();
        at.push(e);
        at.sort_by_key(|e| (e.entry.chain, e.entry.seq));
        self.changed = Some(self.changed.map_or(f, |c| c.min(f)));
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
}

fn replica(world: World, acts: &BTreeMap<u64, Vec<Act>>, workers: i32) -> ReplicaImpl<PeWorld> {
    let templates = [n::BOX, n::SPHERE].into_iter().map(|t| (t, find(&world, t).expect("a template"))).collect();
    let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
    // M2 F6 E: a floor frozen at 0, as before (the scene drives no finalize).
    config.on_loop_cap = u64::MAX;
    config.cut_every = K;
    config.physics = config.physics.with_workers(workers);
    let fake = Fake { acts: acts.clone(), templates };
    ReplicaImpl::new(PeWorld::new(world, DomainId(0)), config).expect("a replica").with_runner(Box::new(fake))
}

fn roots(r: &mut ReplicaImpl<PeWorld>, to: u64) -> Vec<(u64, Hash)> {
    (0..=to).step_by(K as usize).filter_map(|f| r.grid_root(Frame(f)).map(|h| (f, h))).collect()
}

fn at(r: &ReplicaImpl<PeWorld>, id: ObjectId) -> [f64; 3] {
    (r.world().world().store().world_transform(id).expect("placed").pos - Pos::ORIGIN).0
}

/// The body's linear velocity in the physics (`BodyState` rows are written only at a cut).
fn speed(r: &ReplicaImpl<PeWorld>, id: ObjectId) -> [f32; 3] {
    r.physics().velocity(id).expect("a body").0
}

/// An unrelated late edit at `f` (a box dropped far away), to roll the replica back across what the script did.
fn late_box(b: &mut EntryBuilder, f: u64) -> SignedEntry {
    let spawned = find(&plane(), n::SPAWNED).expect("Spawned");
    let ops = vec![
        Op::Copy {
            source: Target::Existing(find(&plane(), n::BOX).expect("Box")),
            new: 0,
            parent: Target::Existing(spawned),
            index: None,
            size: 1,
            of: pe_world::edit::copied_mark(&[find(&plane(), n::BOX).expect("Box")]),
        },
        Op::SetRow { id: Target::New(0), row: row(Transform::local([20.0, 0.5, 20.0])) },
    ];
    b.next(Class::Edit, Frame(f), Bytes::from(tx(ops).encode()))
}

/// G3: a copy of the sphere template launched at 8 m/s along -z leaves at that speed, and a replay across the launch
/// (a late entry before it), with 1 or 8 physics workers, reaches the same roots.
#[test]
fn a_copied_template_leaves_with_its_launch_and_replays_to_the_same_roots() {
    let world = scripted(&[]);
    let acts = BTreeMap::from([(
        20,
        vec![Act::Copy { name: n::SPHERE, at: [0.0, 1.5, -3.0], linear: [0.0, 0.0, -8.0], angular: [0.0, 3.0, 0.0] }],
    )]);
    let copy = ObjectId::spawned(LINE, spawner(), Frame(20), 0);
    let mut b = EntryBuilder::on_line(&keys(), 1, LINE);
    let late = late_box(&mut b, 12);

    let mut all = Source::default();
    all.add(late.clone());
    let mut a = replica(world.clone(), &acts, 1);
    a.advance(Frame(21), &mut all);
    assert!(a.world().world().store().exists(copy), "copied");
    assert!(a.world().world().store().get_raw(tag_desc(&v1()).id(), copy).is_some(), "the copy carries the tag");
    let v = speed(&a, copy);
    assert!((v[2] + 8.0).abs() < 0.3 && v[0].abs() < 0.1, "launched: {v:?}");
    let start = at(&a, copy);
    a.advance(Frame(40), &mut all);
    let moved = start[2] - at(&a, copy)[2];
    assert!(moved > 2.0, "flew along -z: {moved} m in 19 frames");
    assert_eq!(a.faults(), 0);

    let mut s = Source::default();
    let mut r = replica(world.clone(), &acts, 8);
    r.advance(Frame(30), &mut s);
    s.add(late);
    let adv = r.advance(Frame(40), &mut s);
    assert!(adv.rolled_back_to.is_some_and(|f| f.0 <= 12), "rolled back: {adv:?}");
    assert_eq!(roots(&mut r, 40), roots(&mut a, 40), "a replay across the launch, on 8 workers");
    assert_eq!(r.faults(), 0);
}

/// G3: a velocity set in the frame whose entry rebuilds the body (a shape edit) is applied after the rebuild, which
/// would otherwise start the body at rest (@vdw-physics), on time and in a replay.
#[test]
fn a_velocity_in_the_frame_an_entry_rebuilds_the_body_survives_and_replays() {
    let w0 = plane();
    let mut a0 = Author::new(&w0);
    let the_box = a0.spawn(0, n::BOX, [0.0, 0.3, -2.0]);
    let world = {
        let mut w = scripted(&[]);
        for e in &a0.out {
            assert!(matches!(w.apply_edit(Frame(0), e).0, Outcome::Applied { .. }));
        }
        w
    };
    let grow = {
        let s = *world.store().get::<Collider>(the_box).expect("a shape");
        let ops = vec![Op::SetRow {
            id: Target::Existing(the_box),
            row: row(Collider { size: s.size.map(|x| x * 1.2), ..s }),
        }];
        a0.b.next(Class::Edit, Frame(24), Bytes::from(tx(ops).encode()))
    };
    let acts = BTreeMap::from([(24, vec![Act::Velocity { object: the_box, linear: [0.0, 6.0, 0.0] }])]);

    let mut all = Source::default();
    all.add(grow.clone());
    let mut a = replica(world.clone(), &acts, 1);
    a.advance(Frame(25), &mut all);
    let v = speed(&a, the_box);
    assert!(v[1] > 5.0, "the rebuilt body took the velocity: {v:?}");
    a.advance(Frame(40), &mut all);
    assert_eq!(a.faults(), 0);

    let mut s = Source::default();
    let mut r = replica(world, &acts, 1);
    r.advance(Frame(32), &mut s);
    s.add(grow);
    let adv = r.advance(Frame(40), &mut s);
    assert!(adv.rolled_back_to.is_some_and(|f| f.0 <= 24), "rolled back: {adv:?}");
    assert_eq!(roots(&mut r, 40), roots(&mut a, 40));
    assert_eq!(r.faults(), 0);
}

/// G2: a placed player lands at the new feet at rest, carrying its hand's hold: the held box arrives with the hand
/// (past the hand's teleport distance the hold moves with it, @vdw-physics), not flung, and no fault. A replay across
/// the place reaches the same roots.
/// The G2 place scene: member 1 grabs a box with its hand (frames 60-88), carries it up (92-100), and a script places
/// member 1's body 10 m along +x at frame 104.
struct PlaceScene {
    world: World,
    acts: BTreeMap<u64, Vec<Act>>,
    entries: Vec<SignedEntry>,
    body: ObjectId,
    hand: ObjectId,
    the_box: ObjectId,
    feet: [f64; 3],
}

fn place_scene() -> PlaceScene {
    let w0 = plane();
    let body = w0.body_of(keys().key(1)).expect("member 1's body");
    let mut a1 = Author::new(&w0);
    let the_box = a1.spawn(10, n::BOX, [0.0, 0.3, 0.0]);
    let hand = ObjectId::hand(LINE, keys().key(1), 1, Frame(0));
    let above = |dy: f64| pos(0.0, 0.2 + 0.12 + dy, 0.0);
    let pose =
        |p: Pos, engaged: bool| HandPose { pos: p, rot: [0.0, 0.0, 0.0, 1.0], grip: 0.8, engaged, fingers: None };
    for f in (60..90).step_by(4) {
        a1.input(f, &Input::Hand { hand, poses: vec![pose(above(0.0), f >= 84)], hold: 4 });
    }
    a1.input(88, &Input::Grab { object: the_box, hand: Some(hand) });
    for f in (92..104).step_by(4) {
        a1.input(f, &Input::Hand { hand, poses: vec![pose(above(0.3), true)], hold: 4 });
    }
    let start = (w0.store().world_transform(body).expect("placed").pos - Pos::ORIGIN).0;
    let feet = [start[0] + 10.0, start[1], start[2]];
    let acts = BTreeMap::from([(104, vec![Act::Place { body, feet }])]);
    PlaceScene { world: scripted(&[]), acts, entries: a1.out, body, hand, the_box, feet }
}

/// The late half of the scene's entries (frames 92 on) reaches the replica at 106, so it rolls back across the place.
fn place_late(r: &mut ReplicaImpl<PeWorld>, entries: &[SignedEntry]) -> Source {
    let mut s = Source::default();
    let (early, late): (Vec<_>, Vec<_>) = entries.iter().cloned().partition(|e| e.entry.stamp.0 < 92);
    for e in early {
        s.add(e);
    }
    r.advance(Frame(106), &mut s);
    for e in late {
        s.add(e);
    }
    let adv = r.advance(Frame(110), &mut s);
    assert!(adv.rolled_back_to.is_some_and(|f| f.0 <= 104), "rolled back across the place: {adv:?}");
    s
}

#[test]
fn a_placed_player_lands_with_its_held_box_and_replays_to_the_same_roots() {
    let PlaceScene { world, acts, entries, body, hand, the_box, feet } = place_scene();

    let mut all = Source::default();
    for e in &entries {
        all.add(e.clone());
    }
    let mut a = replica(world.clone(), &acts, 1);
    a.advance(Frame(103), &mut all);
    assert!(a.world().world().claims().any(|(o, _)| o == the_box), "held before the place");
    let held_off: Vec<f64> = (0..3).map(|k| at(&a, the_box)[k] - at(&a, hand)[k]).collect();
    a.advance(Frame(110), &mut all);
    let now = at(&a, body);
    assert!((now[0] - feet[0]).abs() < 0.3 && (now[2] - feet[2]).abs() < 0.3, "placed: {now:?} for {feet:?}");
    let (b, h) = (at(&a, the_box), at(&a, hand));
    let gap: f64 = (0..3).map(|k| (b[k] - h[k] - held_off[k]).powi(2)).sum::<f64>().sqrt();
    assert!(gap < 0.3, "the box came with the hand: {gap} m from its place in it");
    let v = speed(&a, the_box);
    assert!(v.iter().map(|c| c * c).sum::<f32>().sqrt() < 3.0, "not flung: {v:?}");
    assert_eq!(a.faults(), 0);

    let mut r = replica(world, &acts, 1);
    place_late(&mut r, &entries);
    assert_eq!(roots(&mut r, 110), roots(&mut a, 110));
    assert_eq!(r.faults(), 0);
}

/// G2 under track R's observer with its check (@engine-architect): a replay whose window holds the placed player is
/// shadowed without falling back, and the graft equals the full replay: the placed feet reach the shadow's reconcile
/// (`BodyRows::player_feet`, recorded in `RecordedRows`).
#[test]
fn the_observers_shadow_places_a_player_as_the_full_replay_does() {
    let PlaceScene { world, acts, entries, .. } = place_scene();
    let probe = reach_probe::probe();
    let mut r = replica(world, &acts, 1).with_reach_probe(probe.clone(), true);
    let mut s = place_late(&mut r, &entries);
    r.advance(Frame(140), &mut s);
    assert_eq!(r.faults(), 0);
    let st = probe.lock().expect("the probe").clone();
    assert!(st.shadow_replays > 0 && st.shadow_skipped.is_empty(), "the shadow ran: {:?}", st.shadow_skipped);
    assert!(st.shadow_player_frames > 0, "the shadow stepped the player");
    assert!(st.graft_checks > 0, "the graft check ran");
    assert_eq!(st.graft_mismatches, 0, "graft parts that differed: {:?}", st.first_graft_differences);
    assert_eq!(st.shadow_mismatches, 0, "group bodies that differed: {:?}", st.first_mismatches);
}

/// Member 1's entries, built in stamp order against a scratch world, so a copy's ids are known.
struct Author {
    b: EntryBuilder,
    scratch: World,
    out: Vec<SignedEntry>,
}

impl Author {
    fn new(world: &World) -> Self {
        Author { b: EntryBuilder::on_line(&keys(), 1, LINE), scratch: world.clone(), out: vec![] }
    }

    fn input(&mut self, at: u64, i: &Input) {
        self.out.push(self.b.next(Class::Input, Frame(at), Bytes::from(i.encode())));
    }

    /// A copy of template `name` under `Spawned` at `local`: the copy's root id.
    fn spawn(&mut self, at: u64, name: &str, local: [f64; 3]) -> ObjectId {
        let (template, spawned) =
            (find(&self.scratch, name).expect("a template"), find(&self.scratch, n::SPAWNED).unwrap());
        let ops = vec![
            Op::Copy {
                source: Target::Existing(template),
                new: 0,
                parent: Target::Existing(spawned),
                index: None,
                size: 1,
                of: pe_world::edit::copied_mark(&[template]),
            },
            Op::SetRow { id: Target::New(0), row: row(Transform::local(local)) },
        ];
        let e = self.b.next(Class::Edit, Frame(at), Bytes::from(tx(ops).encode()));
        let (o, _) = self.scratch.apply_edit(Frame(at), &e);
        self.out.push(e);
        match o {
            Outcome::Applied { created, .. } => created[0],
            r => panic!("refused at {at}: {r:?}"),
        }
    }
}
