//! Scripts may only use their own files (logic.md 6.2b): what a script's source may contain, decided from its text alone,
//! before any compiler starts.
//!
//! [`check`] is a list of what is allowed, not of what isn't. It reads each file as rustc's lexer does (comments,
//! strings, raw strings, characters and lifetimes, raw names), so spacing, comments and strings neither hide a use nor
//! cause a refusal, and it refuses whatever it and rustc could read differently. Then:
//! - **attributes** are those of [`ATTRIBUTES`] and [`INNER_ATTRIBUTES`], written out where they are used: `#` is always
//!   followed by `[` or `![` and one of those names, never by something a macro puts there;
//! - **macros** are those of [`MACROS`], pe-sdk's ([`SDK_MACROS`]) and the ones the script defines, called by their
//!   own name, never by one a macro was given or a `use ... as` made;
//! - **a script's own macros** take fragments by kind, but no `tt`, and define no further macro: a loose token could
//!   become part of an attribute or a macro's name after it was checked;
//! - **`include!`, `include_str!` and `include_bytes!`** take the plain name of a file of the script, and those words
//!   appear nowhere else;
//! - **the names of the macros that read this machine's variables** (`env!`, `option_env!`) or hold assembly, and pe-sdk's
//!   internal ones, appear nowhere at all, so nothing can bring one in under another name;
//! - **nothing keeps anything from one object to the next** ([`KEEPING`], 4.1b), and nothing reaches more than one row:
//!   what does is among pe-sdk's internal names;
//! - **`mod name;`** names a file of the script, where the compiler looks for it, and `mod name { ... }` is lower case;
//! - **a file's first line** starts with `#!` only as `#![`;
//! - **a line** has at most [`MAX_LINE`] characters;
//! - **`extern`** is only `extern crate` for the standard crates.
//!
//! That our compiler's version refuses something is no reason to allow it here: the lists say what scripts need. It is the
//! same on every machine, since it depends on the archive's bytes only. A change to what it accepts bumps
//! [`crate::build::BUILD_SERVICE_VERSION`].

use std::collections::BTreeSet;

/// Why a script's source is refused, and where: the first place, by file and position.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotAllowed {
    /// The path in the archive, `src/lib.rs`.
    pub file: String,
    /// Line and column, from 1.
    pub line: u32,
    pub column: u32,
    pub why: String,
}

impl std::fmt::Display for NotAllowed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} line {}: {}", self.file, self.line, self.why)
    }
}

/// The attributes `#![...]` a script may use.
pub const INNER_ATTRIBUTES: &[&str] = &["allow", "deny", "doc", "expect", "forbid", "no_std", "warn"];

/// The attributes `#[...]` a script may use: the language's that only say something about the item they are on, and
/// pe-sdk's two field modes.
pub const ATTRIBUTES: &[&str] = &[
    "allow",
    "clippy",
    "cfg",
    "cold",
    "decoupled",
    "default",
    "deny",
    "deprecated",
    "derive",
    "desynchronized",
    "diagnostic",
    "doc",
    "expect",
    "forbid",
    "ignore",
    "inline",
    "macro_export",
    "macro_use",
    "must_use",
    "non_exhaustive",
    "repr",
    "rustfmt",
    "should_panic",
    "test",
    "track_caller",
    "warn",
];

/// The standard macros a script may call.
pub const MACROS: &[&str] = &[
    "assert",
    "assert_eq",
    "assert_ne",
    "cfg",
    "column",
    "compile_error",
    "concat",
    "dbg",
    "debug_assert",
    "debug_assert_eq",
    "debug_assert_ne",
    "eprint",
    "eprintln",
    "file",
    "format",
    "format_args",
    "line",
    "matches",
    "module_path",
    "panic",
    "print",
    "println",
    "stringify",
    "thread_local",
    "todo",
    "unimplemented",
    "unreachable",
    "vec",
    "write",
    "writeln",
];

/// pe-sdk's macros for scripts (its `__pe_...` ones are its own).
pub const SDK_MACROS: &[&str] = &["component", "link", "method", "methods_of", "script", "system"];

/// The words that bring in a file: only as `include!("name.rs")`, with a file of the script.
const INCLUDES: &[&str] = &["include", "include_bytes", "include_str"];

/// Words no script uses, whatever for: refused wherever they stand, so no macro or `use ... as` can bring one in under
/// another name. So is every name that starts with [`SDK_OWN`]. `atomic` and `wasm32` are here for [`KEEPING`].
const WORDS: &[&str] = &["asm", "atomic", "env", "global_asm", "macro", "naked_asm", "option_env", "wasm32"];

/// Of [`WORDS`], those with which a script could keep something from one object to the next (logic.md 4.1b).
///
/// Safe code can change a `static` only if its type is `Sync` and changes through a shared reference: in `core` that is
/// what `core::sync::atomic` holds, whose types' names are refused too. The others are in `std`, which a script can't link (pe-sdk has the panic handler).
/// `alloc` alone finds no allocator. `core::arch::wasm32::memory_grow` tells how often it was asked.
/// **Look at `core` again for each when the toolchain's pin moves.**
const KEEPING: &[&str] = &["atomic", "wasm32"];

/// How the names of what pe-sdk keeps to itself start.
const SDK_OWN: &str = "__pe_";

/// The kinds of fragment a script's own macro may take: all but `tt`.
const FRAGMENTS: &[&str] = &[
    "block",
    "expr",
    "expr_2021",
    "ident",
    "item",
    "lifetime",
    "literal",
    "meta",
    "pat",
    "pat_param",
    "path",
    "stmt",
    "ty",
    "vis",
];

/// Names that can't be a macro's: after one, `!` is an operator (`return !(a)`).
const KEYWORDS: &[&str] = &[
    "Self", "abstract", "as", "async", "await", "become", "box", "break", "const", "continue", "crate", "do", "dyn",
    "else", "enum", "extern", "false", "final", "fn", "for", "gen", "if", "impl", "in", "let", "loop", "match", "mod",
    "move", "mut", "override", "priv", "pub", "ref", "return", "self", "static", "struct", "super", "trait", "true",
    "try", "type", "typeof", "unsafe", "unsized", "use", "virtual", "where", "while", "yield",
];

/// The most characters a line of a script may have. The compiler repeats the whole line in each message about it, so a
/// script on one line could make far more text than the script itself. The longest line of the engine's own is under 200.
pub const MAX_LINE: usize = 1_000;

/// The crates `extern crate` may name.
const CRATES: &[&str] = &["alloc", "core", "pe_sdk", "std"];

/// Checks every file of a script (an archive's, as `source_files` gives them).
pub fn check(files: &[(&str, &[u8])]) -> Result<(), NotAllowed> {
    let mut lexed = Vec::new();
    for (path, body) in files {
        let at = |line, column, why: String| NotAllowed { file: (*path).into(), line, column, why };
        let text = std::str::from_utf8(body).map_err(|_| at(1, 1, "the file isn't UTF-8".into()))?;
        for (n, line) in text.split('\n').enumerate() {
            if line.len() > MAX_LINE && line.chars().count() > MAX_LINE {
                let why = format!("a line has at most {MAX_LINE} characters; break this one up");
                return Err(at(n as u32 + 1, MAX_LINE as u32 + 1, why));
            }
        }
        let tokens = lex(text).map_err(|e| at(e.line, e.column, e.why))?;
        let pairs = pair(&tokens).map_err(|(k, why)| at(tokens[k].line, tokens[k].column, why))?;
        lexed.push((*path, tokens, pairs));
    }
    let paths: BTreeSet<&str> = files.iter().map(|(p, _)| *p).collect();
    let (mut own, mut included) = (BTreeSet::new(), BTreeSet::new());
    for (path, t, _) in &lexed {
        for k in 0..t.len() {
            if let (Some(w), Some(Kind::Plain(file))) = (word(t, k), t.get(k + 3).map(|t| &t.kind))
                && INCLUDES.contains(&w)
            {
                included.insert(beside(path, file));
            }
            if let (Some("macro_rules"), true, Some(name)) = (word(t, k), is(t, k + 1, b'!'), word(t, k + 2)) {
                own.insert(name);
            }
        }
    }
    for (path, tokens, pairs) in &lexed {
        let file = File { path, t: tokens, pairs, own: &own, included: included.contains(*path), paths: &paths };
        file.check().map_err(|(k, why)| {
            let t = &tokens[k.min(tokens.len() - 1)];
            NotAllowed { file: (*path).into(), line: t.line, column: t.column, why }
        })?;
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Kind<'a> {
    /// A name; `raw`: written `r#name`.
    Word {
        name: &'a str,
        raw: bool,
    },
    Lifetime,
    /// A plain `"..."` with no prefix and no escape: its text.
    Plain(&'a str),
    /// Any other literal.
    Literal,
    /// One ASCII punctuation character.
    Punct(u8),
}

#[derive(Clone, Debug)]
struct Token<'a> {
    kind: Kind<'a>,
    line: u32,
    column: u32,
}

struct LexError {
    line: u32,
    column: u32,
    why: String,
}

fn word<'a>(t: &[Token<'a>], k: usize) -> Option<&'a str> {
    match t.get(k)?.kind {
        Kind::Word { name, .. } => Some(name),
        _ => None,
    }
}

fn is(t: &[Token], k: usize, c: u8) -> bool {
    t.get(k).is_some_and(|t| t.kind == Kind::Punct(c))
}

/// The path of `file` named from the file at `path`.
fn beside(path: &str, file: &str) -> String {
    format!("{}/{file}", path.rsplit_once('/').map_or("", |(folder, _)| folder))
}

fn opens(t: &[Token], k: usize) -> bool {
    is(t, k, b'(') || is(t, k, b'[') || is(t, k, b'{')
}

/// The matching delimiter of each delimiter (its own index for any other token).
fn pair(t: &[Token]) -> Result<Vec<usize>, (usize, String)> {
    let mut pairs: Vec<usize> = (0..t.len()).collect();
    let mut open = Vec::new();
    for (k, tok) in t.iter().enumerate() {
        let Kind::Punct(c) = tok.kind else { continue };
        match c {
            b'(' | b'[' | b'{' => open.push((k, c)),
            b')' | b']' | b'}' => {
                let want = match c {
                    b')' => b'(',
                    b']' => b'[',
                    _ => b'{',
                };
                match open.pop() {
                    Some((o, had)) if had == want => (pairs[o], pairs[k]) = (k, o),
                    _ => return Err((k, format!("`{}` closes nothing that is open", c as char))),
                }
            }
            _ => {}
        }
    }
    match open.pop() {
        Some((k, c)) => Err((k, format!("`{}` is never closed", c as char))),
        None => Ok(pairs),
    }
}

struct File<'a> {
    path: &'a str,
    t: &'a [Token<'a>],
    pairs: &'a [usize],
    /// The macros the script defines, in any of its files.
    own: &'a BTreeSet<&'a str>,
    /// Whether an `include!` of the script names it: its modules' files are then looked for beside it.
    included: bool,
    /// The script's files.
    paths: &'a BTreeSet<&'a str>,
}

type Refusal = Result<(), (usize, String)>;

fn no(k: usize, why: impl Into<String>) -> Refusal {
    Err((k, why.into()))
}

impl File<'_> {
    fn check(&self) -> Refusal {
        // Where the script's own macros are defined: the only place for a `$`.
        let mut defined = 0;
        // The `mod name { ... }` blocks around `k`: where each ends, and its name.
        let mut inside: Vec<(usize, &str)> = Vec::new();
        for k in 0..self.t.len() {
            while inside.last().is_some_and(|(end, _)| *end < k) {
                inside.pop();
            }
            match &self.t[k].kind {
                Kind::Word { name, raw } => {
                    if *name == "macro_rules" {
                        if k < defined {
                            return no(k, "a macro may not define another macro");
                        }
                        defined = self.definition(k)?;
                    }
                    self.word(k, name, *raw)?;
                    if *name == "mod" && !raw {
                        self.module(k, &inside, k < defined)?;
                        if let (true, Some(m)) = (is(self.t, k + 2, b'{'), word(self.t, k + 1)) {
                            inside.push((self.pairs[k + 2], m));
                        }
                    }
                }
                Kind::Punct(b'#') => self.attribute(k)?,
                Kind::Punct(b'$') if k >= defined => return no(k, "`$` belongs in a macro's own definition"),
                // In a macro's body, `!` after an optional piece could end up behind any name.
                Kind::Punct(b'!') if k < defined && opens(self.t, k + 1) && self.after_repetition(k) => {
                    return no(k, "write a macro's name right before its `!`");
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn after_repetition(&self, k: usize) -> bool {
        let closes = |k: usize| is(self.t, k, b')');
        k > 0 && (closes(k - 1) || (k > 1 && b"?*+".iter().any(|&c| is(self.t, k - 1, c)) && closes(k - 2)))
    }

    fn is_macro_name(&self, name: &str) -> bool {
        MACROS.contains(&name) || SDK_MACROS.contains(&name) || self.own.contains(&name)
    }

    fn word(&self, k: usize, name: &str, raw: bool) -> Refusal {
        let t = self.t;
        if INCLUDES.contains(&name) {
            return self.include(k, name);
        }
        if KEEPING.contains(&name) || name.starts_with("Atomic") {
            return no(
                k,
                format!(
                    "`{name}` isn't available to scripts: a script keeps nothing from one object to the next; keep it in a \
                     component's field"
                ),
            );
        }
        if WORDS.contains(&name) || name.starts_with(SDK_OWN) {
            return no(k, format!("`{name}` isn't available to scripts, as a name either; choose another"));
        }
        let keyword = !raw && KEYWORDS.contains(&name);
        // `a != b` is the one other use of `!` after a name.
        if is(t, k + 1, b'!') && !is(t, k + 2, b'=') {
            // A fragment's name may be a keyword: `$type!(...)`.
            if k > 0 && is(t, k - 1, b'$') {
                return no(k, "a macro is called by its own name, not one another macro was given");
            }
            if !keyword && name != "macro_rules" && !self.is_macro_name(name) {
                return no(k, format!("the macro `{name}!` isn't available to scripts"));
            }
        }
        if !keyword {
            return Ok(());
        }
        match name {
            "as" => match word(t, k + 1) {
                Some(to) if self.is_macro_name(to) => no(k + 1, format!("`{to}` is a macro's name; choose another")),
                _ => Ok(()),
            },
            "extern" => match (word(t, k + 1), word(t, k + 2)) {
                (Some("crate"), Some(c)) if CRATES.contains(&c) => Ok(()),
                _ => no(k, "`extern` isn't available to scripts, but for `extern crate alloc`, `core` or `std`"),
            },
            _ => Ok(()),
        }
    }

    /// `#` at `k`: `#[name ...]` or `#![name ...]`, the name allowed.
    fn attribute(&self, k: usize) -> Refusal {
        let open = if is(self.t, k + 1, b'!') { k + 2 } else { k + 1 };
        if !is(self.t, open, b'[') {
            return no(k, "`#` starts an attribute, `#[...]`, and nothing else");
        }
        let list = if open == k + 1 { ATTRIBUTES } else { INNER_ATTRIBUTES };
        match word(self.t, open + 1) {
            Some(name) if list.contains(&name) => Ok(()),
            Some(name) => no(open + 1, format!("the attribute `{name}` isn't available to scripts")),
            None => no(open, "an attribute's name is written out, not put there by a macro"),
        }
    }

    /// `mod` at `k`: `mod name { ... }`, or `mod name;` with its file in the script, where the compiler looks: in this
    /// file's folder of modules, and in it the folder of each `mod` block of `inside`.
    fn module(&self, k: usize, inside: &[(usize, &str)], in_macro: bool) -> Refusal {
        let Some(name) = word(self.t, k + 1) else {
            return no(k, "a module's name is written out, not put there by a macro");
        };
        if is(self.t, k + 2, b'{') {
            // Its folder's name, if a module inside it has a file, which a macro may put there. Lower case as in an
            // archive's paths: Windows would find that file under another case, and Linux wouldn't.
            return if pe_world::script::path_ok(&format!("src/{name}/a.rs")) {
                Ok(())
            } else {
                no(k + 1, format!("`{name}` can't be a module's name; use lower-case letters, digits and `_`"))
            };
        }
        if !is(self.t, k + 2, b';') {
            return no(k, "a module is `mod name { ... }` or `mod name;`");
        }
        if in_macro {
            return no(k, "a macro may not bring in a module's file");
        }
        let (folder, file) = self.path.rsplit_once('/').unwrap_or(("", self.path));
        let mut from = folder.to_string();
        if !matches!(file, "lib.rs" | "mod.rs") && !self.included {
            from = format!("{folder}/{}", file.strip_suffix(".rs").unwrap_or(file));
        }
        for (_, block) in inside {
            from.push('/');
            from.push_str(block);
        }
        let (file, in_folder) = (format!("{from}/{name}.rs"), format!("{from}/{name}/mod.rs"));
        if self.paths.contains(file.as_str()) || self.paths.contains(in_folder.as_str()) {
            Ok(())
        } else {
            no(k + 1, format!("the script has no file {file} for this module"))
        }
    }

    /// One of [`INCLUDES`] at `k`: `name!("file.rs")`, the file one of the script's, named from this file's folder.
    fn include(&self, k: usize, name: &str) -> Refusal {
        let t = self.t;
        let form = || no(k, format!("`{name}` is only for the script's own files: {name}!(\"file.rs\")"));
        if !is(t, k + 1, b'!') || !opens(t, k + 2) {
            return form();
        }
        let Some(Kind::Plain(file)) = t.get(k + 3).map(|t| &t.kind) else { return form() };
        let end = if is(t, k + 4, b',') { k + 5 } else { k + 4 };
        if self.pairs[k + 2] != end {
            return form();
        }
        let path = beside(self.path, file);
        // An archive's paths are lower-case names and `/` only, so a match is the script's file and nothing else.
        if self.paths.contains(path.as_str()) {
            Ok(())
        } else {
            no(
                k + 3,
                format!("the script has no file {file:?} beside {}; a script may only use its own files", self.path),
            )
        }
    }

    /// `macro_rules` at `k`: a definition whose matchers take no `tt`. Returns the index after it.
    fn definition(&self, k: usize) -> Result<usize, (usize, String)> {
        let t = self.t;
        let form = |at: usize| (at, "a macro is defined as `macro_rules! name { (...) => { ... } }`".to_string());
        if !is(t, k + 1, b'!') || word(t, k + 2).is_none() || !opens(t, k + 3) {
            return Err(form(k));
        }
        let (mut at, end) = (k + 4, self.pairs[k + 3]);
        while at < end {
            if !opens(t, at) {
                return Err(form(at));
            }
            let close = self.pairs[at];
            self.matcher(at + 1, close)?;
            let body = close + 3;
            if !is(t, close + 1, b'=') || !is(t, close + 2, b'>') || !opens(t, body) || body >= end {
                return Err(form(close));
            }
            self.body(body + 1, self.pairs[body])?;
            at = self.pairs[body] + 1;
            if at < end {
                if !is(t, at, b';') {
                    return Err(form(at));
                }
                at += 1;
            }
        }
        Ok(end + 1)
    }

    fn matcher(&self, from: usize, to: usize) -> Refusal {
        for k in (from..to).filter(|&k| is(self.t, k, b'$')) {
            if is(self.t, k + 1, b'(') || word(self.t, k + 1) == Some("crate") {
                continue;
            }
            if word(self.t, k + 1).is_none() || !is(self.t, k + 2, b':') {
                return no(k, "a macro's fragment is `$name:kind`");
            }
            match word(self.t, k + 3) {
                Some(kind) if FRAGMENTS.contains(&kind) => {}
                Some("tt") => {
                    return no(k + 3, "a script's macro takes no `tt`; use `expr`, `ident`, `ty` or another kind");
                }
                _ => return no(k, "a macro's fragment is `$name:kind`, with one of the language's kinds"),
            }
        }
        Ok(())
    }

    fn body(&self, from: usize, to: usize) -> Refusal {
        for k in (from..to).filter(|&k| is(self.t, k, b'$')) {
            if !is(self.t, k + 1, b'(') && word(self.t, k + 1).is_none() {
                return no(k, "in a macro's body, `$` is followed by a fragment's name or `(...)`");
            }
        }
        Ok(())
    }
}

/// rustc's tokens (edition 2024), comments and spaces dropped. Whatever this and rustc could read differently, or
/// rustc reads only after an error, is refused: a name outside ASCII, an unknown literal prefix or suffix, a quote that
/// is neither a character nor a lifetime.
fn lex(text: &str) -> Result<Vec<Token<'_>>, LexError> {
    let body = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut l = Lexer { s: body, b: body.as_bytes(), at: 0, placed: 0, line: 1, column: 1 };
    // rustc drops a first line that starts `#!`, unless a `[` follows, and it looks for that `[` past some comments and not
    // others. Right after the `#!`, there is nothing to look past.
    if body.starts_with("#!") && !body.starts_with("#![") {
        return Err(l.error(0, "a script doesn't start with `#!`, but for `#![`"));
    }
    let mut out: Vec<Token> = Vec::new();
    loop {
        l.skip()?;
        let start = l.at;
        let Some(c) = l.peek(0) else { return Ok(out) };
        let (line, column) = l.place(start);
        let kind = match c {
            _ if starts_name(c) => l.name()?,
            b'0'..=b'9' => l.number()?,
            b'"' => {
                l.at += 1;
                l.string(start)?
            }
            b'\'' => l.quote(start)?,
            b'!' | b'#'..=b'&' | b'('..=b'/' | b':'..=b'@' | b'[' | b']' | b'^' | b'{'..=b'~' => {
                if out.is_empty() && l.b[start..].starts_with(b"---") {
                    return Err(l.error(start, "a script doesn't start with `---`"));
                }
                l.at += 1;
                Kind::Punct(c)
            }
            _ => return Err(l.error(start, "only plain ASCII is allowed outside strings and comments")),
        };
        out.push(Token { kind, line, column });
    }
}

struct Lexer<'a> {
    s: &'a str,
    b: &'a [u8],
    at: usize,
    /// The last place asked for, and its line and column: counted on from there, so a long line costs no more than a
    /// short one.
    placed: usize,
    line: u32,
    column: u32,
}

fn starts_name(c: u8) -> bool {
    c.is_ascii_alphabetic() || c == b'_'
}

fn in_name(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

impl<'a> Lexer<'a> {
    fn peek(&self, n: usize) -> Option<u8> {
        self.b.get(self.at + n).copied()
    }

    /// The line and column (in characters) of `at`, never before the last place asked for.
    fn place(&mut self, at: usize) -> (u32, u32) {
        for &c in &self.b[self.placed..at] {
            match c {
                b'\n' => (self.line, self.column) = (self.line + 1, 1),
                // The rest of a character that has begun.
                0x80..=0xbf => {}
                _ => self.column += 1,
            }
        }
        self.placed = at;
        (self.line, self.column)
    }

    fn error(&mut self, at: usize, why: &str) -> LexError {
        let (line, column) = self.place(at);
        LexError { line, column, why: why.into() }
    }

    /// Spaces and comments; block comments nest.
    fn skip(&mut self) -> Result<(), LexError> {
        loop {
            match (self.peek(0), self.peek(1)) {
                (Some(b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c), _) => self.at += 1,
                (Some(b'/'), Some(b'/')) => {
                    let rest = &self.b[self.at..];
                    self.at += rest.iter().position(|&c| c == b'\n').unwrap_or(rest.len());
                }
                (Some(b'/'), Some(b'*')) => {
                    let start = self.at;
                    let mut depth = 0;
                    loop {
                        match (self.peek(0), self.peek(1)) {
                            (Some(b'/'), Some(b'*')) => {
                                depth += 1;
                                self.at += 2;
                            }
                            (Some(b'*'), Some(b'/')) => {
                                depth -= 1;
                                self.at += 2;
                                if depth == 0 {
                                    break;
                                }
                            }
                            (Some(_), _) => self.at += 1,
                            (None, _) => return Err(self.error(start, "a comment is never closed")),
                        }
                    }
                }
                _ => return Ok(()),
            }
        }
    }

    fn take_name(&mut self) -> &'a str {
        let from = self.at;
        while self.peek(0).is_some_and(in_name) {
            self.at += 1;
        }
        &self.s[from..self.at]
    }

    /// A name, a raw name, or a literal with a prefix (`b"`, `br#"`, `c"`, `cr"`, `r"`, `b'`).
    fn name(&mut self) -> Result<Kind<'a>, LexError> {
        let start = self.at;
        let name = self.take_name();
        match self.peek(0) {
            Some(b'"') if matches!(name, "b" | "c") => {
                self.at += 1;
                self.string(start).map(|_| Kind::Literal)
            }
            Some(b'\'') if name == "b" => match self.quote(start)? {
                Kind::Literal => Ok(Kind::Literal),
                _ => Err(self.error(start, "a quote here is neither a character nor a lifetime")),
            },
            Some(b'"' | b'#') if matches!(name, "r" | "br" | "cr") => {
                let hashes = self.b[self.at..].iter().take_while(|&&c| c == b'#').count();
                match self.peek(hashes) {
                    Some(b'"') if hashes <= 255 => {
                        self.at += hashes + 1;
                        self.raw_string(start, hashes)
                    }
                    Some(c) if name == "r" && hashes == 1 && starts_name(c) => {
                        self.at += 1;
                        let name = self.take_name();
                        if matches!(self.peek(0), Some(b'"' | b'\'' | b'#')) {
                            return Err(self.error(start, "put a space after this name"));
                        }
                        Ok(Kind::Word { name, raw: true })
                    }
                    _ => Err(self.error(start, "a raw string or a raw name was expected here")),
                }
            }
            Some(b'"' | b'\'' | b'#') => Err(self.error(start, "put a space after this name")),
            _ => Ok(Kind::Word { name, raw: false }),
        }
    }

    /// Digits with whatever letters follow them. A fraction is lexed as a second number, which changes nothing here.
    fn number(&mut self) -> Result<Kind<'a>, LexError> {
        let start = self.at;
        let n = self.take_name();
        // `1e+r"..."`: rustc takes the `r` as the number's suffix.
        if n.ends_with(['e', 'E']) && matches!(self.peek(0), Some(b'+' | b'-')) && self.peek(1).is_some_and(starts_name)
        {
            return Err(self.error(start, "put spaces around this sign"));
        }
        Ok(Kind::Literal)
    }

    /// After a literal's end: rustc would take a name there as the literal's suffix.
    fn ended(&mut self, start: usize, kind: Kind<'a>) -> Result<Kind<'a>, LexError> {
        match self.peek(0) {
            Some(c) if starts_name(c) || !c.is_ascii() => Err(self.error(start, "put a space after this literal")),
            _ => Ok(kind),
        }
    }

    /// The rest of a string after its opening quote.
    fn string(&mut self, start: usize) -> Result<Kind<'a>, LexError> {
        let (from, mut escaped) = (self.at, false);
        loop {
            match self.peek(0) {
                Some(b'"') => break,
                Some(b'\\') => {
                    escaped = true;
                    self.at += 2;
                }
                Some(_) => self.at += 1,
                None => return Err(self.error(start, "a string is never closed")),
            }
        }
        let text = self.s.get(from..self.at).filter(|_| !escaped);
        self.at += 1;
        self.ended(start, text.map_or(Kind::Literal, Kind::Plain))
    }

    fn raw_string(&mut self, start: usize, hashes: usize) -> Result<Kind<'a>, LexError> {
        loop {
            match self.peek(0) {
                Some(b'"') => {
                    self.at += 1;
                    if self.b[self.at..].iter().take(hashes).filter(|&&c| c == b'#').count() == hashes {
                        self.at += hashes;
                        return self.ended(start, Kind::Literal);
                    }
                }
                Some(_) => self.at += 1,
                None => return Err(self.error(start, "a string is never closed")),
            }
        }
    }

    /// At a `'`: a character (`'a'`, `'\n'`, `'\u{e9}'`) or a lifetime.
    fn quote(&mut self, start: usize) -> Result<Kind<'a>, LexError> {
        self.at += 1;
        let rest = &self.s[self.at..];
        let bad = "a quote here is neither a character nor a lifetime";
        let length = if let Some(escape) = rest.strip_prefix('\\') {
            let hex = |s: &str| !s.is_empty() && s.bytes().all(|c| c.is_ascii_hexdigit() || c == b'_');
            match escape.as_bytes().first() {
                Some(b'n' | b'r' | b't' | b'\\' | b'0' | b'\'' | b'"') => 2,
                Some(b'x') if escape.get(1..3).is_some_and(hex) => 4,
                Some(b'u') => match escape.strip_prefix("u{").and_then(|s| s.split_once('}')) {
                    Some((digits, _)) if hex(digits) => 4 + digits.len(),
                    _ => return Err(self.error(start, bad)),
                },
                _ => return Err(self.error(start, bad)),
            }
        } else {
            match rest.chars().next() {
                Some(c) if !matches!(c, '\'' | '\n' | '\r' | '\t') && rest[c.len_utf8()..].starts_with('\'') => {
                    c.len_utf8()
                }
                Some(c) if c.is_ascii() && starts_name(c as u8) => {
                    self.take_name();
                    return match self.peek(0) {
                        Some(b'\'' | b'#') => Err(self.error(start, bad)),
                        Some(c) if !c.is_ascii() => Err(self.error(start, bad)),
                        _ => Ok(Kind::Lifetime),
                    };
                }
                _ => return Err(self.error(start, bad)),
            }
        };
        if !rest[length..].starts_with('\'') {
            return Err(self.error(start, bad));
        }
        self.at += length + 1;
        self.ended(start, Kind::Literal)
    }
}
