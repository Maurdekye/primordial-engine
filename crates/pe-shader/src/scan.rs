//! The first look at a text, before naga reads it: its length, how long its statements are and how deep its brackets, the
//! names that are the engine's, the comments on the members of its structs, and where its functions' bodies are.

use std::collections::HashMap;
use std::ops::Range;

use crate::{Fault, MOST_DEEP};

/// The longest text, bytes: a script's (logic.md 4.1a).
pub const MAX_SOURCE: usize = 256 << 10;
/// The most signs a statement may have, commas aside. Each can nest what is in it, and naga follows that by calling itself.
const MOST_SIGNS: u32 = 20_000;

/// What WGSL takes for a space besides ASCII's: a name after one could pass for a part of the word before it.
const BLANKS: [char; 5] = ['\u{85}', '\u{200e}', '\u{200f}', '\u{2028}', '\u{2029}'];

/// Where WGSL ends a comment that starts with `//`. What follows is read as text again.
const LINE_ENDS: [char; 7] = ['\n', '\u{b}', '\u{c}', '\r', '\u{85}', '\u{2028}', '\u{2029}'];

/// What the first look found.
#[derive(Default)]
pub(crate) struct Scanned<'a> {
    /// There is a `struct Inputs`.
    pub inputs: bool,
    /// The comment before each member that has one, by the struct's name and its own. naga keeps them too, but counts
    /// only the members with a comment (30.0.1), so what comes after one without has another's.
    pub comments: HashMap<(&'a str, &'a str), Vec<String>>,
    /// What is between the brackets of each function.
    pub bodies: Vec<Range<usize>>,
    /// How often each word is there.
    pub words: HashMap<&'a str, u32>,
}

/// `text` with nothing in its functions. Every line and column stays where it is.
pub(crate) fn without_bodies(text: &str, bodies: &[Range<usize>]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut from = 0;
    for body in bodies {
        out.push_str(&text[from..body.start]);
        out.extend(text[body.clone()].bytes().map(|b| if b == b'\n' { '\n' } else { ' ' }));
        from = body.end;
    }
    out + &text[from..]
}

pub(crate) fn scan(text: &str) -> Result<Scanned<'_>, Fault> {
    let at = |i: usize, what: &str| Err(fault_at(text, i, what));
    if text.len() > MAX_SOURCE {
        return at(0, "the text is longer than 256 KiB");
    }
    let b = text.as_bytes();
    // Letters beyond ASCII too: no byte of theirs is a sign.
    let is_word = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || !c.is_ascii();
    let (mut i, mut signs, mut open) = (0, 0u32, 0u32);
    // The last two words, the struct that this is in, and the comments since its last member.
    let (mut statement, mut before, mut last, mut within) = (0, "", "", None);
    let (mut comments, mut out) = (Vec::new(), Scanned::default());
    // How many curly brackets are open, whether the next one starts a function's body, and where the one it is in began.
    let (mut curly, mut function, mut body) = (0u32, false, None);
    while i < b.len() {
        if b[i..].starts_with(b"//") {
            let end = text[i..].find(LINE_ENDS).map_or(b.len(), |n| i + n);
            if within.is_some() && b[i..].starts_with(b"///") {
                comments.push(text[i..end].to_string());
            }
            i = end;
            continue;
        }
        if b[i..].starts_with(b"/*") {
            let Some(end) = after_comment(b, i) else { return at(i, "this comment has no end") };
            if within.is_some() && b[i..].starts_with(b"/**") {
                comments.push(text[i..end].to_string());
            }
            i = end;
            continue;
        }
        if is_word(b[i]) {
            let from = i;
            while i < b.len() && is_word(b[i]) {
                i += 1;
            }
            let word = &text[from..i];
            if let Some(k) = word.find(BLANKS) {
                return at(from + k, "there is an invisible sign here: use a plain space");
            }
            if word.starts_with("pe_") {
                return at(from, "names that start with pe_ are the engine's");
            }
            out.inputs |= last == "struct" && word == "Inputs";
            function |= curly == 0 && word == "fn";
            *out.words.entry(word).or_default() += 1;
            (before, last) = (last, word);
            continue;
        }
        match b[i] {
            0 => return at(i, "there is a zero byte here"),
            b';' | b'{' | b'}' => (signs, statement) = (0, i),
            c if c.is_ascii_punctuation() && c != b',' => signs += 1,
            _ => {}
        }
        match b[i] {
            b'{' if before == "struct" => (within, comments) = (Some(last), Vec::new()),
            b'}' => within = None,
            // Only a member's name has one after it in a struct.
            b':' if !comments.is_empty() => {
                if let Some(of) = within {
                    out.comments.insert((of, last), std::mem::take(&mut comments));
                }
            }
            _ => {}
        }
        match b[i] {
            b'{' => {
                if std::mem::take(&mut function) {
                    body = Some(i + 1);
                }
                curly += 1;
            }
            b'}' => {
                curly = curly.saturating_sub(1);
                if let Some(from) = body.take_if(|_| curly == 0) {
                    out.bodies.push(from..i);
                }
            }
            _ => {}
        }
        match b[i] {
            b'(' | b'[' | b'{' => open += 1,
            b')' | b']' | b'}' => open = open.saturating_sub(1),
            _ => {}
        }
        if signs > MOST_SIGNS {
            return at(statement, "this statement is too long: split it up");
        }
        if open > 2 * MOST_DEEP {
            return at(i, "the brackets are nested too deep");
        }
        i += 1;
    }
    // One without an end: what is wrong with it is said when the whole text is read.
    out.bodies.extend(body.map(|from| from..b.len()));
    Ok(out)
}

/// Where the comment that starts at `i` ends. One can be within another.
fn after_comment(b: &[u8], mut i: usize) -> Option<usize> {
    let mut deep = 0;
    while i < b.len() {
        if b[i..].starts_with(b"/*") {
            (deep, i) = (deep + 1, i + 2);
        } else if b[i..].starts_with(b"*/") {
            (deep, i) = (deep - 1, i + 2);
            if deep == 0 {
                return Some(i);
            }
        } else {
            i += 1;
        }
    }
    None
}

pub(crate) fn fault_at(text: &str, i: usize, what: &str) -> Fault {
    let before = &text.as_bytes()[..i.min(text.len())];
    let line = before.iter().filter(|c| **c == b'\n').count() as u32 + 1;
    let start = before.iter().rposition(|c| *c == b'\n').map_or(0, |k| k + 1);
    Fault { line, column: (before.len() - start) as u32 + 1, what: what.into() }
}

/// How deep a finished text may lead naga: brackets, and signs that follow each other within one. naga writes brackets
/// around each sum, so what it wrote has a few for each of the [`MOST_DEEP`] levels.
const MOST_TANGLED: u32 = 512;

/// Whether reading the finished `text` would lead naga deeper than any that [`crate::finish`] writes, or it has a comment,
/// where naga writes none. The renderer's thread for these texts has the stack for all that pass (pe-render's
/// tests/custom.rs).
pub fn tangled(text: &str) -> bool {
    if text.contains("//") || text.contains("/*") {
        return true;
    }
    // How many signs follow each other in each bracket that is open, and all of them, with the brackets.
    let (mut open, mut all) = (vec![0u32], 0u32);
    for (i, c) in text.bytes().enumerate() {
        match c {
            b'(' | b'[' | b'{' => {
                open.push(0);
                all += 1;
            }
            b')' | b']' | b'}' => {
                all -= open.pop().unwrap_or(0);
                let Some(within) = open.last_mut() else { return true };
                all -= 1;
                // What comes after a block is on its own, but an `else` is within the `if` before it. After another
                // bracket the same thing goes on.
                if c == b'}' && text[i + 1..].trim_start().starts_with("else") {
                    *within += 1;
                    all += 1;
                } else if c == b'}' {
                    all -= std::mem::take(within);
                }
            }
            b',' | b';' => all -= open.last_mut().map_or(0, std::mem::take),
            _ if c.is_ascii_punctuation() && c != b'_' => {
                all += 1;
                open.last_mut().into_iter().for_each(|n| *n += 1);
            }
            _ => {}
        }
        if all > MOST_TANGLED {
            return true;
        }
    }
    false
}
