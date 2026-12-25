//! This machine's local scripts over a world's snapshots (logic.md 7.5; pe-replica `logic::local_host`), with a real
//! module (pe-logic's test script `draw`) committed as a local one.
#![cfg(feature = "logic")]

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use bytes::Bytes;
use pe_logic::run::RunSettings;
use pe_logic::runtime::Settings;
use pe_replica::local_values::{Field, LocalValues};
use pe_replica::logic::local_host::{LocalHost, MAX_MOVED};
use pe_replica::logic::{Described, LogicRunner, ModuleInbox};
use pe_replica::mock::MockClock;
use pe_replica::{PeWorld, ReplicaConfig, ReplicaImpl};
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::{
    Class, DomainId, EntrySource, Frame, Hash, HostTime, ObjectId, Outcome, Pos, Replica, SignedEntry, SimRate,
};
use pe_sim::{ComponentDesc, FieldDesc, FieldKind, Transform};
use pe_world::edit::{Actor, AssetTarget, Op, Row, Target, Transaction};
use pe_world::per_player::{Declared, Mode, ModeRow, Selector};
use pe_world::script::tag_desc;
use pe_world::{BlobRef, BlobStore, GENESIS, World, WorldSnapshot, perm};

const DIAL: u128 = 100;
const S: i64 = 1_000_000_000;
const ANGLE: u16 = 1;
const PASSES: u16 = 2;
const STEPS: u16 = 3;

fn big_stack(f: impl FnOnce() + Send + 'static) {
    let size = Settings::default().thread_stack();
    std::thread::Builder::new().stack_size(size).spawn(f).unwrap().join().unwrap();
}

fn draw() -> &'static [u8] {
    static W: OnceLock<Vec<u8>> = OnceLock::new();
    W.get_or_init(|| {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../pe-logic/tests/scripts/draw");
        let target = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scripts-local");
        let tools = pe_logic::build::Toolchain::current().unwrap_or_else(|e| panic!("{e}"));
        pe_logic::build::build(&tools, &dir, &pe_logic::build::engine_sdk(), &target).unwrap_or_else(|e| panic!("{e}"))
    })
}

fn source() -> Bytes {
    pe_world::script::pack_source(&[("src/lib.rs", b"// draw\n".as_slice())]).unwrap().into()
}

fn inbox() -> ModuleInbox {
    LogicRunner::new(Settings::default(), RunSettings::default()).unwrap().inbox()
}

/// A world whose member 0 committed `draw` as a local script and attached it to a dial that member 0 computes.
struct Scene {
    w: World,
    d: Described,
    b: EntryBuilder,
}

fn apply(w: &mut World, b: &mut EntryBuilder, at: u64, ops: Vec<Op>) {
    let t =
        Transaction { inline: vec![], actor: Actor::Person, label: None, preconditions: vec![], ops, blobs: vec![] };
    let (o, _) = w.apply_edit(Frame(at), &b.next(Class::Edit, Frame(at), Bytes::from(t.encode())));
    assert!(matches!(o, Outcome::Applied { .. }), "{o:?}");
}

fn scene(inbox: &ModuleInbox) -> Scene {
    let keys = TestKeys::new(5, 2);
    let mut w = World::new(1, BlobStore::default());
    w.set_member(keys.key(0), perm::EDITOR);
    w.set_member(keys.key(1), perm::EDITOR);
    w.create(ObjectId::from_u128(DIAL), None, keys.key(0), GENESIS).unwrap();
    let v = Hash(BlobRef::of(&source()).hash);
    let d = inbox.describe(draw(), &v).unwrap_or_else(|e| panic!("{e}"));
    assert!(d.local, "the build says it is local");
    let mut components = d.components.clone();
    components.push(tag_desc(&v));
    let commit = Op::commit_script(AssetTarget::New(0), None, source(), Hash([1; 32]), Hash([2; 32]), d.module, 0);
    let dial = d.components.iter().find(|c| c.name() == "Dial").unwrap().id();
    let mut bytes = keys.key(0).0.to_vec();
    bytes.extend([0u8; 12]);
    let set = |component, bytes| Op::SetRow {
        id: Target::Existing(ObjectId::from_u128(DIAL)),
        row: Row { component, instance: 0, bytes },
    };
    let mut b = EntryBuilder::new(&keys, 0);
    for ops in [
        vec![Op::Register { components, modes: d.modes.clone() }, commit.as_local()],
        vec![set(tag_desc(&v).id(), vec![]), set(dial, bytes)],
    ] {
        apply(&mut w, &mut b, 0, ops);
    }
    Scene { w, d, b }
}

fn text(t: &str) -> Bytes {
    pe_world::script::pack_source(&[("src/lib.rs", t.as_bytes())]).unwrap().into()
}

impl Scene {
    fn at(&mut self, f: u64) -> Arc<WorldSnapshot> {
        self.w.end_frame(Frame(f));
        self.w.set_frame(Frame(f + 1));
        let s = self.w.snapshot(Frame(0));
        assert_eq!(s.frame(), Frame(f + 1));
        s
    }

    /// The script's next version, committed as a local one: `components` without the tag.
    fn commit(&mut self, f: u64, n: u8, components: Vec<ComponentDesc>, modes: Vec<Declared>, src: Bytes) {
        let owner = *self.w.modules().iter().find(|(_, m)| m.local).unwrap().0;
        let v = Hash(BlobRef::of(&src).hash);
        let base = self.w.modules()[&owner].version;
        let mut all = components;
        all.push(tag_desc(&v));
        let at = AssetTarget::Existing(owner);
        let c = Op::commit_script(at, Some(base), src, Hash([1; 32]), Hash([2; 32]), Hash([n; 32]), f);
        apply(&mut self.w, &mut self.b, f, vec![Op::Register { components: all, modes }, c.as_local()]);
    }

    fn value(&self, v: &Mutex<LocalValues>, field: u16) -> Option<[u8; 4]> {
        let component = self.d.components.iter().find(|c| c.name() == "Dial").unwrap().id();
        let at = Field { object: ObjectId::from_u128(DIAL), component, field };
        v.lock().unwrap().get(&at).map(|b| b.try_into().unwrap())
    }

    fn count(&self, v: &Mutex<LocalValues>, field: u16) -> u32 {
        self.value(v, field).map_or(0, u32::from_le_bytes)
    }
}

fn step_time(f: Frame) -> HostTime {
    HostTime(f.0 as i64 * S / 60)
}

/// With no display, each new step drives one per-frame pass beside its step pass; a state a rollback stepped again
/// drives none. Once frames are asked for, only they do, and steps take over again 250 ms after the last one. The dial
/// turns by the time that passed throughout.
#[test]
fn steps_drive_the_per_frame_pass_only_while_nothing_displays() {
    big_stack(|| {
        let inbox = inbox();
        let mut s = scene(&inbox);
        let me = TestKeys::new(5, 2).key(0);
        let values = Arc::new(Mutex::new(LocalValues::default()));
        let mut h = LocalHost::new(&inbox, me, 60, values.clone());
        // Its module isn't built here yet: it doesn't run, and the player can be told why.
        let first = s.at(0);
        h.state(first, step_time(Frame(1)), step_time);
        assert_eq!((s.count(&values, PASSES), h.notes().not_running.len()), (0, 1));
        inbox.load(draw()).unwrap();
        for f in 1..=30 {
            let w = s.at(f);
            let now = step_time(w.frame());
            h.state(w.clone(), now, step_time);
            h.state(w, now, step_time);
        }
        assert!(h.notes().not_running.is_empty(), "{:?}", h.notes());
        assert_eq!((s.count(&values, PASSES), s.count(&values, STEPS)), (30, 30), "once a step, not once a state");
        // A 120 Hz display for a second: two frames a step.
        for f in 31..=90 {
            for half in 0..2 {
                let now = HostTime(step_time(Frame(f + 1)).0 + half * S / 120);
                h.display_frame(now, HostTime(now.0 + S / 120));
            }
            let w = s.at(f);
            let now = step_time(w.frame());
            h.state(w, now, step_time);
        }
        assert_eq!((s.count(&values, PASSES), s.count(&values, STEPS)), (30 + 120, 90), "only frames run it");
        // The display stops: nothing for 250 ms (15 steps), then a pass a step.
        for f in 91..=150 {
            let w = s.at(f);
            let now = step_time(w.frame());
            h.state(w, now, step_time);
        }
        let passes = s.count(&values, PASSES) - 150;
        assert!((43..=46).contains(&passes), "{passes}");
        // One step's time for the first pass, then every moment from step 2's time to step 151's.
        let angle = f32::from_le_bytes(s.value(&values, ANGLE).unwrap());
        assert!((angle - (1.0 + 149.0) / 60.0).abs() < 0.02, "no time lost or counted twice: {angle}");
    });
}

/// The log's entries by stamp, as a replica reads them.
#[derive(Default)]
struct Log {
    entries: BTreeMap<Frame, Vec<SignedEntry>>,
    changed: Option<Frame>,
}

impl Log {
    fn add(&mut self, e: SignedEntry) {
        let f = e.entry.stamp;
        self.entries.entry(f).or_default().push(e);
        self.changed = Some(self.changed.map_or(f, |c| c.min(f)));
    }
}

impl EntrySource for Log {
    fn entries_at(&self, frame: Frame) -> Option<&[SignedEntry]> {
        Some(self.entries.get(&frame).map_or(&[][..], Vec::as_slice))
    }
    fn kept_from(&self) -> Frame {
        Frame(0)
    }
    fn horizon(&self) -> Option<Frame> {
        None
    }
    fn take_changed_from(&mut self) -> Option<Frame> {
        self.changed.take()
    }
}

/// `draw`'s row that asks its object for placement `how`, about the dial.
fn stage(how: u32) -> Vec<u8> {
    let of = DIAL;
    let mut row = [how.to_le_bytes(), [0; 4]].concat();
    row.extend(((of >> 64) as u64).to_le_bytes());
    row.extend((of as u64).to_le_bytes());
    row
}

/// What a local script does, placing objects included, is nowhere in the simulation (logic.md 7.5, DR2): one log gives
/// the same root at every frame at 72 Hz, at 144 Hz and with no display, a rollback in it, whether the script runs on
/// or faults; and the same as on a machine that runs no local script.
#[test]
fn one_log_gives_the_same_roots_at_any_display_rate_and_with_none() {
    big_stack(|| {
        let inbox = inbox();
        inbox.load(draw()).unwrap();
        let keys = TestKeys::new(5, 2);
        let me = keys.key(0);
        const PLACED: [u128; 4] = [101, 102, 103, 104];
        // Per display rate (72, 144, none) and `None` for no host: the roots, the frame passes and the placements seen.
        let run = |host: Option<Option<i64>>, trap: bool| {
            let mut s = scene(&inbox);
            let id = |name: &str| s.d.components.iter().find(|c| c.name() == name).unwrap().id();
            let tag = tag_desc(&Hash(BlobRef::of(&source()).hash)).id();
            let (how, trouble) = (id("Stage"), id("Trouble"));
            let set = |o: u128, component, bytes| Op::SetRow {
                id: Target::Existing(ObjectId::from_u128(o)),
                row: Row { component, instance: 0, bytes },
            };
            let mut ops = Vec::new();
            for (o, n) in PLACED.into_iter().zip(1..) {
                s.w.create(ObjectId::from_u128(o), None, me, GENESIS).unwrap();
                s.w.insert(ObjectId::from_u128(o), Transform::at(Pos::ORIGIN)).unwrap();
                ops.extend([set(o, tag, vec![]), set(o, how, stage(n))]);
            }
            apply(&mut s.w, &mut s.b, 0, ops);
            let entry = |b: &mut EntryBuilder, at: u64, ops: Vec<Op>| {
                let actor = Actor::Person;
                let t = Transaction { inline: vec![], actor, label: None, preconditions: vec![], ops, blobs: vec![] };
                b.next(Class::Edit, Frame(at), Bytes::from(t.encode()))
            };
            let mut log = Log::default();
            log.add(entry(&mut s.b, 10, vec![set(101, how, stage(3))]));
            if trap {
                log.add(entry(&mut s.b, 20, vec![set(DIAL, trouble, [2u32.to_le_bytes(), [0; 4]].concat())]));
            }
            let late = entry(&mut EntryBuilder::new(&keys, 1), 25, vec![set(102, how, stage(1))]);

            let clock = MockClock { rate: SimRate::DEFAULT, start: HostTime(0) };
            let mut config = ReplicaConfig::new(SimRate::DEFAULT, Duration::from_millis(133), Arc::new(clock));
            config.on_loop_cap = u64::MAX;
            config.cut_every = 8;
            let mut r = ReplicaImpl::new(PeWorld::new(s.w.clone(), DomainId(0)), config).expect("a replica");
            let values = Arc::new(Mutex::new(LocalValues::default()));
            let mut h = host.map(|_| LocalHost::new(&inbox, me, 60, values.clone()));
            let (mut shown, mut placed, mut faults, mut before) = (0i64, 0, 0, None);
            for p in 1..=60 {
                if p == 40 {
                    before = r.grid_root(Frame(32));
                    log.add(late.clone());
                }
                r.advance(Frame(p), &mut log);
                let Some(h) = &mut h else { continue };
                let world = r.world_snapshot().expect("a snapshot").downcast::<WorldSnapshot>().expect("pe-world's");
                let now = step_time(Frame(p));
                let mut passes = h.state(world, now, step_time);
                while let Some(hz) = host.flatten().filter(|hz| shown * S / hz < step_time(Frame(p + 1)).0) {
                    let at = HostTime(shown * S / hz);
                    passes.extend(h.display_frame(at, HostTime(at.0 + S / hz)));
                    shown += 1;
                }
                for pass in &passes {
                    placed += h.moved(pass).placed.len();
                    faults += pass.faults.len();
                }
            }
            assert_eq!(r.faults(), 0);
            let roots: Vec<_> = (0..=56).step_by(8).filter_map(|f| Some((f, r.grid_root(Frame(f))?))).collect();
            assert!(roots.len() > 3 && roots.last().is_some_and(|x| x.0 == 56), "{roots:?}");
            let after = roots.iter().find(|x| x.0 == 32).map(|x| x.1);
            assert!(before.is_some() && after.is_some() && before != after, "the late entry was stepped back to");
            (roots, s.count(&values, PASSES), placed, faults)
        };
        for trap in [false, true] {
            let (want, ..) = run(None, trap);
            let runs = [Some(72), Some(144), None].map(|hz| run(Some(hz), trap));
            for (roots, passes, placed, faults) in &runs {
                assert_eq!(roots, &want);
                assert!(*passes > 10 && *placed > 40, "it ran and placed: {passes} passes, {placed}");
                assert_eq!(*faults, usize::from(trap), "it faulted, once");
            }
            assert!(runs[1].1 > runs[0].1 && runs[0].1 > runs[2].1, "the passes follow the display's rate");
        }
    });
}

/// DR6: a script that moves more than the cap, what is under its objects included, loses that pass's placements, and
/// one at the cap keeps them, each object listed under its parent. A group with no `Transform` has no place to be
/// carried from, so what is under it is carried by the next object up, as the world's own poses are composed.
#[test]
fn a_script_that_moves_too_many_objects_loses_its_placements() {
    big_stack(|| {
        let inbox = inbox();
        inbox.load(draw()).unwrap();
        let mut s = scene(&inbox);
        let me = TestKeys::new(5, 2).key(0);
        let how = s.d.components.iter().find(|c| c.name() == "Stage").unwrap().id();
        let row = Row { component: how, instance: 0, bytes: stage(1) };
        apply(&mut s.w, &mut s.b, 0, vec![Op::SetRow { id: Target::Existing(ObjectId::from_u128(DIAL)), row }]);
        let id = |n: usize| ObjectId::from_u128(1000 + n as u128);
        s.w.insert(ObjectId::from_u128(DIAL), Transform::at(Pos::ORIGIN)).unwrap();
        // A chain of three under the dial, then its other children: with the dial itself, the cap exactly.
        for n in 1..MAX_MOVED {
            let parent = if n == 2 || n == 3 { id(n - 1) } else { ObjectId::from_u128(DIAL) };
            s.w.create(id(n), Some(parent), me, GENESIS).unwrap();
            if n != 2 {
                s.w.insert(id(n), Transform::local([0.0; 3])).unwrap();
            }
        }
        let mut h = LocalHost::new(&inbox, me, 60, Arc::new(Mutex::new(LocalValues::default())));
        let mut moved = |s: &mut Scene, f: u64| {
            let w = s.at(f);
            let now = step_time(w.frame());
            h.state(w, now, step_time);
            let pass = h.display_frame(now, now).expect("a state came");
            assert!(pass.faults.is_empty() && pass.placed.len() == 1, "{pass:?}");
            h.moved(&pass)
        };
        let m = moved(&mut s, 0);
        assert_eq!((m.placed.len(), m.under.len(), m.over.len()), (1, MAX_MOVED - 2, 0));
        assert_eq!((m.under[&id(3)], m.under[&id(1)]), (id(1), ObjectId::from_u128(DIAL)), "past the group 2");
        s.w.create(id(MAX_MOVED), Some(id(3)), me, GENESIS).unwrap();
        let m = moved(&mut s, 1);
        assert_eq!((m.placed.len(), m.under.len(), m.over.len()), (0, 0, 1));
    });
}

/// The other player's machine runs the same script for itself: it counts its own passes and never writes the dial.
#[test]
fn another_player_s_machine_runs_it_for_that_player() {
    big_stack(|| {
        let inbox = inbox();
        inbox.load(draw()).unwrap();
        let mut s = scene(&inbox);
        let values = Arc::new(Mutex::new(LocalValues::default()));
        let mut h = LocalHost::new(&inbox, TestKeys::new(5, 2).key(1), 60, values.clone());
        for f in 0..10 {
            let w = s.at(f);
            h.state(w, step_time(Frame(f + 1)), step_time);
        }
        assert_eq!((s.count(&values, PASSES), s.value(&values, ANGLE)), (10, None));
    });
}

/// The test script `name`, built to use the script or shader `asset` as the one it names.
fn built_for(name: &str, asset: &[u8; 32]) -> Vec<u8> {
    let logic = Path::new(env!("CARGO_MANIFEST_DIR")).join("../pe-logic/tests/scripts").join(name);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    let hex: String = asset.iter().map(|b| format!("{b:02x}")).collect();
    let sdk = pe_logic::build::engine_sdk().canonicalize().unwrap();
    let sdk = sdk.to_str().unwrap().trim_start_matches(r"\\?\").replace('\\', "/");
    for (file, from, to) in [
        ("Cargo.toml", "../../../../pe-sdk", sdk.as_str()),
        ("Cargo.lock", "", ""),
        ("src/lib.rs", &"0".repeat(64), hex.as_str()),
    ] {
        let text = std::fs::read_to_string(logic.join(file)).unwrap();
        assert!(text.contains(from), "{file}");
        std::fs::write(dir.join(file), if from.is_empty() { text } else { text.replace(from, to) }).unwrap();
    }
    let target = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scripts-local");
    let tools = pe_logic::build::Toolchain::current().unwrap_or_else(|e| panic!("{e}"));
    pe_logic::build::build(&tools, &dir, &pe_logic::build::engine_sdk(), &target).unwrap_or_else(|e| panic!("{e}"))
}

/// A script's new version starts from the values its old one left (7.4's re-key rules), and what was sent isn't sent
/// again; a field the new version doesn't have, or has as synchronized, loses its value, and so does what a pass of the
/// old version writes late. A rollback that takes the commit out brings the values back to the old ids.
#[test]
fn a_new_version_starts_from_the_old_one_s_local_values() {
    use pe_replica::local_values::{Publisher, Versions, Wiring};
    struct Read;
    impl Wiring for Read {
        fn wired(&self, _: &Field) -> bool {
            true
        }
        fn published(&self, _: &Field) -> Option<Vec<u8>> {
            None
        }
    }
    big_stack(|| {
        let inbox = inbox();
        let mut s = scene(&inbox);
        let object = ObjectId::from_u128(DIAL);
        let first = s.at(0);
        let dial = |w: &WorldSnapshot| {
            let row = w.modules().values().next().unwrap();
            *row.components.iter().find(|&&c| w.component_desc(c).unwrap().name() == "Dial").unwrap()
        };
        let at = |component, field| Field { object, component, field };
        let old = dial(&first);
        let (mut versions, mut p) = (Versions::default(), Publisher::default());
        let mut v = LocalValues::default();
        versions.follow(&first, &mut v, &mut p);
        for (field, x) in [(1, [1; 4]), (PASSES, [2; 4]), (STEPS, [3; 4])] {
            v.set(at(old, field), &x);
            p.sent(at(old, field), x.to_vec(), HostTime(0));
        }
        let all = |v: &LocalValues| v.iter().map(|(f, x)| (f.component, f.field, x[0])).collect::<Vec<_>>();
        let same = |c| vec![(c, 1, 1), (c, PASSES, 2), (c, STEPS, 3)];

        let two = text("// two\n");
        let d = inbox.describe(draw(), &Hash(BlobRef::of(&two).hash)).unwrap_or_else(|e| panic!("{e}"));
        s.commit(1, 8, d.components, d.modes, two);
        let second = s.at(1);
        let new = dial(&second);
        assert_ne!(old, new);
        let seen = v.changes();
        versions.follow(&second, &mut v, &mut p);
        assert_eq!(all(&v), same(new));
        assert!(v.changes() > seen, "a reader looks again");
        assert!(p.due(HostTime(S), &v, &Read).is_empty(), "sent before the commit");
        v.set(at(old, PASSES), &[9; 4]);
        versions.follow(&second, &mut v, &mut p);
        versions.prune(&mut v);
        assert_eq!(all(&v), same(new), "a late write is dropped");

        // The commit rolled back, and applied again.
        versions.follow(&first, &mut v, &mut p);
        assert_eq!(all(&v), same(old));
        versions.follow(&second, &mut v, &mut p);
        assert_eq!(all(&v), same(new));

        // The script removed: its values go, so that it starts afresh if it comes back.
        let (mut world, mut left, mut sent) = (s.w.clone(), v.clone(), p.clone());
        let (&script, row) = world.modules().iter().next().unwrap();
        let op = Op::RemoveScript { script, base: row.version };
        apply(&mut world, &mut s.b.clone(), 2, vec![op]);
        versions.clone().follow(&world.snapshot(Frame(0)), &mut left, &mut sent);
        assert_eq!(all(&left), []);

        // `angle` no longer per-player, `passes` moved to another place, and no `steps`.
        let three = text("// three\n");
        let fields =
            vec![FieldDesc::new("passes", FieldKind::U32, 0, 1), FieldDesc::new("angle", FieldKind::F32, 4, 1)];
        let v3 = Hash(BlobRef::of(&three).hash);
        let id = pe_world::script::script_component_id(&v3, "Dial", fields.clone()).unwrap();
        let row = ModeRow { mode: Mode::Desynchronized, selector: Selector::Latest };
        let modes = vec![Declared { component: id, field: 0, row }];
        s.commit(2, 9, vec![ComponentDesc::new(id, "Dial", fields).unwrap()], modes, three);
        versions.follow(&s.at(2), &mut v, &mut p);
        assert_eq!(all(&v), [(id, 0, 2)]);
    });
}

/// logic.md 7.5's two scripts: a shared one uses the local one's component, by its asset, so a new version of the owner
/// is followed to its new component ids, and one with another layout stops the script with the reason. The runner holds
/// no module of the owner's: what binds is a function of the world.
#[test]
fn a_shared_script_uses_a_local_one_s_component_through_its_versions() {
    use pe_replica::logic::ScriptRunner;
    use pe_replica::world::WorldModel;
    use pe_seams::Stage;
    big_stack(|| {
        let inbox = inbox();
        let mut s = scene(&inbox);
        let owner = *s.w.modules().keys().next().unwrap();
        let object = ObjectId::from_u128(DIAL);
        let me = TestKeys::new(5, 2).key(0);
        let set =
            |component, bytes| Op::SetRow { id: Target::Existing(object), row: Row { component, instance: 0, bytes } };
        // The shared script, attested by both players and put on the dial's object.
        let source: Bytes = pe_world::script::pack_source(&[("src/lib.rs", b"// mirror\n".as_slice())]).unwrap().into();
        let v = Hash(BlobRef::of(&source).hash);
        let mut runner = LogicRunner::new(Settings::default(), RunSettings::default()).unwrap();
        let wasm = built_for("mirror", &owner);
        let d = runner.inbox().describe(&wasm, &v).unwrap_or_else(|e| panic!("{e}"));
        assert!(!d.local);
        let names: Vec<_> = d.components.iter().map(|c| c.name()).collect();
        assert_eq!(names, ["Seen", pe_world::script::STOPS_NAME], "only its own are registered");
        let mut components = d.components.clone();
        components.push(tag_desc(&v));
        let commit = Op::commit_script(AssetTarget::New(0), None, source, Hash([1; 32]), Hash([2; 32]), d.module, 1);
        apply(&mut s.w, &mut s.b, 1, vec![Op::Register { components, modes: vec![] }, commit]);
        let script = *s.w.pending().keys().next().expect("it waits for the other player");
        let mut other = EntryBuilder::new(&TestKeys::new(5, 2), 1);
        apply(&mut s.w, &mut other, 1, vec![Op::AttestBuild { script, version: v, module: d.module }]);
        s.w.end_frame(Frame(1));
        assert_eq!(s.w.shared_modules().count(), 1, "active");
        let seen = d.components[0].id();
        apply(&mut s.w, &mut s.b, 2, vec![set(tag_desc(&v).id(), vec![]), set(seen, vec![0; 4])]);
        runner.insert(&wasm).unwrap();

        let dial = |w: &World| {
            let ids = &w.modules()[&owner].components;
            *ids.iter().find(|&&c| w.store().registry().get(c).is_some_and(|d| d.name() == "Dial")).unwrap()
        };
        let turned = |angle: f32| {
            let mut b = me.0.to_vec();
            b.extend(angle.to_le_bytes());
            b.extend([0u8; 8]);
            b
        };
        let mut run = |w: &World, f: u64| {
            let mut p = PeWorld::new(w.clone(), DomainId(0));
            let missing = p.logic_stage(Frame(f), Stage::LogicPrePhysics, &mut runner).missing;
            p.logic_stage(Frame(f), Stage::LogicPostPhysics, &mut runner);
            (p.world().clone(), missing, runner.why_missing(&script))
        };
        let angle = |w: &World| f32::from_le_bytes(w.store().get_raw(seen, object).unwrap().try_into().unwrap());

        let c = dial(&s.w);
        apply(&mut s.w, &mut s.b, 2, vec![set(c, turned(0.5))]);
        let (w, missing, why) = run(&s.w, 2);
        assert!(missing.is_empty(), "{why:?}");
        assert_eq!((angle(&w), w.store().get_raw(c, object)), (0.5, Some(&turned(0.5)[..])));
        apply(&mut s.w, &mut s.b, 2, vec![set(c, turned(2.0))]);
        let (w, ..) = run(&s.w, 2);
        assert_eq!(angle(&w), 2.0);
        assert_eq!(w.store().get_raw(c, object).unwrap()[..32], [0; 32], "it wrote the other script's row");

        // The owner's next version, with the same components: new ids, the rows moved to them.
        let (two, three) = (text("// two\n"), text("// three\n"));
        let d2 = inbox.describe(draw(), &Hash(BlobRef::of(&two).hash)).unwrap_or_else(|e| panic!("{e}"));
        s.commit(2, 8, d2.components, d2.modes, two);
        assert_ne!(dial(&s.w), c, "the new version's own id");
        let (w, missing, why) = run(&s.w, 2);
        assert!(missing.is_empty(), "{why:?}");
        assert_eq!((angle(&w), w.store().get_raw(dial(&s.w), object).unwrap()[..32].to_vec()), (2.0, vec![0; 32]));

        // One that declares the dial otherwise: the script stops, and says why.
        let v3 = Hash(BlobRef::of(&three).hash);
        let fields = vec![FieldDesc::new("angle", FieldKind::F32, 0, 1)];
        let id = pe_world::script::script_component_id(&v3, "Dial", fields.clone()).unwrap();
        s.commit(2, 9, vec![ComponentDesc::new(id, "Dial", fields).unwrap()], vec![], three);
        let (_, missing, why) = run(&s.w, 2);
        assert_eq!(missing, [script]);
        assert!(why.as_ref().is_some_and(|w| w.contains("dial.Dial") && w.contains("differs")), "{why:?}");
    });
}

/// A script moves an input of a player's shader (logic.md 7.5), by the shader's asset: through a new version with the same
/// inputs too, whose component has another id. One whose inputs lie otherwise stops it with the reason.
#[test]
fn a_shared_script_moves_a_shader_s_input_through_its_versions() {
    use pe_replica::logic::ScriptRunner;
    use pe_replica::world::WorldModel;
    use pe_seams::Stage;
    use pe_world::shader::{Input, Inputs, Shader, What};
    big_stack(|| {
        let mut s = scene(&inbox());
        let object = ObjectId::from_u128(DIAL);
        let set =
            |component, bytes| Op::SetRow { id: Target::Existing(object), row: Row { component, instance: 0, bytes } };
        let block = |text: &str, inputs: &[&str]| -> Bytes {
            let number = |n: &&str| Input {
                name: n.to_string(),
                what: What::F32 { default: vec![0.0], color: false, range: None },
                about: String::new(),
            };
            let inputs = Inputs::new("Water", "", inputs.iter().map(number).collect()).unwrap();
            Shader { helpers: 1, inputs, text: text.into() }.pack().into()
        };
        apply(&mut s.w, &mut s.b, 1, vec![Op::commit_shader(AssetTarget::New(0), None, block("// 1", &["speed"]))]);
        let water = *s.w.idle_scripts().keys().next().expect("current at once");
        let inputs = |w: &World| w.idle_scripts()[&water].components[0];
        let first = inputs(&s.w);
        apply(&mut s.w, &mut s.b, 1, vec![set(first, 1.0f32.to_le_bytes().to_vec())]);

        // The script, attested by both players and put on the same object.
        let source: Bytes = pe_world::script::pack_source(&[("src/lib.rs", b"// tide\n".as_slice())]).unwrap().into();
        let v = Hash(BlobRef::of(&source).hash);
        let mut runner = LogicRunner::new(Settings::default(), RunSettings::default()).unwrap();
        let wasm = built_for("tide", &water);
        let d = runner.inbox().describe(&wasm, &v).unwrap_or_else(|e| panic!("{e}"));
        let mut components = d.components.clone();
        components.push(tag_desc(&v));
        let commit = Op::commit_script(AssetTarget::New(0), None, source, Hash([1; 32]), Hash([2; 32]), d.module, 1);
        apply(&mut s.w, &mut s.b, 1, vec![Op::Register { components, modes: vec![] }, commit]);
        let script = *s.w.pending().keys().next().expect("it waits for the other player");
        let mut other = EntryBuilder::new(&TestKeys::new(5, 2), 1);
        apply(&mut s.w, &mut other, 1, vec![Op::AttestBuild { script, version: v, module: d.module }]);
        s.w.end_frame(Frame(1));
        assert_eq!(s.w.shared_modules().count(), 1, "active");
        let tide = d.components.iter().find(|c| c.name() == "Tide").unwrap().id();
        let ours = vec![set(tag_desc(&v).id(), vec![]), set(tide, 0.5f32.to_le_bytes().to_vec())];
        apply(&mut s.w, &mut s.b, 2, ours);
        runner.insert(&wasm).unwrap();

        let mut run = |w: &World, f: u64| {
            let mut p = PeWorld::new(w.clone(), DomainId(0));
            let missing = p.logic_stage(Frame(f), Stage::LogicPrePhysics, &mut runner).missing;
            (p.world().clone(), missing, runner.why_missing(&script))
        };
        let speed =
            |w: &World| f32::from_le_bytes(w.store().get_raw(inputs(w), object).unwrap()[..4].try_into().unwrap());
        let (w, missing, why) = run(&s.w, 2);
        assert!(missing.is_empty(), "{why:?}");
        assert_eq!(speed(&w), 1.5, "the script moved it");
        s.w = w;

        let next = |s: &mut Scene, block| {
            let base = Some(s.w.idle_scripts()[&water].version);
            apply(&mut s.w, &mut s.b, 2, vec![Op::commit_shader(AssetTarget::Existing(water), base, block)]);
        };
        next(&mut s, block("// 2", &["speed"]));
        assert_ne!(inputs(&s.w), first, "the new version's own component");
        let (w, missing, why) = run(&s.w, 3);
        assert!(missing.is_empty(), "{why:?}");
        assert_eq!(speed(&w), 2.0, "it goes on where it was");

        next(&mut s, block("// 3", &["speed", "depth"]));
        let (w, missing, why) = run(&s.w, 3);
        assert_eq!(missing, [script]);
        assert!(why.as_ref().is_some_and(|w| w.contains("water.Water") && w.contains("differs")), "{why:?}");
        assert_eq!(speed(&w), 1.5, "nobody moves it now");
    });
}
