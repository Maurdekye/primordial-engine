//! The build port (api.md 7.1; agreed with @vdw-physics and @engine-architect): pe-api's
//! handle to the machine's one build service, which pe-app implements (its `Builder`) over pe-logic. pe-api never
//! links the compiler or the runtime.
//!
//! - One build at a time per machine, on the service's thread: the replica's attesting builds first, then API builds,
//!   first in, first out within each. A queued API build whose deadline passed leaves the queue unbuilt; a started
//!   one finishes into the cache, so a retry answers at once.
//! - One cache by V (the archive's hash), shared by `code_check`, the `code` op and the build thread.
//! - Every `build` here is an author's build: the service applies the author's margins (15 s, 512 MiB) and refuses
//!   with [`BuildRefused::Margin`], which names the margin, never `compile`.

use std::time::Instant;

use pe_core::Hash;
use pe_seams::world_api::{Diagnostic, DiagnosticKind, Diagnostics, Severity};
use pe_sim::ComponentDesc;

/// The machine's build service, as pe-api calls it.
pub trait Builds: Send + Sync {
    /// Build and validate a source archive (logic.md 4.1a) as its author's machine. Blocking, on an API worker
    /// thread, never the simulation thread; `deadline` bounds the wait in the queue.
    fn build(&self, archive: &[u8], deadline: Instant) -> Result<Built, BuildRefused>;

    /// The `order` lines (logic.md 3.5) for committing `built`, replacing the script `replaces` if it's a new version
    /// of one: the writes another script's can hide and the changes to the world's order, from what this machine's
    /// runner computed its order from (`inputs`), counting objects in `snap` (the dry run's). With them, what its calls
    /// of other scripts' methods would come to (logic.md 3.8): one that is an [`Severity::Error`] refuses the commit.
    /// None by default (a port with no runner).
    fn order_notes(
        &self,
        _built: &Built,
        _replaces: Option<[u8; 32]>,
        _inputs: &pe_seams::replica::OrderInputs,
        _snap: &pe_world::WorldSnapshot,
    ) -> Vec<Diagnostic> {
        Vec::new()
    }

    /// The scripts of `inputs` that use script `asset` (logic.md 3.8), each with whether it names its components: that one
    /// stops without it, and one that only calls its methods goes on. None by default (a port with no runner).
    fn uses(&self, _asset: [u8; 32], _inputs: &pe_seams::replica::OrderInputs) -> Vec<([u8; 32], bool)> {
        Vec::new()
    }
}

/// A build that passed.
#[derive(Clone, Debug, PartialEq)]
pub struct Built {
    /// The metered bytes' hash, `Script::module_hash()`: exactly `CommitScript.author_module`.
    pub module: Hash,
    pub toolchain: Hash,
    /// As `CommitScript` carries it.
    pub sdk: Hash,
    /// The component types it declares, under V's ids.
    pub components: Vec<ComponentDesc>,
    /// The per-player modes they declare (logic.md 7.4), which the commit's `Register` carries beside them.
    pub modes: Vec<pe_world::per_player::Declared>,
    /// It is a local script (logic.md 7.5): each player's own machine runs it for that player. The build decides, by
    /// what the code uses.
    pub local: bool,
    pub systems: Vec<String>,
    pub warnings: Vec<Diagnostic>,
    /// The build itself at the pinned job count (logic.md 6.2b), never the time in the queue.
    pub build_ms: u32,
    /// The most memory the build's processes used together (logic.md 6.2a item 5); `None` where it isn't known, and then
    /// no memory margin applies.
    pub peak_bytes: Option<u64>,
}

/// One of the author's margins (rulings Q4 (b) and M1's memory cap).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Margin {
    /// Over 15 s; `measured` in ms.
    Time,
    /// Over 512 MiB; `measured` in bytes.
    Memory,
}

/// A build that didn't pass, or didn't run.
#[derive(Clone, Debug, PartialEq)]
pub enum BuildRefused {
    /// rustc's diagnostics, or pe-logic's kinds. From pe-logic's `BuildError::Rustc` (@iter-bench),
    /// one `Diagnostic` per message: `level` `error` to `Error`, `warning` to `Warning`, `note`/`help` to `Note`;
    /// `code` as is; the first primary span's `file` (crate-relative, `src/lib.rs`), `line` and `column`. An internal
    /// compiler error, or any build that fails for a reason of this machine's (`Local`), is `Unavailable`, never
    /// the author's error.
    Failed(Vec<Diagnostic>),
    /// Built, but past an author's margin.
    Margin { which: Margin, measured: u64 },
    /// The deadline passed in the queue.
    Timeout,
    /// The service can't build here now.
    Unavailable(String),
}

/// The M1 source form, one file, as an archive (logic.md 4.1a): `src/lib.rs`.
pub fn archive_of(source: &str) -> Result<Vec<u8>, String> {
    pe_world::script::pack_source(&[("src/lib.rs", source.as_bytes())]).map_err(|e| format!("{e:?}"))
}

/// A margin refusal as one diagnostic that names it.
pub fn margin_diagnostic(which: Margin, measured: u64) -> Diagnostic {
    let message = match which {
        Margin::Time => format!(
            "The build took {:.1} s, over the author's 15 s margin: every machine must build it too. Make the \
             script smaller or simpler.",
            measured as f64 / 1000.0
        ),
        Margin::Memory => format!(
            "The build used {} MiB, over the author's 512 MiB margin: every machine must build it too. Make the \
             script smaller or simpler.",
            measured >> 20
        ),
    };
    Diagnostic {
        kind: DiagnosticKind::Margin,
        severity: Severity::Error,
        message,
        file: None,
        line: None,
        column: None,
        code: None,
    }
}

/// The note on a local script's build (logic.md 7.5): its author may not know that what the code uses made it one.
pub fn local_note(b: &Built) -> Option<Diagnostic> {
    b.local.then(|| Diagnostic {
        kind: DiagnosticKind::Local,
        severity: Severity::Note,
        message: "This script is local: it uses local_user, elapsed_s, published or a Frame system, so each player's \
                  own machine runs it, for that player only, and it can write only that player's own values. It is \
                  current from its commit's own frame; nobody attests it."
            .into(),
        file: None,
        line: None,
        column: None,
        code: None,
    })
}

/// A passed build as `code_check` answers it.
pub fn diagnostics_of(b: &Built) -> Diagnostics {
    Diagnostics {
        ok: true,
        diagnostics: b.warnings.iter().cloned().chain(local_note(b)).collect(),
        module: Some(b.module.to_string()),
        systems: b.systems.clone(),
        // The version's tag and marks are the engine's bookkeeping, never a component an agent writes (api.md 4.3).
        components: b
            .components
            .iter()
            .map(|d| d.name().to_string())
            .filter(|n| n != pe_world::script::TAG_NAME && !pe_world::script::is_kept_for_it(n))
            .collect(),
        build_ms: Some(b.build_ms),
    }
}

/// A failed build as `code_check` answers it.
pub fn refusal_diagnostics(diagnostics: Vec<Diagnostic>) -> Diagnostics {
    Diagnostics { ok: false, diagnostics, module: None, systems: vec![], components: vec![], build_ms: None }
}
