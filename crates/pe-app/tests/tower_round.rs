//! The tower game's rounds, end to end on the real replica with the game script built for real (tower step C): a
//! three-member tower world installs the script through entries (the commit, another member's attestation, then
//! install phase 2 resolved by pe-api), and the members play through their own signed inputs (hands and moves).
//!
//! - Pressing the start button makes the presser the cannon player on the deck, seats the other two on the copied
//!   tower, and the cannon fires where its player looks.
//! - Both tower players walking off into the void: the cannon wins; one coming down onto the base (the tower taken
//!   away under them) and holding it 5 s: the tower wins. Either way the result shows, everyone goes back to the lobby, and the round's tower and
//!   balls are removed.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use pe_api::builds::Builds;
use pe_app::builds::{BuildConfig, Builder};
use pe_logic::build::Toolchain;
use pe_replica::logic::LogicRunner;
use pe_replica::mock::MockClock;
use pe_replica::{PeWorld, ReplicaConfig, ReplicaImpl};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{
    Class, DomainId, EntrySource, Frame, Hash, HostTime, LineId, MemberKey, ObjectId, Pos, Replica, SignedEntry,
};
use pe_world::components::{Collider, shape_kind};
use pe_world::edit::{Actor, AssetTarget, Op, Transaction};
use pe_world::preset::tower::names;
use pe_world::preset::{Preset, Session, find, m1_session};
use pe_world::{BlobStore, BodyHandPose, Input, MoveSample, Value, World, perm};

const LINE: LineId = LineId(Hash([7; 32]));
const RATE: u64 = 60;
const CLOCK: MockClock = MockClock { rate: pe_seams::SimRate::DEFAULT, start: HostTime(1_000_000_000) };

/// Agreement's stand-in: entries by frame, in chain and seq order.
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

/// A tower world being played: the replica, the entries, each member's chain.
struct Game {
    r: ReplicaImpl<PeWorld>,
    s: Source,
    keys: TestKeys,
    chains: Vec<EntryBuilder>,
    frame: u64,
}

fn tx(ops: Vec<Op>) -> Transaction {
    Transaction { inline: vec![], actor: Actor::Person, label: None, preconditions: vec![], ops, blobs: vec![] }
}

impl Game {
    /// A three-member tower world with the game installed: built for real, committed by member 0 at frame 1, attested
    /// by member 1 at frame 2, and phase 2 (resolved by pe-api against the world as it is) applied at frame 5. Each
    /// test builds in its own folder `dir`: two builds in one folder at once collide on its files when tests run in
    /// parallel.
    fn new(dir: &str) -> Game {
        let keys = TestKeys::new(5, 3);
        let s = Session {
            seed: 5,
            origin: Pos::ORIGIN,
            preset: Preset::Tower,
            line: LINE,
            rate: pe_seams::SimRate::DEFAULT,
            gravity: pe_world::GRAVITY,
            agree: b"pe-agree's settings".to_vec(),
            members: (0..3).map(|i| (keys.key(i), perm::ADMIN | perm::EDITOR)).collect::<Vec<(MemberKey, u32)>>(),
        };
        let world = m1_session(&s, BlobStore::default()).expect("the tower world");
        let runner = LogicRunner::with_defaults().expect("a runner");
        let config = BuildConfig {
            margin: Duration::from_secs(3600),
            ..BuildConfig::new(
                Toolchain::current().unwrap_or_else(|e| panic!("{e}")),
                pe_logic::build::engine_sdk(),
                PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("b").join(dir),
            )
        };
        let builder = Builder::new(config, runner.inbox()).expect("a builder");
        let source = pe_app::tower::archive();
        let built = Builds::build(&builder, &source, Instant::now() + Duration::from_secs(600)).expect("built");
        // The runner holds the module as the attester's pass hands it over (pe-app `Attester`): an API build alone
        // leaves it with the builder.
        let held = builder.build(&source).unwrap_or_else(|e| panic!("the cached build: {e:?}"));
        runner.inbox().load_script(held.script).expect("the runner takes the module");
        let v = Hash(pe_world::BlobRef::of(&source).hash);
        let tag = pe_world::script::tag_desc(&v);
        let mut components = built.components.clone();
        if !components.iter().any(|c| c.id() == tag.id()) {
            components.insert(0, tag);
        }
        let mut config = ReplicaConfig::new(pe_seams::SimRate::DEFAULT, Duration::from_millis(133), Arc::new(CLOCK));
        config.cut_every = 8;
        let r = ReplicaImpl::new(PeWorld::new(world, DomainId(0)), config)
            .expect("a replica")
            .with_runner(Box::new(runner));
        let chains = (0..3).map(|i| EntryBuilder::on_line(&keys, i, LINE)).collect();
        let mut g = Game { r, s: Source::default(), keys, chains, frame: 0 };
        let commit = tx(vec![
            Op::Register { components, modes: built.modes.clone() },
            Op::commit_script(
                AssetTarget::New(0),
                None,
                Bytes::from(source),
                built.toolchain,
                built.sdk,
                built.module,
                1,
            ),
        ]);
        // The asset's id derives from the commit's entry (world-model.md 7.9). The attestation goes a frame later, since
        // a frame's entries apply in chain order and member 1's chain may come first.
        let e = g.edit(0, 1, commit);
        let asset = pe_world::script::asset_created(e.line, e.author, e.chain, e.seq, 0);
        g.edit(1, 2, tx(vec![Op::AttestBuild { script: asset, version: v, module: built.module }]));
        g.advance_to(4);
        assert!(g.w().modules().contains_key(&asset), "the game script is active: {:?}", g.w().pending().keys());
        let snap = g.w().snapshot(Frame(4));
        let api_tx = pe_app::tower::transaction(&snap, 2, Some(&asset)).expect("phase 2 fills");
        let view = pe_api::world::WorldView::new(snap.clone(), None);
        let resolved = pe_api::resolve::resolve_tx(&view, &api_tx, &|_| None).expect("phase 2 resolves");
        let edit = pe_api::edit::to_world(&resolved, Actor::Person, &snap, None).expect("phase 2 maps to pe-world");
        g.edit(0, 5, edit.tx);
        g.advance_to(8);
        assert!(g.round().is_some(), "the game root carries its Round row");
        g
    }

    fn w(&self) -> &World {
        self.r.world().world()
    }

    fn edit(&mut self, member: usize, at: u64, t: Transaction) -> pe_seams::Entry {
        let e = self.chains[member].next(Class::Edit, Frame(at), Bytes::from(t.encode()));
        let entry = e.entry.clone();
        self.s.add(e);
        entry
    }

    fn input(&mut self, member: usize, at: u64, i: &Input) {
        let e = self.chains[member].next(Class::Input, Frame(at), Bytes::from(i.encode()));
        self.s.add(e);
    }

    fn advance_to(&mut self, f: u64) {
        self.r.advance(Frame(f), &mut self.s);
        self.frame = f;
        assert_eq!(self.r.faults(), 0, "no script or replica fault by frame {f}");
    }

    fn body(&self, member: usize) -> ObjectId {
        self.w().body_of(self.keys.key(member)).expect("every member has a body")
    }

    fn feet(&self, member: usize) -> [f64; 3] {
        (self.w().store().world_transform(self.body(member)).expect("placed").pos - Pos::ORIGIN).0
    }

    /// The Round row's fields, by name.
    fn round(&self) -> Option<BTreeMap<String, Value>> {
        let w = self.w();
        let root = find(w, names::ROOT)?;
        Some(w.snapshot(w.frame()).fields(root, "Round")?.into_iter().collect())
    }

    fn field(&self, name: &str) -> u64 {
        match self.round().expect("a Round row").get(name) {
            Some(Value::U(v)) => *v,
            other => panic!("Round.{name}: {other:?}"),
        }
    }

    fn id_field(&self, name: &str) -> Option<ObjectId> {
        match self.round().expect("a Round row").get(name) {
            Some(Value::Object(v)) => *v,
            other => panic!("Round.{name}: {other:?}"),
        }
    }

    /// Member `m`'s right hand at world place `at` with `grip`, from frame `from`, held long.
    fn hand_at(&mut self, m: usize, from: u64, at: [f64; 3], grip: f32) {
        let hand = ObjectId::hand(LINE, self.keys.key(m), 1, Frame(0));
        let feet = self.feet(m);
        let offset = pe_seams::Offset([at[0] - feet[0], at[1] - feet[1], at[2] - feet[2]]);
        let pose = BodyHandPose { offset, rot: [0.0, 0.0, 0.0, 1.0], grip, engaged: false, fingers: None };
        self.input(m, from, &Input::BodyHand { hand, poses: vec![pose], hold: 250 });
    }

    /// Member `m`'s right hand gripping or not where it is now (relative to its body), from frame `from`.
    fn grip(&mut self, m: usize, from: u64, grip: f32) {
        let pose = BodyHandPose {
            offset: pe_seams::Offset([0.2, 1.2, 0.3]),
            rot: [0.0, 0.0, 0.0, 1.0],
            grip,
            engaged: false,
            fingers: None,
        };
        let hand = ObjectId::hand(LINE, self.keys.key(m), 1, Frame(0));
        self.input(m, from, &Input::BodyHand { hand, poses: vec![pose], hold: 250 });
    }

    /// Member `m` moves with `stick` facing `heading` (2^32 a turn, 0 facing -Z), from frame `from` for `frames`.
    fn walk(&mut self, m: usize, from: u64, stick: [i8; 2], heading: u32, frames: u8) {
        let body = self.body(m);
        let sample = MoveSample {
            stick,
            stick_yaw: 0,
            heading,
            jumps: 0,
            head_pos: [0.0, 1.6, 0.0],
            head_rot: [0.0, 0.0, 0.0, 1.0],
            tracked: true,
        };
        self.input(m, from, &Input::Move { body, samples: vec![sample], hold: frames });
    }

    /// The live dynamic boxes and spheres (the templates are inert): the round's tower and balls.
    fn copies(&self) -> usize {
        let w = self.w();
        w.store()
            .iter::<Collider>()
            .filter(|(id, s)| {
                (s.kind == shape_kind::BOX || s.kind == shape_kind::SPHERE)
                    && w.store()
                        .get::<pe_world::components::RigidBody>(*id)
                        .is_some_and(|b| b.kind == pe_world::components::body_kind::DYNAMIC)
                    && !w.inert(*id)
            })
            .count()
    }

    /// The round's tower: the copy of its template on the base, the parent of every live tower piece.
    fn tower_copy(&self) -> ObjectId {
        let w = self.w();
        let piece = w
            .store()
            .iter::<Collider>()
            .map(|(id, _)| id)
            .find(|&id| {
                w.store()
                    .get::<pe_world::components::RigidBody>(id)
                    .is_some_and(|b| b.kind == pe_world::components::body_kind::DYNAMIC)
                    && !w.inert(id)
            })
            .expect("a live tower piece");
        w.store().parent(piece).expect("the tower's frame")
    }

    /// Member 0 presses the start button: its hand goes to the cap open (arming it), then grips.
    fn press_start(&mut self) {
        let f = self.frame + 1;
        self.hand_at(0, f, [-1.0, 1.1, -1.0], 0.0);
        self.advance_to(f + 10);
        assert_eq!(self.field("phase"), 0, "an open hand at the button starts nothing");
        self.hand_at(0, f + 11, [-1.0, 1.1, -1.0], 1.0);
        self.advance_to(f + 20);
        assert_eq!(self.field("phase"), 1, "the button started a round: {}", self.diagnose());
    }

    /// What the game sees: member 0's right hand (place and row), the Round row, a pedestal lamp's light.
    fn diagnose(&self) -> String {
        let w = self.w();
        let hand = ObjectId::hand(LINE, self.keys.key(0), 1, Frame(0));
        let at = w.store().world_transform(hand).map(|t| (t.pos - Pos::ORIGIN).0);
        let row = w.store().get::<pe_world::components::Hand>(hand).map(|h| (h.grip, h.engaged));
        let lamp = find(w, names::PEDESTAL_LAMP).and_then(|l| w.store().get::<pe_world::components::Light>(l).copied());
        let snap = w.snapshot(w.frame());
        let tags = find(w, names::ROOT).map(|r| snap.components_on(r).len());
        let modules: Vec<_> = snap.modules().values().map(|m| (m.activate_at, m.faulted)).collect();
        format!(
            "frame {}; hand at {at:?}, (grip, engaged) {row:?}; root components {tags:?}; round {:?}; lamp {:?}; \
             modules (activate_at, faulted) {modules:?}; script notes {:?}",
            w.frame().0,
            self.round(),
            lamp.map(|l| l.intensity),
            self.r.script_notes()
        )
    }
}

fn big_stack(f: impl FnOnce() + Send + 'static) {
    let stack = pe_logic::Settings::default().thread_stack();
    std::thread::Builder::new().stack_size(stack).spawn(f).unwrap().join().unwrap();
}

/// A round starts at the button and seats everyone; the cannon fires where its player looks; both tower players
/// walking off into the void hand the cannon the win; then the result shows, everyone goes back to the lobby, and the
/// round's copies are gone.
#[test]
fn a_round_the_cannon_wins_when_every_tower_player_falls() {
    big_stack(|| {
        let mut g = Game::new("tower-round-cannon");
        assert_eq!(g.copies(), 0, "the base starts empty");
        g.press_start();
        assert_eq!(g.field("phase"), 1, "the button started a round");
        assert_eq!(g.id_field("cannon"), Some(g.body(0)), "the presser runs the cannon");
        let seated: Vec<_> = ["s0", "s1"].iter().map(|s| g.id_field(s).expect("seated")).collect();
        assert!(seated.contains(&g.body(1)) && seated.contains(&g.body(2)), "the other two are seated: {seated:?}");
        assert_eq!(g.field("seated"), 2);
        let pieces = pe_world::preset::tower::pieces(pe_world::preset::tower::Kind::Jenga).len();
        assert_eq!(g.copies(), pieces, "the jenga tower is copied onto the base");
        g.advance_to(g.frame + 30);
        for m in [1, 2] {
            let f = g.feet(m);
            assert!((f[1] - 1.8).abs() < 0.15 && (f[2] + 14.0).abs() < 0.5, "member {m} stands on the tower: {f:?}");
        }
        let f0 = g.feet(0);
        assert!((f0[1] - 1.0).abs() < 0.15 && (f0[2] + 26.3).abs() < 0.3, "the cannon player is on the deck: {f0:?}");
        // Aim: turn half round to face +Z (the tower), let go, then grip: one ball.
        let f = g.frame + 1;
        g.walk(0, f, [0, 0], 1 << 31, 250);
        g.grip(0, f, 0.0);
        g.advance_to(f + 5);
        g.grip(0, f + 6, 1.0);
        g.advance_to(f + 12);
        assert!(g.field("last_shot") > 0, "the cannon fired");
        assert_eq!(g.copies(), pieces + 1, "one ball is in flight");
        // Both tower players walk off the tower's -Z side and keep going, into the void.
        let f = g.frame + 1;
        g.walk(1, f, [0, 127], 0, 90);
        g.walk(2, f, [0, 127], 0, 90);
        let mut ended = None;
        for _ in 0..(10 * RATE) {
            g.advance_to(g.frame + 1);
            if g.field("phase") == 2 {
                ended = Some(g.frame);
                break;
            }
        }
        assert!(ended.is_some(), "the round ended");
        assert_eq!(g.field("winner"), 2, "every tower player fell: the cannon wins");
        // The result shows for 5 s, then everyone is back in the lobby and the round's copies are removed.
        g.advance_to(ended.unwrap() + 5 * RATE + 10);
        assert_eq!(g.field("phase"), 0, "back in the lobby");
        for m in 0..3 {
            let f = g.feet(m);
            assert!(f[1].abs() < 0.3 && f[2] > -2.0 && f[2] < 6.0, "member {m} is back in the lobby: {f:?}");
        }
        assert_eq!(g.copies(), 0, "the tower and the ball are gone");
    });
}

/// A tower player who comes down onto the base and stays there 5 s wins for the tower. The tower spans the base, so
/// nobody can step down beside it: here the tower is taken away under the seated players (a member's edit deletes the
/// round's copy, as if the cannon had cleared it), and they drop onto the base.
#[test]
fn a_round_the_tower_wins_when_a_player_holds_the_base() {
    big_stack(|| {
        let mut g = Game::new("tower-round-tower");
        g.press_start();
        assert_eq!(g.field("phase"), 1);
        g.advance_to(g.frame + 30);
        let copy = g.tower_copy();
        let f = g.frame + 1;
        g.edit(0, f, tx(vec![Op::Delete { id: pe_world::edit::Target::Existing(copy) }]));
        g.advance_to(f + 1);
        assert_eq!(g.copies(), 0, "the tower is gone");
        let mut ended = None;
        for _ in 0..(8 * RATE) {
            g.advance_to(g.frame + 1);
            if g.field("phase") == 2 {
                ended = Some(g.frame);
                break;
            }
        }
        let f = g.feet(1);
        assert!(ended.is_some(), "the round ended; member 1 is at {f:?}");
        assert_eq!(g.field("winner"), 1, "a tower player held the base: the tower wins (member 1 at {f:?})");
        assert!(f[1].abs() < 0.2 && (f[2] + 14.0).abs() < 1.1, "on the base's top: {f:?}");
    });
}
