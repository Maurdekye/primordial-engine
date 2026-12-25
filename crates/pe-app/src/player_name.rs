//! This machine's player name, found without asking (A1; the user, 2026-12-01: "your name will be automatically derived
//! from your steam profile name (then your os account name if its not available, then your computer's name after that)").
//!
//! - **Read at each start, never kept**, so it follows a rename.
//! - **Steam's name without its SDK or the network:** `config/loginusers.vdf` in Steam's own folder lists the accounts
//!   that signed in on this machine, each with its profile name (`PersonaName`). The one marked `MostRecent` is used,
//!   else the one with the newest `timestamp` (Steam doesn't always write the mark). `AccountName`, beside it, is the
//!   login name and is never read.
//! - **Names are other people's text:** control, direction-changing and invisible characters are dropped, runs of
//!   spaces become one, and at most [`MAX_CHARS`] characters are kept. A source left with nothing falls to the next.
//! - **Other players see it** (the user, 2026-12-21): each session puts it on this player's body
//!   (`Input::SetName`, world-model.md 8.2). A page shows it with a short code after it only when another player in the
//!   present domain has the same one ("Ann (3fa2)"; eight digits if those four are the same too), and shows [`crate::leave::player`]'s key form without a name. The code
//!   is worked out here, for display, so there is nothing to agree on. Someone who has left keeps the name last seen, and so do
//!   the recent players and the friends of earlier runs ([`remember`]). A name is a label: every act on a player goes by its key.
//! - **Logs hold no names, only keys:** an account name is often a person's real one, and logs are shared. Every line the
//!   game makes names a player by key ("Player 3fa2c1d0"), and [`dress`] puts the names in where a line is drawn,
//!   after it was logged. The log says where this player's own name came from ([`Source`]), and [`Found`] prints none.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use pe_seams::MemberKey;

/// The longest name kept, in characters: Steam's own limit.
pub const MAX_CHARS: usize = 32;
/// The largest accounts file read; Steam's is a few hundred bytes an account.
const MAX_FILE: u64 = 1 << 20;

/// Where a name came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Steam,
    Account,
    Computer,
}

impl Source {
    /// For the log.
    pub fn label(self) -> &'static str {
        match self {
            Source::Steam => "the Steam profile",
            Source::Account => "the system account",
            Source::Computer => "the computer's name",
        }
    }
}

/// A name and where it came from.
#[derive(Clone, PartialEq, Eq)]
pub struct Found {
    pub name: String,
    pub source: Source,
}

impl std::fmt::Debug for Found {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Found").field("source", &self.source).finish_non_exhaustive()
    }
}

/// This machine's player name, or `None` when no source has one.
pub fn find() -> Option<Found> {
    let steam = steam_folders().iter().find_map(|d| steam_name(d));
    choose(steam, account(), computer())
}

/// The first source with a usable name, in the user's order.
fn choose(steam: Option<String>, account: Option<String>, computer: Option<String>) -> Option<Found> {
    [(steam, Source::Steam), (account, Source::Account), (computer, Source::Computer)]
        .into_iter()
        .find_map(|(n, source)| Some(Found { name: clean(&n?)?, source }))
}

/// `raw` as a name others may read (module doc), if anything is left of it.
pub(crate) fn clean(raw: &str) -> Option<String> {
    tidy(raw, MAX_CHARS)
}

/// The most accents on one letter: no language's writing needs more.
const MAX_ACCENTS: usize = 3;

/// Other people's text in one line of at most `most` characters, without those that draw nothing or turn the writing
/// direction (module doc), if anything is left of it.
pub(crate) fn tidy(raw: &str, most: usize) -> Option<String> {
    // Unicode's Default_Ignorable_Code_Point characters, and two kinds more that draw nothing.
    let hidden = |c: char| {
        matches!(c, '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}'..='\u{1160}' | '\u{17b4}'..='\u{17b5}'
            | '\u{180b}'..='\u{180f}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}'
            | '\u{3164}' | '\u{fe00}'..='\u{fe0f}' | '\u{feff}' | '\u{ffa0}' | '\u{fff0}'..='\u{fff8}'
            | '\u{1bca0}'..='\u{1bca3}' | '\u{1d173}'..='\u{1d17a}' | '\u{e0000}'..='\u{e0fff}')
            // The blank Braille pattern, and the annotation marks.
            || matches!(c, '\u{2800}' | '\u{fff9}'..='\u{fffb}')
    };
    // Accents that stand on the letter before them. More than a few on one letter would run across the lines above.
    let accent = |c: char| {
        matches!(c, '\u{300}'..='\u{36f}' | '\u{483}'..='\u{489}' | '\u{1ab0}'..='\u{1aff}' | '\u{1dc0}'..='\u{1dff}'
            | '\u{20d0}'..='\u{20ff}' | '\u{fe20}'..='\u{fe2f}')
    };
    let mut stacked = 0;
    let low = |c: &char| {
        stacked = if accent(*c) { stacked + 1 } else { 0 };
        stacked <= MAX_ACCENTS
    };
    let kept = raw.chars().filter(|&c| c.is_whitespace() || !(c.is_control() || hidden(c)));
    let shown: String = kept.filter(low).collect();
    let spaced = shown.split_whitespace().collect::<Vec<_>>().join(" ");
    let name: String = spaced.chars().take(most).collect();
    let name = name.trim_end();
    (!name.is_empty()).then(|| name.to_string())
}

/// The profile name of the account last signed in to the Steam in `folder`, if its accounts file has one.
fn steam_name(folder: &Path) -> Option<String> {
    let path = folder.join("config").join("loginusers.vdf");
    if std::fs::metadata(&path).ok()?.len() > MAX_FILE {
        return None;
    }
    newest_persona(&String::from_utf8_lossy(&std::fs::read(path).ok()?))
}

/// A piece of Valve's text format: a quoted or bare word, or a brace.
#[derive(Debug, PartialEq)]
enum Token {
    Word(String),
    Open,
    Close,
}

fn tokens(text: &str) -> Vec<Token> {
    let mut out = Vec::new();
    let mut it = text.trim_start_matches('\u{feff}').chars().peekable();
    while let Some(c) = it.next() {
        match c {
            c if c.is_whitespace() => {}
            '{' => out.push(Token::Open),
            '}' => out.push(Token::Close),
            '/' if it.peek() == Some(&'/') => {
                it.by_ref().find(|&c| c == '\n');
            }
            '"' => {
                let mut w = String::new();
                loop {
                    match it.next() {
                        // A file cut off inside a word: the word isn't whole, so it isn't one.
                        None => return out,
                        Some('"') => break,
                        Some('\\') => match it.next() {
                            Some('n') => w.push('\n'),
                            Some('t') => w.push('\t'),
                            Some(c) => w.push(c),
                            None => return out,
                        },
                        Some(c) => w.push(c),
                    }
                }
                out.push(Token::Word(w));
            }
            c => {
                let mut w = String::from(c);
                while let Some(c) = it.next_if(|c| !c.is_whitespace() && !matches!(c, '{' | '}' | '"')) {
                    w.push(c);
                }
                out.push(Token::Word(w));
            }
        }
    }
    out
}

/// The `PersonaName` of the account marked `MostRecent`, else of the one with the newest `timestamp`; an account without
/// a usable name doesn't count, nor does one the file doesn't finish. Keys are matched without regard to case.
fn newest_persona(text: &str) -> Option<String> {
    let mut best: Option<((bool, u64), String)> = None;
    let (mut depth, mut key) = (0u32, None::<String>);
    let (mut name, mut recent, mut at) = (None::<String>, false, 0u64);
    for t in tokens(text) {
        match t {
            Token::Open => {
                depth += 1;
                key = None;
                (name, recent, at) = (None, false, 0);
            }
            Token::Close => {
                // "users" is the first level, each account the second.
                if depth == 2
                    && let Some(n) = name.take()
                    && clean(&n).is_some()
                    && best.as_ref().is_none_or(|(b, _)| (recent, at) > *b)
                {
                    best = Some(((recent, at), n));
                }
                depth = depth.saturating_sub(1);
                key = None;
            }
            Token::Word(w) => match key.take() {
                None => key = Some(w),
                Some(k) if depth == 2 => match k.to_ascii_lowercase().as_str() {
                    "personaname" => name = Some(w),
                    "mostrecent" => recent = w == "1",
                    "timestamp" => at = w.parse().unwrap_or(0),
                    _ => {}
                },
                Some(_) => {}
            },
        }
    }
    best.map(|(_, n)| n)
}

/// The name this run gives its player's body ([`set_mine`]).
static MINE: OnceLock<String> = OnceLock::new();

/// Use `name` for this run's player.
pub fn set_mine(name: String) {
    let _ = MINE.set(name);
}

/// This run's player name, if one was found.
pub fn mine() -> Option<&'static str> {
    MINE.get().map(String::as_str)
}

/// The players' names as this machine shows them.
#[derive(Default)]
struct Names {
    /// The present domain's players with a name.
    here: BTreeMap<MemberKey, String>,
    /// Every name seen in this run, the newest for each key.
    seen: BTreeMap<MemberKey, String>,
    /// The other players in the present domain, near or far.
    others: Vec<MemberKey>,
}

static NAMES: Mutex<Names> = Mutex::new(Names { here: BTreeMap::new(), seen: BTreeMap::new(), others: Vec::new() });

/// The names a session's world holds now, empty for a player without one: `present`, the domain this machine is in, whose players
/// tell two alike apart. Its world may hold only those near this one (regions): the rest is in [`set_others`].
pub fn note<'a>(names: impl IntoIterator<Item = (MemberKey, &'a str)>, present: bool) {
    NAMES.lock().unwrap_or_else(|e| e.into_inner()).note(names, present);
}

/// The other players in the present domain, near or far.
pub fn set_others(others: Vec<MemberKey>) {
    NAMES.lock().unwrap_or_else(|e| e.into_inner()).others = others;
}

/// The other players in the present domain, near or far, as of the last half second.
pub fn others() -> Vec<MemberKey> {
    NAMES.lock().unwrap_or_else(|e| e.into_inner()).others.clone()
}

/// How a page names player `who` (module doc), or `None` for one whose name this run hasn't seen. For the API; a line about to
/// be drawn goes through [`dress`].
pub fn known(who: MemberKey) -> Option<String> {
    NAMES.lock().unwrap_or_else(|e| e.into_inner()).shown(who)
}

/// The name `who` goes by, as this run last saw it, without a code; `None` for one it hasn't seen.
pub fn seen(who: MemberKey) -> Option<String> {
    NAMES.lock().unwrap_or_else(|e| e.into_inner()).seen.get(&who).cloned()
}

/// The names kept from earlier runs, for players this one hasn't seen yet (crate::recent, crate::friends).
pub fn remember(kept: impl IntoIterator<Item = (MemberKey, String)>) {
    let mut n = NAMES.lock().unwrap_or_else(|e| e.into_inner());
    for (key, name) in kept {
        n.seen.entry(key).or_insert(name);
    }
}

/// `line` as a player reads it: each player named by key in it ("Player 3fa2c1d0", or "player …" mid-sentence) by the name
/// it goes by, where this run has seen one. For text about to be drawn, never for a log.
pub fn dress(line: &str) -> String {
    NAMES.lock().unwrap_or_else(|e| e.into_inner()).dress(line)
}

/// `spec` with every row's and line's players by name ([`dress`]).
pub fn dress_list(mut spec: pe_render::page_list::ListSpec) -> pe_render::page_list::ListSpec {
    for r in spec.sections.iter_mut().flat_map(|s| &mut s.rows) {
        (r.text, r.detail) = (dress(&r.text), dress(&r.detail));
    }
    for l in &mut spec.lines {
        *l = dress(l);
    }
    spec
}

/// The key form at the start of `text`, if it is one: its first eight hex digits' bytes.
fn key_form(text: &str) -> Option<[u8; 4]> {
    let hex = text.strip_prefix("Player ").or_else(|| text.strip_prefix("player "))?.as_bytes();
    let ends = hex.get(8).is_none_or(|c| !c.is_ascii_alphanumeric());
    let digit = |i: usize| hex.get(i).filter(|c| !c.is_ascii_uppercase()).and_then(|c| char::from(*c).to_digit(16));
    let mut out = [0u8; 4];
    for (i, b) in out.iter_mut().enumerate() {
        *b = (digit(2 * i)? * 16 + digit(2 * i + 1)?) as u8;
    }
    ends.then_some(out)
}

/// How long a key form is: "Player " and eight digits.
const KEY_FORM: usize = 15;

impl Names {
    /// One pass, so what a name says is never read as a key form.
    fn dress(&self, line: &str) -> String {
        let mut out = String::with_capacity(line.len());
        let (mut rest, mut inside) = (line, false);
        while let Some(c) = rest.chars().next() {
            let named = (!inside).then(|| key_form(rest)).flatten().and_then(|short| {
                let mut with = self.seen.keys().filter(|k| k.0[..4] == short);
                // Two keys with one short form: neither, rather than the wrong one.
                with.next().filter(|_| with.next().is_none()).and_then(|k| self.shown(*k))
            });
            match named {
                Some(n) => {
                    out.push_str(&n);
                    rest = &rest[KEY_FORM..];
                    inside = false;
                }
                None => {
                    out.push(c);
                    rest = &rest[c.len_utf8()..];
                    inside = c.is_alphanumeric();
                }
            }
        }
        out
    }

    fn note<'a>(&mut self, names: impl IntoIterator<Item = (MemberKey, &'a str)>, present: bool) {
        if present {
            self.here.clear();
        }
        let mut now = BTreeMap::<MemberKey, Option<String>>::new();
        for (k, raw) in names {
            // Another build may not have cleaned it.
            let name = clean(raw);
            let held = now.entry(k).or_default();
            *held = name.or(held.take());
        }
        for (k, name) in now {
            let Some(name) = name else {
                // Here without a name: it has taken it off, and isn't shown by it any more.
                if present {
                    self.seen.remove(&k);
                }
                continue;
            };
            if self.seen.get(&k) != Some(&name) {
                self.seen.insert(k, name.clone());
            }
            if present {
                self.here.insert(k, name);
            }
        }
        // Who is far away is here too, by the name last seen.
        if present {
            for k in &self.others {
                if let Some(name) = self.seen.get(k) {
                    self.here.entry(*k).or_insert_with(|| name.clone());
                }
            }
        }
    }

    fn shown(&self, who: MemberKey) -> Option<String> {
        let name = self.here.get(&who).or_else(|| self.seen.get(&who))?;
        let same = fold(name);
        // Two alike, or a name that reads as a key form or ends as with a code, so it can't pass for another player.
        let shared = key_form(&same).is_some()
            || ends_coded(&same)
            || self.here.iter().any(|(k, n)| *k != who && fold(n) == same);
        // Four digits can be matched by making keys until one fits, so two alike in them too show eight.
        let alike = |k: &MemberKey| *k != who && k.0[..2] == who.0[..2];
        let digits = if self.here.iter().any(|(k, n)| alike(k) && fold(n) == same) { 4 } else { 2 };
        let code: String = who.0[..digits].iter().map(|b| format!("{b:02x}")).collect();
        Some(if shared { format!("{name} ({code})") } else { name.clone() })
    }
}

/// Whether `name` ends as one shown with a code does: four or eight hex digits between brackets or other marks, "ann
/// (0101)".
fn ends_coded(name: &str) -> bool {
    let tight: Vec<char> = name.chars().filter(|c| !c.is_whitespace()).collect();
    let Some(last) = tight.iter().rposition(|c| c.is_alphanumeric()) else { return false };
    let Some(before) = tight[..last].iter().rposition(|c| !c.is_alphanumeric()) else { return false };
    let code = &tight[before + 1..=last];
    last + 1 < tight.len() && matches!(code.len(), 4 | 8) && code.iter().all(char::is_ascii_hexdigit)
}

/// `name` as two are compared: without regard to case or to full-width forms.
fn fold(name: &str) -> String {
    let narrow = |c: char| match c {
        '\u{ff01}'..='\u{ff5e}' => char::from_u32(c as u32 - 0xfee0).unwrap_or(c),
        c => c,
    };
    name.chars().map(narrow).flat_map(char::to_lowercase).collect()
}

fn env(key: &str) -> Option<String> {
    std::env::var_os(key).map(|v| v.to_string_lossy().into_owned())
}

/// Where Steam may be installed, likeliest first.
#[cfg(windows)]
fn steam_folders() -> Vec<PathBuf> {
    let usual = env("ProgramFiles(x86)").map(|p| Path::new(&p).join("Steam"));
    registry_steam_path().into_iter().chain(usual).collect()
}

#[cfg(target_os = "macos")]
fn steam_folders() -> Vec<PathBuf> {
    env("HOME").map(|h| Path::new(&h).join("Library/Application Support/Steam")).into_iter().collect()
}

#[cfg(not(any(windows, target_os = "macos")))]
fn steam_folders() -> Vec<PathBuf> {
    // The usual link and folder, then Flatpak's and Snap's.
    let places = [
        ".steam/steam",
        ".local/share/Steam",
        ".var/app/com.valvesoftware.Steam/.local/share/Steam",
        "snap/steam/common/.local/share/Steam",
    ];
    env("HOME").map_or_else(Vec::new, |h| places.iter().map(|p| Path::new(&h).join(p)).collect())
}

/// `HKEY_CURRENT_USER\Software\Valve\Steam`, `SteamPath`: where this user's Steam is, whichever drive it is on.
#[cfg(windows)]
fn registry_steam_path() -> Option<PathBuf> {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (sub_key, value) = (wide(r"Software\Valve\Steam"), wide("SteamPath"));
    let mut data = [0u16; 1024];
    let mut bytes = std::mem::size_of_val(&data) as u32;
    // SAFETY: both strings end with a zero, `data` is `bytes` long, and the call writes at most that many bytes.
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            sub_key.as_ptr(),
            value.as_ptr(),
            // Any type but a string is refused; the call then also ends it with a zero.
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            data.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    let len = data.iter().position(|&c| c == 0)?;
    (r == 0 && len > 0).then(|| PathBuf::from(String::from_utf16_lossy(&data[..len])))
}

/// The system account's name.
fn account() -> Option<String> {
    if cfg!(windows) { env("USERNAME") } else { env("USER").or_else(|| env("LOGNAME")) }
}

/// The computer's name.
#[cfg(not(unix))]
fn computer() -> Option<String> {
    env("COMPUTERNAME")
}

#[cfg(unix)]
fn computer() -> Option<String> {
    let mut buf = [0u8; 256];
    // SAFETY: `buf` is as long as said; the last byte is left out so the name always ends with a zero.
    let r = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len() - 1) };
    let len = buf.iter().position(|&b| b == 0)?;
    (r == 0).then(|| String::from_utf8_lossy(&buf[..len]).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account_block(id: u32, name: &str, rest: &str) -> String {
        format!("\t\"{id}\"\n\t{{\n\t\t\"AccountName\"\t\"login{id}\"\n\t\t\"PersonaName\"\t\"{name}\"\n{rest}\t}}\n")
    }

    fn file(blocks: &[String]) -> String {
        format!("\"users\"\n{{\n{}}}\n", blocks.concat())
    }

    #[test]
    fn the_account_marked_most_recent_wins_else_the_newest() {
        let old = account_block(1, "Older", "\t\t\"MostRecent\"\t\"1\"\n\t\t\"timestamp\"\t\"100\"\n");
        let new = account_block(2, "Newer", "\t\t\"MostRecent\"\t\"0\"\n\t\t\"timestamp\"\t\"200\"\n");
        assert_eq!(newest_persona(&file(&[old, new])).as_deref(), Some("Older"));
        // Steam doesn't always write the mark (seen on a real install, 12-21).
        let a = account_block(1, "First", "\t\t\"timestamp\"\t\"300\"\n");
        let b = account_block(2, "Second", "\t\t\"Timestamp\"\t\"200\"\n");
        assert_eq!(newest_persona(&file(&[a, b])).as_deref(), Some("First"));
    }

    #[test]
    fn escapes_and_braces_in_a_name_are_its_text() {
        let f = file(&[account_block(1, r#"a \"q\" } { \\ // b"#, "")]);
        assert_eq!(newest_persona(&f).as_deref(), Some(r#"a "q" } { \ // b"#));
    }

    #[test]
    fn a_broken_file_gives_no_name_and_the_login_name_is_never_used() {
        let whole = file(&[account_block(1, "Name", "\t\t\"timestamp\"\t\"1\"\n")]);
        let end = whole.find("\t}\n").unwrap();
        for cut in 0..=end {
            assert_eq!(newest_persona(&whole[..cut]), None, "cut at {cut}");
        }
        assert_eq!(newest_persona(&file(&[account_block(1, "", "")])), None);
        assert_eq!(newest_persona("}}}{\"PersonaName\" \"x\"}"), None);
        // An account whose name is empty doesn't hide an older one with a name.
        let blank = account_block(1, " ", "\t\t\"timestamp\"\t\"9\"\n");
        let named = account_block(2, "Named", "\t\t\"timestamp\"\t\"1\"\n");
        assert_eq!(newest_persona(&file(&[blank, named])).as_deref(), Some("Named"));
    }

    #[test]
    fn each_source_falls_to_the_next() {
        let s = |t: &str| Some(t.to_string());
        let got = |f: Option<Found>| f.map(|f| (f.name, f.source));
        assert_eq!(got(choose(s("St"), s("ac"), s("pc"))), Some(("St".into(), Source::Steam)));
        assert_eq!(got(choose(s("\u{200b} "), s("ac"), s("pc"))), Some(("ac".into(), Source::Account)));
        assert_eq!(got(choose(s("\u{3164}"), s("ac"), s("pc"))), Some(("ac".into(), Source::Account)), "a blank name");
        assert_eq!(got(choose(None, s(""), s("pc"))), Some(("pc".into(), Source::Computer)));
        assert_eq!(got(choose(None, None, None)), None);
    }

    #[test]
    fn a_name_is_shown_plainly_and_kept_short() {
        assert_eq!(clean("  a\t\n b  ").as_deref(), Some("a b"));
        // A direction override can't make a name read as another's, and a line can't be broken by one.
        let tower = |n| format!("e{}x", "\u{301}".repeat(n));
        assert_eq!(clean(&tower(90)), Some(tower(3)), "accents don't run across the lines above");
        assert_eq!(clean("ab\u{202e}cd\u{7}e\u{e0041}").as_deref(), Some("abcde"));
        assert_eq!(clean("Zoë 日本 🦊").as_deref(), Some("Zoë 日本 🦊"));
        assert_eq!(clean("❤\u{fe0f} Zoë").as_deref(), Some("❤ Zoë"), "an emoji loses only its style mark");
        assert_eq!(clean(&"é".repeat(40)).map(|n| n.chars().count()), Some(MAX_CHARS));
    }

    #[test]
    fn a_code_shows_only_while_two_players_here_share_a_name() {
        let key = |b: u8| MemberKey([b; 32]);
        let mut n = Names::default();
        n.note([(key(1), "Ann"), (key(2), "Bo")], true);
        assert_eq!(n.shown(key(1)).as_deref(), Some("Ann"));
        assert_eq!(n.shown(key(3)), None, "no name: the page shows its key form");
        n.note([(key(1), "Ann"), (key(2), "Bo"), (key(3), "ＡNN")], true);
        assert_eq!(n.shown(key(1)).as_deref(), Some("Ann (0101)"));
        assert_eq!(n.shown(key(3)).as_deref(), Some("ＡNN (0303)"));
        assert_eq!(n.shown(key(2)).as_deref(), Some("Bo"));
        // One leaves: the other's code goes. Who left keeps its name, told apart from the one still here.
        n.note([(key(1), "Ann"), (key(2), "Bo")], true);
        assert_eq!(n.shown(key(1)).as_deref(), Some("Ann"));
        assert_eq!(n.shown(key(3)).as_deref(), Some("ＡNN (0303)"));
        // A domain in the background tells names, not who is alike here.
        n.note([(key(4), "Bo")], false);
        assert_eq!(n.shown(key(2)).as_deref(), Some("Bo"));
        // Taken off while still here: not shown any more. A background domain doesn't say so.
        n.note([(key(1), "Ann"), (key(2), ""), (key(3), "Ann")], true);
        assert_eq!((n.shown(key(2)), n.shown(key(1)).as_deref()), (None, Some("Ann (0101)")));
        n.note([(key(1), "")], false);
        assert_eq!(n.shown(key(1)).as_deref(), Some("Ann (0101)"));
        // One made to look the same with a character that draws nothing.
        n.note([(key(1), "Ann"), (key(3), "Ann\u{fe0f}")], true);
        assert_eq!((n.shown(key(1)), n.shown(key(3))), (Some("Ann (0101)".into()), Some("Ann (0303)".into())));
        // One whose key was made to have the same four digits.
        let mut near = [1; 32];
        near[2..].fill(9);
        n.note([(key(1), "Ann"), (MemberKey(near), "Ann"), (key(3), "Ann")], true);
        assert_eq!(n.shown(key(1)).as_deref(), Some("Ann (01010101)"));
        assert_eq!(n.shown(MemberKey(near)).as_deref(), Some("Ann (01010909)"));
        assert_eq!(n.shown(key(3)).as_deref(), Some("Ann (0303)"));
        // A received name is cleaned again.
        n.note([(key(5), "ev\u{202e}il\n")], true);
        assert_eq!(n.shown(key(5)).as_deref(), Some("evil"));
    }

    /// Two players in one domain who share a name are told apart also while one of them is too far away to be in the world here.
    #[test]
    fn a_code_shows_also_when_one_of_two_alike_is_far_away() {
        let key = |b: u8| MemberKey([b; 32]);
        let mut n = Names { others: vec![key(1), key(3)], ..Names::default() };
        n.note([(key(1), "Ann")], true);
        assert_eq!(n.shown(key(1)).as_deref(), Some("Ann"), "the other's name isn't known yet");
        n.note([(key(3), "Ann")], true);
        assert_eq!([1, 3].map(|k| n.shown(key(k)).unwrap()), ["Ann (0101)", "Ann (0303)"]);
        n.others = vec![key(3)];
        n.note([(key(3), "Ann")], true);
        assert_eq!(n.shown(key(3)).as_deref(), Some("Ann"), "the other left");
    }

    /// A name can't pass for another player's coded name or key form: it always carries its own code.
    #[test]
    fn a_name_made_to_read_as_another_player_carries_its_own_code() {
        let key = MemberKey([9; 32]);
        let shown = |name: &str| {
            let mut n = Names::default();
            n.note([(key, name)], true);
            n.shown(key).unwrap()
        };
        for forged in [
            "Ann (0101)",
            "Ann (01FE)",
            "Ann(0101)",
            "Ann ( 0101 )",
            "Ann （０１０１）",
            "Ann [0101]",
            "Ann (01010101)",
            "Player 3fa2c1d0",
            "PLAYER 3fa2c1d0",
            "player 3FA2C1D0",
            "Ｐlayer 3fa2c1d0",
        ] {
            assert_eq!(shown(forged), format!("{forged} (0909)"));
        }
        for plain in
            ["Ann", "Ann 0101", "Ann0101!", "(Ann)", "(0101", "Ann (ghij)", "Ann (01)", "Ann (010101)", "!!!!!"]
        {
            assert_eq!(shown(plain), plain);
        }
    }

    #[test]
    fn a_line_by_key_is_drawn_with_names() {
        let key = |b: u8| MemberKey([b; 32]);
        let mut n = Names::default();
        n.note([(key(0x1a), "Ann"), (key(0x2b), "Player 3c3c3c3c"), (key(0x3c), "Bo")], true);
        let line = "Player 1a1a1a1a and player 3c3c3c3c are out of sync, player 99999999 isn't";
        assert_eq!(n.dress(line), "Ann and Bo are out of sync, player 99999999 isn't");
        assert_eq!(n.dress("Player 1a1a1a1a's link dropped · é"), "Ann's link dropped · é");
        // A name that reads as another's key form isn't read again, and carries its own code.
        assert_eq!(n.dress("player 2b2b2b2b"), "Player 3c3c3c3c (2b2b)");
        for plain in [
            "",
            "Player",
            "player 1a1a1a1",
            "Player 1a1a1a1a1",
            "xplayer 1a1a1a1a",
            "player é1a1a1a",
            "player 1A1A1A1A",
        ] {
            assert_eq!(n.dress(plain), plain);
        }
        // Lines the game really makes, so a change to their form is noticed here.
        let real = crate::leave::dropped(key(0x1a));
        assert!(n.dress(&real).starts_with("Ann's connection dropped"), "{real}");
    }

    /// The world takes every name this module makes: its rule refuses nothing [`clean`] lets through.
    #[test]
    fn the_world_takes_every_cleaned_name() {
        for c in (0..=u32::from(char::MAX)).filter_map(char::from_u32) {
            if let Some(n) = clean(&format!("a{c}b")) {
                assert!(pe_world::components::PlayerName::of(&n).is_some(), "{:04x}", c as u32);
            }
        }
        assert_eq!(MAX_CHARS, pe_world::components::PlayerName::MAX_CHARS);
    }

    #[test]
    fn a_found_name_isn_t_printed() {
        let f = Found { name: "Secret".into(), source: Source::Account };
        assert!(!format!("{f:?}").contains("Secret"));
    }

    #[test]
    fn the_accounts_file_is_read_from_steam_s_folder() {
        let dir = std::env::temp_dir().join(format!("pe-app-steam-{}", std::process::id()));
        assert_eq!(steam_name(&dir), None, "no Steam there");
        std::fs::create_dir_all(dir.join("config")).unwrap();
        std::fs::write(dir.join("config/loginusers.vdf"), file(&[account_block(1, "Ann", "")])).unwrap();
        assert_eq!(steam_name(&dir).as_deref(), Some("Ann"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
