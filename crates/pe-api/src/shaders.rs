//! The shader port (api.md 7.2): pe-api's handle to the program that reads players' shaders, which pe-app implements over
//! pe-shader. pe-api never reads a shader's text itself, and never the game: only that program, in its sandbox.

use pe_core::Hash;
use pe_seams::world_api::{Diagnostic, DiagnosticKind, Severity};

/// The machine's reader of shaders, as pe-api calls it.
pub trait Shaders: Send + Sync {
    /// Reads `text`, for a shader named `name`: its block, the text with the list of its inputs, as a commit carries it
    /// (pe-world's `shader::Shader`). Blocking, on an API worker thread: well under a second, 10 s at most.
    fn read(&self, name: &str, text: &str) -> Result<Vec<u8>, ShaderRefused>;

    /// The block of a commit that was submitted from here. Until a stranger's shader is limited in what it may do to a
    /// machine, one is drawn only where its text was given.
    fn committed(&self, _block: &[u8]) {}

    /// How a shader is written, for an agent that has never seen one; `None` where none can be read.
    fn guide(&self) -> Option<String> {
        None
    }

    /// Why this machine doesn't draw the shader of this version now, in a sentence; `None` if it does.
    fn not_drawn(&self, _version: &Hash) -> Option<String> {
        None
    }
}

/// A text that wasn't read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShaderRefused {
    /// What is wrong with it and where, from 1; 0 for the text as a whole.
    Text { line: u32, column: u32, what: String },
    /// Nothing could be read here now, which says nothing about the text.
    Unavailable(String),
}

/// A fault in a text, as a `compile` refusal names it.
pub fn diagnostic(line: u32, column: u32, what: String) -> Diagnostic {
    Diagnostic {
        kind: DiagnosticKind::Shader,
        severity: Severity::Error,
        message: what,
        file: None,
        line: (line > 0).then_some(line),
        column: (line > 0).then_some(column),
        code: None,
    }
}
