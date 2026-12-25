//! All scripts' work in one step (logic.md 4.5), with `tests/scripts/busy`: one budget, who is stopped when it runs
//! out, and that no machine's caches or history change either. And the links' own (3.7): which wait when too many are due.

use std::collections::{BTreeSet, VecDeque};
use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use pe_core::coords::CellKey;
use pe_core::{Frame, Hash, LineId, ObjectId};
use pe_logic::run::{self, Loaded, Logic, RunSettings, SMALL_SHARE, StageCtx, StageReport};
use pe_logic::runtime::{self, Fault, Script, Settings};
use pe_sdk::layout::Stage;
use pe_sim::{ComponentDesc, ComponentId, Registry, SimStore, Transform};

fn big_stack(f: impl FnOnce() + Send + 'static) {
    let s = Settings::default();
    std::thread::Builder::new().stack_size(s.thread_stack()).spawn(f).unwrap().join().unwrap();
}

fn busy() -> &'static [u8] {
    static WASM: OnceLock<Vec<u8>> = OnceLock::new();
    WASM.get_or_init(|| {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/scripts/busy");
        let target = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scripts");
        let tc = pe_logic::build::Toolchain::current().unwrap();
        pe_logic::build::build(&tc, &dir, &pe_logic::build::engine_sdk(), &target).unwrap_or_else(|e| panic!("{e}"))
    })
}

fn script() -> Script {
    static SCRIPT: OnceLock<Script> = OnceLock::new();
    let load = || {
        let s = Settings::default();
        Script::load(&runtime::engine(&s).unwrap(), s, busy()).unwrap_or_else(|e| panic!("{e}"))
    };
    SCRIPT.get_or_init(load).clone()
}

fn key(script: usize) -> Hash {
    let mut k = [0; 32];
    k[..4].copy_from_slice(&(script as u32 + 1).to_be_bytes());
    Hash(k)
}

/// Script `script`'s components are the ones it lists, in order, then its tag.
fn id(script: usize, k: usize) -> ComponentId {
    ComponentId(ComponentId::FIRST_USER + 100 + 20 * script as u128 + k as u128)
}

const TAG: usize = 19;
const BUSY: usize = 0;
const WIDE: usize = 1;
const IDLE: usize = 2;
const MAKER: usize = 3;
const MADE: usize = 4;
const SEEK: usize = 5;
const DIAL: usize = 6;
const LAMP: usize = 7;
const DEEP: usize = 8;
const WATCH: usize = 9;
const CRIER: usize = 10;
const STAMP: usize = 11;
const MURMUR: usize = 12;
const PLACE: usize = 13;
/// Where the marks of its one link are.
const MARKS: usize = 14;

/// A world with the script bound as scripts 0, 1 ..., each with the frame its version activated.
#[derive(Clone)]
struct World {
    store: SimStore,
    /// Each script's key and the frame it activated.
    scripts: Vec<Frame>,
    settings: RunSettings,
    faulted: BTreeSet<Hash>,
    /// Those that a guest committed.
    guests: BTreeSet<usize>,
    /// Which cell each object lies in, if the limits go by cell.
    cells: Option<Cells>,
    /// Whether what the runs did is noted, for whoever can't do them.
    notes: bool,
    next: u128,
}

fn bytes(words: &[u32]) -> Vec<u8> {
    words.iter().flat_map(|w| w.to_le_bytes()).collect()
}

impl World {
    fn new(activated: &[u64], settings: RunSettings) -> World {
        let m = run::read_manifest(&script()).unwrap();
        let mut registry = Registry::new();
        for n in 0..activated.len() {
            registry.register(ComponentDesc::new(id(n, TAG), "pe.tag", Vec::new()).unwrap()).unwrap();
            for (k, c) in m.components.iter().filter(|c| pe_logic::manifest::is_own(&c.name)).enumerate() {
                registry.register(run::component_desc(c, id(n, k)).unwrap()).unwrap();
            }
        }
        let store = SimStore::new(Arc::new(registry), 0x5eed);
        let scripts = activated.iter().map(|&f| Frame(f)).collect();
        World {
            store,
            scripts,
            settings,
            faulted: BTreeSet::new(),
            guests: BTreeSet::new(),
            cells: None,
            notes: false,
            next: 1,
        }
    }

    /// A budget of `per_step`, of which one call may have three quarters.
    fn small(activated: &[u64], per_step: u64) -> World {
        let settings = RunSettings { fuel_per_step: per_step, fuel_per_call: per_step / 4 * 3, ..Default::default() };
        World::new(activated, settings)
    }

    /// A machine that has just met the world: it has run nothing.
    fn machine(&self) -> Logic {
        let m = run::read_manifest(&script()).unwrap();
        let own = m.components.iter().filter(|c| pe_logic::manifest::is_own(&c.name)).count();
        let mut logic = Logic::new(self.settings);
        for (n, &activated) in self.scripts.iter().enumerate() {
            let ids: Vec<ComponentId> = (0..own).map(|k| id(n, k)).collect();
            let l = Loaded::bind(key(n), script(), m.clone(), &ids, id(n, TAG), &[], self.store.registry());
            let mut l = l.unwrap_or_else(|e| panic!("{e}"));
            l.set_activated(activated, self.guests.contains(&n));
            logic.insert(l);
        }
        logic
    }

    fn object(&mut self, script: usize, rows: &[(usize, &[u32])]) -> ObjectId {
        let o = ObjectId::from_u128(self.next << 64 | self.next);
        self.next += 1;
        self.store.create(o).unwrap();
        self.store.insert_raw(id(script, TAG), o, &[]).unwrap();
        self.set(script, o, rows);
        o
    }

    fn set(&mut self, script: usize, o: ObjectId, rows: &[(usize, &[u32])]) {
        for &(k, words) in rows {
            self.store.insert_raw(id(script, k), o, &bytes(words)).unwrap();
        }
    }

    fn busy(&mut self, script: usize, spins: u32) -> ObjectId {
        self.object(script, &[(BUSY, &[spins, 0, 0])])
    }

    /// The first word of a row.
    fn word(&self, script: usize, k: usize, o: ObjectId) -> u32 {
        u32::from_le_bytes(self.store.get_raw(id(script, k), o).unwrap()[..4].try_into().unwrap())
    }

    /// What a busy object has counted.
    fn sum(&self, script: usize, o: ObjectId) -> u32 {
        u32::from_le_bytes(self.store.get_raw(id(script, BUSY), o).unwrap()[4..8].try_into().unwrap())
    }

    /// One frame on `logic`, both stages; the world keeps who stopped, as pe-world does.
    fn frame(&mut self, logic: &mut Logic, f: u64) -> [StageReport; 2] {
        self.store.set_frame(Frame(f));
        [Stage::PrePhysics, Stage::PostPhysics].map(|stage| {
            let mut ctx = StageCtx::new(LineId::origin(), 60, stage, &self.faulted);
            ctx.cells = self.cells.clone().map(|cells| -> pe_logic::run::CellOf {
                Arc::new(move |o| cells.get(&o).map(|&c| CellKey { level: 5, c: [c, 0, 0] }))
            });
            ctx.note_runs = self.notes;
            let r = logic.run_stage(&mut self.store, &mut ctx);
            self.faulted.extend(r.faults.iter().map(|f| f.script));
            // What was made lies where its maker does.
            if let Some(cells) = &mut self.cells {
                let made = r.created.iter().filter_map(|(new, by)| Some((*new, *cells.get(by)?)));
                let made: Vec<_> = made.collect();
                cells.extend(made);
            }
            r
        })
    }

    fn hash(&self) -> u64 {
        self.store.checked_state_hash().unwrap()
    }
}

/// Who stopped in a frame, and why.
fn stopped(r: &[StageReport; 2]) -> Vec<(Hash, Option<u8>, bool)> {
    let faults = r.iter().flat_map(|r| r.failures());
    faults.map(|f| (f.script, f.fault.code(), matches!(f.fault, Fault::StepFuel { .. }))).collect()
}

/// The spins that use `part` of `budget` in each stage.
fn spins(budget: u64, part: f64) -> u32 {
    static PER_1000: OnceLock<f64> = OnceLock::new();
    let one = |spins| {
        let mut w = World::new(&[0], RunSettings::default());
        w.busy(0, spins);
        w.frame(&mut w.machine(), 1)[0].work as f64
    };
    let per = PER_1000.get_or_init(|| one(2_000) - one(1_000));
    (budget as f64 * part / per * 1000.0) as u32
}

/// Large enough that a script which does nothing much stays below a [`SMALL_SHARE`] of it.
const BUDGET: u64 = 80_000_000;

/// Over the budget, the newest script that used a real share of it is stopped, whoever ran out: not the older one that
/// uses as much, and not a newer one that uses little. The rest of that step is skipped, and in the next one all others
/// run.
#[test]
fn over_the_budget_the_newest_that_used_a_real_share_is_stopped() {
    big_stack(|| {
        let mut w = World::small(&[1, 7, 5, 9], BUDGET);
        let (big, little) = (spins(BUDGET, 0.22), 10);
        let objects: Vec<ObjectId> =
            [big, little, big, little].iter().enumerate().map(|(k, &n)| w.busy(k, n)).collect();
        let mut logic = w.machine();
        let r = w.frame(&mut logic, 1);
        assert!(r[0].failures().is_empty() && r[0].work > BUDGET / 5 * 2, "the first stage fits: {}", r[0].work);
        assert_eq!(stopped(&r), [], "and so does the second");
        // The old one grows.
        w.set(0, objects[0], &[(BUSY, &[spins(BUDGET, 0.34), 0, 0])]);
        let r = w.frame(&mut logic, 2);
        assert_eq!(stopped(&r), [(key(2), Some(1), true)]);
        assert_eq!(r[1].failures()[0].system, "", "no one system's");
        assert_eq!(r[1].work, BUDGET);
        assert_eq!(r[1].touches.len(), 4, "a skipped script still says what it is bound to");
        let before: Vec<u32> = (0..4).map(|k| w.sum(k, objects[k])).collect();
        let r = w.frame(&mut logic, 3);
        assert_eq!(stopped(&r), []);
        let ran: Vec<bool> = (0..4).map(|k| w.sum(k, objects[k]) != before[k]).collect();
        assert_eq!(ran, [true, true, false, true]);
    });
}

/// How new a script is goes by the version it runs: an old script whose heavy version came last is the one that stops.
#[test]
fn a_script_just_updated_counts_as_new() {
    big_stack(|| {
        for (activated, stops) in [([1, 5], 1), ([6, 5], 0), ([5, 5], 1)] {
            let mut w = World::small(&activated, BUDGET);
            for k in 0..2 {
                w.busy(k, spins(BUDGET, 0.3));
            }
            let r = w.frame(&mut w.machine(), 1);
            assert_eq!(stopped(&r), [(key(stops), Some(1), true)], "{activated:?}");
        }
    });
}

/// A guest's script goes before anyone else's, however old it is; an admin's goes only if no guest's took a real share.
#[test]
fn a_guests_script_is_stopped_before_an_admins_new_one() {
    big_stack(|| {
        for (guests, stops) in [(&[][..], 2), (&[0], 0), (&[0, 1], 1), (&[3], 2)] {
            let mut w = World::small(&[1, 2, 9, 5], BUDGET);
            w.guests = guests.iter().copied().collect();
            for k in 0..3 {
                w.busy(k, spins(BUDGET, 0.4));
            }
            w.busy(3, 1);
            let r = w.frame(&mut w.machine(), 1);
            assert_eq!(stopped(&r), [(key(stops), Some(1), true)], "guests' {guests:?}");
        }
    });
}

/// Nobody with a real share, since hundreds of small ones add up: the newest of those that ran stops, so that the world
/// isn't over in every step to come.
#[test]
fn hundreds_of_small_scripts_over_the_budget_stop_the_newest() {
    big_stack(|| {
        let n = SMALL_SHARE as usize + 90;
        let activated: Vec<u64> = (0..n as u64).map(|k| if k == 40 { 5_000 } else { k }).collect();
        let budget = 5 * BUDGET;
        let mut w = World::small(&activated, budget);
        for k in 0..n {
            w.busy(k, spins(budget, 0.8 / SMALL_SHARE as f64));
        }
        // The last in the order never gets to run, so it isn't the one.
        let mut logic = w.machine();
        assert_eq!(stopped(&w.frame(&mut logic, 1)), [(key(40), Some(1), true)]);
        assert_eq!(stopped(&w.frame(&mut logic, 2)).len(), 1, "and one a step, until they fit");
    });
}

/// The call under way when it runs out leaves nothing, nor does any after it, in either stage.
#[test]
fn the_call_that_ran_out_is_undone_and_the_rest_of_the_step_is_skipped() {
    big_stack(|| {
        let mut w = World::small(&[1, 2, 3], BUDGET);
        let objects: Vec<ObjectId> = (0..3).map(|k| w.busy(k, spins(BUDGET, 0.4))).collect();
        let wide = w.object(0, &[(WIDE, &[0; 32])]);
        let r = w.frame(&mut w.machine(), 1);
        assert_eq!(stopped(&r), [(key(2), Some(1), true)]);
        let ran: Vec<bool> = (0..3).map(|k| w.sum(k, objects[k]) != 0).collect();
        assert_eq!(ran, [true, true, false]);
        assert_eq!(w.word(0, WIDE, wide), 1, "what ran before it stays");
        assert_eq!((r[1].calls, r[1].work), (0, BUDGET), "nothing in the second stage");
    });
}

/// A script that never ends is stopped for that itself, and the others go on in the same step.
#[test]
fn a_script_that_never_ends_is_stopped_for_itself() {
    big_stack(|| {
        let settings = RunSettings { fuel_per_step: BUDGET, fuel_per_call: BUDGET / 4, ..Default::default() };
        let mut w = World::new(&[1, 2], settings);
        w.busy(0, u32::MAX);
        let other = w.busy(1, 10);
        let r = w.frame(&mut w.machine(), 1);
        assert_eq!(stopped(&r), [(key(0), Some(1), false)]);
        assert!(w.sum(1, other) != 0 && r[1].calls == 1, "the newer one runs, in both stages");
    });
}

/// A call that never ends counts as all it was given, but that takes no room from the others: they run in the same step.
/// One that panics counts as what it used.
#[test]
fn a_failure_takes_nothing_from_the_others() {
    big_stack(|| {
        let mut w = World::small(&[1, 2], BUDGET);
        w.object(0, &[(BUSY, &[10, 0, 1])]);
        let r = w.frame(&mut w.clone().machine(), 1);
        assert_eq!(stopped(&r), [(key(0), Some(3), false)]);
        assert!(r[0].work < BUDGET / 10, "{}", r[0].work);

        let mut w = World::small(&[1, 2], BUDGET);
        w.busy(0, u32::MAX);
        let other = w.busy(1, spins(BUDGET, 0.3));
        let mut logic = w.machine();
        let r = w.frame(&mut logic, 1);
        assert_eq!(stopped(&r), [(key(0), Some(1), false)]);
        assert!(r[0].work > BUDGET && w.sum(1, other) != 0, "{}", r[0].work);
        assert_eq!(stopped(&w.frame(&mut logic, 2)), []);
    });
}

/// A script that never ends on one or two objects stops on those. On more, failures would take too long: it stops
/// everywhere, though it is the older one, and the other runs on in the same step.
#[test]
fn a_script_that_never_ends_on_too_many_objects_stops_everywhere() {
    big_stack(|| {
        for endless in [1, 2, 3, 40] {
            let settings = RunSettings { fuel_per_step: BUDGET, fuel_per_call: BUDGET / 4, ..Default::default() };
            let mut w = World::new(&[1, 2], settings);
            let good = w.busy(0, 10);
            for _ in 0..endless {
                w.busy(0, u32::MAX);
            }
            // Less than a call may use.
            let other = w.busy(1, spins(BUDGET, 0.2));
            let mut logic = w.machine();
            let r = w.frame(&mut logic, 1);
            let everywhere = endless > 2;
            assert_eq!(stopped(&r).len(), if everywhere { 1 } else { endless }, "{endless}");
            assert!(stopped(&r).iter().all(|s| *s == (key(0), Some(1), false)), "{endless}: {:?}", stopped(&r));
            assert_eq!((r[0].faults.len(), w.sum(0, good) != 0), (usize::from(everywhere), !everywhere), "{endless}");
            assert!(w.sum(1, other) != 0 && r[0].work <= BUDGET / 4 * 7, "{endless}: {}", r[0].work);
            assert_eq!(stopped(&w.frame(&mut logic, 2)), []);
        }
    });
}

/// One script is stopped once failures have used up their allowance. What those of a second one use beyond it comes out of the
/// budget, so a step has an end however many never end. Red: nothing limits the second one's.
#[test]
fn the_failures_of_a_second_script_have_an_end_too() {
    big_stack(|| {
        let settings = RunSettings { fuel_per_step: BUDGET, fuel_per_call: BUDGET / 4, ..Default::default() };
        let mut w = World::new(&[1, 2], settings);
        for script in [0, 1] {
            for _ in 0..40 {
                w.busy(script, u32::MAX);
            }
        }
        let mut logic = w.machine();
        for script in [0, 1] {
            let r = w.frame(&mut logic, script as u64 + 1);
            let everywhere: Vec<Hash> = r.iter().flat_map(|r| &r.faults).map(|f| f.script).collect();
            assert_eq!(everywhere, [key(script)]);
            assert!(r.iter().all(|r| r.work <= BUDGET / 4 * 7), "{} {}", r[0].work, r[1].work);
        }
        assert_eq!(stopped(&w.frame(&mut logic, 3)), []);
    });
}

/// That a script failed on an object doesn't excuse a step that is too full without it: the newest with a real share is
/// stopped all the same. Else a script that fails in every step would keep the last in the order from ever running. Red:
/// nobody is stopped in a step with a failure.
#[test]
fn a_failure_doesnt_excuse_a_step_that_is_too_full() {
    big_stack(|| {
        let mut w = World::small(&[1, 5, 2], BUDGET);
        for k in 0..2 {
            w.busy(k, spins(BUDGET, 0.3));
        }
        w.object(2, &[(BUSY, &[10, 0, 1])]);
        let r = w.frame(&mut w.machine(), 6);
        assert_eq!(stopped(&r), [(key(2), Some(3), false), (key(1), Some(1), true)]);
    });
}

/// A call that is too long for all its objects together is made in parts: each object may use what one call may. Red: the
/// object that a call ends on has failed, wherever it stood in it.
#[test]
fn a_call_too_long_for_all_its_objects_is_made_in_parts() {
    big_stack(|| {
        let settings = RunSettings { fuel_per_step: BUDGET, fuel_per_call: BUDGET / 10, ..Default::default() };
        let mut w = World::new(&[1], settings);
        let all: Vec<_> = (0..8).map(|_| w.busy(0, spins(BUDGET, 0.04))).collect();
        let mut alone = w.clone();
        all[1..].iter().for_each(|&o| alone.store.destroy(o).unwrap());
        let r = w.frame(&mut w.machine(), 1);
        assert_eq!((stopped(&r), r[0].calls), (vec![], 4), "two at a time");
        alone.frame(&mut alone.machine(), 1);
        assert!(all.iter().all(|&o| w.sum(0, o) == alone.sum(0, all[0])), "each as if it were alone");
    });
}

/// What a script asks for on an object fits or doesn't whoever is there with it: only its own commands count. And where its
/// rows lie in memory tells it nothing. Red: a command that didn't fit behind those of others is lost; the rows as they lie
/// in the batch.
#[test]
fn neighbours_take_no_room_and_leave_no_trace() {
    big_stack(|| {
        // One object's events fill more than half of the room.
        let most = 2_000;
        let mut w = World::new(&[1], RunSettings::default());
        let quiet: Vec<_> = (0..3).map(|_| w.object(0, &[(MURMUR, &[most, 0])])).collect();
        let criers = 2;
        for _ in 0..criers {
            w.object(0, &[(CRIER, &[most])]);
        }
        let places: Vec<_> = (0..3).map(|_| w.object(0, &[(PLACE, &[0])])).collect();
        let r = w.frame(&mut w.machine(), 1);
        assert_eq!((stopped(&r), r[0].events.len()), (vec![], (3 + criers) * most as usize));
        for &o in &quiet {
            let row = w.store.get_raw(id(0, MURMUR), o).unwrap();
            assert_eq!(row[4..], [0; 4], "nothing missed");
        }
        let at: Vec<u32> = places.iter().map(|&o| w.word(0, PLACE, o)).collect();
        assert!(at[0] != 0 && at.iter().all(|a| *a == at[0]), "{at:?}");

        // Too much for one object alone is still too much.
        let mut w = World::new(&[1], RunSettings::default());
        let (good, bad) = (w.object(0, &[(CRIER, &[10])]), w.object(0, &[(CRIER, &[20_000])]));
        let r = w.frame(&mut w.machine(), 1);
        let on: Vec<_> = r[0].stops.iter().map(|s| (s.object, s.fault.clone())).collect();
        assert_eq!(on, [(bad, Fault::Status(pe_sdk::layout::status::COMMANDS_FULL))]);
        assert!(r[0].events.len() == 10 && r[0].events.iter().all(|e| e.object == good));
    });
}

/// The cells of a world, for [`World::cells`]: which one each object lies in, those without a place left out.
type Cells = std::collections::BTreeMap<ObjectId, i128>;

/// A step's report without what a machine may see otherwise.
fn told(r: &[StageReport; 2], cells: &Cells, of: &BTreeSet<Option<i128>>) -> Vec<(Hash, String, ObjectId, Fault)> {
    let stops = r.iter().flat_map(|r| &r.stops).filter(|s| of.contains(&cells.get(&s.object).copied()));
    let mut all: Vec<_> = stops.map(|s| (s.script, s.system.clone(), s.object, s.fault.clone())).collect();
    all.sort_by_key(|s| (s.0, s.2));
    all
}

/// (4.5) With limits by cell, everything in a cell goes as if there were nothing else in the world: what each object does,
/// which scripts stop there and where links wait, however much is done elsewhere, in cells that run out of their budget in
/// some steps, fail too much in others, and stay well below in most. Red: an object counts for
/// the cell it is in now; what is made counts for no cell; a cell pays for finding the objects of all.
#[test]
fn a_cell_goes_as_if_there_were_nothing_else() {
    big_stack(|| {
        const CELLS: i128 = 5;
        let (mut well, mut over, mut waited, mut failed) = (0, 0, 0, 0);
        for seed in 0..12u64 {
            let mut x = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
            let mut dice = move |n: u64| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                (x >> 11) % n
            };
            // What two scripts need for being there, and as much again for what they do.
            let budget = 3_000_000;
            let settings = RunSettings { fuel_per_step: budget, fuel_per_call: budget / 4, ..Default::default() };
            let mut w = World::new(&[3, 1, 2], settings);
            let mut cells = Cells::new();
            for _ in 0..150 {
                let script = dice(3) as usize;
                let rows: Vec<(usize, Vec<u32>)> = match dice(12) {
                    0..=3 => vec![(BUSY, vec![spins(budget, dice(8) as f64 / 100.0), 0, u32::from(dice(20) == 0)])],
                    4 if dice(3) == 0 => vec![(BUSY, vec![u32::MAX, 0, 0])],
                    4 | 5 => vec![(MAKER, vec![dice(20) as u32])],
                    // Mostly little, or no cell would stay below its budget.
                    k @ (6 | 7) => {
                        let most = if dice(8) == 0 { 3_000 } else { 100 };
                        let n = dice(most) as u32;
                        vec![if k == 6 { (CRIER, vec![n]) } else { (MURMUR, vec![n, 0]) }]
                    }
                    8 => vec![(WIDE, vec![0; 32]), (PLACE, vec![0])],
                    _ => {
                        let by = if dice(3) == 0 { 0.0f32 } else { 1.0 };
                        vec![(DIAL, vec![1.0f32.to_bits(), by.to_bits()]), (LAMP, vec![0]), (WATCH, vec![0, 0])]
                    }
                };
                let rows: Vec<(usize, &[u32])> = rows.iter().map(|(k, r)| (*k, &r[..])).collect();
                let o = w.object(script, &rows);
                // One cell has most of it, and a few things have no place.
                let cell = if dice(2) == 0 { 0 } else { dice(CELLS as u64 + 1) as i128 };
                if cell < CELLS {
                    cells.insert(o, cell);
                }
            }
            // And a cell in which more links are due in every step than may run.
            if seed % 3 == 0 {
                for _ in 0..budget / 2 / one_link() {
                    let o = w.object(1, &[(DIAL, &[1.0f32.to_bits(), 1.0f32.to_bits()]), (LAMP, &[0])]);
                    cells.insert(o, CELLS);
                }
            }
            w.cells = Some(cells.clone());
            // Each cell, what has no place, and some of the cells together.
            let parts: Vec<BTreeSet<Option<i128>>> = (0..=CELLS)
                .map(|c| BTreeSet::from([Some(c)]))
                .chain([BTreeSet::from([None]), (0..CELLS).filter(|_| dice(2) == 0).map(Some).collect()])
                .collect();
            let mut alone: Vec<(World, Logic)> = parts
                .iter()
                .map(|part| {
                    let mut p = w.clone();
                    let gone: Vec<_> = p.store.objects().filter(|o| !part.contains(&cells.get(o).copied())).collect();
                    gone.into_iter().for_each(|o| p.store.destroy(o).unwrap());
                    let logic = p.machine();
                    (p, logic)
                })
                .collect();
            let mut logic = w.machine();
            for f in 1..=8 {
                let whole = w.frame(&mut logic, f);
                assert!(whole.iter().all(|r| r.faults.is_empty()), "{:?}", whole.map(|r| r.faults));
                let stops = || whole.iter().flat_map(|r| &r.stops);
                over += stops().filter(|s| matches!(s.fault, Fault::StepFuel { .. })).count();
                failed += stops().filter(|s| matches!(s.fault, Fault::Fuel { .. })).count();
                waited += whole.iter().map(|r| r.waiting).sum::<u32>();
                for (part, (p, logic)) in parts.iter().zip(&mut alone) {
                    let r = p.frame(logic, f);
                    let at = format!("seed {seed}, frame {f}, cells {part:?}");
                    well += u32::from(stopped(&r).is_empty());
                    // What was made since lies where its maker does.
                    let (now, own) = [&w, &*p].map(|w| w.cells.as_ref().expect("by cell")).into();
                    assert_eq!(told(&r, own, part), told(&whole, now, part), "{at}");
                    let events = |r: &[StageReport; 2]| -> Vec<_> {
                        let here = |e: &&run::Event| part.contains(&now.get(&e.object).copied());
                        r.iter().flat_map(|r| &r.events).filter(here).cloned().collect()
                    };
                    assert_eq!(events(&r), events(&whole), "{at}");
                    for o in p.store.objects().collect::<Vec<_>>() {
                        for c in w.store.registry().iter().map(|d| d.id()) {
                            assert_eq!(p.store.get_raw(c, o), w.store.get_raw(c, o), "{at}: {o:?}, {c:?}");
                        }
                    }
                    let here = |o: &ObjectId| part.contains(&now.get(o).copied());
                    assert_eq!(p.store.objects().count(), w.store.objects().filter(here).count(), "{at}");
                }
            }
        }
        assert!(well > 100 && over > 20 && waited > 200 && failed > 5, "{well}, {over}, {waited}, {failed}");
    });
}

/// A thousand doors in one cell that look for players in every step and find none: each counts at the fixed price of a search, since
/// nobody is told of it, and together that leaves the cell most of its budget. Nor are they told. Red if each counts at what it cost, also
/// where nobody would be told anyway.
#[test]
fn a_thousand_searches_that_find_nothing_stop_nobody() {
    big_stack(|| {
        let mut w = World::new(&[1], RunSettings::default());
        let doors: Vec<ObjectId> = (0..1_000).map(|_| w.object(0, &[(SEEK, &[0, 1, 1f32.to_bits(), 0])])).collect();
        for (n, &o) in doors.iter().enumerate() {
            let at = pe_core::Pos::ORIGIN.checked_add(pe_core::Offset([10.0 * n as f64, 0.0, 0.0])).unwrap();
            w.store.insert(o, Transform::at(at)).unwrap();
        }
        w.cells = Some(doors.iter().map(|&o| (o, 0)).collect());
        let before = w.clone().frame(&mut w.machine(), 1);
        w.notes = true;
        let r = w.frame(&mut w.machine(), 1);
        assert!(
            stopped(&r).is_empty() && r[0].runs.values().all(|o| o.is_nothing()),
            "{:?}",
            r[0].runs.values().next()
        );
        assert_eq!(r[0].runs.len(), 1_000);
        assert_eq!(before[0].work, r[0].work, "the price goes by the world, not by whether anybody is to be told");
        println!("{} of {}", r[0].work, w.settings.fuel_per_step);
        assert!((16_000_000..w.settings.fuel_per_step / 2).contains(&r[0].work), "{}", r[0].work);
    });
}

/// (4.5) Limits by cell change nothing where none is reached, and nothing at all in a world whose objects all lie in one
/// cell. Where a cell runs out, the others go on, also with the script that was stopped there.
#[test]
fn only_the_cell_that_ran_out_is_stopped() {
    big_stack(|| {
        let build = |old: f64, new: f64| {
            let mut w = World::small(&[1, 2], BUDGET);
            let o = [(0, old), (1, new), (1, 0.1), (0, 0.1)].map(|(s, part)| w.busy(s, spins(BUDGET, part)));
            (w, o)
        };
        // The old one alone fits, in both stages.
        for (old, new) in [(0.05, 0.05), (0.4, 0.7)] {
            let (mut w, o) = build(old, new);
            let (mut one, mut two) = (w.clone(), w.clone());
            one.cells = Some(o.iter().map(|&o| (o, 7)).collect());
            two.cells = Some(o.iter().zip([1, 1, 2, 2]).map(|(&o, c)| (o, c)).collect());
            let r = [&mut w, &mut one, &mut two].map(|w| w.frame(&mut w.machine(), 3));
            let ran = |w: &World| [0, 1, 1, 0].iter().zip(&o).map(|(&s, &o)| w.sum(s, o) != 0).collect::<Vec<_>>();
            if new < 0.1 {
                assert!(r.iter().all(|r| stopped(r).is_empty()));
                assert!(w.hash() == one.hash() && w.hash() == two.hash());
                continue;
            }
            // Together, all is too much, and the newer script stops: everywhere, or on all it has in the only cell.
            assert_eq!(stopped(&r[0]), [(key(1), Some(1), true)]);
            assert_eq!((stopped(&r[1]), r[1][0].faults.len()), (vec![(key(1), Some(1), true); 2], 0));
            assert_eq!(ran(&w), ran(&one));
            // In two cells, it stops where the work is, and goes on in the other.
            assert_eq!((stopped(&r[2]), r[2][0].stops[0].object), (vec![(key(1), Some(1), true)], o[1]));
            assert_eq!(ran(&two)[2..], [true; 2]);
            let before = two.sum(1, o[2]);
            assert_eq!(stopped(&two.frame(&mut two.machine(), 4)), []);
            assert!(two.sum(1, o[2]) != before && two.sum(1, o[1]) == 0);
        }
    });
}

/// What the step costs in which a script fails on one of many objects: by a panic, and by a command that can't be done, of a
/// system that writes nothing and of one that writes a row on each. It prints; run it alone, in release.
#[test]
#[ignore = "a measurement, not a check"]
fn cost_of_finding_the_object_a_script_fails_on() {
    big_stack(|| {
        for (scripts, objects) in [(1, 1_000), (1, 2_000), (1, 4_000), (100, 1_000), (100, 3_900)] {
            let whats = [
                ("a panic", BUSY, false),
                ("a command", MAKER, false),
                ("a command and rows", STAMP, false),
                ("a command and rows, all give one", STAMP, true),
            ];
            for (what, by, all_give) in whats {
                // More than a script may make in a step.
                if all_give && objects > 1_000 {
                    continue;
                }
                let command = by != BUSY;
                let mut ms = [Vec::new(), Vec::new()];
                let mut work = [0; 2];
                // The search used up what failures may (4.5).
                let mut everywhere = false;
                for n in 0..20 {
                    let fails = n % 2;
                    let mut w = World::new(&vec![1; scripts], RunSettings::default());
                    let all: Vec<_> = (0..objects)
                        .map(|k| {
                            let last = u32::from(k == objects - 1);
                            let busy = [10, 0, last * u32::from(!command) * fails as u32];
                            let makes = [last.max(all_give.into()), 0];
                            let makes = if by == STAMP { (STAMP, &makes[..]) } else { (MAKER, &makes[..1]) };
                            w.object(0, &[(BUSY, &busy), makes])
                        })
                        .collect();
                    for k in 1..scripts {
                        w.busy(k, 10);
                    }
                    if command && fails == 1 {
                        let taken = ObjectId::spawned(LineId::origin(), *all.last().unwrap(), Frame(2), 0);
                        w.store.create(taken).unwrap();
                    }
                    let mut logic = w.machine();
                    if !command && fails == 1 {
                        w.set(0, *all.last().unwrap(), &[(BUSY, &[10, 0, 0])]);
                    }
                    w.frame(&mut logic, 1);
                    if !command && fails == 1 {
                        w.set(0, *all.last().unwrap(), &[(BUSY, &[10, 0, 1])]);
                    }
                    let t = Instant::now();
                    let r = w.frame(&mut logic, 2);
                    ms[fails].push(t.elapsed().as_secs_f64() * 1e3);
                    work[fails] = r[0].work + r[1].work;
                    assert_eq!(r[0].stops.len() + r[0].faults.len(), fails, "{:?}", r[0].faults);
                    everywhere |= !r[0].faults.is_empty();
                }
                ms.iter_mut().for_each(|m| m.sort_by(f64::total_cmp));
                println!(
                    "{scripts} scripts, {objects} objects, {what}: {:.1} ms and {:.1} million, without it {:.1} ms and {:.1} million{}",
                    ms[1][5],
                    work[1] as f64 / 1e6,
                    ms[0][5],
                    work[0] as f64 / 1e6,
                    if everywhere { ", stopped everywhere" } else { "" }
                );
            }
        }
    });
}

/// What a step costs with many small scripts. It prints; run it alone, in release.
#[test]
#[ignore = "a measurement, not a check"]
fn cost_of_100_small_scripts() {
    big_stack(|| {
        for each in [1, 20] {
            let mut w = World::new(&[1; 100], RunSettings::default());
            for n in 0..100 * each {
                w.busy(n % 100, 10);
            }
            let mut logic = w.machine();
            let mut ms = Vec::new();
            for f in 1..=240 {
                let t = Instant::now();
                let r = w.frame(&mut logic, f);
                ms.push(t.elapsed().as_secs_f64() * 1e3);
                assert_eq!(stopped(&r), []);
            }
            ms.sort_by(f64::total_cmp);
            println!("100 scripts, {each} objects each: median {:.3} ms, p95 {:.3} ms a step", ms[120], ms[228]);
        }
    });
}

/// What a machine kept from earlier steps changes neither what a step costs nor who is stopped: one that ran every
/// step, with its columns still in place, and one that has just come. A link that rests costs nothing on either.
#[test]
fn what_a_machine_kept_changes_no_cost() {
    big_stack(|| {
        let mut w = World::new(&[1, 2], RunSettings::default());
        let busy = w.busy(0, 0);
        for n in 0..40 {
            w.object(0, &[(DIAL, &[0, (n % 2) * 1.0f32.to_bits()]), (LAMP, &[0]), (WIDE, &[0; 32])]);
            w.object(1, &[(DIAL, &[n, 0]), (LAMP, &[0])]);
        }
        let mut old = w.machine();
        for f in 1..=5 {
            w.frame(&mut old, f);
        }
        let mut other = w.clone();
        let (a, b) = (w.frame(&mut old, 6), other.frame(&mut w.machine(), 6));
        let costs = |r: &[StageReport; 2]| [r[0].work, r[0].turns, r[1].work, r[1].turns];
        assert_eq!((a[0].calls, costs(&a)), (b[0].calls, costs(&b)));
        assert!(a[0].turns > 0, "20 of the 80 links are due");
        w.set(0, busy, &[(BUSY, &[0; 3])]);
        for o in w.store.rows(id(0, DIAL)).map(|r| r.0).collect::<Vec<_>>() {
            w.set(0, o, &[(DIAL, &[5, 0])]);
        }
        w.frame(&mut old, 7);
        let mut other = w.clone();
        for r in [w.frame(&mut old, 8), other.frame(&mut w.machine(), 8)] {
            assert_eq!((r[0].turns, r[1].turns), (0, 0), "all 80 rest");
        }

        // The same where the budget runs out, wherever that is: more and more work ahead of the rest pushes it there.
        let most = a[1].work;
        w.settings.fuel_per_step = most * 11 / 10;
        let mut ran_out = 0;
        for k in 0..40 {
            let mut old = w.clone();
            let mut logic = old.machine();
            for f in 6..=9 {
                assert_eq!(stopped(&old.frame(&mut logic, f)), []);
            }
            old.set(0, busy, &[(BUSY, &[spins(most, 0.03 * f64::from(k)), 0, 0])]);
            let mut new = old.clone();
            let (a, b) = (old.frame(&mut logic, 10), new.frame(&mut new.machine(), 10));
            assert_eq!((stopped(&a), old.hash()), (stopped(&b), new.hash()), "step {k}");
            assert_eq!([a[0].work, a[1].work], [b[0].work, b[1].work], "step {k}");
            ran_out += stopped(&a).len();
        }
        assert!((25..40).contains(&ran_out), "{ran_out} of 40 ran out");
    });
}

/// A late input changes whether the budget ran out, and the stop with it, both ways: a machine that steps again from
/// before it ends where one that knew all along is.
#[test]
fn a_late_input_undoes_the_stop_or_brings_it() {
    big_stack(|| {
        let heavy = spins(BUDGET, 0.3);
        // What the machines disagree about at first: what script 1's object counts from frame 3 on.
        let run = |w: &mut World, logic: &mut Logic, o: ObjectId, frames: std::ops::RangeInclusive<u64>, n: u32| {
            let mut stops = Vec::new();
            for f in frames {
                if f == 3 {
                    let sum = w.sum(1, o);
                    w.set(1, o, &[(BUSY, &[n, sum, 0])]);
                }
                stops.extend(stopped(&w.frame(logic, f)).iter().map(|s| (f, s.0)));
            }
            stops
        };
        for (first, then) in [(heavy, 10), (10, heavy)] {
            let mut w = World::small(&[1, 2], BUDGET);
            w.busy(0, heavy);
            let o = w.busy(1, 10);
            let mut logic = w.machine();
            assert_eq!(run(&mut w, &mut logic, o, 1..=2, 0), []);
            let saved = w.clone();
            let stops = |n: u32| if n == heavy { vec![(3, key(1))] } else { vec![] };
            assert_eq!(run(&mut w, &mut logic, o, 3..=6, first), stops(first));
            assert_eq!(w.faulted.contains(&key(1)), first == heavy);
            // Back to frame 2, on the same runner, with what it has cached since.
            let mut again = saved.clone();
            assert_eq!(run(&mut again, &mut logic, o, 3..=8, then), stops(then));
            let mut knew = saved.clone();
            assert_eq!(run(&mut knew, &mut saved.machine(), o, 3..=8, then), stops(then));
            assert_eq!((again.hash(), &again.faulted), (knew.hash(), &knew.faulted));
        }
    });
}

/// Past half the budget, each script says that others can decide what it gets to do, so a re-solve steps whole (3.5a).
#[test]
fn past_half_the_budget_every_script_depends_on_the_others() {
    big_stack(|| {
        for (part, reads) in [(0.2, [false, false]), (0.3, [false, true])] {
            let mut w = World::small(&[1, 2], BUDGET);
            w.busy(0, spins(BUDGET, part));
            w.busy(1, 10);
            let r = w.frame(&mut w.machine(), 1);
            assert_eq!(stopped(&r), []);
            for (stage, want) in r.iter().zip(reads) {
                assert_eq!(stage.touches.iter().map(|t| t.reads_other).collect::<Vec<_>>(), [want; 2], "{part}");
            }
        }
    });
}

/// A script that doesn't run in a frame isn't made ready for it, and one that does pays for its memory once.
#[test]
fn a_scripts_memory_is_paid_for_once_and_only_if_it_runs() {
    big_stack(|| {
        let work = |rows: &[(usize, &[u32])], scripts: usize| {
            let mut w = World::new(&vec![1; scripts], RunSettings::default());
            if !rows.is_empty() {
                w.object(0, rows);
            }
            w.frame(&mut w.machine(), 1).map(|r| r.work)
        };
        // What making it ready costs.
        let memory = script().instantiate(Box::new(runtime::NoServices)).unwrap().memory().len() as u64 / 4;
        let (none, idle) = (work(&[], 1), work(&[(IDLE, &[0])], 1));
        let (busy, both) = (work(&[(BUSY, &[0; 3])], 1), work(&[(BUSY, &[0; 3]), (IDLE, &[0])], 1));
        assert!(idle[0] - none[0] > memory, "{none:?} {idle:?}");
        assert!(both[0] - busy[0] < memory, "once in a stage");
        assert!(busy[1] - busy[0] < none[1] - none[0] + memory, "and once in a frame");
        assert!(work(&[], 100)[1] < 100 * memory, "a script with nothing to do costs little");
    });
}

impl World {
    /// The frame in which the link last ran on `o`, if it did: a mark that is for no version only holds its place.
    fn ran(&self, script: usize, o: ObjectId) -> Option<u32> {
        let row = self.store.get_raw(id(script, MARKS), o)?;
        let [of, ran] = [0, 4].map(|k| u32::from_le_bytes(row[k..k + 4].try_into().unwrap()));
        (of != 0).then_some(ran)
    }
}

/// How much one run of the link takes of the links' half of a frame, of [`pe_logic::run::STEP_FUEL`].
fn one_link() -> u64 {
    let mut w = World::new(&[1], RunSettings::default());
    w.object(0, &[(DIAL, &[1, 0]), (LAMP, &[0])]);
    w.frame(&mut w.machine(), 1)[1].turns
}

/// Links that are due on more objects than may run in a frame: no script stops, the rest wait, and each has had its turn
/// after one round, though all are due again in every frame. A machine that comes half-way and one that rolls back run
/// the same ones. Red: they run in the order of their ids, or a link forgets where it still waits.
#[test]
fn links_that_are_due_on_too_many_objects_take_turns() {
    big_stack(|| {
        // Room for about ten runs a frame: the links' half as much again, and a script's one link may use all of it.
        let settings = RunSettings { fuel_per_step: one_link() * 20, ..Default::default() };
        let mut w = World::new(&[1], settings);
        let lamps: Vec<_> = (1..=100).map(|n| w.object(0, &[(DIAL, &[n, 1.0f32.to_bits()]), (LAMP, &[0])])).collect();
        let mut logic = w.machine();
        let mut at = Vec::new();
        for f in 1..=60u32 {
            at.push((w.clone(), w.hash()));
            let mut other = w.clone();
            let (a, b) = (w.frame(&mut logic, u64::from(f)), other.frame(&mut w.machine(), u64::from(f)));
            assert_eq!((stopped(&a), w.hash()), (vec![], other.hash()), "frame {f}");
            assert_eq!((a[1].turns, a[0].waiting + a[1].waiting), (b[1].turns, b[0].waiting + b[1].waiting));
            assert!(a.iter().chain(&b).all(|r| r.looks_missed == 0), "frame {f}: the rolling check had to repair it");
            let ran = lamps.iter().filter(|&&o| w.ran(0, o) == Some(f)).count();
            assert!((8..=12).contains(&ran), "frame {f}: {ran} ran");
            assert_eq!(ran + (a[0].waiting + a[1].waiting) as usize, 100);
            // 100 lamps, at least 8 a frame: none waits longer than 13.
            for &o in lamps.iter().filter(|_| f >= 13) {
                assert!(w.ran(0, o).is_some_and(|r| f - r < 13), "frame {f}: {:?}", w.ran(0, o));
            }
        }
        let end = w.hash();
        // Back to before frame 30, with what this machine remembers of frame 60.
        w = at[29].0.clone();
        for f in 30..=60 {
            assert_eq!(w.hash(), at[f - 1].1, "before frame {f}");
            w.frame(&mut logic, f as u64);
        }
        assert_eq!(w.hash(), end);
        // At rest, they are all done one round later, and then cost nothing. (The link doubles; so do the bits of numbers
        // as small as these.)
        for &o in &lamps {
            w.set(0, o, &[(DIAL, &[7, 0])]);
        }
        for f in 61..=74 {
            assert!(w.frame(&mut logic, f).iter().all(|r| r.looks_missed == 0), "frame {f}");
        }
        assert!(lamps.iter().all(|&o| w.word(0, LAMP, o) == 14));
        assert_eq!(w.frame(&mut logic, 75)[1].turns, 0);
    });
}

/// New objects, more in every step than may run, don't keep the ones that were there from their turns, and get some
/// themselves. Red: one the link has never seen goes first.
#[test]
fn new_objects_dont_keep_old_ones_waiting() {
    big_stack(|| {
        // Room for about ten runs a frame.
        let settings = RunSettings { fuel_per_step: one_link() * 20, ..Default::default() };
        let mut w = World::new(&[1], settings);
        let lamp = |w: &mut World| w.object(0, &[(DIAL, &[1, 1.0f32.to_bits()]), (LAMP, &[0])]);
        let old = [lamp(&mut w), lamp(&mut w), lamp(&mut w)];
        let (mut logic, mut news, mut new_ran) = (w.machine(), VecDeque::new(), 0);
        for f in 1..=40u32 {
            news.push_back([(); 15].map(|()| lamp(&mut w)));
            // Each new one is there for two steps.
            if news.len() > 2 {
                for o in news.pop_front().unwrap() {
                    w.store.destroy(o).unwrap();
                }
            }
            let mut other = w.clone();
            let (a, _) = (w.frame(&mut logic, u64::from(f)), other.frame(&mut w.machine(), u64::from(f)));
            assert_eq!((stopped(&a), w.hash()), (vec![], other.hash()), "frame {f}");
            assert!(a[0].waiting + a[1].waiting > 0, "frame {f}: too few for the test");
            for o in old {
                assert!(w.ran(0, o).is_some_and(|r| f - r < 4), "frame {f}: {:?}", w.ran(0, o));
            }
            new_ran += news.iter().flatten().filter(|&&o| w.ran(0, o) == Some(f)).count();
        }
        assert!(new_ran >= 40 * 4, "{new_ran}");
    });
}

/// A script whose links are always due on too many objects doesn't keep another's from running, whichever comes first in
/// the order. Red: no share of its own for each link.
#[test]
fn every_scripts_links_have_a_share_of_their_own() {
    big_stack(|| {
        for few in [0, 2] {
            let settings = RunSettings { fuel_per_step: one_link() * 100, ..Default::default() };
            let mut w = World::new(&[1, 1, 1], settings);
            let always =
                |w: &mut World, script: usize| w.object(script, &[(DIAL, &[1, 1.0f32.to_bits()]), (LAMP, &[0])]);
            for script in (0..3).filter(|&s| s != few) {
                for _ in 0..100 {
                    always(&mut w, script);
                }
            }
            let one = always(&mut w, few);
            let mut logic = w.machine();
            for f in 1..=10u32 {
                assert_eq!(stopped(&w.frame(&mut logic, u64::from(f))), []);
                assert_eq!(w.ran(few, one), Some(f), "script {few}, frame {f}");
            }
        }
    });
}

/// While a link waits, a system that reads what it drives sees what stood there and can tell; once it has run, it sees
/// the new value.
#[test]
fn a_system_can_tell_that_a_link_it_reads_from_is_behind() {
    big_stack(|| {
        let settings = RunSettings { fuel_per_step: one_link() * 20, ..Default::default() };
        let mut w = World::new(&[1], settings);
        let rows: [(usize, &[u32]); 3] = [(DIAL, &[9, 0]), (LAMP, &[4]), (WATCH, &[0, 0])];
        let lamps: Vec<_> = (0..30).map(|_| w.object(0, &rows)).collect();
        let mut logic = w.machine();
        let mut behind = 0;
        for f in 1..=6u64 {
            let waiting = w.frame(&mut logic, f).iter().map(|r| r.waiting).sum::<u32>();
            for &o in &lamps {
                let row = w.store.get_raw(id(0, WATCH), o).unwrap();
                let [glow, late] = [0, 4].map(|k| u32::from_le_bytes(row[k..k + 4].try_into().unwrap()));
                assert_eq!(glow, if w.ran(0, o).is_some() { 18 } else { 4 }, "frame {f}");
                assert_eq!(late, (waiting > 0) as u32, "frame {f}");
            }
            behind += (waiting > 0) as u32;
        }
        assert!((2..=3).contains(&behind), "{behind} frames");
        assert_eq!(w.word(0, WATCH, lamps[29]), 18);
    });
}

/// What scripts do costs the same whatever else the world holds, however long the columns they use are: with 100 and with
/// 100,000 objects elsewhere that carry the same components and no script.
#[test]
fn objects_no_script_touches_change_no_cost() {
    big_stack(|| {
        let work = |elsewhere: usize| {
            let mut w = World::new(&[1], RunSettings::default());
            // Their ids come first, so a walk to the script's own objects passes all of them.
            for _ in 0..elsewhere {
                let o = w.object(0, &[(WIDE, &[7; 32]), (IDLE, &[0]), (DEEP, &[0])]);
                w.store.remove_raw(id(0, TAG), o).unwrap();
                w.store.insert(o, Transform::default()).unwrap();
            }
            for what in 1..=3 {
                let o = w.object(0, &[(SEEK, &[what, 5, 0, 0]), (DEEP, &[0]), (WIDE, &[0; 32]), (IDLE, &[0])]);
                w.store.insert(o, Transform::default()).unwrap();
            }
            w.object(0, &[(MAKER, &[10])]);
            w.object(0, &[(DIAL, &[0, 1.0f32.to_bits()]), (LAMP, &[0])]);
            let mut logic = w.machine();
            [1, 2].map(|f| {
                let r = w.frame(&mut logic, f);
                assert_eq!((stopped(&r), r[0].created.len(), r[1].destroyed.len()), (vec![], 10, 10));
                r.map(|r| (r.work, r.turns))
            })
        };
        assert_eq!(work(100), work(100_000));
    });
}

/// A script can remove all the objects it may have made in one step, as a game that starts over does. Red: a removal costs
/// what a creation does.
#[test]
fn a_script_can_remove_all_it_made_in_one_step() {
    big_stack(|| {
        let mut w = World::new(&[1], RunSettings::default());
        for _ in 0..pe_world::script::MAX_SCRIPT_OBJECTS {
            w.object(0, &[(MADE, &[0])]);
        }
        let r = w.frame(&mut w.machine(), 1);
        assert_eq!((stopped(&r), r[1].destroyed.len()), (vec![], pe_world::script::MAX_SCRIPT_OBJECTS as usize));
    });
}

/// What each kind of work takes against what it costs: the nanoseconds behind a unit of fuel, which the prices keep
/// near those of the guest's own (`time_of_a_unit_of_fuel`). It prints; run it alone, in release: `cargo test -p
/// pe-logic --release --test work -- --ignored --nocapture`.
#[test]
#[ignore = "a measurement, not a check"]
fn time_of_a_unit_of_work() {
    big_stack(|| {
        let settings = RunSettings { fuel_per_step: u64::MAX / 4, fuel_per_call: 1 << 40, ..Default::default() };
        let one = 1.0f32.to_bits();
        type Build = Box<dyn Fn(&mut World)>;
        let many = |n: usize, rows: &'static [(usize, &'static [u32])]| -> Build {
            Box::new(move |w| {
                for _ in 0..n {
                    w.object(0, rows);
                }
            })
        };
        static ZEROS: [u32; 32] = [0; 32];
        static WIDE_ROW: [(usize, &[u32]); 1] = [(WIDE, &ZEROS)];
        let dials = move |n: usize, by: u32| -> Build {
            Box::new(move |w| {
                for k in 0..n {
                    w.object(0, &[(DIAL, &[k as u32, by]), (LAMP, &[0])]);
                }
            })
        };
        let seeks = |objects: usize, seekers: usize, what: u32, n: u32, radius: f32| -> Build {
            Box::new(move |w| {
                for k in 0..objects {
                    let seek = [what, n, radius.to_bits(), 0];
                    let o = if k < seekers { w.object(0, &[(SEEK, &seek)]) } else { w.object(0, &[(IDLE, &[0])]) };
                    let pos = [(k % 100) as f64, (k / 100 % 100) as f64, (k / 10_000) as f64];
                    w.store.insert(o, Transform { pos, ..Transform::default() }).unwrap();
                }
            })
        };
        let chain = |depth: usize| -> Build {
            Box::new(move |w| {
                let mut up = None;
                for _ in 0..depth {
                    let o = w.object(0, &[(DEEP, &[0])]);
                    w.store.insert(o, Transform::default()).unwrap();
                    w.store.set_parent(o, up, None).unwrap();
                    up = Some(o);
                }
            })
        };
        let kinds: Vec<(&str, usize, Build)> = vec![
            ("nothing, 1 script", 1, many(0, &[])),
            ("nothing, 256 scripts", 256, many(0, &[])),
            (
                "spins",
                1,
                Box::new(|w| {
                    w.busy(0, 1_000_000);
                }),
            ),
            (
                "256 scripts with one object each",
                256,
                Box::new(|w| {
                    for k in 0..256 {
                        w.object(k, &[(IDLE, &[0])]);
                    }
                }),
            ),
            ("1 idle object", 1, many(1, &[(IDLE, &[0])])),
            ("10000 idle objects", 1, many(10_000, &[(IDLE, &[0])])),
            ("1000 wide rows", 1, many(1_000, &WIDE_ROW)),
            ("10000 wide rows", 1, many(10_000, &WIDE_ROW)),
            ("1000 made and removed", 1, many(1, &[(MAKER, &[1_000])])),
            (
                "1000 made and removed among 10000 wide ones",
                1,
                Box::new(|w| {
                    for _ in 0..10_000 {
                        w.object(0, &WIDE_ROW);
                    }
                    w.object(0, &[(MAKER, &[1_000])]);
                }),
            ),
            ("1000 events", 1, many(1, &[(CRIER, &[1_000])])),
            ("1000 links that change", 1, dials(1_000, one)),
            ("1000 links at rest", 1, dials(1_000, 0)),
            ("a pose 64 deep, for each on the way", 1, chain(64)),
            ("near, 1 of 10000", 1, seeks(10_000, 1, 0, 1, 3.0)),
            ("near, 100 of 10000", 1, seeks(10_000, 100, 0, 1, 3.0)),
            ("near, 100 of 10000, wide", 1, seeks(10_000, 100, 0, 1, 64.0)),
            ("100000 searches that find nothing", 1, seeks(100, 100, 0, 1_000, 0.1)),
            ("100000 gets of a row", 1, seeks(100, 100, 1, 1_000, 0.0)),
            ("100000 gets of a pose", 1, seeks(100, 100, 2, 1_000, 0.0)),
            ("100000 random numbers", 1, seeks(100, 100, 3, 1_000, 0.0)),
        ];
        for (what, scripts, build) in kinds {
            let mut w = World::new(&vec![1; scripts], settings);
            build(&mut w);
            let mut logic = w.machine();
            let mut runs: Vec<(f64, u64)> = (1..=12)
                .map(|f| {
                    let start = Instant::now();
                    let r = w.frame(&mut logic, f);
                    let ns = start.elapsed().as_nanos() as f64;
                    assert_eq!(stopped(&r), [], "{what}");
                    (ns, r[1].work + r[1].turns)
                })
                .skip(2)
                .collect();
            runs.sort_by(|a, b| a.0.total_cmp(&b.0));
            let ((ns, work), worst) = (runs[0], runs[9].0);
            println!(
                "{:7.3} ns a unit: {what} ({:.3} ms, to {:.3}; {:.2}M units)",
                ns / work as f64,
                ns / 1e6,
                worst / 1e6,
                work as f64 / 1e6
            );
        }
    });
}
