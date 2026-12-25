//! The player's local settings store (AV1 voice first; agreed with @gnosarium-ux).
//!
//! One store per running app, shared by the dash (`MenuHost::setting` / `set_setting`), the voice thread and, later,
//! the agent's settings tools. Settings are local: never sent, never shown to anyone else. Every key has a type, a
//! default and a range; an unknown key reads `None` and a write of the
//! wrong type or out of range is refused, so an agent's mistake is an error message, not a broken setting.
//!
//! Readers on a real-time path (the voice thread) watch [`Settings::generation`], which bumps on every change,
//! and copy what they need into their own atomics; only the store's users off the audio callback take its lock.
//! The store persists to `settings.txt` in the per-user data folder, one `key = value` line each, written whole
//! through a temporary file on every change.

use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// A setting's value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SettingValue {
    Bool(bool),
    Int(i64),
    Text(String),
}

impl fmt::Display for SettingValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bool(b) => write!(f, "{b}"),
            Self::Int(i) => write!(f, "{i}"),
            Self::Text(t) => write!(f, "{t:?}"),
        }
    }
}

/// Why a write was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SetError {
    UnknownKey(String),
    WrongType {
        key: String,
        expected: &'static str,
    },
    OutOfRange {
        key: String,
        min: i64,
        max: i64,
    },
    /// The value was set in memory, but the file could not be written.
    Save(String),
}

impl fmt::Display for SetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownKey(k) => write!(f, "no setting {k:?}"),
            Self::WrongType { key, expected } => write!(f, "{key} takes {expected}"),
            Self::OutOfRange { key, min, max } => write!(f, "{key} takes {min} to {max}"),
            Self::Save(e) => write!(f, "set, but not saved: {e}"),
        }
    }
}

impl std::error::Error for SetError {}

#[derive(Clone, Copy)]
enum Kind {
    Bool(bool),
    Int { default: i64, min: i64, max: i64 },
    Text,
}

/// The fixed keys. Per-player keys (`voice.player.<member key hex>.volume` and `.muted`) and `media.player.<key>.hidden`
/// ([`hidden_key`]) are matched separately.
const KEYS: &[(&str, Kind)] = &[
    // The dash's mic switch (dash D). On by default: the world mic is open (Q14), voices on (Q34).
    ("voice.mic", Kind::Bool(true)),
    // Voice activation (ruling C6). Push-to-talk (`Capture::set_push_to_talk`) gets its key once a binding sends the
    // held state to the voice thread; until then the key is unknown, so it can't silence the mic for good.
    // The voice bus, in percent.
    ("voice.volume", Kind::Int { default: 100, min: 0, max: 200 }),
    // The world's sounds (world-model.md 3.2 `Sound`: the home's dawn ambience among them), in percent: this player's
    // own level, never the world's mute.
    ("sound.volume", Kind::Int { default: 100, min: 0, max: 200 }),
    // The game's own sounds, off and on (crate::launch): the volume is kept while they are off.
    (crate::launch::SOUND_ON, Kind::Bool(true)),
    // How the game starts (crate::launch), read at the next start: whether an AI agent on this PC may connect, and the
    // VR program's OpenXR manifest; empty means the PC's own default.
    (crate::launch::AGENTS, Kind::Bool(crate::launch::AGENTS_BY_DEFAULT)),
    (crate::launch::RUNTIME, Kind::Text),
    // Players' shaders are drawn (crate::player_shaders).
    (crate::player_shaders::SHOWN, Kind::Bool(true)),
    // The player opened the menu in the window once, so it no longer says how.
    (crate::launch::MENU_KNOWN, Kind::Bool(false)),
    // "Let other players find me": the standing connections to friends (crate::standing).
    (crate::standing::FIND_ME, Kind::Bool(true)),
    // "Ask my router to open the port" (crate::router); only while the one above is on.
    (crate::router::ASK, Kind::Bool(true)),
    // Microphone gain before the encoder, in dB.
    ("voice.mic_gain_db", Kind::Int { default: 0, min: -20, max: 20 }),
    // Automatic gain control on the mic: a quiet speaker is brought up to a common level, a loud one down.
    ("voice.auto_gain", Kind::Bool(true)),
    ("voice.noise_suppression", Kind::Bool(true)),
    // Exact device names (cpal's); empty means the system default.
    ("voice.input_device", Kind::Text),
    ("voice.output_device", Kind::Text),
    // The in-game keyboard's language, by its two letters (pe-render's `keyboard`); empty is English.
    ("keyboard.language", Kind::Text),
];
const PLAYER_VOLUME: Kind = Kind::Int { default: 100, min: 0, max: 200 };
const PLAYER_MUTED: Kind = Kind::Bool(false);

fn kind(key: &str) -> Option<Kind> {
    if let Some(&(_, k)) = KEYS.iter().find(|(name, _)| *name == key) {
        return Some(k);
    }
    if hidden_member(key).is_some() {
        return Some(PLAYER_MUTED);
    }
    let rest = key.strip_prefix("voice.player.")?;
    let (member, field) = rest.split_once('.')?;
    if member.len() != 64 || !member.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()) {
        return None;
    }
    match field {
        "volume" => Some(PLAYER_VOLUME),
        "muted" => Some(PLAYER_MUTED),
        _ => None,
    }
}

fn default(kind: Kind) -> SettingValue {
    match kind {
        Kind::Bool(b) => SettingValue::Bool(b),
        Kind::Int { default, .. } => SettingValue::Int(default),
        Kind::Text => SettingValue::Text(String::new()),
    }
}

/// The per-player key for `member` (a member key, `MemberKey`'s 32 bytes) and `field` (`volume` or `muted`).
pub fn player_key(member: &[u8; 32], field: &str) -> String {
    let mut key = String::from("voice.player.");
    for b in member {
        key.push_str(&format!("{b:02x}"));
    }
    key.push('.');
    key.push_str(field);
    key
}

/// The key that hides `member`'s pictures, sounds and files from this player (crate::hidden).
pub fn hidden_key(member: &[u8; 32]) -> String {
    let hex: String = member.iter().map(|b| format!("{b:02x}")).collect();
    format!("media.player.{hex}.hidden")
}

/// The member a [`hidden_key`] is of.
pub fn hidden_member(key: &str) -> Option<[u8; 32]> {
    let hex = key.strip_prefix("media.player.")?.strip_suffix(".hidden")?;
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()) {
        return None;
    }
    let mut member = [0; 32];
    for (i, b) in member.iter_mut().enumerate() {
        *b = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(member)
}

struct Inner {
    values: Mutex<BTreeMap<String, SettingValue>>,
    generation: AtomicU64,
    path: Option<PathBuf>,
}

/// The shared store. Cloning shares it.
#[derive(Clone)]
pub struct Settings(Arc<Inner>);

impl Settings {
    /// A store that is never saved (tests, headless runs).
    pub fn in_memory() -> Self {
        Self(Arc::new(Inner { values: Mutex::default(), generation: AtomicU64::new(0), path: None }))
    }

    /// The store saved at `path`, read from it if it exists. Lines that name an unknown key, or hold a value of the
    /// wrong type or out of range, are skipped and returned, so a file edited by hand never stops the app.
    pub fn load(path: &Path) -> io::Result<(Self, Vec<String>)> {
        let mut values = BTreeMap::new();
        let mut skipped = Vec::new();
        match std::fs::read_to_string(path) {
            Ok(text) => {
                for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
                    match parse_line(line) {
                        Some((key, value)) if check(&key, &value).is_ok() => {
                            values.insert(key, value);
                        }
                        _ => skipped.push(line.to_owned()),
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let inner = Inner { values: Mutex::new(values), generation: AtomicU64::new(0), path: Some(path.into()) };
        Ok((Self(Arc::new(inner)), skipped))
    }

    /// The value of `key`, or its default; `None` for an unknown key.
    pub fn get(&self, key: &str) -> Option<SettingValue> {
        let kind = kind(key)?;
        let values = self.0.values.lock().unwrap_or_else(|e| e.into_inner());
        Some(values.get(key).cloned().unwrap_or_else(|| default(kind)))
    }

    pub fn get_bool(&self, key: &str) -> Option<bool> {
        match self.get(key)? {
            SettingValue::Bool(b) => Some(b),
            _ => None,
        }
    }

    pub fn get_int(&self, key: &str) -> Option<i64> {
        match self.get(key)? {
            SettingValue::Int(i) => Some(i),
            _ => None,
        }
    }

    /// Sets `key`, bumps the generation and saves the file. A value equal to the default is stored as no entry.
    pub fn set(&self, key: &str, value: SettingValue) -> Result<(), SetError> {
        let kind = check(key, &value)?;
        let text = {
            let mut values = self.0.values.lock().unwrap_or_else(|e| e.into_inner());
            if value == default(kind) {
                values.remove(key);
            } else {
                values.insert(key.to_owned(), value);
            }
            self.0.generation.fetch_add(1, Ordering::Release);
            self.0.path.as_ref().map(|_| render(&values))
        };
        if let (Some(path), Some(text)) = (&self.0.path, text) {
            save(path, &text).map_err(|e| SetError::Save(e.to_string()))?;
        }
        Ok(())
    }

    /// Bumps on every change; a reader copies what it needs when this differs from the value it last saw.
    pub fn generation(&self) -> u64 {
        self.0.generation.load(Ordering::Acquire)
    }

    /// The keys set away from their defaults, in order.
    pub fn changed(&self) -> Vec<(String, SettingValue)> {
        let values = self.0.values.lock().unwrap_or_else(|e| e.into_inner());
        values.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
    }
}

fn check(key: &str, value: &SettingValue) -> Result<Kind, SetError> {
    let kind = kind(key).ok_or_else(|| SetError::UnknownKey(key.to_owned()))?;
    match (kind, value) {
        (Kind::Bool(_), SettingValue::Bool(_)) | (Kind::Text, SettingValue::Text(_)) => Ok(kind),
        (Kind::Int { min, max, .. }, SettingValue::Int(i)) if (min..=max).contains(i) => Ok(kind),
        (Kind::Int { min, max, .. }, SettingValue::Int(_)) => Err(SetError::OutOfRange { key: key.into(), min, max }),
        (k, _) => Err(SetError::WrongType {
            key: key.into(),
            expected: match k {
                Kind::Bool(_) => "true or false",
                Kind::Int { .. } => "a whole number",
                Kind::Text => "text",
            },
        }),
    }
}

fn parse_line(line: &str) -> Option<(String, SettingValue)> {
    let (key, value) = line.split_once('=')?;
    let (key, value) = (key.trim(), value.trim());
    let value = match value {
        "true" => SettingValue::Bool(true),
        "false" => SettingValue::Bool(false),
        v if v.starts_with('"') => SettingValue::Text(unquote(v)?),
        v => SettingValue::Int(v.parse().ok()?),
    };
    Some((key.to_owned(), value))
}

/// Reads back what `{:?}` wrote for a string: quotes, with `\"`, `\\`, `\n`, `\r`, `\t` and `\u{..}` escapes.
fn unquote(v: &str) -> Option<String> {
    let inner = v.strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::new();
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next()? {
            '"' => out.push('"'),
            '\\' => out.push('\\'),
            '\'' => out.push('\''),
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            '0' => out.push('\0'),
            'u' => {
                if chars.next()? != '{' {
                    return None;
                }
                let hex: String = chars.by_ref().take_while(|&c| c != '}').collect();
                out.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
            }
            _ => return None,
        }
    }
    Some(out)
}

fn render(values: &BTreeMap<String, SettingValue>) -> String {
    let mut text =
        String::from("# Primordial Engine settings: local to this player, never sent. Written by the app.\n");
    for (k, v) in values {
        text.push_str(&format!("{k} = {v}\n"));
    }
    text
}

fn save(path: &Path, text: &str) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("txt.tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)
}

/// Where the settings file lives: beside the identity seed, in the per-user data folder (net.rs).
pub fn default_settings_path() -> io::Result<PathBuf> {
    let identity = crate::net::default_identity_path()?;
    Ok(identity.with_file_name("settings.txt"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALICE: [u8; 32] = [0xab; 32];

    #[test]
    fn defaults_read_back_and_unknown_keys_are_none() {
        let s = Settings::in_memory();
        assert_eq!(s.get_bool("voice.mic"), Some(true));
        assert_eq!(s.get_int("voice.volume"), Some(100));
        assert_eq!(s.get(&player_key(&ALICE, "volume")), Some(SettingValue::Int(100)));
        assert_eq!(s.get(&player_key(&ALICE, "muted")), Some(SettingValue::Bool(false)));
        assert_eq!(s.get("voice.nope"), None);
        assert_eq!(s.get("voice.player.ab.volume"), None, "not a member key");
        assert_eq!(hidden_member(&hidden_key(&[0xab; 32])), Some([0xab; 32]));
        assert_eq!(s.get_bool(&hidden_key(&[0xab; 32])), Some(false));
        assert_eq!(s.get("media.player.ab.hidden"), None, "not a member key");
        assert_eq!(s.get(&player_key(&ALICE, "volume").to_uppercase()), None);
    }

    #[test]
    fn writes_are_checked() {
        let s = Settings::in_memory();
        assert!(s.set("voice.volume", SettingValue::Int(150)).is_ok());
        assert_eq!(s.get_int("voice.volume"), Some(150));
        assert_eq!(
            s.set("voice.volume", SettingValue::Int(201)),
            Err(SetError::OutOfRange { key: "voice.volume".into(), min: 0, max: 200 })
        );
        assert!(matches!(s.set("voice.mic", SettingValue::Int(1)), Err(SetError::WrongType { .. })));
        assert!(matches!(s.set("voice.unknown", SettingValue::Bool(true)), Err(SetError::UnknownKey(_))));
        // Push-to-talk has no key until a binding drives it: on, it would silence the mic for good.
        assert!(matches!(s.set("voice.push_to_talk", SettingValue::Bool(true)), Err(SetError::UnknownKey(_))));
        assert_eq!(s.get("voice.push_to_talk"), None);
        assert_eq!(s.get_int("voice.volume"), Some(150), "a refused write changes nothing");
    }

    #[test]
    fn the_generation_bumps_on_every_change() {
        let s = Settings::in_memory();
        let g = s.generation();
        s.set(&player_key(&ALICE, "muted"), SettingValue::Bool(true)).unwrap();
        assert_eq!(s.generation(), g + 1);
        let _ = s.set("voice.volume", SettingValue::Int(-1));
        assert_eq!(s.generation(), g + 1, "a refused write doesn't bump it");
    }

    #[test]
    fn the_file_round_trips_and_bad_lines_are_skipped() {
        let dir = std::env::temp_dir().join(format!("pe-settings-test-{}", std::process::id()));
        let path = dir.join("settings.txt");
        let _ = std::fs::remove_dir_all(&dir);
        {
            let (s, skipped) = Settings::load(&path).unwrap();
            assert!(skipped.is_empty());
            s.set("voice.volume", SettingValue::Int(40)).unwrap();
            s.set("voice.mic", SettingValue::Bool(false)).unwrap();
            s.set("voice.input_device", SettingValue::Text("Mic \"Array\" \\ 2".into())).unwrap();
            s.set(&player_key(&ALICE, "volume"), SettingValue::Int(70)).unwrap();
            // Back to the default: no line.
            s.set(&player_key(&ALICE, "volume"), SettingValue::Int(100)).unwrap();
        }
        let mut text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("voice.player"), "{text}");
        text.push_str("voice.volume2 = 3\nvoice.mic_gain_db = 99\ngarbage\n");
        std::fs::write(&path, text).unwrap();
        let (s, skipped) = Settings::load(&path).unwrap();
        assert_eq!(s.get_int("voice.volume"), Some(40));
        assert_eq!(s.get_bool("voice.mic"), Some(false));
        assert_eq!(s.get("voice.input_device"), Some(SettingValue::Text("Mic \"Array\" \\ 2".into())));
        assert_eq!(skipped, ["voice.volume2 = 3", "voice.mic_gain_db = 99", "garbage"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
