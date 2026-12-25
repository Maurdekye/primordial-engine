//! The guest ABI, v0 (docs/spec/logic.md 3.1 and 3.4): what a script module may import and must export.

use wasmparser::ValType::{self, F32, I32, I64};

/// What `pe_abi_version()` returns for this ABI.
pub const ABI_VERSION: i32 = 1;

/// The import module every host function lives in.
pub const IMPORT_MODULE: &str = "pe";

/// One function signature: parameters, then results.
pub struct Sig {
    pub name: &'static str,
    pub params: &'static [ValType],
    pub results: &'static [ValType],
}

/// The host functions of ABI v0 (3.4). Pointers are offsets into the module's own memory.
pub const IMPORTS: &[Sig] = &[
    // get(component, object_id_ptr, dst) -> rows copied (0 or 1): one row of a component declared in `reads_other`.
    Sig { name: "get", params: &[I32, I32, I32], results: &[I32] },
    // This variant supplies the destination's exact row size.
    Sig { name: "get_sized", params: &[I32, I32, I32, I32], results: &[I32] },
    // get_for(component, object_id_ptr, dst, len, by_id_ptr) -> rows copied (0 or 1): `get_sized`, for the row of object `by`.
    Sig { name: "get_for", params: &[I32, I32, I32, I32, I32], results: &[I32] },
    // query_near(component, centre, radius, dst, cap) -> count: objects near the bound one, nearest first, then by id.
    Sig { name: "query_near", params: &[I32, I32, F32, I32, I32], results: &[I32] },
    // query_near_with(component, centre, radius, flags, dst, cap) -> count: `query_near`, with `pe_sdk::layout::near`'s flags.
    Sig { name: "query_near_with", params: &[I32, I32, F32, I32, I32, I32], results: &[I32] },
    // rand(object_id_ptr, stream) -> 64 random bits from the domain's counter-based stream for (frame, system, object,
    // stream). The guest names the object; the host keys the stream.
    Sig { name: "rand", params: &[I32, I32], results: &[I64] },
    // member(list, index, dst) -> 0 or 1: the key at `index` of the members present (list 0), joined (1) or left (2)
    // since the last step, 32 bytes; 0 past the list's end. Only for a system that declares `members`.
    Sig { name: "member", params: &[I32, I32, I32], results: &[I32] },
    // call(slot, object_id_ptr, args, args_len, results, results_len, by_id_ptr) -> a `pe_sdk::layout::call` status: runs
    // the system's declared call `slot` on the object (3.8), for the row of object `by`. The results are written only
    // when it is 0.
    Sig { name: "call", params: &[I32, I32, I32, I32, I32, I32, I32], results: &[I32] },
    // for_set(slot, by_ptr, object_id_ptr, dst, len) -> a `pe_sdk::layout::set` status: whether the system may set the component
    // at `slot` of its `sets` on the object, from the bound object `by`, and with OK its row (3.3b).
    Sig { name: "for_set", params: &[I32, I32, I32, I32, I32], results: &[I32] },
    // is_on(object_id_ptr, component) -> 0 or 1: whether the object is there and on (3.2a), and unless `component` is negative,
    // whether it has that one, on too. `component` is one of `reads_other`.
    Sig { name: "is_on", params: &[I32, I32], results: &[I32] },
    // is_on_for(object_id_ptr, component, by_id_ptr) -> 0 or 1: `is_on`, for the row of object `by`.
    Sig { name: "is_on_for", params: &[I32, I32, I32], results: &[I32] },
    // tell(slot, object_id_ptr, args, args_len, by_id_ptr): the same call, of which the caller hears nothing.
    Sig { name: "tell", params: &[I32, I32, I32, I32, I32], results: &[] },
    // room(object_id_ptr) -> how many more objects the script could make for the object when this system call began (4.4);
    // 0 for a system that doesn't declare `creates`.
    Sig { name: "room", params: &[I32], results: &[I32] },
    // mark(at): the fuel left, 8 bytes at `at`. The metering pass writes it in place of the call, so no module calls it.
    Sig { name: "mark", params: &[I32], results: &[] },
    // log(ptr, len): a diagnostic line for the author's tools; never affects state.
    Sig { name: "log", params: &[I32, I32], results: &[] },
    // The local draw imports (7.5): a module with any of them is a local script ([`LOCAL_IMPORTS`]).
    // local_user(dst): this machine's member key, 32 bytes.
    Sig { name: "local_user", params: &[I32], results: &[] },
    // elapsed() -> seconds from the moment this system last ran for to the moment it runs for now.
    Sig { name: "elapsed", params: &[], results: &[F32] },
    // get_published(component, object_id_ptr, dst, len) -> rows copied (0 or 1): `get_sized`, with each per-player
    // field as a shared script's plain read gives it.
    Sig { name: "get_published", params: &[I32, I32, I32, I32], results: &[I32] },
];

/// The imports that make a script local (7.1 point 1, 7.5).
pub const LOCAL_IMPORTS: &[&str] = &["local_user", "elapsed", "get_published"];

/// The functions a module must export, besides its memory, named `memory`.
pub const EXPORTS: &[Sig] = &[
    Sig { name: "pe_abi_version", params: &[], results: &[I32] },
    // A pointer (low 32 bits) and length (high 32 bits) of the manifest bytes (3.2).
    Sig { name: "pe_manifest", params: &[], results: &[I64] },
    // pe_run(system, batch) -> status: one system over one batch; 0 is ok.
    Sig { name: "pe_run", params: &[I32, I32], results: &[I32] },
];

/// The export the module's memory must have.
pub const MEMORY_EXPORT: &str = "memory";

pub fn import(name: &str) -> Option<&'static Sig> {
    IMPORTS.iter().find(|s| s.name == name)
}

pub fn export(name: &str) -> Option<&'static Sig> {
    EXPORTS.iter().find(|s| s.name == name)
}

impl Sig {
    pub fn matches(&self, t: &wasmparser::FuncType) -> bool {
        t.params() == self.params && t.results() == self.results
    }

    pub fn describe(&self) -> String {
        format!("{}({:?}) -> {:?}", self.name, self.params, self.results)
    }
}
