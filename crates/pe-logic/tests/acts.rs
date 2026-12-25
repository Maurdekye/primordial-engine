//! A script's physical commands through the runner (world-model.md 7.9; logic.md 3.3), with `tests/scripts/cannon`
//! over a store with pe-world's components and pe-world's side (`StageActs`): a copy's ids and tag, the velocities and
//! places reported, a refusal that leaves the script running, a fault for a wrong-kind target, the velocity limits,
//! the flags byte, fail-closed without a world, and a `Transform` write on a held object refused, not a fault.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::{Arc, OnceLock};

use pe_core::{Frame, Hash, LineId, MemberKey, ObjectId, Offset, Pos};
use pe_logic::run::{self, EngineComponent, Loaded, Logic, Refused, RunSettings, StageCtx, StageReport};
use pe_logic::runtime::{self, Fault, Script, Settings};
use pe_sdk::layout::Stage;
use pe_sim::{ComponentDesc, ComponentId, SimStore, Transform};
use pe_world::BlobRef;
use pe_world::acts::{Launch, StageActs};
use pe_world::components::{Collider, Name, Player, RigidBody, body_kind, engine_registry, shape_kind};

const KEY: Hash = Hash([11; 32]);
const TAG: ComponentId = ComponentId(ComponentId::FIRST_USER + 99);
const ENGINE: &[EngineComponent<'static>] =
    &[EngineComponent { name: "pe.Transform", id: ComponentId::TRANSFORM, scripts_may_write: true, tag: None }];

fn big_stack(f: impl FnOnce() + Send + 'static) {
    let s = Settings::default();
    std::thread::Builder::new().stack_size(s.thread_stack()).spawn(f).unwrap().join().unwrap();
}

fn cannon() -> &'static [u8] {
    static WASM: OnceLock<Vec<u8>> = OnceLock::new();
    WASM.get_or_init(|| {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("scripts").join("cannon");
        let target = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scripts");
        pe_logic::build::build(
            &pe_logic::build::Toolchain::current().unwrap(),
            &dir,
            &pe_logic::build::engine_sdk(),
            &target,
        )
        .unwrap_or_else(|e| panic!("{e}"))
    })
}

fn oid(n: u128) -> ObjectId {
    ObjectId::from_u128(n)
}

fn pos(x: f64, y: f64, z: f64) -> Pos {
    Pos::ORIGIN.checked_add(Offset([x, y, z])).expect("in range")
}

const FOLDER: u128 = 10;
const BALL: u128 = 11;
const LIVE: u128 = 20;
const UNTAGGED: u128 = 21;
const BODY: u128 = 30;
const SHOOTER: u128 = 40;
const NUDGED: u128 = 50;

struct World {
    store: SimStore,
    logic: Logic,
    names: Vec<String>,
    ids: Vec<ComponentId>,
    line: LineId,
    side: StageActs,
}

/// An order row: kind, pad, target, at, linear, angular.
fn order(kind: u32, target: ObjectId, at: Pos, linear: [f32; 3], angular: [f32; 3]) -> Vec<u8> {
    let mut b = kind.to_le_bytes().to_vec();
    b.extend([0u8; 4]);
    let v = target.to_u128();
    b.extend(((v >> 64) as u64).to_le_bytes());
    b.extend((v as u64).to_le_bytes());
    // A `Pos`'s row: the chunk then the offset in it, as a root `Transform` splits it.
    let t = Transform::at(at);
    for k in 0..3 {
        b.extend(t.chunk[k].to_le_bytes());
    }
    for k in 0..3 {
        b.extend(t.pos[k].to_le_bytes());
    }
    for x in linear.iter().chain(&angular) {
        b.extend(x.to_le_bytes());
    }
    b
}

impl World {
    /// A template folder (10) holding a dynamic ball (11), a tagged live ball (20), an untagged one (21), a player body
    /// (30), the shooter (40, tagged, no order yet) and a tagged object the `nudge` system moves (50).
    fn new() -> World {
        let s = Settings::default();
        let e = runtime::engine(&s).unwrap();
        let script = Script::load(&e, s, cannon()).unwrap_or_else(|e| panic!("{e}"));
        let m = run::read_manifest(&script).unwrap();
        let own: Vec<_> = m.components.iter().filter(|c| pe_logic::manifest::is_own(&c.name)).cloned().collect();
        let ids: Vec<ComponentId> =
            (0..own.len()).map(|k| ComponentId(ComponentId::FIRST_USER + 100 + k as u128)).collect();
        let mut registry = engine_registry();
        registry.register(ComponentDesc::new(TAG, "pe.tag", Vec::new()).unwrap()).unwrap();
        for (c, &id) in own.iter().zip(&ids) {
            registry.register(run::component_desc(c, id).unwrap()).unwrap();
        }
        let names = own.iter().map(|c| c.name.clone()).collect();
        let mut store = SimStore::new(Arc::new(registry), 0x5eed);
        pe_world::components::register_player(&mut store);
        let dynamic =
            RigidBody { kind: body_kind::DYNAMIC, gravity_scale: 1.0, density: 800.0, ..RigidBody::STATIC_DEFAULT };
        let sphere = Collider { kind: shape_kind::SPHERE, size: [0.1, 0.0, 0.0], ..Collider::default() };
        store.create(oid(FOLDER)).unwrap();
        store.insert(oid(FOLDER), Transform::at(pos(0.0, -50.0, 0.0))).unwrap();
        store.insert(oid(FOLDER), Name { text: BlobRef::of(pe_world::templates::FOLDER.as_bytes()) }).unwrap();
        store.create(oid(BALL)).unwrap();
        store.set_parent(oid(BALL), Some(oid(FOLDER)), None).unwrap();
        store.insert(oid(BALL), Transform::local([1.0, 0.0, 0.0])).unwrap();
        store.insert(oid(BALL), dynamic).unwrap();
        store.insert(oid(BALL), sphere).unwrap();
        for (n, tagged) in [(LIVE, true), (UNTAGGED, false)] {
            store.create(oid(n)).unwrap();
            store.insert(oid(n), Transform::at(pos(n as f64, 1.0, 0.0))).unwrap();
            store.insert(oid(n), dynamic).unwrap();
            store.insert(oid(n), sphere).unwrap();
            if tagged {
                store.insert_raw(TAG, oid(n), &[]).unwrap();
            }
        }
        store.create(oid(BODY)).unwrap();
        store.insert(oid(BODY), Transform::at(pos(0.0, 0.0, 5.0))).unwrap();
        store.insert(oid(BODY), Player { owner: MemberKey([5; 32]), ..Player::default() }).unwrap();
        store.insert_raw(TAG, oid(BODY), &[]).unwrap();
        for n in [SHOOTER, NUDGED] {
            store.create(oid(n)).unwrap();
            store.insert(oid(n), Transform::at(pos(0.0, 0.0, -(n as f64)))).unwrap();
            store.insert_raw(TAG, oid(n), &[]).unwrap();
        }
        let loaded =
            Loaded::bind(KEY, script, m, &ids, TAG, ENGINE, store.registry()).unwrap_or_else(|e| panic!("{e}"));
        let mut logic = Logic::new(RunSettings::default());
        logic.insert(loaded);
        let side = StageActs { shape_limit: 1000, ..StageActs::default() };
        let mut w = World { store, logic, names, ids, line: LineId::origin(), side };
        let by = w.id("Nudge");
        w.store.insert_raw(by, oid(NUDGED), &1.0f32.to_le_bytes()).unwrap();
        w
    }

    fn id(&self, name: &str) -> ComponentId {
        self.ids[self.names.iter().position(|n| n == name).unwrap()]
    }

    /// Give the shooter this order through the system `system` binds (Order, CreatesOnly or PhysicsOnly).
    fn order(&mut self, system: &str, row: Vec<u8>) {
        for c in ["Order", "CreatesOnly", "PhysicsOnly"] {
            let _ = self.store.remove_raw(self.id(c), oid(SHOOTER));
        }
        let c = self.id(system);
        self.store.insert_raw(c, oid(SHOOTER), &row).unwrap();
    }

    /// The pre-physics stage of frame `f` with the world's side and `held` held; `acts: false` gives none.
    fn frame(&mut self, f: u64, held: &[ObjectId], acts: bool) -> StageReport {
        self.store.set_frame(Frame(f));
        let side = StageActs { held: held.iter().copied().collect(), ..self.side.clone() };
        let held = held.to_vec();
        let none = BTreeSet::new();
        let mut ctx = StageCtx::new(self.line, 60, Stage::PrePhysics, &none);
        ctx.guard = Some(Arc::new(move |o| held.contains(&o)));
        ctx.validate = Some(Arc::new(|_, _, _| Ok(())));
        ctx.acts = acts.then_some(&side);
        self.logic.run_stage(&mut self.store, &mut ctx)
    }
}

fn faulted(r: &StageReport, why: &str) -> bool {
    r.failures().iter().any(|f| matches!(&f.fault, Fault::BadCommand(m) if m.contains(why)))
}

const STILL: [f32; 3] = [0.0; 3];

#[test]
fn a_copy_takes_the_spawner_count_and_the_tag_and_reports_its_launch() {
    big_stack(|| {
        let mut w = World::new();
        w.order("Order", order(1, oid(BALL), pos(3.0, 2.0, 1.0), [0.0, 0.0, -8.0], [0.0, 2.0, 0.0]));
        let r = w.frame(1, &[], true);
        assert!(r.failures().is_empty(), "{:?}", r.failures());
        let id = ObjectId::spawned(w.line, oid(SHOOTER), Frame(1), 0);
        assert_eq!(r.copied, vec![id]);
        assert!(w.store.get_raw(TAG, id).is_some(), "the copy carries the script's tag");
        assert_eq!(r.launched, vec![Launch { object: id, linear: [0.0, 0.0, -8.0], angular: [0.0, 2.0, 0.0] }]);
        assert_eq!((w.store.world_transform(id).unwrap().pos - pos(3.0, 2.0, 1.0)).0, [0.0; 3]);
    });
}

#[test]
fn a_velocity_and_a_place_are_reported_and_a_refusal_leaves_the_script_running() {
    big_stack(|| {
        let mut w = World::new();
        w.order("Order", order(2, oid(LIVE), pos(0.0, 0.0, 0.0), [1.0, 2.0, 3.0], STILL));
        let r = w.frame(1, &[], true);
        assert_eq!(r.launched, vec![Launch { object: oid(LIVE), linear: [1.0, 2.0, 3.0], angular: STILL }]);
        let r = w.frame(2, &[oid(LIVE)], true);
        assert!(r.failures().is_empty() && r.launched.is_empty(), "held: {r:?}");
        assert!(matches!(r.refused.as_slice(), [(o, Refused::Command(_))] if *o == oid(LIVE)));
        w.order("Order", order(2, oid(999), pos(0.0, 0.0, 0.0), [1.0, 0.0, 0.0], STILL));
        let r = w.frame(3, &[], true);
        assert!(r.failures().is_empty() && r.refused.len() == 1, "gone: {r:?}");
        w.order("Order", order(3, oid(BODY), pos(4.0, 1.0, -2.0), STILL, STILL));
        let r = w.frame(4, &[], true);
        assert_eq!(r.placed, vec![oid(BODY)]);
        assert_eq!((w.store.world_transform(oid(BODY)).unwrap().pos - pos(4.0, 1.0, -2.0)).0, [0.0; 3]);
        w.order("Order", order(3, oid(999), pos(4.0, 1.0, -2.0), STILL, STILL));
        let r = w.frame(5, &[], true);
        assert!(r.failures().is_empty() && r.refused.len() == 1 && r.placed.is_empty(), "gone: {r:?}");
    });
}

/// World-model.md 7.8a: what a script makes for an object is its maker's. For a guest's it counts, also what this stage
/// made before; past a limit the command does nothing and the script goes on. World logic's stay world logic's.
#[test]
fn what_a_script_makes_for_a_guests_object_is_the_guests() {
    use pe_world::components::{Made, register_made};
    use pe_world::guests::{Count, Limits};
    big_stack(|| {
        let guest = MemberKey([7; 32]);
        let mut w = World::new();
        let ball = || order(1, oid(BALL), pos(3.0, 2.0, 1.0), STILL, STILL);
        w.order("Order", ball());
        let maker = |w: &World, id| (w.store.node(id).creator, w.store.has::<Made>(id));
        register_made(&mut w.store);
        let r = w.frame(1, &[], true);
        assert_eq!(maker(&w, r.copied[0]), (MemberKey::LOGIC, false));
        let mut n = w.store.node(oid(SHOOTER));
        n.creator = guest;
        w.store.set_node_record(oid(SHOOTER), &n);
        // A player who is no guest has what their object makes, uncounted.
        let r = w.frame(2, &[], true);
        assert_eq!(maker(&w, r.copied[0]), (guest, false));
        w.store.insert(oid(SHOOTER), Made { cube: [0; 3], thing: 1, _pad: [0; 7] }).unwrap();
        w.side.guest_limits = Limits::DEFAULT;
        let r = w.frame(3, &[], true);
        assert_eq!(maker(&w, r.copied[0]), (guest, true));
        let one = Count { things: 1, parts: 1 };
        w.side.guest_limits = Limits { each: one, cube: Count { things: 9, parts: 9 } };
        assert_eq!(w.frame(4, &[], true).copied.len(), 1, "up to the limit");
        let mut had = pe_world::guests::Guests::default();
        had.members.insert(guest, one);
        w.side.guests = Arc::new(had);
        let r = w.frame(5, &[], true);
        assert!(r.copied.is_empty() && r.faults.is_empty(), "{r:?}");
        assert!(matches!(&r.refused[..], [(o, Refused::Command(why))] if *o == oid(SHOOTER) && why.contains("guest")));
        // The same for all guests together, in the cube where it would be.
        w.side.guest_limits = Limits { each: Count { things: 9, parts: 9 }, cube: one };
        assert_eq!(w.frame(6, &[], true).copied.len(), 1);
        let mut had = pe_world::guests::Guests::default();
        had.cubes.insert([0; 3], one);
        w.side.guests = Arc::new(had);
        assert!(w.frame(7, &[], true).copied.is_empty(), "the ball's place is in the cube at the origin");
        w.order("Order", order(1, oid(BALL), pos(100.0, 2.0, 1.0), STILL, STILL));
        assert_eq!(w.frame(8, &[], true).copied.len(), 1, "another cube has room");
    });
}

const ADMIN: MemberKey = MemberKey([3; 32]);
const GUEST: MemberKey = MemberKey([7; 32]);

impl World {
    /// `maker`'s object `n`, with the script's tag if `tagged`, under `parent`. A guest's has a `Made` row.
    fn made(&mut self, n: u128, maker: MemberKey, tagged: bool, parent: Option<u128>) -> ObjectId {
        if !self.store.exists(oid(n)) {
            self.store.create(oid(n)).unwrap();
            self.store.insert(oid(n), Transform::at(pos(n as f64, 1.0, 0.0))).unwrap();
        }
        if tagged {
            self.store.insert_raw(TAG, oid(n), &[]).unwrap();
        }
        if let Some(p) = parent {
            self.store.set_parent_keep_world(oid(n), Some(oid(p)), None).unwrap();
        }
        let mut node = self.store.node(oid(n));
        node.creator = maker;
        self.store.set_node_record(oid(n), &node);
        if maker != ADMIN {
            pe_world::components::register_made(&mut self.store);
            let made = pe_world::components::Made { cube: [0; 3], thing: 1, _pad: [0; 7] };
            self.store.insert(oid(n), made).unwrap();
        }
        oid(n)
    }

    /// Whether object `from` destroys `target` in frame `f`, and whose thing was in the way. It never stops the script.
    fn destroys(&mut self, f: u64, from: ObjectId, target: ObjectId) -> Result<(), Option<ObjectId>> {
        let c = self.id("Order");
        self.store.insert_raw(c, from, &order(4, target, Pos::ORIGIN, STILL, STILL)).unwrap();
        let before = self.store.subtree(target);
        let r = self.frame(f, &[], true);
        assert!(r.failures().is_empty(), "{:?}", r.failures());
        self.store.remove_raw(c, from).unwrap();
        if !self.store.exists(target) {
            return Ok(());
        }
        assert_eq!(self.store.subtree(target), before, "a refused destroy moves nothing");
        Err(r.refused.iter().find_map(|(o, why)| match why {
            Refused::NotYours(x) if *o == target => Some(*x),
            _ => None,
        }))
    }
}

/// World-model.md 7.8a: on a guest's object a script reaches only what that guest made. So a guest's copy of an admin's
/// script, pointed at an admin's thing with the script's tag, does nothing, and in the same call the admin's own does. No
/// part of what goes, or is left behind, may be somebody else's. Whoever made the object the script runs on decides, not who
/// added the script. Red: the tag alone gives the right.
#[test]
fn on_a_guests_object_a_script_destroys_only_what_the_guest_made() {
    big_stack(|| {
        let mut w = World::new();
        let (admins, guests) = (w.made(SHOOTER, ADMIN, true, None), w.made(41, GUEST, true, None));
        let lamps = [60, 61].map(|n| w.made(n, ADMIN, true, None));
        let c = w.id("Order");
        for (from, lamp) in [(guests, lamps[0]), (admins, lamps[1])] {
            w.store.insert_raw(c, from, &order(4, lamp, Pos::ORIGIN, STILL, STILL)).unwrap();
        }
        let r = w.frame(1, &[], true);
        assert!(r.failures().is_empty(), "{:?}", r.failures());
        assert_eq!((r.removed, r.refused), (vec![lamps[1]], vec![(lamps[0], Refused::NotYours(lamps[0]))]));
        [guests, admins].into_iter().for_each(|o| assert!(w.store.remove_raw(c, o).unwrap()));

        // An admin's part under a guest's thing: with the tag it would go, without it be left behind.
        for (n, tagged) in [(70, true), (80, false)] {
            let thing = w.made(n, GUEST, true, None);
            let own = w.made(n + 1, GUEST, tagged, Some(n));
            assert_eq!(w.store.parent(own), Some(thing));
            let part = w.made(n + 2, ADMIN, tagged, Some(n));
            assert_eq!(w.destroys(2, guests, thing), Err(Some(part)), "tagged {tagged}");
            w.store.destroy(part).unwrap();
            assert_eq!(w.destroys(3, guests, thing), Ok(()), "tagged {tagged}: its own things go");
        }
        // Another guest's.
        let other = w.made(90, MemberKey([8; 32]), true, None);
        assert_eq!(w.destroys(4, guests, other), Err(Some(other)));
        // A guest's script on an admin's object cleans up what it made there, and takes the admin's other things.
        w.side.guest_scripts.insert(KEY.0, GUEST);
        assert_eq!(w.destroys(5, admins, lamps[0]), Ok(()));
        assert_eq!(w.destroys(6, admins, other), Ok(()));
        // On a thing world logic made, as the tower game's, nothing changes.
        let nobodys = w.made(95, MemberKey::LOGIC, true, None);
        w.store.remove_raw(pe_world::components::ids::MADE, nobodys).unwrap();
        let lamp = w.made(96, ADMIN, true, None);
        assert_eq!(w.destroys(7, nobodys, lamp), Ok(()));
    });
}

/// A copy a script makes of a guest's thing is that guest's, also on an admin's object, and so if only a part of the source
/// is a guest's: it carries what that part does. So the admin's script on it can't reach the admin's things. Red: the copy
/// belongs to whoever made the object the script runs on.
#[test]
fn a_copy_of_a_guests_thing_is_the_guests() {
    big_stack(|| {
        const PART: u128 = 12;
        let c = |w: &World| w.id("Order");
        for (ball, part, second, whose) in [
            (ADMIN, ADMIN, None, ADMIN),
            (GUEST, ADMIN, None, GUEST),
            (ADMIN, GUEST, None, GUEST),
            (ADMIN, MemberKey([8; 32]), Some(GUEST), MemberKey([8; 32])),
        ] {
            let mut w = World::new();
            w.side.guest_limits = pe_world::guests::Limits::DEFAULT;
            pe_world::components::register_made(&mut w.store);
            let lamp = w.made(60, ADMIN, true, None);
            w.made(BALL, ball, true, None);
            w.made(PART, part, false, Some(BALL));
            second.into_iter().for_each(|g| _ = w.made(PART + 1, g, false, Some(BALL)));
            w.made(SHOOTER, ADMIN, true, None);
            w.order("Order", order(1, oid(BALL), pos(3.0, 2.0, 1.0), STILL, STILL));
            let r = w.frame(1, &[], true);
            assert!(r.failures().is_empty() && r.refused.is_empty(), "{r:?}");
            assert_eq!(r.copied.len(), 2 + second.iter().len());
            for &o in &r.copied {
                let made = w.store.has::<pe_world::components::Made>(o);
                assert_eq!((w.store.node(o).creator, made), (whose, whose != ADMIN));
            }
            w.store.remove_raw(c(&w), oid(SHOOTER)).unwrap();
            let reached = w.destroys(2, r.copied[0], lamp);
            assert_eq!(reached, if whose == ADMIN { Ok(()) } else { Err(Some(lamp)) });
        }
    });
}

/// A guest's script moves the guest who added it, and nobody else, and so does any script on a guest's thing.
#[test]
fn a_guests_script_or_thing_places_only_the_guest() {
    big_stack(|| {
        let mut w = World::new();
        w.order("Order", order(3, oid(BODY), pos(4.0, 1.0, -2.0), STILL, STILL));
        w.side.guest_scripts.insert(KEY.0, MemberKey([7; 32]));
        let r = w.frame(1, &[], true);
        assert!(r.placed.is_empty() && r.faults.is_empty() && r.refused.len() == 1, "{r:?}");
        w.side.guest_scripts.insert(KEY.0, MemberKey([5; 32]));
        assert_eq!(w.frame(2, &[], true).placed, vec![oid(BODY)], "its own player");
        // An admin's script on a guest's thing, such as their copy of a teleporter, moves only that guest. Red: anyone.
        w.side.guest_scripts.clear();
        w.made(SHOOTER, GUEST, true, None);
        let r = w.frame(3, &[], true);
        assert!(r.placed.is_empty() && r.failures().is_empty() && r.refused.len() == 1, "{r:?}");
        w.made(SHOOTER, MemberKey([5; 32]), true, None);
        assert_eq!(w.frame(4, &[], true).placed, vec![oid(BODY)], "the player is that guest");
    });
}

/// Re-solve step 4's reach (logic.md 3.5a): a command's target, and every id a copy draws, is touched; a copy reads
/// its source with its subtree and ancestors, and sets `reads_other` (the shape limit counts the whole world).
#[test]
fn each_command_reports_what_it_touched_and_read() {
    big_stack(|| {
        let mut w = World::new();
        let touch = |r: &StageReport| {
            assert_eq!(r.touches.len(), 1, "one script: {:?}", r.touches);
            r.touches[0].clone()
        };
        w.order("Order", order(1, oid(BALL), pos(3.0, 2.0, 1.0), STILL, STILL));
        let t = touch(&w.frame(1, &[], true));
        let id = ObjectId::spawned(w.line, oid(SHOOTER), Frame(1), 0);
        assert!(t.touched.contains(&id) && t.touched.contains(&oid(SHOOTER)), "the copy and its spawner: {t:?}");
        assert!(t.reads.contains(&oid(BALL)) && t.reads.contains(&oid(FOLDER)), "the source and its folder: {t:?}");
        assert!(t.reads_other, "a copy reads the world's shape count");
        for (kind, target, held) in
            [(2, LIVE, false), (2, LIVE, true), (2, 999, false), (3, BODY, false), (3, 999, false)]
        {
            let mut w = World::new();
            w.order("Order", order(kind, oid(target), pos(0.0, 0.0, 0.0), STILL, STILL));
            let held = if held { vec![oid(target)] } else { vec![] };
            let t = touch(&w.frame(1, &held, true));
            assert!(t.touched.contains(&oid(target)), "kind {kind}, target {target}, held {held:?}: {t:?}");
            assert!(!t.reads_other, "kind {kind}: no other object read");
        }
    });
}

/// The tag check faults during parsing, before apply can visit the target. Step 4 still needs
/// both ancestors of the untagged ball, even though no velocity was applied.
#[test]
fn a_faulting_set_velocity_reads_the_targets_ancestors_during_parsing() {
    big_stack(|| {
        let mut w = World::new();
        let root = oid(60);
        w.store.create(root).unwrap();
        w.store.set_parent(oid(FOLDER), Some(root), None).unwrap();
        w.order("Order", order(2, oid(BALL), Pos::ORIGIN, [1.0, 0.0, 0.0], STILL));
        let r = w.frame(1, &[], true);
        assert!(faulted(&r, "set_velocity: the object does not carry the script's tag"), "{r:?}");
        assert!(r.launched.is_empty());
        let [touch] = r.touches.as_slice() else { panic!("expected one script: {:?}", r.touches) };
        assert!(touch.touched.contains(&oid(BALL)));
        assert!(touch.reads.contains(&oid(FOLDER)) && touch.reads.contains(&root), "{touch:?}");
    });
}

#[test]
fn an_untagged_or_wrong_kind_target_faults() {
    big_stack(|| {
        let cases = [
            (order(2, oid(UNTAGGED), pos(0.0, 0.0, 0.0), [1.0, 0.0, 0.0], STILL), "tag"),
            (order(2, oid(BODY), pos(0.0, 0.0, 0.0), [1.0, 0.0, 0.0], STILL), "no Body"),
            (order(3, oid(LIVE), pos(0.0, 0.0, 0.0), STILL, STILL), "not a player body"),
            (order(1, oid(FOLDER), pos(0.0, 0.0, 0.0), STILL, STILL), "marker"),
        ];
        for (row, why) in cases {
            let mut w = World::new();
            w.order("Order", row);
            let r = w.frame(1, &[], true);
            assert!(faulted(&r, why), "{why}: {:?}", r.failures());
            assert!(r.copied.is_empty() && r.launched.is_empty() && r.placed.is_empty());
        }
    });
}

#[test]
fn a_velocity_past_the_limits_faults_and_nothing_is_clamped() {
    big_stack(|| {
        // A row can't hold a non-finite float, so the script makes the launch's z NaN (1) or infinite (2).
        let cases: [([f32; 3], [f32; 3], u32, &str); 4] = [
            ([401.0, 0.0, 0.0], STILL, 0, "faster"),
            (STILL, STILL, 1, "not finite"),
            (STILL, [0.0, 48.0, 0.0], 0, "eighth"),
            (STILL, STILL, 2, "not finite"),
        ];
        for (linear, angular, poison, why) in cases {
            for kind in [1, 2] {
                let target = if kind == 1 { BALL } else { LIVE };
                let mut w = World::new();
                w.order("Order", order(kind | poison << 8, oid(target), pos(0.0, 1.0, 0.0), linear, angular));
                let r = w.frame(1, &[], true);
                assert!(faulted(&r, why), "{kind} {why}: {:?}", r.failures());
            }
        }
        let mut w = World::new();
        w.order("Order", order(2, oid(LIVE), pos(0.0, 0.0, 0.0), [399.0, 0.0, 0.0], [0.0, 47.0, 0.0]));
        assert!(w.frame(1, &[], true).faults.is_empty(), "just inside both limits at 60 Hz");
    });
}

#[test]
fn each_command_needs_its_flag_and_a_world() {
    big_stack(|| {
        let copy = || order(1, oid(BALL), pos(0.0, 1.0, 0.0), STILL, STILL);
        let velocity = || order(2, oid(LIVE), pos(0.0, 0.0, 0.0), [1.0, 0.0, 0.0], STILL);
        let place = || order(3, oid(BODY), pos(0.0, 0.0, 0.0), STILL, STILL);
        for (system, row, ok) in [
            ("CreatesOnly", copy(), true),
            ("CreatesOnly", velocity(), false),
            ("CreatesOnly", place(), false),
            ("PhysicsOnly", copy(), false),
            ("PhysicsOnly", velocity(), true),
            ("PhysicsOnly", place(), true),
        ] {
            let mut w = World::new();
            w.order(system, row);
            let r = w.frame(1, &[], true);
            assert_eq!(r.failures().is_empty(), ok, "{system}: {:?}", r.failures());
            if !ok {
                assert!(faulted(&r, "does not declare"), "{system}: {:?}", r.failures());
            }
        }
        let mut w = World::new();
        w.order("Order", velocity());
        assert!(faulted(&w.frame(1, &[], false), "no world"), "fail closed without StageCtx::acts");
    });
}

#[test]
fn a_transform_write_on_a_held_object_is_refused_not_a_fault() {
    big_stack(|| {
        let mut w = World::new();
        let x = |w: &World| (w.store.world_transform(oid(NUDGED)).unwrap().pos - Pos::ORIGIN).0[0];
        let r = w.frame(1, &[oid(NUDGED)], true);
        assert!(r.failures().is_empty(), "{:?}", r.failures());
        assert_eq!(r.refused, vec![(oid(NUDGED), Refused::Guarded(oid(NUDGED)))]);
        assert_eq!(x(&w), 0.0, "the holder's pose wins");
        let r = w.frame(2, &[], true);
        assert!(r.failures().is_empty() && r.refused.is_empty());
        assert_eq!(x(&w), 1.0, "let go, the script moves it again: it never faulted");
    });
}

/// A command can move an object after its own system has written its row: the script's next system, on the same
/// objects, sees where it is now and doesn't put it back.
#[test]
fn a_script_sees_what_its_own_command_moved() {
    big_stack(|| {
        // A crate that carries the script's tag, below a thing without it or a `Transform`, on a platform the script
        // may destroy. The thing becomes a root, and the crate's local pose is rewritten to keep it in place.
        let mut w = World::new();
        let (platform, thing, krate) = (oid(60), oid(61), oid(62));
        for (o, parent) in [(platform, None), (thing, Some(platform)), (krate, Some(thing))] {
            w.store.create(o).unwrap();
            w.store.set_parent(o, parent, None).unwrap();
        }
        w.store.insert(platform, Transform::at(pos(5.0, 2.0, 0.0))).unwrap();
        w.store.insert(krate, Transform::local([1.0, 0.0, 0.0])).unwrap();
        w.store.insert_raw(TAG, platform, &[]).unwrap();
        w.store.insert_raw(TAG, krate, &[]).unwrap();
        let place = |w: &World, o| (w.store.world_transform(o).unwrap().pos - Pos::ORIGIN).0;
        assert_eq!(place(&w, krate), [6.0, 2.0, 0.0]);
        // A `Tip` row is an order's without the launch.
        let row = |kind, target, at| order(kind, target, at, STILL, STILL)[..72].to_vec();
        let tip = w.id("Tip");
        w.store.insert_raw(tip, krate, &row(4, platform, Pos::ORIGIN)).unwrap();
        let r = w.frame(1, &[], true);
        assert!(r.failures().is_empty(), "{:?}", r.failures());
        assert_eq!((r.destroyed.as_slice(), r.orphaned.as_slice()), ([platform].as_slice(), [thing].as_slice()));
        assert_eq!(place(&w, krate), [6.0, 2.0, 0.0], "the crate stays where it was");

        // A player's body that carries the tag, placed.
        let mut w = World::new();
        w.store.insert_raw(tip, oid(BODY), &row(3, oid(BODY), pos(4.0, 1.0, -2.0))).unwrap();
        let r = w.frame(1, &[], true);
        assert!(r.failures().is_empty(), "{:?}", r.failures());
        assert_eq!(r.placed, [oid(BODY)]);
        assert_eq!(place(&w, oid(BODY)), [4.0, 1.0, -2.0], "the player stays where they were put");
    });
}

#[test]
fn the_flags_byte_decodes_both_bits_and_refuses_any_other() {
    use pe_sdk::layout::{Access, Stage as S};
    use pe_sdk::manifest::{SystemInfo, encode};
    let sys = SystemInfo {
        name: "s",
        stage: S::PrePhysics,
        bound: &[],
        grain: &[],
        reads_other: &[],
        prev_other: &[],
        emits: &[],
        creates: true,
        physics: true,
        ..SystemInfo::EMPTY
    };
    let mut buf = [0u8; 256];
    let len = encode(&mut buf, 0, (0, 16), &[], &[], &[sys]).unwrap();
    let m = pe_logic::manifest::decode(&buf[..len]).unwrap();
    assert!(m.systems[0].creates && m.systems[0].physics);
    // magic, abi, sdk, addr, cap, use count, component count, system count, then the name (u32 length and "s") and the stage.
    let flags = 4 * 8 + 4 + 1 + 1;
    assert_eq!(buf[flags], 3);
    buf[flags] = 1;
    let m = pe_logic::manifest::decode(&buf[..len]).unwrap();
    assert!(m.systems[0].creates && !m.systems[0].physics, "a manifest from before physics decodes as it did");
    buf[flags] = 8;
    assert!(pe_logic::manifest::decode(&buf[..len]).is_err(), "an unknown bit refuses the manifest");
    let _ = Access::Read;
}

/// A copy takes a place for each of its objects (logic.md 4.4). Without room it does nothing, as a refusal, and draws no id.
#[test]
fn a_copy_without_room_is_refused_and_the_script_runs_on() {
    use pe_logic::run::{NoRoom, Refused};
    big_stack(|| {
        let mut w = World::new();
        let most = pe_world::script::MAX_SCRIPT_OBJECTS as usize;
        for n in w.store.count(TAG)..most - 1 {
            let o = oid(1_000_000 + n as u128);
            w.store.create(o).unwrap();
            w.store.insert_raw(TAG, o, &[]).unwrap();
        }
        w.order("Order", order(1, oid(BALL), pos(3.0, 2.0, 1.0), STILL, STILL));
        let r = w.frame(1, &[], true);
        assert_eq!((r.copied.len(), r.refused.len()), (1, 0), "the last place: {:?}", r.refused);
        assert_eq!(w.store.count(TAG), most);
        w.order("Order", order(1, oid(BALL), pos(6.0, 2.0, 1.0), STILL, STILL));
        let r = w.frame(2, &[], true);
        assert!(r.copied.is_empty() && r.failures().is_empty(), "{:?}", r.failures());
        assert_eq!(r.refused, [(oid(SHOOTER), Refused::NoRoom(NoRoom::World))]);
        assert_eq!(r.no_room.len(), 1);
        assert_eq!(w.store.count(TAG), most);
    });
}

/// What each command to the world takes against what it costs (logic.md 4.5), as `tests/work.rs` measures the rest. It
/// prints; run it alone, in release: `cargo test -p pe-logic --release --test acts -- --ignored --nocapture`.
#[test]
#[ignore = "a measurement, not a check"]
fn time_of_a_command() {
    big_stack(|| {
        const N: usize = 500;
        // Each of `N` shooters gives this order in every step: `pieces` is how large what it copies or destroys is.
        for (what, kind, pieces) in [
            ("no order", 0, 1),
            ("a copy of 1 object", 1, 1),
            ("a copy of 2 objects", 1, 2),
            ("a velocity", 2, 1),
            ("a player placed", 3, 1),
            ("a destroy of 1 object", 4, 1),
            ("a destroy of 8 objects", 4, 8),
            ("a destroy of what is gone", 4, 0),
        ] {
            let mut w = World::new();
            for k in 1..pieces {
                let o = oid(200 + k as u128);
                w.store.create(o).unwrap();
                w.store.set_parent(o, Some(oid(BALL)), None).unwrap();
                w.store.insert(o, Transform::default()).unwrap();
            }
            let row = w.id("Order");
            let tree = |k: usize, p: usize| oid(10_000 + (k * 10 + p) as u128);
            let at = pos(3.0, 2.0, 1.0);
            for k in 0..N {
                let o = oid(100_000 + k as u128);
                let target = match kind {
                    1 => oid(BALL),
                    2 => oid(LIVE),
                    3 => oid(BODY),
                    _ => tree(k, 0),
                };
                w.store.create(o).unwrap();
                w.store.insert_raw(TAG, o, &[]).unwrap();
                w.store.insert_raw(row, o, &order(kind, target, at, STILL, STILL)).unwrap();
            }
            let mut runs: Vec<(u128, u64)> = (1..=12)
                .map(|f| {
                    for k in (0..N).filter(|_| kind == 4) {
                        for p in 0..pieces {
                            w.store.create(tree(k, p)).unwrap();
                            w.store.insert_raw(TAG, tree(k, p), &[]).unwrap();
                            w.store.insert(tree(k, p), Transform::default()).unwrap();
                            if p > 0 {
                                w.store.set_parent(tree(k, p), Some(tree(k, p - 1)), None).unwrap();
                            }
                        }
                    }
                    let start = std::time::Instant::now();
                    let r = w.frame(f, &[], true);
                    let ns = start.elapsed().as_nanos();
                    assert!(
                        r.failures().is_empty() && r.refused.is_empty(),
                        "{what}: {:?} {:?}",
                        r.failures(),
                        r.refused
                    );
                    let copies = r.copied.iter().filter(|&&o| w.store.parent(o).is_none()).copied();
                    for o in copies.collect::<Vec<_>>() {
                        w.store.destroy(o).unwrap();
                    }
                    (ns, r.work)
                })
                .skip(2)
                .collect();
            runs.sort_unstable();
            let ((ns, work), worst) = (runs[0], runs[9].0);
            println!(
                "{:7.3} ns a unit: {what}, {N} times ({:.3} ms, to {:.3}; {:.2}M units)",
                ns as f64 / work as f64,
                ns as f64 / 1e6,
                worst as f64 / 1e6,
                work as f64 / 1e6
            );
        }
    });
}
