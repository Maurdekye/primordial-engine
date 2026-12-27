//! The wasmtime host (docs/spec/logic.md 5.1): the engine's fixed settings, a script's compiled module, and an
//! instance with injected fuel and depth, the per-frame reset and deterministic faults (3.6).

use crate::abi;
use crate::meter::{self, Config as MeterConfig, DEPTH_GLOBAL, FUEL_GLOBAL, GLOBAL_PREFIX, Refusal, Report};
use wasmtime::{
    Caller, Config, Engine, Extern, Global, Instance as WtInstance, InstancePre, Linker, Memory, Module, OptLevel,
    Store, StoreLimits, StoreLimitsBuilder, Strategy, Trap, Val,
};

/// The settings every machine uses. They are part of a build's identity, like the pass version.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    pub meter: MeterConfig,
    /// wasmtime's own stack limit. Set above what the depth meter guarantees, so a script hits the depth meter, a
    /// deterministic fault, before wasmtime's stack check, which depends on the machine's frame sizes.
    pub max_wasm_stack: usize,
    /// A memory limit per instance; `memory.grow` past it returns -1, the same on every machine. A build whose module
    /// starts with more is refused before it is loaded ([`crate::build::check_module`]).
    pub max_memory: usize,
}

impl Settings {
    /// The native stack the thread that runs guests needs: wasmtime's limit plus room for the host's own frames.
    /// wasmtime checks `max_wasm_stack` against the stack it entered on, so a thread with less than this could
    /// overflow natively before either the depth meter or wasmtime's check fires. Spawn guest threads with it.
    pub fn thread_stack(&self) -> usize {
        self.max_wasm_stack + (2 << 20)
    }
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            meter: MeterConfig::default(),
            max_wasm_stack: 8 << 20,
            max_memory: pe_world::script::MAX_SCRIPT_MEMORY,
        }
    }
}

/// The engine of 5.1: Cranelift at `speed`, wasmtime's fuel and epochs off (metering is in the module), the
/// features of 5.3 and NaN canonicalization by Cranelift unless the pass canonicalizes at observation points.
pub fn engine(s: &Settings) -> wasmtime::Result<Engine> {
    let mut c = Config::new();
    c.strategy(Strategy::Cranelift);
    c.cranelift_opt_level(OptLevel::Speed);
    c.cranelift_nan_canonicalization(!s.meter.nan_observe);
    c.consume_fuel(false);
    c.epoch_interruption(false);
    c.wasm_simd(!s.meter.nan_observe);
    c.wasm_relaxed_simd(false);
    c.wasm_memory64(false);
    c.wasm_tail_call(false);
    c.wasm_multi_memory(false);
    // wasmtime refuses a max_wasm_stack above its async stack size, even with async off.
    c.async_stack_size(s.max_wasm_stack.max(2 << 20));
    c.max_wasm_stack(s.max_wasm_stack);
    Engine::new(&c)
}

/// What a running system may ask of the world (3.4). Every answer is a pure function of the state at the start of
/// the system call and the arguments. The batch runner implements it over the store.
pub trait Services: Send {
    /// Size of the declared component, if the index is valid.
    fn row_size(&self, _: u32) -> Option<usize> {
        None
    }
    /// One row of `component` on `object`, into `dst`; `false` when the object has no such row. `by` is the object it is read
    /// for, if the module says so.
    fn get(
        &mut self,
        component: u32,
        object: [u8; 16],
        dst: &mut [u8],
        fuel: &mut i64,
        by: Option<[u8; 16]>,
    ) -> Result<bool, Fault>;
    /// Objects near the bound object with `component`, nearest first then by id, as records written into `dst`;
    /// returns how many (at most `cap`). `flags`: [`pe_sdk::layout::near`]'s.
    fn query_near(
        &mut self,
        component: u32,
        centre: [u8; 16],
        radius: f32,
        flags: u32,
        dst: &mut [u8],
        fuel: &mut i64,
    ) -> Result<u32, Fault>;
    /// 64 bits of the domain's counter-based stream for (frame, system, `object`, `stream`).
    fn rand(&mut self, object: [u8; 16], stream: u32) -> u64;
    /// Runs the system's declared call `slot` on `object`, `depth` guest calls deep (3.8), for the row of object `by`: its
    /// results into `results`, and a [`pe_sdk::layout::call`] status.
    #[allow(clippy::too_many_arguments)]
    fn call(
        &mut self,
        _slot: u32,
        _object: [u8; 16],
        _args: &[u8],
        _results: &mut [u8],
        _fuel: &mut i64,
        _depth: u32,
        _by: [u8; 16],
    ) -> Result<i32, Fault> {
        Err(Fault::Other("call: the system declares no calls".into()))
    }
    /// [`Services::call`], of which the caller hears nothing (3.8a).
    fn tell(
        &mut self,
        _slot: u32,
        _object: [u8; 16],
        _args: &[u8],
        _fuel: &mut i64,
        _depth: u32,
        _by: [u8; 16],
    ) -> Result<(), Fault> {
        Err(Fault::Other("tell: the system declares no calls".into()))
    }
    /// The member list (7.5), for a system that declares it; `None` faults the call.
    fn members(&self) -> Option<&pe_world::MemberList> {
        None
    }
    /// This machine's member, for a local script (7.5); `None` faults the call.
    fn local_user(&self) -> Option<[u8; 32]> {
        None
    }
    /// Seconds since the system last ran here, for a local script; `None` faults the call.
    fn elapsed(&self) -> Option<f32> {
        None
    }
    /// Whether the system may set the component at `slot` of its `sets` on `object`, from `by`, which it runs on (3.3b): a
    /// [`pe_sdk::layout::set`] status, and with `OK` that row in `dst`.
    fn for_set(&mut self, _: u32, _: [u8; 16], _: [u8; 16], _: &mut [u8]) -> Result<i32, Fault> {
        Err(Fault::Other("set: undeclared component".into()))
    }
    /// Whether `object` is there and on, and if a component is given, whether it has that one and it is on, too (3.2a). The last
    /// is the object that asks, if the module says so.
    fn is_on(&mut self, _: [u8; 16], _: Option<u32>, _: Option<[u8; 16]>) -> Result<bool, Fault> {
        Ok(false)
    }
    /// How many more objects the script could make for `_object` as the system call began (4.4).
    fn room(&self, _object: [u8; 16]) -> u32 {
        0
    }
    /// [`Services::get`] with each per-player field as a shared script reads it, for a local script.
    fn get_published(&mut self, _: u32, _: [u8; 16], _: &mut [u8], _: &mut i64) -> Result<bool, Fault> {
        Err(not_local("get_published"))
    }
}

/// A local script's host function called where no local pass runs it.
fn not_local(what: &str) -> Fault {
    Fault::Other(format!("{what}: only a local script's pass has it"))
}

/// Services that know nothing: for loading, the manifest call and tests.
pub struct NoServices;

impl Services for NoServices {
    fn get(&mut self, _: u32, _: [u8; 16], _: &mut [u8], _: &mut i64, _: Option<[u8; 16]>) -> Result<bool, Fault> {
        Ok(false)
    }
    fn query_near(&mut self, _: u32, _: [u8; 16], _: f32, _: u32, _: &mut [u8], _: &mut i64) -> Result<u32, Fault> {
        Ok(0)
    }
    fn rand(&mut self, _: [u8; 16], _: u32) -> u64 {
        0
    }
}

pub struct HostState {
    limits: StoreLimits,
    pub services: Box<dyn Services>,
    /// `pe.log` lines, kept only where the caller wants them (the author's tools).
    pub log: Option<Vec<String>>,
}

/// A host function's own error: the guest passed a range outside its memory. Deterministic, so it is a fault.
#[derive(Debug)]
struct BadPointer;

impl std::fmt::Display for BadPointer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a host call was given a range outside the module's memory")
    }
}

impl std::error::Error for BadPointer {}

fn memory(c: &mut Caller<'_, HostState>) -> wasmtime::Result<Memory> {
    match c.get_export(abi::MEMORY_EXPORT) {
        Some(Extern::Memory(m)) => Ok(m),
        _ => Err(BadPointer.into()),
    }
}

fn range(len_mem: usize, ptr: u32, len: usize) -> wasmtime::Result<std::ops::Range<usize>> {
    let a = ptr as usize;
    let b = a.checked_add(len).ok_or(BadPointer)?;
    if b > len_mem { Err(BadPointer.into()) } else { Ok(a..b) }
}

#[derive(Debug)]
struct HostFault(Fault);

impl std::fmt::Display for HostFault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}", self.0)
    }
}

impl std::error::Error for HostFault {}

pub(crate) fn charge(fuel: &mut i64, cost: u64, operation: &'static str) -> Result<(), Fault> {
    if cost > (*fuel).max(0) as u64 {
        return Err(Fault::HostFuel { budget: 0, cost, operation });
    }
    *fuel -= cost as i64;
    Ok(())
}

fn host_fuel(c: &mut Caller<'_, HostState>) -> (Global, i64) {
    let global = c.get_export(FUEL_GLOBAL).and_then(Extern::into_global).expect("added by the pass");
    (global, global.get(c).unwrap_i64())
}

/// What calls of the host cost, besides the bytes they move (5.2) [V `tests/runtime.rs`, `time_of_a_unit_of_fuel`]: one that
/// reads a row, one for a random number, and one that does next to nothing.
const GET_FUEL: u64 = 256;
const RAND_FUEL: u64 = 320;
const SMALL_FUEL: u64 = 192;
/// All of them, for [`crate::identity`].
pub(crate) const HOST_PRICES: [u64; 3] = [GET_FUEL, RAND_FUEL, SMALL_FUEL];

fn small_call(c: &mut Caller<'_, HostState>, operation: &'static str) -> wasmtime::Result<()> {
    let (global, mut fuel) = host_fuel(c);
    charge(&mut fuel, SMALL_FUEL, operation).map_err(HostFault)?;
    global.set(c, Val::I64(fuel))
}

/// `is_on` and `is_on_for`.
fn is_on(mut c: Caller<'_, HostState>, object: i32, component: i32, by: Option<i32>) -> wasmtime::Result<i32> {
    let (global, mut fuel) = host_fuel(&mut c);
    charge(&mut fuel, GET_FUEL, "is_on").map_err(HostFault)?;
    global.set(&mut c, Val::I64(fuel))?;
    let m = memory(&mut c)?;
    let (data, st) = m.data_and_store_mut(&mut c);
    let id = |at: i32| -> wasmtime::Result<[u8; 16]> {
        Ok(data[range(data.len(), at as u32, 16)?].try_into().expect("16 bytes"))
    };
    let (object, by) = (id(object)?, by.map(id).transpose()?);
    Ok(st.services.is_on(object, u32::try_from(component).ok(), by).map_err(HostFault)? as i32)
}

/// `query_near` and `query_near_with`.
fn query_near(
    c: &mut Caller<'_, HostState>,
    component: i32,
    centre: i32,
    radius: f32,
    flags: u32,
    dst: i32,
    cap: i32,
) -> wasmtime::Result<i32> {
    use pe_sdk::layout::{MAX_NEAR, NEAR_BYTES};

    let (global, mut fuel) = host_fuel(c);
    let m = memory(c)?;
    let (data, st) = m.data_and_store_mut(&mut *c);
    let id = data[range(data.len(), centre as u32, 16)?].try_into().expect("16 bytes");
    let cap = usize::try_from(cap).map_err(|_| BadPointer)?.min(MAX_NEAR);
    let out = range(data.len(), dst as u32, cap * NEAR_BYTES)?;
    let found = st.services.query_near(component as u32, id, radius, flags, &mut data[out], &mut fuel);
    let n = found.map_err(HostFault)?;
    global.set(c, Val::I64(fuel))?;
    Ok(n as i32)
}

fn get_row(
    mut caller: Caller<'_, HostState>,
    component: i32,
    object: i32,
    dst: i32,
    cap: Option<i32>,
    published: bool,
    by: Option<i32>,
) -> wasmtime::Result<i32> {
    let (global, mut fuel) = host_fuel(&mut caller);
    let m = memory(&mut caller)?;
    let (data, st) = m.data_and_store_mut(&mut caller);
    let id = data[range(data.len(), object as u32, 16)?].try_into().expect("16 bytes");
    let by = by.map(|by| range(data.len(), by as u32, 16)).transpose()?.map(|r| data[r].try_into().expect("16 bytes"));
    let size = st.services.row_size(component as u32);
    let len = cap.map_or(size.unwrap_or(0), |cap| cap as u32 as usize);
    let out = range(data.len(), dst as u32, len)?;
    charge(&mut fuel, GET_FUEL + len as u64, "get row").map_err(HostFault)?;
    let mut get = |out: &mut [u8]| match published {
        true => st.services.get_published(component as u32, id, out, &mut fuel),
        false => st.services.get(component as u32, id, out, &mut fuel, by),
    };
    let found = size == Some(len) && get(&mut data[out]).map_err(HostFault)?;
    global.set(&mut caller, Val::I64(fuel))?;
    Ok(found as i32)
}

/// The host functions of ABI v1.
fn linker(e: &Engine) -> wasmtime::Result<Linker<HostState>> {
    let mut l = Linker::<HostState>::new(e);
    l.func_wrap(abi::IMPORT_MODULE, "get", |c: Caller<'_, HostState>, comp: i32, obj: i32, dst: i32| {
        get_row(c, comp, obj, dst, None, false, None)
    })?;
    l.func_wrap(
        abi::IMPORT_MODULE,
        "get_sized",
        |c: Caller<'_, HostState>, comp: i32, obj: i32, dst: i32, cap: i32| {
            get_row(c, comp, obj, dst, Some(cap), false, None)
        },
    )?;
    l.func_wrap(
        abi::IMPORT_MODULE,
        "get_for",
        |c: Caller<'_, HostState>, comp: i32, obj: i32, dst: i32, cap: i32, by: i32| {
            get_row(c, comp, obj, dst, Some(cap), false, Some(by))
        },
    )?;
    l.func_wrap(
        abi::IMPORT_MODULE,
        "get_published",
        |c: Caller<'_, HostState>, comp: i32, obj: i32, dst: i32, len: i32| {
            get_row(c, comp, obj, dst, Some(len), true, None)
        },
    )?;
    l.func_wrap(abi::IMPORT_MODULE, "local_user", |mut c: Caller<'_, HostState>, dst: i32| {
        let m = memory(&mut c)?;
        let (data, st) = m.data_and_store_mut(&mut c);
        let r = range(data.len(), dst as u32, 32)?;
        let me = st.services.local_user().ok_or_else(|| HostFault(not_local("local_user")))?;
        data[r].copy_from_slice(&me);
        Ok(())
    })?;
    l.func_wrap(abi::IMPORT_MODULE, "elapsed", |c: Caller<'_, HostState>| {
        Ok(c.data().services.elapsed().ok_or_else(|| HostFault(not_local("elapsed")))?)
    })?;
    l.func_wrap(
        abi::IMPORT_MODULE,
        "for_set",
        |mut c: Caller<'_, HostState>, slot: i32, by: i32, object: i32, dst: i32, len: i32| {
            let (global, mut fuel) = host_fuel(&mut c);
            let m = memory(&mut c)?;
            let (data, st) = m.data_and_store_mut(&mut c);
            let id = |at: i32| -> wasmtime::Result<[u8; 16]> {
                Ok(data[range(data.len(), at as u32, 16)?].try_into().expect("16 bytes"))
            };
            let (by, object) = (id(by)?, id(object)?);
            let out = range(data.len(), dst as u32, len as u32 as usize)?;
            charge(&mut fuel, GET_FUEL + out.len() as u64, "for_set").map_err(HostFault)?;
            let status = st.services.for_set(slot as u32, by, object, &mut data[out]).map_err(HostFault)?;
            global.set(&mut c, Val::I64(fuel))?;
            Ok(status)
        },
    )?;
    l.func_wrap(abi::IMPORT_MODULE, "is_on", |c: Caller<'_, HostState>, object: i32, component: i32| {
        is_on(c, object, component, None)
    })?;
    l.func_wrap(abi::IMPORT_MODULE, "is_on_for", |c: Caller<'_, HostState>, object: i32, component: i32, by: i32| {
        is_on(c, object, component, Some(by))
    })?;
    l.func_wrap(abi::IMPORT_MODULE, "room", |mut c: Caller<'_, HostState>, object: i32| {
        small_call(&mut c, "room")?;
        let m = memory(&mut c)?;
        let (data, st) = m.data_and_store_mut(&mut c);
        let id = data[range(data.len(), object as u32, 16)?].try_into().expect("16 bytes");
        Ok(st.services.room(id) as i32)
    })?;
    l.func_wrap(abi::IMPORT_MODULE, "mark", |_: Caller<'_, HostState>, _: i32| -> wasmtime::Result<()> {
        Err(HostFault(Fault::Other("mark: the metering pass leaves no call to it".into())).into())
    })?;
    l.func_wrap(
        abi::IMPORT_MODULE,
        "query_near",
        |mut c: Caller<'_, HostState>, comp: i32, centre: i32, radius: f32, dst: i32, cap: i32| {
            query_near(&mut c, comp, centre, radius, 0, dst, cap)
        },
    )?;
    l.func_wrap(
        abi::IMPORT_MODULE,
        "query_near_with",
        |mut c: Caller<'_, HostState>, comp: i32, centre: i32, radius: f32, flags: i32, dst: i32, cap: i32| {
            query_near(&mut c, comp, centre, radius, flags as u32, dst, cap)
        },
    )?;
    l.func_wrap(abi::IMPORT_MODULE, "rand", |mut c: Caller<'_, HostState>, obj: i32, stream: i32| {
        let (global, mut fuel) = host_fuel(&mut c);
        charge(&mut fuel, RAND_FUEL, "rand").map_err(HostFault)?;
        global.set(&mut c, Val::I64(fuel))?;
        let m = memory(&mut c)?;
        let (data, st) = m.data_and_store_mut(&mut c);
        let r = range(data.len(), obj as u32, 16)?;
        let id: [u8; 16] = data[r].try_into().expect("16 bytes");
        Ok(st.services.rand(id, stream as u32) as i64)
    })?;
    l.func_wrap(abi::IMPORT_MODULE, "member", |mut c: Caller<'_, HostState>, list: i32, index: i32, dst: i32| {
        let (global, mut fuel) = host_fuel(&mut c);
        let m = memory(&mut c)?;
        let (data, st) = m.data_and_store_mut(&mut c);
        let out = range(data.len(), dst as u32, 32)?;
        charge(&mut fuel, 48, "member").map_err(HostFault)?;
        let undeclared = || HostFault(Fault::Other("the member list: the system doesn't declare members".into()));
        let all = st.services.members().ok_or_else(undeclared)?;
        let keys = match list {
            0 => &all.present,
            1 => &all.joined,
            2 => &all.left,
            _ => return Err(BadPointer.into()),
        };
        let key = keys.get(index as u32 as usize).copied();
        if let Some(k) = key {
            data[out].copy_from_slice(&k.0);
        }
        global.set(&mut c, Val::I64(fuel))?;
        Ok(key.is_some() as i32)
    })?;
    l.func_wrap(
        abi::IMPORT_MODULE,
        "call",
        |mut c: Caller<'_, HostState>,
         slot: i32,
         obj: i32,
         args: i32,
         args_len: i32,
         out: i32,
         out_len: i32,
         by: i32| {
            use pe_sdk::layout::MAX_VALUE_BYTES;

            let (global, mut fuel) = host_fuel(&mut c);
            let depth = c.get_export(DEPTH_GLOBAL).and_then(Extern::into_global).expect("added by the pass");
            let depth = depth.get(&mut c).unwrap_i32() as u32;
            let m = memory(&mut c)?;
            let (data, st) = m.data_and_store_mut(&mut c);
            let id = data[range(data.len(), obj as u32, 16)?].try_into().expect("16 bytes");
            let by = data[range(data.len(), by as u32, 16)?].try_into().expect("16 bytes");
            if args_len as u32 > MAX_VALUE_BYTES || out_len as u32 > MAX_VALUE_BYTES {
                return Err(BadPointer.into());
            }
            let args = data[range(data.len(), args as u32, args_len as usize)?].to_vec();
            let out = range(data.len(), out as u32, out_len as usize)?;
            let mut results = vec![0; out.len()];
            let status =
                st.services.call(slot as u32, id, &args, &mut results, &mut fuel, depth, by).map_err(HostFault)?;
            if status == pe_sdk::layout::call::OK {
                data[out].copy_from_slice(&results);
            }
            global.set(&mut c, Val::I64(fuel))?;
            Ok(status)
        },
    )?;
    l.func_wrap(
        abi::IMPORT_MODULE,
        "tell",
        |mut c: Caller<'_, HostState>, slot: i32, obj: i32, args: i32, args_len: i32, by: i32| {
            let (global, mut fuel) = host_fuel(&mut c);
            let depth = c.get_export(DEPTH_GLOBAL).and_then(Extern::into_global).expect("added by the pass");
            let depth = depth.get(&mut c).unwrap_i32() as u32;
            let m = memory(&mut c)?;
            let (data, st) = m.data_and_store_mut(&mut c);
            let id = data[range(data.len(), obj as u32, 16)?].try_into().expect("16 bytes");
            let by = data[range(data.len(), by as u32, 16)?].try_into().expect("16 bytes");
            if args_len as u32 > pe_sdk::layout::MAX_VALUE_BYTES {
                return Err(BadPointer.into());
            }
            let args = data[range(data.len(), args as u32, args_len as usize)?].to_vec();
            st.services.tell(slot as u32, id, &args, &mut fuel, depth, by).map_err(HostFault)?;
            global.set(&mut c, Val::I64(fuel))?;
            Ok(())
        },
    )?;
    l.func_wrap(abi::IMPORT_MODULE, "log", |mut c: Caller<'_, HostState>, ptr: i32, len: i32| {
        small_call(&mut c, "log")?;
        let m = memory(&mut c)?;
        let (data, st) = m.data_and_store_mut(&mut c);
        let r = range(data.len(), ptr as u32, len.max(0) as usize)?;
        if let Some(log) = st.log.as_mut() {
            log.push(String::from_utf8_lossy(&data[r]).into_owned());
        }
        Ok(())
    })?;
    Ok(l)
}

/// Why a module could not be loaded.
#[derive(Debug)]
pub enum LoadError {
    Refused(Refusal),
    /// Cranelift or the linker failed on a module the validator accepted: a local fault, never a world fault.
    Compile(String),
    /// [`Script::load_metered`]: the bytes are not the module the row names.
    NotTheModule {
        expected: pe_core::Hash,
        got: pe_core::Hash,
    },
    /// [`crate::check_identity`]: this machine's runner is not the one the bundle or world recorded.
    OtherRunner,
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LoadError::Refused(r) => write!(f, "refused: {r}"),
            LoadError::Compile(e) => write!(f, "compile: {e}"),
            LoadError::OtherRunner => write!(f, "not the runner the bundle or world recorded (pe_logic::identity)"),
            LoadError::NotTheModule { expected, got } => {
                write!(f, "not the module the row names: expected {expected:?}, got {got:?}")
            }
        }
    }
}

impl std::error::Error for LoadError {}

/// A script's module: validated, metered and compiled for this engine.
///
/// A clone shares the compiled code (wasmtime's `InstancePre` is reference-counted) and copies only the metered bytes,
/// so binding a module again never compiles it again: a runner re-binding a script after a rollback across its
/// activation clones what it holds instead of loading it (@vdw-physics, pe-replica's `LogicRunner`).
#[derive(Clone)]
pub struct Script {
    engine: Engine,
    settings: Settings,
    pre: InstancePre<HostState>,
    pub report: Report,
    /// The metered bytes, which every machine produces identically from the same input.
    pub metered: Vec<u8>,
}

impl Script {
    pub fn load(engine: &Engine, settings: Settings, wasm: &[u8]) -> Result<Script, LoadError> {
        let (metered, report) = meter::instrument(wasm, settings.meter).map_err(LoadError::Refused)?;
        let module = Module::new(engine, &metered).map_err(|e| LoadError::Compile(e.to_string()))?;
        let pre =
            linker(engine).and_then(|l| l.instantiate_pre(&module)).map_err(|e| LoadError::Compile(e.to_string()))?;
        Ok(Script { engine: engine.clone(), settings, pre, report, metered })
    }

    /// Loads bytes the metering pass already produced, as they are: a fault bundle carries exactly the module that
    /// ran (S2 `Replica::module`; @coordinator-opus). Refused unless `Hash::of("pe.logic.module",
    /// bytes)` equals `expected`, the row's `author_module`; then [`meter::check_metered`] checks what the runtime
    /// relies on, and the module compiles on the same engine and linker as [`Script::load`]. The pass is never run
    /// again: metering twice gives other bytes and another hash. `report.segments` and `report.max_weight` are 0.
    ///
    /// **`settings` must be the world's, the ones the bytes were metered with.** The hash pins the bytes, not the
    /// settings: the pass bakes `meter.depth_limit` into the module while the host classifies a depth trap by
    /// `settings.meter.depth_limit`, so a larger limit here turns every depth fault into `Unreachable`; and bytes
    /// metered with `nan_observe` off but loaded with it on run with neither Cranelift's NaN canonicalization nor the
    /// pass's, so NaN bits differ. Nothing here can detect either (@shader-reviewer's Low on e6f4b242). A replay
    /// caller checks [`crate::check_identity`] against the runner identity the bundle or world recorded before it
    /// loads (@coordinator-opus: replay refuses a mismatched runner).
    pub fn load_metered(
        engine: &Engine,
        settings: Settings,
        metered: &[u8],
        expected: pe_core::Hash,
    ) -> Result<Script, LoadError> {
        let got = pe_core::Hash::of("pe.logic.module", metered);
        if got != expected {
            return Err(LoadError::NotTheModule { expected, got });
        }
        let report = meter::check_metered(metered, settings.meter).map_err(LoadError::Refused)?;
        let module = Module::new(engine, metered).map_err(|e| LoadError::Compile(e.to_string()))?;
        let pre =
            linker(engine).and_then(|l| l.instantiate_pre(&module)).map_err(|e| LoadError::Compile(e.to_string()))?;
        Ok(Script { engine: engine.clone(), settings, pre, report, metered: metered.to_vec() })
    }

    pub fn instantiate(&self, services: Box<dyn Services>) -> wasmtime::Result<Instance> {
        Instance::new(self, services)
    }

    /// The hash of the metered bytes, which is what runs: `CommitScript::author_module` carries the author's, and a
    /// machine whose own differs never runs the module (6.2 step 3, a build fault).
    pub fn module_hash(&self) -> pe_core::Hash {
        pe_core::Hash::of("pe.logic.module", &self.metered)
    }

    /// Whether the module imports host function `name`, so that it may ask what that answers.
    pub(crate) fn asks(&self, name: &str) -> bool {
        self.pre.module().imports().any(|i| i.name() == name)
    }

    /// Whether the module can ask for another object's rows or call a method for its result.
    pub(crate) fn asks_others(&self) -> bool {
        let of = ["get", "get_sized", "get_for", "call", "for_set", "is_on", "is_on_for"];
        self.pre.module().imports().any(|i| of.contains(&i.name()))
    }

    /// Whether the module imports a function only a local script has ([`abi::LOCAL_IMPORTS`]).
    pub(crate) fn imports_local(&self) -> bool {
        self.pre.module().imports().any(|i| abi::LOCAL_IMPORTS.contains(&i.name()))
    }
}

/// What a run needed and isn't here ([`Fault::NotHere`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Missing {
    pub what: String,
    /// The object that asked and what it asked for, if that was one thing.
    pub want: Option<(pe_core::ObjectId, pe_core::ObjectId)>,
    /// If it looked around itself: the places there that are here only as they were.
    pub places: Vec<pe_core::coords::CellKey>,
}

/// How a call ended badly (3.6). Every kind but `HostStack` is the same on every machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fault {
    /// The fuel ran out; `budget` was the call's.
    Fuel {
        budget: u64,
    },
    /// All the scripts of the step together used `budget`, the most they may (logic.md 4.5).
    StepFuel {
        budget: u64,
    },
    /// Fuel ran out in a host service, while charging for the named operation.
    HostFuel {
        budget: u64,
        cost: u64,
        operation: &'static str,
    },
    /// The call depth passed the limit.
    Depth {
        limit: u32,
    },
    Unreachable,
    OutOfBounds,
    DivideByZero,
    IntegerOverflow,
    BadConversion,
    IndirectCall,
    /// A host call was handed a range outside the module's memory.
    BadPointer,
    /// The call returned a status other than 0.
    Status(i32),
    /// A row the call wrote, or a row a command carried, is not a legal value of its component (3.3 step 1).
    InvalidRow {
        component: String,
        field: String,
    },
    /// A command the system may not give, or a malformed one (3.3 step 3).
    BadCommand(String),
    /// wasmtime's own stack check fired before the depth meter: `max_wasm_stack` is below what the depth limit
    /// allows on this machine. A local fault (a configuration bug), never world state.
    HostStack,
    /// It needed what isn't here, in a part of a world (logic.md 3.6a): the run on that object ends without a trace. Never
    /// world state, and no failure.
    NotHere(Missing),
    /// Somebody else says that the run failed there, with this code of theirs ([`Fault::code`]).
    Elsewhere {
        code: u8,
    },
    /// A host-service argument refusal or another trap reported by wasmtime.
    Other(String),
}

impl Fault {
    /// What the author of the stopped script reads, if it isn't the fault of one of its systems.
    pub fn of_all(&self) -> Option<String> {
        let Fault::StepFuel { budget } = self else { return None };
        Some(format!(
            "all the scripts here did more work in one step than they may together ({budget} units of fuel), and this is \
             the newest that did a real share of it. Make its systems do less in one step, for example a part of their \
             objects at a time, and commit it again"
        ))
    }

    /// True for the faults that are world state (3.6); false for a local fault of this machine.
    pub fn is_deterministic(&self) -> bool {
        !matches!(self, Fault::HostStack | Fault::NotHere(_))
    }

    /// The fault's kind as the world records it in the script's modules row (3.6; world-model's codec reads this
    /// table). Stable: a code is never reused or renumbered. None for [`Fault::HostStack`] and [`Fault::NotHere`], which are
    /// never world state.
    pub fn code(&self) -> Option<u8> {
        Some(match self {
            Fault::Fuel { .. } | Fault::HostFuel { .. } | Fault::StepFuel { .. } => 1,
            Fault::Depth { .. } => 2,
            Fault::Unreachable => 3,
            Fault::OutOfBounds => 4,
            Fault::DivideByZero => 5,
            Fault::IntegerOverflow => 6,
            Fault::BadConversion => 7,
            Fault::IndirectCall => 8,
            Fault::BadPointer => 9,
            Fault::Status(_) => 10,
            Fault::InvalidRow { .. } => 11,
            Fault::BadCommand(_) => 12,
            Fault::Other(_) => 13,
            Fault::Elsewhere { code } => *code,
            Fault::HostStack | Fault::NotHere(_) => return None,
        })
    }
}

/// What a fault's code ([`Fault::code`]) stands for, for a script's author.
pub fn fault_name(code: u8) -> &'static str {
    match code {
        1 => "it ran too long",
        2 => "too many calls inside each other",
        3 => "it panicked",
        4 => "memory out of bounds",
        5 => "a division by zero",
        6 => "a number too large",
        7 => "a conversion that can't be done",
        8 => "a call of no function",
        9 => "a bad pointer",
        10 => "a bad status",
        11 => "a value the world doesn't take",
        12 => "a command that can't be done",
        _ => "another failure",
    }
}

/// A global's bits. Reference types can't change: the validator refuses the operators that would.
fn val_bits(v: &Val) -> u64 {
    match *v {
        Val::I32(x) => x as u32 as u64,
        Val::I64(x) => x as u64,
        Val::F32(x) => x as u64,
        Val::F64(x) => x,
        _ => 0,
    }
}

/// How much memory [`Instance::is_as_instantiated`] compares at a time.
const PAGE: usize = 4 << 10;
static ZEROS: [u8; PAGE] = [0; PAGE];

/// One live instance. Between frames, [`Instance::reset`] brings it back to its state just after instantiation.
pub struct Instance {
    store: Store<HostState>,
    inst: WtInstance,
    memory: Memory,
    fuel: Global,
    depth: Global,
    /// The module's own mutable globals and their values after instantiation.
    globals: Vec<(Global, Val)>,
    image: Vec<u8>,
    /// Which [`PAGE`]s of `image` are all zeros.
    blank: Vec<bool>,
    depth_limit: u32,
}

impl Instance {
    fn new(script: &Script, services: Box<dyn Services>) -> wasmtime::Result<Instance> {
        let limits = StoreLimitsBuilder::new()
            .memory_size(script.settings.max_memory)
            .memories(1)
            .instances(1)
            .trap_on_grow_failure(false)
            .build();
        let mut store = Store::new(&script.engine, HostState { limits, services, log: None });
        store.limiter(|s| &mut s.limits);
        let inst = script.pre.instantiate(&mut store)?;
        let memory = inst.get_memory(&mut store, abi::MEMORY_EXPORT).expect("validated: the memory is exported");
        let fuel = inst.get_global(&mut store, FUEL_GLOBAL).expect("added by the pass");
        let depth = inst.get_global(&mut store, DEPTH_GLOBAL).expect("added by the pass");
        let mut globals = Vec::new();
        for g in &script.report.mutable_globals {
            let gl = inst.get_global(&mut store, &format!("{GLOBAL_PREFIX}{g}")).expect("exported by the pass");
            let v = gl.get(&mut store);
            globals.push((gl, v));
        }
        let image = memory.data(&store).to_vec();
        let blank = image.chunks(PAGE).map(|p| p == &ZEROS[..p.len()]).collect();
        Ok(Instance {
            store,
            inst,
            memory,
            fuel,
            depth,
            globals,
            image,
            blank,
            depth_limit: script.settings.meter.depth_limit,
        })
    }

    pub fn services_mut(&mut self) -> &mut Box<dyn Services> {
        &mut self.store.data_mut().services
    }

    pub fn set_services(&mut self, s: Box<dyn Services>) -> Box<dyn Services> {
        std::mem::replace(&mut self.store.data_mut().services, s)
    }

    /// Keep `pe.log` lines from now on (the author's tools only).
    pub fn keep_log(&mut self, on: bool) {
        self.store.data_mut().log = on.then(Vec::new);
    }

    pub fn take_log(&mut self) -> Vec<String> {
        self.store.data_mut().log.as_mut().map(std::mem::take).unwrap_or_default()
    }

    /// The bits of the module's own mutable globals, in index order: for tests and the inspector.
    pub fn global_bits(&mut self) -> Vec<u64> {
        let gs: Vec<Global> = self.globals.iter().map(|(g, _)| *g).collect();
        gs.iter().map(|g| val_bits(&g.get(&mut self.store))).collect()
    }

    pub fn memory(&self) -> &[u8] {
        self.memory.data(&self.store)
    }

    pub fn memory_mut(&mut self) -> &mut [u8] {
        self.memory.data_mut(&mut self.store)
    }

    /// How many bytes of memory it starts with, which is what [`Instance::reset`] copies.
    pub(crate) fn initial_memory(&self) -> usize {
        self.image.len()
    }

    /// Restore memory and globals to their state after instantiation (5.1). Returns false when the memory has
    /// grown, which a copy cannot undo: the caller then makes a fresh instance. Tables and passive segments
    /// cannot change: the validator refuses the operators that would change them.
    pub fn reset(&mut self) -> bool {
        if self.memory.data_size(&self.store) != self.image.len() {
            return false;
        }
        self.memory.data_mut(&mut self.store).copy_from_slice(&self.image);
        for (g, v) in &self.globals {
            g.set(&mut self.store, *v).expect("same type");
        }
        self.depth.set(&mut self.store, Val::I32(0)).expect("i32");
        true
    }

    /// Whether its memory past the first `skip` bytes and the module's own globals are as they were after instantiation:
    /// what a pure link must leave (logic.md 3.7).
    pub fn is_as_instantiated(&mut self, skip: usize) -> bool {
        let now = self.memory.data(&self.store);
        if now.len() != self.image.len() {
            return false;
        }
        // Most of a module's memory starts as zeros. Comparing those pages with one page of zeros that stays in the
        // cache, not with the image's own, reads half the memory.
        for (k, page) in now.chunks(PAGE).enumerate().skip(skip / PAGE) {
            let from = skip.saturating_sub(k * PAGE);
            let was = if self.blank[k] { &ZEROS[..page.len()] } else { &self.image[k * PAGE..][..page.len()] };
            if page[from..] != was[from..] {
                return false;
            }
        }
        let kept: Vec<u64> = self.globals.iter().map(|(_, v)| val_bits(v)).collect();
        self.global_bits() == kept
    }

    /// What a call that ended with `fault` used of its `budget`: known after a panic, which leaves through `unreachable`, and
    /// where the host ended it, since the module's count is written down before both. Otherwise all of it, so that nothing
    /// a script ran goes uncounted.
    pub fn used(&mut self, fault: &Fault, budget: u64) -> u64 {
        self.left(fault).map_or(budget, |left| budget - left.min(budget))
    }

    /// What a call that ended with `fault` had left, where that is known ([`Instance::used`]).
    pub(crate) fn left(&mut self, fault: &Fault) -> Option<u64> {
        let known = matches!(fault, Fault::Unreachable | Fault::Status(_) | Fault::BadPointer | Fault::Other(_));
        known.then(|| self.fuel.get(&mut self.store).unwrap_i64().max(0) as u64)
    }

    /// Call an export with a fuel budget. Returns the results and the fuel used, or the fault.
    pub fn call<P, R>(&mut self, name: &str, args: P, budget: u64) -> Result<(R, u64), Fault>
    where
        P: wasmtime::WasmParams,
        R: wasmtime::WasmResults,
    {
        self.call_at(name, args, budget, 0)
    }

    /// [`Instance::call`], starting `depth` guest calls deep: a method's, inside its caller's.
    fn call_at<P, R>(&mut self, name: &str, args: P, budget: u64, depth: u32) -> Result<(R, u64), Fault>
    where
        P: wasmtime::WasmParams,
        R: wasmtime::WasmResults,
    {
        // Below 2^62, so no count the module flushes can reach the fuel trap's mark (`meter::FUEL_TRAPPED`).
        let budget = budget.min(1 << 62);
        self.fuel.set(&mut self.store, Val::I64(budget as i64)).expect("i64");
        self.depth.set(&mut self.store, Val::I32(depth as i32)).expect("i32");
        let f = self
            .inst
            .get_typed_func::<P, R>(&mut self.store, name)
            .map_err(|e| Fault::Other(format!("export {name:?}: {e}")))?;
        let r = f.call(&mut self.store, args);
        let left = self.fuel.get(&mut self.store).unwrap_i64();
        match r {
            Ok(v) => Ok((v, budget - left.max(0) as u64)),
            Err(e) => Err(self.classify(&e, budget, left)),
        }
    }

    fn classify(&mut self, e: &wasmtime::Error, budget: u64, fuel_left: i64) -> Fault {
        if e.downcast_ref::<BadPointer>().is_some() {
            return Fault::BadPointer;
        }
        if let Some(HostFault(fault)) = e.downcast_ref::<HostFault>() {
            return match fault {
                Fault::HostFuel { cost, operation, .. } => Fault::HostFuel { budget, cost: *cost, operation },
                // A method it called ran out: the budget was this call's.
                Fault::Fuel { .. } => Fault::Fuel { budget },
                fault => fault.clone(),
            };
        }
        let Some(t) = e.downcast_ref::<Trap>() else { return Fault::Other(e.to_string()) };
        match t {
            Trap::UnreachableCodeReached => {
                // The depth meter raises the global past the limit before it traps, and only then; a fuel trap
                // leaves its own mark. Depth first: a caller may have flushed a negative count that no check has
                // seen yet (shader-reviewer L3).
                let depth = self.depth.get(&mut self.store).unwrap_i32() as u32;
                if depth > self.depth_limit {
                    Fault::Depth { limit: self.depth_limit }
                } else if fuel_left == crate::meter::FUEL_TRAPPED {
                    Fault::Fuel { budget }
                } else {
                    Fault::Unreachable
                }
            }
            Trap::MemoryOutOfBounds | Trap::TableOutOfBounds | Trap::HeapMisaligned => Fault::OutOfBounds,
            Trap::IntegerDivisionByZero => Fault::DivideByZero,
            Trap::IntegerOverflow => Fault::IntegerOverflow,
            Trap::BadConversionToInteger => Fault::BadConversion,
            Trap::IndirectCallToNull | Trap::BadSignature => Fault::IndirectCall,
            Trap::StackOverflow => Fault::HostStack,
            other => Fault::Other(format!("{other:?}")),
        }
    }

    /// [`Instance::run_system`] for a method, `depth` guest calls deep on its caller's fuel, which is left at what it
    /// didn't use, whether or not it faults.
    pub(crate) fn run_method(&mut self, system: u32, depth: u32, fuel: &mut i64) -> Result<(), Fault> {
        let budget = (*fuel).max(0) as u64;
        let ran = self.call_at::<(i32, i32), i32>("pe_run", (system as i32, 0), budget, depth);
        *fuel = self.fuel.get(&mut self.store).unwrap_i64().clamp(0, budget as i64);
        match ran? {
            (0, _) => Ok(()),
            (status, _) => Err(Fault::Status(status)),
        }
    }

    /// `pe_run(system, batch)`: a status other than 0 is a fault.
    pub fn run_system(&mut self, system: u32, batch: u32, budget: u64) -> Result<u64, Fault> {
        let (status, used) = self.call::<(i32, i32), i32>("pe_run", (system as i32, batch as i32), budget)?;
        if status != 0 { Err(Fault::Status(status)) } else { Ok(used) }
    }
}
