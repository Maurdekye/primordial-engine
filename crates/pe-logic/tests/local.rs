//! Local scripts (docs/spec/logic.md 7.5): per-frame passes that write only their own player's values, whatever the
//! display does. The guest is `scripts/draw`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, OnceLock};

use pe_core::{Hash, MemberKey, ObjectId};
use pe_logic::feed::{Mode, PerField, PerPlayer, Published, Selector};
use pe_logic::run::local::{FieldAt, LocalLogic, OwnValues, Pass, PassCtx, PassReport};
use pe_logic::run::{self, EngineComponent, Loaded, RunSettings};
use pe_logic::runtime::{self, Fault, Script, Settings};
use pe_sim::{Component, ComponentDesc, ComponentId, Registry, SimStore};
use pe_world::components::{Active, Light, Renderer};

const TAG: ComponentId = ComponentId(ComponentId::FIRST_USER + 1);
const DIAL: ComponentId = ComponentId(ComponentId::FIRST_USER + 100);
const TROUBLE: ComponentId = ComponentId(ComponentId::FIRST_USER + 101);
const CROWD: ComponentId = ComponentId(ComponentId::FIRST_USER + 102);
const STAGE: ComponentId = ComponentId(ComponentId::FIRST_USER + 103);
const CLOCK: ComponentId = ComponentId(ComponentId::FIRST_USER + 104);
const STOPPED: ComponentId = ComponentId(ComponentId::FIRST_USER + 105);
const TINT: ComponentId = ComponentId(ComponentId::FIRST_USER + 106);
const KEY: Hash = Hash([7; 32]);
const A: MemberKey = MemberKey([1; 32]);
const B: MemberKey = MemberKey([2; 32]);
const ENGINE: &[EngineComponent<'static>] = &[
    EngineComponent { name: "pe.Light", id: <Light as Component>::ID, scripts_may_write: true, tag: None },
    EngineComponent { name: "pe.Renderer", id: <Renderer as Component>::ID, scripts_may_write: true, tag: None },
];
/// `draw`'s own components in the manifest's order.
const OWN: [ComponentId; 7] = [DIAL, TROUBLE, CROWD, STAGE, CLOCK, TINT, STOPPED];
const S: i64 = 1_000_000_000;
/// `Dial`'s and `Light`'s fields by index.
const ANGLE: u16 = 1;
const PASSES: u16 = 2;
const STEPS: u16 = 3;
const INTENSITY: u16 = 1;
const RANGE: u16 = 2;
/// `Renderer`'s and `Tint`'s.
const ACTIVE: u16 = 3;
const RUNS: u16 = 1;
const SEES: u16 = 2;

fn build(name: &str) -> Vec<u8> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("scripts").join(name);
    let target = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scripts-local");
    let (tools, sdk) = (pe_logic::build::Toolchain::current().unwrap(), pe_logic::build::engine_sdk());
    pe_logic::build::build(&tools, &dir, &sdk, &target).unwrap_or_else(|e| panic!("{e}"))
}

fn draw() -> &'static [u8] {
    static WASM: OnceLock<Vec<u8>> = OnceLock::new();
    WASM.get_or_init(|| build("draw"))
}

fn big_stack(f: impl FnOnce() + Send + 'static) {
    let size = Settings::default().thread_stack();
    std::thread::Builder::new().stack_size(size).spawn(f).unwrap().join().unwrap();
}

/// The world's tables: the per-player fields, the same on every object, and the published values.
#[derive(Clone, Default)]
struct Tables {
    modes: BTreeMap<(ComponentId, u16), Mode>,
    feed: BTreeMap<(FieldAt, [u8; 32]), Vec<u8>>,
}

impl PerPlayer for Tables {
    fn any(&self, c: ComponentId) -> bool {
        self.modes.keys().any(|k| k.0 == c)
    }
    fn fields(&self, _: ObjectId, c: ComponentId, n: u16) -> Vec<PerField> {
        let of = |field| Some(PerField { field, mode: *self.modes.get(&(c, field))?, selector: Selector::Latest });
        (0..n).filter_map(of).collect()
    }
    fn feed(&self, o: ObjectId, c: ComponentId, field: u16) -> Vec<Published<'_>> {
        (self.feed.iter().filter(|((at, _), _)| *at == (o, c, field)))
            .map(|((_, m), v)| Published { member: MemberKey(*m), value: v, frame: 1, order: 0 })
            .collect()
    }
    fn members(&self) -> &[MemberKey] {
        &[A, B]
    }
    fn holder(&self, _: ObjectId) -> Option<MemberKey> {
        None
    }
    fn owner(&self, _: ObjectId) -> Option<MemberKey> {
        None
    }
}

#[derive(Default)]
struct Values(BTreeMap<FieldAt, Vec<u8>>);

impl OwnValues for Values {
    fn get(&self, at: FieldAt) -> Option<Vec<u8>> {
        self.0.get(&at).cloned()
    }
    fn set(&mut self, at: FieldAt, value: &[u8]) {
        self.0.insert(at, value.to_vec());
    }
}

/// One machine: `me`'s, over a state with object 1 (a dial `by` A, and a light) and object 2 (trouble).
struct Machine {
    me: MemberKey,
    state: SimStore,
    tables: Tables,
    logic: LocalLogic,
    own: Values,
    members: Vec<MemberKey>,
    steps_before: u64,
}

fn oid(n: u128) -> ObjectId {
    ObjectId::from_u128(n)
}

fn registry(m: &pe_logic::manifest::Manifest, ids: &[ComponentId]) -> Registry {
    let mut r = Registry::new();
    r.register(ComponentDesc::new(TAG, "tag", vec![]).unwrap()).unwrap();
    r.register_type::<Light>().unwrap();
    r.register_type::<Renderer>().unwrap();
    r.register_type::<Active>().unwrap();
    for (c, &id) in m.components.iter().filter(|c| pe_logic::manifest::is_own(&c.name)).zip(ids) {
        r.register(run::component_desc(c, id).unwrap()).unwrap();
    }
    r
}

impl Machine {
    fn new(me: MemberKey) -> Machine {
        Machine::with(me, RunSettings::default())
    }

    fn with(me: MemberKey, settings: RunSettings) -> Machine {
        let s = Settings::default();
        let script = Script::load(&runtime::engine(&s).unwrap(), s, draw()).unwrap_or_else(|e| panic!("{e}"));
        let m = run::read_manifest(&script).unwrap();
        let ids = OWN;
        // By the manifest's component index, the engine's among them.
        let at = [DIAL, TROUBLE, Light::ID, CROWD, STAGE, CLOCK, Renderer::ID, TINT];
        let mut modes: BTreeMap<_, _> = (m.modes.iter())
            .map(|d| {
                ((at[d.component], d.field as u16), if d.mode == 1 { Mode::Decoupled } else { Mode::Desynchronized })
            })
            .collect();
        modes.insert((Light::ID, RANGE), Mode::Decoupled);
        modes.insert((Light::ID, INTENSITY), Mode::Decoupled);
        modes.insert((Renderer::ID, ACTIVE), Mode::Desynchronized);
        let mut state = SimStore::new(Arc::new(registry(&m, &ids)), 1);
        let mut logic = LocalLogic::new(settings);
        logic.bind(KEY, script, m, &ids, TAG, ENGINE, state.registry()).unwrap_or_else(|e| panic!("{e}"));
        let mut dial = A.0.to_vec();
        dial.extend([0u8; 12]);
        let light: Vec<u8> = [0.0f32, 1.0, 1.0, 1.0, 1.0, 1.0, 0.0, 0.0].iter().flat_map(|v| v.to_le_bytes()).collect();
        for (o, rows) in [
            (1, vec![(DIAL, dial), (Light::ID, light)]),
            (2, vec![(TROUBLE, vec![0u8; 8])]),
            (3, vec![(CROWD, vec![0u8; 12])]),
            (4, vec![(CLOCK, vec![0u8; 16])]),
        ] {
            state.create(oid(o)).unwrap();
            state.insert_raw(TAG, oid(o), &[]).unwrap();
            for (c, row) in rows {
                state.insert_raw(c, oid(o), &row).unwrap();
            }
        }
        Machine {
            me,
            state,
            tables: Tables { modes, ..Tables::default() },
            logic,
            own: Values::default(),
            members: vec![A, B],
            steps_before: 0,
        }
    }

    fn pass(&mut self, pass: Pass, at_ns: i64) -> PassReport {
        let before = self.state.clone();
        let ok = |_: ComponentId, _: ObjectId, _: &[u8]| Ok(());
        let ctx = PassCtx {
            me: self.me,
            rate_hz: 60,
            steps_before: self.steps_before,
            at_ns,
            per_player: Some(Arc::new(self.tables.clone())),
            members: self.members.clone(),
            validate: Some(&ok),
        };
        let r = self.logic.run(pass, &self.state, &ctx, &mut self.own);
        for c in [DIAL, TROUBLE, Light::ID] {
            assert!(self.state.same_rows(&before, c), "a pass never changes the state it reads");
        }
        r
    }

    fn own(&self, o: u128, c: ComponentId, field: u16) -> Option<[u8; 4]> {
        self.own.0.get(&(oid(o), c, field)).map(|v| v[..].try_into().unwrap())
    }

    fn angle(&self) -> f32 {
        f32::from_le_bytes(self.own(1, DIAL, ANGLE).unwrap())
    }

    fn passes(&self) -> u32 {
        u32::from_le_bytes(self.own(1, DIAL, PASSES).unwrap())
    }
}

/// logic.md 7.5's rate test at the runner: 72 Hz, 144 Hz and no display (a pass per 60 Hz step) run the per-frame code
/// a different number of times and turn the dial by the same angle, the time that passed.
#[test]
fn the_display_s_rate_changes_how_often_it_runs_and_not_how_far_time_moves_it() {
    big_stack(|| {
        for hz in [72i64, 144, 60] {
            let mut m = Machine::new(A);
            for k in 0..=2 * hz {
                m.pass(Pass::Frame, k * S / hz);
            }
            assert_eq!(m.passes(), 2 * hz as u32 + 1, "{hz} Hz");
            // The first pass has nothing before it, and takes one step's time.
            assert!((m.angle() - 2.0 - 1.0 / 60.0).abs() < 1e-3, "{hz} Hz: {}", m.angle());
            assert_eq!(m.own(1, DIAL, STEPS), None, "a per-frame pass runs no step system");
        }
    });
}

/// A player's local scripts share a budget too (4.5): past it, one stops on this machine, and nothing it did in the
/// pass is kept. A frame's pass has less than a step's.
#[test]
fn local_scripts_past_their_budget_stop_here() {
    big_stack(|| {
        // What one pass before a frame costs: the least budget it fits.
        let fits = |fuel_per_step: u64| {
            let mut m = Machine::with(A, RunSettings { fuel_per_step, ..RunSettings::default() });
            let r = m.pass(Pass::Frame, 0);
            let over =
                r.faults.iter().any(|(k, _, f)| (*k, f) == (KEY, &Fault::StepFuel { budget: fuel_per_step / 4 }));
            assert_eq!((over, r.faults.len()), (m.logic.stopped().contains_key(&KEY), over as usize), "{:?}", r.faults);
            assert_eq!(over, m.own.0.is_empty(), "all or nothing");
            if over {
                assert!(m.pass(Pass::Frame, S).faults.is_empty() && m.own.0.is_empty(), "it doesn't run again");
            }
            !over
        };
        assert!(!fits(40_000) && fits(RunSettings::default().fuel_per_step));
    });
}

/// A local script counts by the domain's own steps, those of its earlier sessions included, and `ctx.time()` still tells
/// one step from the next after years of play. Red: the frame of this session.
#[test]
fn a_local_script_is_told_the_domains_step_and_an_exact_time() {
    big_stack(|| {
        let mut m = Machine::new(A);
        let told = |m: &mut Machine, before: u64, frame: u64| {
            m.steps_before = before;
            m.state.set_frame(pe_core::Frame(frame));
            let r = m.pass(Pass::Frame, 0);
            assert!(r.faults.is_empty(), "{:?}", r.faults);
            let bytes = |f| <[u8; 8]>::try_from(&m.own.0[&(oid(4), CLOCK, f)][..]).unwrap();
            (u64::from_le_bytes(bytes(0)), f64::from_le_bytes(bytes(1)))
        };
        assert_eq!(told(&mut m, 0, 90), (90, 1.5));
        // Four years at 60 steps a second.
        let old = 60 * 3600 * 24 * 365 * 4;
        let (step, time) = told(&mut m, old, 30);
        assert_eq!((step, time), (old + 30, (old / 60) as f64 + 0.5));
        let next = told(&mut m, old, 31).1;
        assert!((next - time - 1.0 / 60.0).abs() < 1e-6, "{next} after {time}");
    });
}

/// A local script reads who is here, and who came or went since its system last ran: once each, however many passes
/// ran in between.
#[test]
fn a_local_script_is_told_of_each_join_and_leave_once() {
    big_stack(|| {
        let mut m = Machine::new(A);
        let told = |m: &mut Machine, members: &[MemberKey], at: i64| {
            m.members = members.to_vec();
            let r = m.pass(Pass::Frame, at * S / 72);
            assert!(r.faults.is_empty(), "{:?}", r.faults);
            [0, 1, 2].map(|f| m.own(3, CROWD, f).map_or(0, u32::from_le_bytes))
        };
        let c = MemberKey([3; 32]);
        assert_eq!(told(&mut m, &[A, B], 0), [2, 0, 0], "the first run has nothing before it");
        assert_eq!(told(&mut m, &[A, c], 1), [2, 1, 1]);
        assert_eq!(told(&mut m, &[A, c], 2), [2, 1, 1]);
        assert_eq!(told(&mut m, &[A], 3), [1, 1, 2]);
    });
}

/// `ctx.draw` puts a placement in the pass's report and nowhere else: no own value, and nothing in the state. The later
/// system's wins. A placement that can't be drawn faults the script, and with it go all it placed.
#[test]
fn a_per_frame_system_places_its_objects_in_the_picture_only() {
    use pe_logic::run::local::{Placed, Space, Takes};
    big_stack(|| {
        let mut m = Machine::new(A);
        let put = |m: &mut Machine, o: u128, how: u32| {
            if !m.state.exists(oid(o)) {
                m.state.create(oid(o)).unwrap();
                m.state.insert_raw(TAG, oid(o), &[]).unwrap();
            }
            let mut row = [how.to_le_bytes(), [0; 4]].concat();
            row.extend([oid(1)].iter().flat_map(|i| {
                let v = i.to_u128();
                [((v >> 64) as u64).to_le_bytes(), (v as u64).to_le_bytes()].concat()
            }));
            m.state.insert_raw(STAGE, oid(o), &row).unwrap();
        };
        for how in 0..=4 {
            put(&mut m, 10 + u128::from(how), how);
        }
        let r = m.pass(Pass::Frame, 0);
        assert!(r.faults.is_empty(), "{:?}", r.faults);
        let still = Placed { space: Space::Own, offset: [0.0; 3], rotation: [0.0, 0.0, 0.0, 1.0], scale: [1.0; 3] };
        let got: BTreeMap<u128, Placed> = r.placed.iter().map(|(o, (_, p))| (o.to_u128(), *p)).collect();
        assert_eq!(got.keys().copied().collect::<Vec<_>>(), [11, 12, 13, 14]);
        assert_eq!((got[&11].space, got[&11].offset), (Space::Own, [0.0, 1.0, 0.0]));
        assert!((got[&11].rotation[1] - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-6);
        assert_eq!(got[&12], Placed { space: Space::Of(oid(1), Takes::Position), offset: [0.0, 2.0, 0.0], ..still });
        let attached = Space::Of(oid(1), Takes::Pose);
        assert_eq!(got[&13], Placed { space: attached, offset: [0.0, 3.0, 0.0], scale: [0.5; 3], ..still });
        assert_eq!(got[&14], Placed { offset: [4.0, 0.0, 0.0], ..still }, "the later system's");
        assert!(r.written.iter().all(|(_, c, _)| *c != STAGE), "a placement is no own value");
        assert!(m.pass(Pass::Step, 1).placed.is_empty());
        put(&mut m, 15, 5);
        let r = m.pass(Pass::Frame, 2);
        assert_eq!((r.faults.len(), r.placed.len()), (1, 0), "{:?}", r.faults);
    });
}

/// A player's own value of a drawing's switch hides it on that player's machine only. Whether it is on, a script hears from
/// the domain's state, for every player alike. No script stops for it, but all of the object's do while the object is off.
/// Red: an answer from the state with the player's own values in it.
#[test]
fn a_players_own_switch_of_a_drawing_is_no_answer_for_scripts() {
    big_stack(|| {
        const IT: u128 = 20;
        let mut m = Machine::new(A);
        let mut n = 0;
        let mut set = |m: &mut Machine, show: u32, active: u8, on: u8| {
            if !m.state.exists(oid(IT)) {
                m.state.create(oid(IT)).unwrap();
                m.state.insert_raw(TAG, oid(IT), &[]).unwrap();
            }
            let row = [show, 0, 0].iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<_>>();
            m.state.insert_raw(TINT, oid(IT), &row).unwrap();
            m.state.insert(oid(IT), Renderer { active, ..Renderer::default() }).unwrap();
            m.state.insert(oid(IT), Active { on, ..Active::default() }).unwrap();
            // Twice, since a pass's writes are there for the next one.
            for _ in 0..2 {
                n += 1;
                let r = m.pass(Pass::Frame, n * S / 72);
                assert!(r.faults.is_empty() && r.dropped.is_empty(), "{r:?}");
            }
            let own = m.own.0.get(&(oid(IT), Renderer::ID, ACTIVE)).map(|v| v[..] == [1]);
            (own, m.own(IT, TINT, RUNS).map_or(0, u32::from_le_bytes), m.own(IT, TINT, SEES).map(u32::from_le_bytes))
        };
        assert_eq!(set(&mut m, 0, 1, 1), (Some(false), 2, Some(1)), "hidden here, and on for the scripts");
        assert_eq!(set(&mut m, 1, 0, 1), (Some(true), 4, Some(0)), "shown here, and off for the scripts");
        assert_eq!(set(&mut m, 0, 1, 0), (Some(true), 4, Some(0)), "with the object off, nothing of it runs");
        assert_eq!(set(&mut m, 0, 1, 1), (Some(false), 6, Some(1)));
    });
}

#[test]
fn a_stall_and_a_clock_that_steps_back_are_bounded() {
    big_stack(|| {
        let mut m = Machine::new(A);
        m.pass(Pass::Frame, 0);
        let first = m.angle();
        m.pass(Pass::Frame, 10 * S);
        assert!((m.angle() - first - 0.25).abs() < 1e-6, "{}", m.angle());
        m.pass(Pass::Frame, 9 * S);
        assert!((m.angle() - first - 0.25).abs() < 1e-6, "never negative: {}", m.angle());
    });
}

#[test]
fn only_the_computing_player_s_machine_turns_the_dial_and_step_systems_run_in_step_passes() {
    big_stack(|| {
        let mut m = Machine::new(B);
        for k in 0..3 {
            m.pass(Pass::Frame, k * S / 72);
            m.pass(Pass::Step, k * S / 60);
        }
        assert_eq!(m.own(1, DIAL, ANGLE), None, "B isn't `by`, so B never wrote the angle");
        assert_eq!((m.passes(), m.own(1, DIAL, STEPS)), (3, Some(3u32.to_le_bytes())));
    });
}

/// A later system in the pass sees what an earlier one wrote, and `published` still gives what a shared script reads.
#[test]
fn a_system_reads_its_player_s_own_value_and_published_reads_the_shared_one() {
    big_stack(|| {
        let mut m = Machine::new(A);
        m.tables.feed.insert(((oid(1), DIAL, ANGLE), B.0), 9.0f32.to_le_bytes().to_vec());
        m.pass(Pass::Frame, 0);
        let light = |m: &Machine, f| f32::from_le_bytes(m.own(1, Light::ID, f).unwrap());
        assert_eq!((light(&m, RANGE), light(&m, INTENSITY)), (m.angle(), 9.0));
        assert!(m.angle() < 1.0, "B's published value is not A's own");
        // A player with a published value and no local one, as after a rejoin, goes on from it.
        let mut m = Machine::new(A);
        m.tables.feed.insert(((oid(1), DIAL, ANGLE), A.0), 3.0f32.to_le_bytes().to_vec());
        m.pass(Pass::Frame, 0);
        assert!((m.angle() - 3.0 - 1.0 / 60.0).abs() < 1e-5, "{}", m.angle());
    });
}

#[test]
fn a_write_to_a_synchronized_field_is_dropped_and_reported_once() {
    big_stack(|| {
        let mut m = Machine::new(A);
        m.tables.modes.remove(&(Light::ID, INTENSITY));
        m.tables.feed.insert(((oid(1), DIAL, ANGLE), B.0), 9.0f32.to_le_bytes().to_vec());
        let r = m.pass(Pass::Frame, 0);
        assert!(matches!(&r.dropped[..], [(KEY, s, why)] if s == "show" && why.contains("Light.intensity")), "{r:?}");
        assert_eq!(m.own(1, Light::ID, INTENSITY), None);
        assert!(m.own(1, Light::ID, RANGE).is_some(), "the row's per-player field is kept");
        assert_eq!(m.pass(Pass::Frame, S / 72).dropped, [], "said once");
        assert!(m.logic.stopped().is_empty(), "not a fault");
    });
}

#[test]
fn an_illegal_value_is_dropped_and_a_trap_drops_the_script_s_writes_and_stops_it_here() {
    big_stack(|| {
        let mut m = Machine::new(A);
        m.own.set((oid(2), TROUBLE, 0), &1u32.to_le_bytes());
        let r = m.pass(Pass::Frame, 0);
        assert!(r.dropped.iter().any(|(_, s, _)| s == "trouble") && r.faults.is_empty(), "{r:?}");
        assert_eq!(m.own(2, TROUBLE, 1), None);
        let (angle, passes) = (m.angle(), m.passes());
        m.own.set((oid(2), TROUBLE, 0), &2u32.to_le_bytes());
        let r = m.pass(Pass::Frame, S / 72);
        assert_eq!((r.faults.len(), r.written), (1, BTreeSet::new()));
        assert_eq!((m.angle(), m.passes()), (angle, passes), "what `turn` wrote in that pass is gone too");
        m.own.set((oid(2), TROUBLE, 0), &0u32.to_le_bytes());
        m.pass(Pass::Frame, 2 * S / 72);
        assert_eq!(m.passes(), passes, "it stays stopped");
    });
}

#[test]
fn a_local_script_binds_only_as_local_and_a_shared_one_only_as_shared() {
    big_stack(|| {
        let s = Settings::default();
        let e = runtime::engine(&s).unwrap();
        let script = Script::load(&e, s, draw()).unwrap();
        let m = run::read_manifest(&script).unwrap();
        assert!(run::is_local(&script, &m));
        let ids = OWN;
        let r = registry(&m, &ids);
        let err = Loaded::bind(KEY, script, m, &ids, TAG, ENGINE, &r).err().expect("refused");
        assert!(err.0.contains("a local script"), "{}", err.0);
        let script = Script::load(&e, s, &build("lamp")).unwrap();
        let m = run::read_manifest(&script).unwrap();
        assert!(!run::is_local(&script, &m));
        let err = LocalLogic::new(RunSettings::default()).bind(KEY, script, m, &[], TAG, ENGINE, &r).err();
        assert!(err.expect("refused").0.contains("shared"));
    });
}
