//! How many objects scripts may make (logic.md 4.4), with `tests/scripts/maker`: past the limits a create does nothing, the
//! script runs on and can see what room it has, and what counts is in the store, the same for every machine.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::{Arc, OnceLock};

use pe_core::{Frame, Hash, LineId, ObjectId};
use pe_logic::run::{self, Loaded, Logic, NoRoom, Refused, RunSettings, StageCtx, StageReport};
use pe_logic::runtime::{self, Script, Settings};
use pe_sdk::layout::Stage;
use pe_sim::{ComponentDesc, ComponentId, Registry, SimStore};
use pe_world::script::{MAX_MADE_PER_STEP as STEP, MAX_SCRIPT_OBJECTS as MOST};

fn big_stack(f: impl FnOnce() + Send + 'static) {
    let s = Settings::default();
    std::thread::Builder::new().stack_size(s.thread_stack()).spawn(f).unwrap().join().unwrap();
}

fn maker() -> &'static [u8] {
    static WASM: OnceLock<Vec<u8>> = OnceLock::new();
    WASM.get_or_init(|| {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/scripts/maker");
        let target = Path::new(env!("CARGO_TARGET_TMPDIR")).join("scripts");
        let tc = pe_logic::build::Toolchain::current().unwrap();
        pe_logic::build::build(&tc, &dir, &pe_logic::build::engine_sdk(), &target, true)
            .unwrap_or_else(|e| panic!("{e}"))
    })
}

const fn key(script: usize) -> Hash {
    Hash([script as u8 + 1; 32])
}

/// Script `script`'s components: Maker, Made, Twin, the one for its stops, then its tag.
fn id(script: usize, k: u128) -> ComponentId {
    ComponentId(ComponentId::FIRST_USER + 100 + 10 * script as u128 + k)
}

const MAKER: u128 = 0;
const MADE: u128 = 1;
const TWIN: u128 = 2;
const STOPPED: u128 = 3;
const TAG: u128 = 9;

/// A world where the maker is bound `bound` times, as scripts 0, 1 ..., and one more script's tag is known whose module
/// this machine doesn't have.
struct World {
    store: SimStore,
    logic: Logic,
    bound: usize,
    next: u128,
}

impl World {
    fn new(bound: usize) -> World {
        let s = Settings::default();
        let script = Script::load(&runtime::engine(&s).unwrap(), s, maker()).unwrap_or_else(|e| panic!("{e}"));
        let m = run::read_manifest(&script).unwrap();
        let mut registry = Registry::new();
        for n in 0..=bound {
            registry.register(ComponentDesc::new(id(n, TAG), "pe.tag", Vec::new()).unwrap()).unwrap();
            for (k, c) in m.components.iter().enumerate().filter(|_| n < bound) {
                registry.register(run::component_desc(c, id(n, k as u128)).unwrap()).unwrap();
            }
        }
        let store = SimStore::new(Arc::new(registry), 0x5eed);
        let mut logic = Logic::new(RunSettings::default());
        for n in 0..bound {
            let ids = [id(n, MAKER), id(n, MADE), id(n, TWIN), id(n, STOPPED)];
            let l = Loaded::bind(key(n), script.clone(), m.clone(), &ids, id(n, TAG), &[], store.registry());
            logic.insert(l.unwrap_or_else(|e| panic!("{e}")));
        }
        World { store, logic, bound, next: 1 }
    }

    /// An object with script `script`'s tag and, unless it is only tagged, one of its components.
    fn object(&mut self, script: usize, row: Option<(u128, &[u32])>) -> ObjectId {
        let o = ObjectId::from_u128(self.next);
        self.next += 1;
        self.store.create(o).unwrap();
        self.store.insert_raw(id(script, TAG), o, &[]).unwrap();
        if let Some((k, words)) = row {
            let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
            self.store.insert_raw(id(script, k), o, &bytes).unwrap();
        }
        o
    }

    /// Script `script`'s maker, asking for `want` objects a step.
    fn maker(&mut self, script: usize, want: u32, careful: bool, gone: bool) -> ObjectId {
        self.object(script, Some((MAKER, &[want, careful.into(), 0, gone.into()])))
    }

    /// The room a maker noted as its last run began.
    fn room(&self, script: usize, maker: ObjectId) -> u32 {
        let row = self.store.get_raw(id(script, MAKER), maker).unwrap();
        u32::from_le_bytes(row[8..12].try_into().unwrap())
    }

    /// The objects with a script's tag.
    fn count(&self) -> u32 {
        (0..=self.bound).map(|n| self.store.count(id(n, TAG)) as u32).sum()
    }

    /// One frame, both stages. Nothing faults, whatever the scripts ask for.
    fn frame(&mut self, f: u64) -> StageReport {
        self.store.set_frame(Frame(f));
        let none = BTreeSet::new();
        let line = LineId::origin();
        let pre = self.logic.run_stage(&mut self.store, &mut StageCtx::new(line, 60, Stage::PrePhysics, &none));
        let post = self.logic.run_stage(&mut self.store, &mut StageCtx::new(line, 60, Stage::PostPhysics, &none));
        assert!(pre.failures().is_empty() && post.failures().is_empty(), "{:?} {:?}", pre.failures(), post.failures());
        pre
    }
}

/// A script that asks for too many gets what it may have in a step, then what the world has room for, then nothing. Each
/// refusal is reported with the object that asked, the script is named once with why, and it runs on.
#[test]
fn a_script_makes_no_more_than_its_step_and_the_world_allow() {
    big_stack(|| {
        let mut w = World::new(1);
        let m = w.maker(0, STEP + 5, false, false);
        let mut left = MOST - 1;
        for f in 1..=6 {
            let may = STEP.min(left);
            let why = if may == STEP { NoRoom::Step } else { NoRoom::World };
            let r = w.frame(f);
            assert_eq!(w.room(0, m), may, "frame {f}: it sees its room");
            assert_eq!(r.created.len() as u32, may, "frame {f}");
            assert_eq!(r.refused.len() as u32, STEP + 5 - may, "frame {f}");
            assert!(r.refused.iter().all(|(o, _)| *o == m));
            assert_eq!(r.refused.last().map(|(_, r)| r.clone()), Some(Refused::NoRoom(why)), "frame {f}");
            assert_eq!(r.no_room.keys().copied().collect::<Vec<_>>(), [key(0)]);
            left -= may;
        }
        assert_eq!(w.count(), MOST);
    });
}

/// One that asks for its room first is never refused.
#[test]
fn a_script_that_asks_first_is_never_refused() {
    big_stack(|| {
        let mut w = World::new(1);
        w.maker(0, u32::MAX, true, false);
        for f in 1..=6 {
            let r = w.frame(f);
            assert!(r.refused.is_empty() && r.no_room.is_empty(), "frame {f}: {:?}", r.no_room);
        }
        assert_eq!(w.count(), MOST);
    });
}

/// What each object makes runs the same script, so the number doubles each step, until the world is full.
#[test]
fn objects_that_double_stop_at_the_worlds_limit() {
    big_stack(|| {
        let mut w = World::new(1);
        w.object(0, Some((TWIN, &[0])));
        for f in 1..=10 {
            w.frame(f);
            assert_eq!(w.count(), 1 << f);
        }
        for f in 11..=16 {
            w.frame(f);
        }
        assert_eq!(w.count(), MOST);
    });
}

/// The limit for a step is each script's own; the world's is shared, in the order the scripts run, and holds for the
/// objects of a script this machine can't run too.
#[test]
fn a_steps_limit_is_each_scripts_and_the_worlds_is_shared() {
    big_stack(|| {
        let mut w = World::new(2);
        let makers = [w.maker(0, STEP + 1, false, false), w.maker(1, STEP + 1, false, false)];
        let r = w.frame(1);
        assert_eq!(r.created.len() as u32, 2 * STEP);
        assert_eq!(r.no_room.len(), 2, "each is told");
        // The script without a module here takes all the room but 10 places.
        while w.count() < MOST - 10 {
            w.object(2, None);
        }
        let r = w.frame(2);
        assert_eq!((w.room(0, makers[0]), w.room(1, makers[1])), (10, 0));
        assert_eq!(r.created.len(), 10);
        assert_eq!(w.count(), MOST);
    });
}

/// An object that scripts have nothing to do with takes no place, and one destroyed gives its place back at the next step,
/// not within its own: making and destroying in turns does no more work.
#[test]
fn a_destroyed_objects_place_is_free_from_the_next_step() {
    big_stack(|| {
        let mut w = World::new(1);
        for n in 0..100 {
            w.store.create(ObjectId::from_u128(1_000_000 + n)).unwrap();
        }
        let m = w.maker(0, STEP, false, true);
        while w.count() < MOST - 10 {
            w.object(0, None);
        }
        for f in 1..=3 {
            let r = w.frame(f);
            assert_eq!((w.room(0, m), r.created.len()), (10, 10), "frame {f}");
            assert_eq!(w.count(), MOST - 10, "frame {f}: they were destroyed again");
        }
    });
}

/// The same frame again from the same store gives the same: what counts is in the store and the frame.
#[test]
fn a_replayed_frame_makes_the_same_objects() {
    big_stack(|| {
        let mut w = World::new(1);
        w.maker(0, STEP + 5, false, false);
        for f in 1..=3 {
            w.frame(f);
        }
        let before = w.store.clone();
        let first = w.frame(4);
        let hash = w.store.state_hash();
        w.store = before;
        let again = w.frame(4);
        assert_eq!((first.created, first.refused, hash), (again.created, again.refused, w.store.state_hash()));
    });
}
