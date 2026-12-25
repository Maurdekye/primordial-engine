//! pe-logic (WS-logic, @iter-bench). Logic: scripts compiled by Cranelift with metering injected into the module, run
//! as systems over the store.
//!
//! Specification: docs/spec/logic.md. v0 so far:
//! - [`abi`]: the guest ABI v0, its host functions and required exports (3.1, 3.4);
//! - [`meter`]: the validator and the injected fuel and depth pass (5.2, 5.3), with the optional NaN
//!   canonicalization at observation points (5.2b);
//! - [`runtime`]: the wasmtime engine of 5.1, a script's compiled module, instances with the per-frame reset and
//!   deterministic faults (3.6);
//! - [`manifest`]: the manifest decoded and checked against the store's layout rules (3.2);
//! - [`build`]: the build service, v0 (4.2);
//! - [`run`]: the batch runner: scripts as systems over the store, faults reported for the caller to keep (3.3,
//!   3.5, 3.6).
//!
//! Still to come in v0: faults kept as world state (with WS-world) and
//! activation inside the window (6.2), and the backends of `code.check` and `code.commit`.

pub mod abi;
pub mod build;
pub mod feed;
pub mod manifest;
pub mod meter;
pub mod order;
pub mod own_files;
pub mod pose;
pub mod preview;
pub mod run;
pub mod runtime;

/// The engine settings of 5.1; `Settings::thread_stack` is the native stack a thread that runs guests needs.
pub use runtime::Settings;

/// pe-logic's result version: bumped on any change that can alter a result (a state, a fault, a fuel count), since
/// the crate's version does not move with its code. That includes pe-logic's own code, the vendored wasmtime patch
/// (`vendor/wasmtime-50.0.1`, `vendor/PATCHES.md`) and wasmtime's cargo features in the workspace manifest, none of
/// which [`WASMTIME_VERSION`] sees (@shader-reviewer's Low on v4-r1). Part of [`identity`].
/// - 2: the colour mark (logic.md 3.2): the manifest decoder accepts a marked field byte it refused before, and binding
///   refuses a `pe.` component whose colour marks differ from the engine's, which it accepted before
///   (@engine-architect's Low 1 on colour-r0).
/// - 3: SDK 4 manifests decode (contexts, methods, calls, other scripts' names; logic.md 3.2), which were refused
///   before; what this engine can't run yet is refused at bind.
/// - 4: pure links run (logic.md 3.7).
/// - 5: methods run (logic.md 3.8).
/// - 6: a script makes a limited number of objects (logic.md 4.4), and can ask how many more.
/// - 7: a script is given zeros for the hash in a body's row (logic.md 3.2).
/// - 8: all scripts of a step share one budget of work (logic.md 4.5).
/// - 9: what a link last saw is in the world, and links that are due take turns (logic.md 3.7).
/// - 10: SDK 5 manifests decode, and systems can wait for a change (logic.md 3.5b).
/// - 11: `pe.query_near` is paid for by what is near its centre, not by the world's size (logic.md 3.4).
/// - 12: a script's step count goes on over a domain's sessions (logic.md 3.4a).
/// - 13: a script that fails stops on that object only (logic.md 3.6), and failed work has an allowance of its own (4.5).
/// - 14: a script's destroy, and what its copy of a guest's thing is, go by whose the things are (world-model.md 7.8a).
/// - 15: on a guest's thing `place_player` moves only that guest (world-model.md 7.8a).
/// - 16: no script runs on what is switched off or in a folder, and searches leave out what is off (logic.md 3.2a).
/// - 17: a script sets fields of other objects (logic.md 3.3b).
/// - 19: a call runs on with the next object when it fails on one, and no longer runs everything again to find it; work is
///   priced by object, so it can be counted by cell (logic.md 3.6, 4.5).
pub const RESULT_VERSION: u32 = 19;

/// The wasmtime release pe-logic runs on, as pinned in the workspace manifest (`=50.0.1`). A test checks it against
/// Cargo.lock.
pub const WASMTIME_VERSION: &str = "50.0.1";

/// The bytes that identify how this pe-logic computes results, for S2's runner identity (@vdw-physics's
/// `ScriptRunner::identity`): two machines whose identities differ may compute different results from the same
/// state. It covers [`RESULT_VERSION`], the wasmtime release, the metering pass's and the ABI's versions, every
/// field of [`Settings`] and the result-relevant fields of [`run::RunSettings`] (`fuel_per_call`; `skip_unchanged`
/// changes nothing a script can see, 3.3a (c), so it is left out). Whoever adds a setting that can change a result
/// adds it here in the same change.
pub fn identity(settings: &Settings, run: &run::RunSettings) -> Vec<u8> {
    let mut b = Vec::with_capacity(64);
    b.extend_from_slice(b"pe.logic.identity.v1");
    b.extend_from_slice(&RESULT_VERSION.to_le_bytes());
    b.extend_from_slice(&(WASMTIME_VERSION.len() as u32).to_le_bytes());
    b.extend_from_slice(WASMTIME_VERSION.as_bytes());
    b.extend_from_slice(&meter::PASS_VERSION.to_le_bytes());
    b.extend_from_slice(&abi::ABI_VERSION.to_le_bytes());
    let Settings { meter: m, max_wasm_stack, max_memory } = settings;
    let meter::Config { depth_limit, nan_observe } = m;
    b.extend_from_slice(&depth_limit.to_le_bytes());
    b.push(*nan_observe as u8);
    b.extend_from_slice(&(*max_wasm_stack as u64).to_le_bytes());
    b.extend_from_slice(&(*max_memory as u64).to_le_bytes());
    let run::RunSettings { fuel_per_call, fuel_per_step, skip_unchanged: _, reset: _, order } = run;
    b.extend_from_slice(&fuel_per_call.to_le_bytes());
    b.extend_from_slice(&fuel_per_step.to_le_bytes());
    for price in run::PRICES.iter().chain(&runtime::HOST_PRICES).chain([&run::SMALL_SHARE]) {
        b.extend_from_slice(&price.to_le_bytes());
    }
    b.extend_from_slice(&run::LINK_FUEL.to_le_bytes());
    b.extend_from_slice(&run::CALL_FUEL.to_le_bytes());
    b.extend_from_slice(&run::TELL_FUEL.to_le_bytes());
    b.extend_from_slice(&(run::MAX_CHAIN as u32).to_le_bytes());
    // Only the field graph adds bytes, so `KeyThenIndex` keeps the identity runners had before it (3.5).
    if *order == run::Rule::FieldGraph {
        b.extend_from_slice(b"order.field-graph");
        b.extend_from_slice(&order::ORDER_VERSION.to_le_bytes());
    }
    b
}

/// Refuses unless this machine's [`identity`] equals `recorded`, the runner identity a fault bundle or the world
/// carries. A replay calls it before [`runtime::Script::load_metered`], whose bytes do not pin the settings
/// (@coordinator-opus: replay refuses a mismatched runner).
pub fn check_identity(recorded: &[u8], settings: &Settings, run: &run::RunSettings) -> Result<(), runtime::LoadError> {
    if identity(settings, run) == recorded { Ok(()) } else { Err(runtime::LoadError::OtherRunner) }
}

#[cfg(test)]
mod identity_tests {
    use super::*;

    #[test]
    fn the_wasmtime_version_is_the_locked_one() {
        let lock = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../Cargo.lock")).unwrap();
        let at = lock.find("name = \"wasmtime\"\nversion = \"").expect("wasmtime in Cargo.lock");
        let v = &lock[at + "name = \"wasmtime\"\nversion = \"".len()..];
        assert_eq!(&v[..v.find('"').unwrap()], WASMTIME_VERSION);
    }

    #[test]
    fn every_result_setting_moves_the_identity_and_the_skip_and_reset_switches_do_not() {
        let (s, r) = (Settings::default(), run::RunSettings::default());
        let base = identity(&s, &r);
        let mut v = Vec::new();
        let mut m = s;
        m.meter.depth_limit += 1;
        v.push(identity(&m, &r));
        let mut m = s;
        m.meter.nan_observe = !m.meter.nan_observe;
        v.push(identity(&m, &r));
        let mut m = s;
        m.max_wasm_stack += 1;
        v.push(identity(&m, &r));
        let mut m = s;
        m.max_memory += 1;
        v.push(identity(&m, &r));
        v.push(identity(&s, &run::RunSettings { fuel_per_call: r.fuel_per_call + 1, ..r }));
        v.push(identity(&s, &run::RunSettings { fuel_per_step: r.fuel_per_step + 1, ..r }));
        for (i, x) in v.iter().enumerate() {
            assert_ne!(*x, base, "setting {i} left the identity unchanged");
        }
        assert_eq!(identity(&s, &run::RunSettings { skip_unchanged: !r.skip_unchanged, ..r }), base);
        assert_eq!(identity(&s, &run::RunSettings { reset: run::Reset::PerCall, ..r }), base);
        assert!(check_identity(&base, &s, &r).is_ok());
        assert!(matches!(check_identity(&v[0], &s, &r), Err(runtime::LoadError::OtherRunner)));
    }
}
