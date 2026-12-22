//! My Domain's files (design domain-eng d1, 1.2; @coordinator-opus): the local home domain, kept in
//! `domains/home/` beside the identity file (the per-user data folder, app.md 4 step 2).
//!
//! - **`content.bin`**: the home's content (pe-world's `content::Content`), the player's own objects. The first run
//!   finds none and writes an empty home: the player chooses what goes in it, from the built-ins that ship with the
//!   game (crate::mydomain's Built-ins tab; the user's rulings, 11-28).
//! - **`domain.toml`**: the home's label and settings, a few `key = value` lines (strings quoted, `true`/`false`).
//!   Keys this build doesn't know are kept as they are, so an older build never drops a newer one's settings.
//! - **Saving is atomic and bounded** ("as long as it doesnt break the disk"): the new bytes go to a
//!   temporary file that is then renamed over `content.bin`, after the last [`KEEP`] saves move down one
//!   (`content.bin.1` is the newest older one). Nothing else is kept: the full history is the M3+ store's.
//! - **A damaged file never loses the home:** if `content.bin` doesn't decode, the newest older save that does is
//!   used, and the damaged file is kept beside it as `content.bin.damaged-<unix seconds>` for a person to look at.
//!   Only when nothing decodes does the home start over, empty.
//! - **A newer file isn't a damaged one** (release compatibility, A9): a home a later version saved doesn't open here,
//!   with a message that says so ([`newer`]), and nothing in its folder is written, renamed or replaced.
//! - **One writer at a time** ([`LOCK`]): a home session's saver holds `home.lock` (an OS file lock, so a crash
//!   releases it) while it runs, and a write away from home takes it for that write. A second pe-app instance with the
//!   same identity then can't save over the first: its home session runs unsaved and says so, and its writes are
//!   refused (@shader-reviewer's L4).
//! - **Swappable:** @fable-reviewer's git layout (M3+) replaces these files; nothing outside this module knows them.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use pe_world::content::{Content, ContentError, VERSION};
use pe_world::preset::courtyard::{COURT_FLOOR_Y, V0_2_0_TOP, court_y, courtyard, dawn_ambience};
use pe_world::preset::home::has_ground;

/// The settings key saying the home has been given the courtyard (v0.2.0), once.
pub(crate) const COURTYARD_KEY: &str = "courtyard";
/// How near the origin a courtyard's court floor must be to count as placed before the origin moved (it was exactly
/// 0 then; now it is 3.9 m below).
const OLD_COURT_TOLERANCE: f64 = 0.01;

/// The home's folder, relative to the per-user data folder.
pub const DIR: [&str; 2] = ["domains", "home"];
/// The content file.
pub const CONTENT: &str = "content.bin";
/// The settings file.
pub const SETTINGS: &str = "domain.toml";
/// How many older saves are kept beside the current one.
pub const KEEP: usize = 5;
/// The save a home session opened from, written once when it starts and never rotated, so a session's changes can
/// at worst lose that session, never the home (@shader-reviewer's M1): the rotation covers only minutes of changes.
pub const OPENED: &str = "content.bin.opened";
/// The file whose OS lock marks the one writer of the home (module doc).
pub const LOCK: &str = "home.lock";

/// The home's write lock, held until dropped ([`Store::try_lock`]).
#[derive(Debug)]
pub struct Lock(#[allow(dead_code)] fs::File);

/// What a refused lock says.
pub const LOCKED: &str = "My Domain is open in another pe-app with this identity";
/// The home's label until a player renames it.
pub const DEFAULT_LABEL: &str = "My Domain";

/// Always set: a setting the genesis sets has no carry-over to wait for ([`Job::keep`]).
static DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// The home's settings (`domain.toml`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub label: String,
    /// Whether others may browse the home without entering it (C10: off by default).
    pub browsable: bool,
    /// (The Private item) Whether the home is invite only: on for a new home (the user's 2 b, "home starts Private"),
    /// and for a `domain.toml` written before the setting existed, which never chose.
    pub private: bool,
    /// (The Private item) The home's invited list, kept here because its `World settings` root is scenery, which the
    /// save never keeps (@design-reviewer's H1): an invite lasts until an admin removes it, across openings. Written as
    /// `invited = <hex key>,<hex key>`; a key it can't read is skipped.
    pub invited: Vec<pe_seams::MemberKey>,
    /// (Remembered domains) The home's lasting domain id, which every session of it carries in its genesis record and
    /// cards: made on the first load that finds none (a new home, or one saved before ids) and kept from then on.
    /// Written as `domain = <32 hex>`.
    pub domain: Option<[u8; 16]>,
    /// Lines this build doesn't read, kept in order.
    pub other: Vec<(String, String)>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            label: DEFAULT_LABEL.into(),
            browsable: false,
            private: true,
            invited: Vec::new(),
            domain: None,
            other: Vec::new(),
        }
    }
}

impl Settings {
    /// The value of a key this build doesn't read itself (another module's setting), as written.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.other.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }

    /// Sets another module's value (written as it is given: quote a string).
    pub fn set(&mut self, key: &str, value: &str) {
        match self.other.iter_mut().find(|(k, _)| k == key) {
            Some(kv) => kv.1 = value.into(),
            None => self.other.push((key.into(), value.into())),
        }
    }

    pub fn encode(&self) -> String {
        let mut s = String::from("# My Domain's settings (Primordial Engine). Edited by the game; safe to read.\n");
        s.push_str(&format!(
            "format = 1\nlabel = {}\nbrowsable = {}\nprivate = {}\n",
            quote(&self.label),
            self.browsable,
            self.private
        ));
        if !self.invited.is_empty() {
            let keys: Vec<String> = self.invited.iter().map(|k| crate::recent::hex32(&k.0)).collect();
            s.push_str(&format!("invited = {}\n", keys.join(",")));
        }
        if let Some(d) = &self.domain {
            s.push_str(&format!("domain = {}\n", d.iter().map(|b| format!("{b:02x}")).collect::<String>()));
        }
        for (k, v) in &self.other {
            s.push_str(&format!("{k} = {v}\n"));
        }
        s
    }

    /// Reads [`Settings::encode`]'s lines; a line it can't read is skipped, a missing key keeps its default.
    pub fn decode(text: &str) -> Settings {
        let mut s = Settings::default();
        for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
            let Some((k, v)) = line.split_once('=') else { continue };
            let (k, v) = (k.trim(), v.trim());
            match k {
                "format" => {}
                "label" => {
                    if let Some(l) = unquote(v).filter(|l| !l.is_empty()) {
                        s.label = l;
                    }
                }
                "browsable" => s.browsable = v == "true",
                "domain" => s.domain = unhex16(v),
                "private" => s.private = v != "false",
                "invited" => {
                    s.invited = v
                        .split(',')
                        .filter_map(|k| crate::recent::unhex32(k.trim()))
                        .map(pe_seams::MemberKey)
                        .collect();
                }
                _ if !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') => {
                    s.other.push((k.into(), v.into()));
                }
                _ => {}
            }
        }
        s
    }
}

/// 32 hex digits as 16 bytes; `None` for anything else.
fn unhex16(v: &str) -> Option<[u8; 16]> {
    let b = v.as_bytes();
    if b.len() != 32 || !v.is_ascii() {
        return None;
    }
    let mut out = [0u8; 16];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(&v[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(out)
}

fn quote(s: &str) -> String {
    let mut q = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => q.push_str("\\\""),
            '\\' => q.push_str("\\\\"),
            '\n' => q.push_str("\\n"),
            c if c.is_control() => {}
            c => q.push(c),
        }
    }
    q.push('"');
    q
}

fn unquote(v: &str) -> Option<String> {
    let inner = v.strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::new();
    let mut it = inner.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            match it.next()? {
                'n' => out.push('\n'),
                c => out.push(c),
            }
        } else {
            out.push(c);
        }
    }
    Some(out)
}

/// What [`Store::load`] found.
#[derive(Debug)]
pub struct Loaded {
    pub content: Content,
    pub settings: Settings,
    /// What happened, for the console and the log: "new home", "opened", or which older save was used and why.
    pub note: String,
}

/// Which content [`Store::load`] opens and [`Store::peek`] shows ([`Store::pick`]).
enum Pick {
    /// `content.bin` decodes.
    Current(Content),
    /// An older save, `content.bin` being damaged (why) or missing (`None`).
    Older { name: String, content: Content, damaged: Option<String> },
    /// No content file and no older save: the first run.
    New,
    /// `content.bin` is damaged (why) and no older save decodes.
    Over(String),
}

/// The error for a home a later version saved (its content's format is `v`): [`Store::load`] and [`Store::peek`] give it
/// instead of opening or showing the home, and [`Store::save`] instead of writing over it. Its kind is `Unsupported`, which no failed read has: trying again won't help.
pub fn newer(v: u16) -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        format!(
            "a newer version of Primordial Engine saved this home (content format {v}; this version reads up to \
             {VERSION}), so only that version or a later one opens it"
        ),
    )
}

/// Where later versions keep the home, from content format 2 on, with its older saves beside it as [`CONTENT`]'s are (`.1`
/// to `.5`, `.opened`): the same magic and format number first. They leave `content.bin` as it was before, which older
/// builds open, so this build looks here too before it takes that one for the home (@world-model).
pub const LATER: &str = "home.bin";

/// The home's folder on disk.
#[derive(Clone, Debug)]
pub struct Store {
    dir: PathBuf,
}

impl Store {
    /// The home beside the identity file `identity` (`<its folder>/domains/home`).
    pub fn beside(identity: &Path) -> Store {
        let base = identity.parent().map_or_else(PathBuf::new, Path::to_path_buf);
        Store { dir: DIR.iter().fold(base, |p, d| p.join(d)) }
    }

    /// A home in `dir` itself (tests).
    pub fn at(dir: PathBuf) -> Store {
        Store { dir }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn content_path(&self) -> PathBuf {
        self.dir.join(CONTENT)
    }

    fn older(&self, k: usize) -> PathBuf {
        self.dir.join(format!("{CONTENT}.{k}"))
    }

    /// The home's content and settings. With no content file (the first run) it is the courtyard
    /// (`pe_world::preset::courtyard`), written at once so the home exists from now on; a home saved before the
    /// courtyard gets it added once (`COURTYARD_KEY`), and a home whose courtyard has the court floor at the origin
    /// (saved before the origin moved to the platform's top) is lowered onto it. An error, with nothing written, when a
    /// later version saved it ([`newer`]).
    pub fn load(&self) -> io::Result<Loaded> {
        fs::create_dir_all(&self.dir)?;
        // The same pick as `peek`, so what the map shows is what opens (pe-review-astra's area 07, 1). Before anything
        // is written, the settings file too: a later version's home is left as it is.
        let pick = self.pick()?;
        let mut settings = match fs::read_to_string(self.dir.join(SETTINGS)) {
            Ok(t) => Settings::decode(&t),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let s = Settings::default();
                self.save_settings(&s)?;
                s
            }
            Err(e) => return Err(e),
        };
        // A damaged file is copied aside, never renamed: the replacement then goes over it atomically, so a stop or a
        // failed write in between leaves the damaged file where it was and the next open picks the same save again.
        let (mut content, mut note) = match pick {
            Pick::Current(c) => (c, "opened".to_string()),
            Pick::New => {
                let c = courtyard();
                self.save(&c)?;
                (c, "new home: the courtyard".to_string())
            }
            Pick::Older { name, content: c, damaged: None } => {
                self.write_current(&c)?;
                (c, format!("{CONTENT} was missing; opened the save before it ({name})"))
            }
            Pick::Older { name, content: c, damaged: Some(why) } => {
                let kept = self.keep_damaged()?;
                self.write_current(&c)?;
                (
                    c,
                    format!(
                        "{CONTENT} didn't open ({why}); opened the save before it ({name}); kept the damaged file as {}",
                        kept.display()
                    ),
                )
            }
            Pick::Over(why) => {
                let kept = self.keep_damaged()?;
                let c = courtyard();
                self.write_current(&c)?;
                (
                    c,
                    format!(
                        "{CONTENT} didn't open ({why}) and no older save did; started over in the courtyard; kept the damaged file as {}",
                        kept.display()
                    ),
                )
            }
        };
        // A settings root copied into a home before 2026-12-17: the edit path refuses its rows, and the whole home with
        // them (A9). The next save goes without them.
        let settings_rows = content.strip_settings();
        if settings_rows > 0 {
            note.push_str(&format!("; left another domain's settings out of {settings_rows} of its objects"));
        }
        // The courtyard (v0.2.0) comes to a home once: a new home starts in it, and one saved before it gets it added,
        // its own objects kept. A home whose owner later removes it keeps it removed (and gets the plain floor back).
        // The origin moved to the platform's top (m6 rebased; the court floor at COURT_FLOOR_Y, 3.9 m below, under
        // m8's three rings): a home whose courtyard still has its court floor at the origin, as the content itself
        // says (`court_y`; whatever the settings file says, so a restored or fallen-back older save is lowered too;
        // @engine-architect's M1), is lowered as a whole by the two rings every such courtyard was made with
        // (`V0_2_0_TOP`, 2.6 m: a constant, so removed ring pieces can't change it, and the court is then far from the
        // origin, so the step can't repeat; @engine-architect's L1, @neon-reviewer's 1), so its platform comes to the
        // origin, every object keeps its place, the floor under the courtyard moves with it, and it keeps its rings
        // (the coordinator's ruling A, 2026-12-08: no third ring is added to what people built). The same once-only
        // step gives it the dawn ambience at its court's centre, as a new courtyard has it, so no settings key is
        // needed for it (the coordinator, 2026-12-03). A home without the courtyard keeps its plain floor at the
        // origin and stays as it is, without the ambience.
        if settings.get(COURTYARD_KEY).is_none() && !has_ground(&content) {
            // Its objects stood anywhere on the old 32 m floor at the origin: those off the court go onto the kept
            // rows first, then all go down onto the new courtyard's court.
            let moved = crate::mydomain::onto_the_court(&mut content);
            content.raise(COURT_FLOOR_Y);
            content.append(&courtyard());
            self.save(&content)?;
            note.push_str("; the courtyard added");
            if moved > 0 {
                note.push_str(&format!(", {moved} of its objects moved onto the court"));
            }
        } else if let Some(court) = court_y(&content)
            && court.abs() < OLD_COURT_TOLERANCE
        {
            content.raise(-V0_2_0_TOP);
            content.append(&dawn_ambience(court - V0_2_0_TOP));
            self.save(&content)?;
            note.push_str(&format!(
                "; moved {V0_2_0_TOP:.1} m down onto the courtyard's new origin, the platform's top, \
                 and given its dawn ambience"
            ));
        }
        if settings.get(COURTYARD_KEY).is_none() {
            settings.set(COURTYARD_KEY, "1");
            self.save_settings(&settings)?;
        }
        // (Remembered domains) A home without a lasting id (new, or saved before ids) gets one now, kept from then on.
        if settings.domain.is_none() {
            settings.domain = Some(crate::genesis::fresh_domain().map_err(|e| io::Error::other(e.to_string()))?);
            // The home still opens when it can't be written: this id then lasts for this session only.
            if let Err(e) = self.save_settings(&settings) {
                let at = self.dir.join(SETTINGS);
                crate::err!(
                    "home: couldn't write the domain's lasting id to {}: {e}; the next load makes another",
                    at.display()
                );
            }
        }
        Ok(Loaded { content, settings, note })
    }

    /// Which content the home opens, reading only: `content.bin` if it decodes, else the newest older save that does
    /// ([`Store::fallback`]), whether `content.bin` is damaged or missing, else a new courtyard (no file at all) or a
    /// start over (only a damaged one). [`Store::load`] and [`Store::peek`] both go by it. An error ([`newer`]) when the
    /// save it comes to is a later version's: an older save behind that one isn't this home as its player left it, and a
    /// new home would push it out of the kept saves.
    fn pick(&self) -> io::Result<Pick> {
        self.no_later_home()?;
        let damaged = match fs::read(self.content_path()) {
            Ok(b) => match Content::decode(&b) {
                Ok(c) => return Ok(Pick::Current(c)),
                Err(ContentError::Newer(v)) => return Err(newer(v)),
                Err(e) => Some(format!("{e:?}")),
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        Ok(match (self.fallback()?, damaged) {
            (Some((name, content)), damaged) => Pick::Older { name, content, damaged },
            (None, None) => Pick::New,
            (None, Some(why)) => Pick::Over(why),
        })
    }

    /// Copies the damaged `content.bin` aside as `content.bin.damaged-<unix s>`, whole and flushed; the file itself
    /// stays until its replacement is written over it. A copy with the same bytes, kept by a recovery that then
    /// failed, is used again, so retries (as on a full disk) don't pile up copies.
    fn keep_damaged(&self) -> io::Result<PathBuf> {
        let bytes = fs::read(self.content_path())?;
        let prefix = format!("{CONTENT}.damaged-");
        for e in fs::read_dir(&self.dir)?.filter_map(Result::ok) {
            if e.file_name().to_string_lossy().starts_with(&prefix)
                && e.metadata().is_ok_and(|m| m.len() == bytes.len() as u64)
                && fs::read(e.path()).is_ok_and(|b| b == bytes)
            {
                return Ok(e.path());
            }
        }
        let kept = self.dir.join(format!("{prefix}{}", unix_s()));
        atomic_write(&kept, &bytes)?;
        Ok(kept)
    }

    /// The newest older save that decodes, by file name: `content.bin.1` to `.5`, then the one the last home session
    /// opened from ([`OPENED`]). A later version's file on the way ends the search ([`newer`]).
    fn fallback(&self) -> io::Result<Option<(String, Content)>> {
        for n in (1..=KEEP).map(|k| format!("{CONTENT}.{k}")).chain([OPENED.to_string()]) {
            let Ok(b) = fs::read(self.dir.join(&n)) else { continue };
            match Content::decode(&b) {
                Ok(c) => return Ok(Some((n, c))),
                Err(ContentError::Newer(v)) => return Err(newer(v)),
                Err(_) => {}
            }
        }
        Ok(None)
    }

    /// The saved home without writing anything (the page's read; @shader-reviewer's M2): `content.bin` if it
    /// decodes, else the newest older save that does, else an empty home. With the file's modification time, so a
    /// caller can keep it until the file changes (`None` with no file).
    /// An error when the file is there but can't be read (another program holds it): what the home holds isn't known; and
    /// when a later version saved it ([`newer`]).
    pub fn peek(&self) -> io::Result<(Option<std::time::SystemTime>, Content)> {
        let mtime = self.modified();
        let mut c = match self.pick()? {
            Pick::Current(c) | Pick::Older { content: c, .. } => c,
            Pick::New | Pick::Over(_) => Content::default(),
        };
        c.strip_settings(); // as `load` does, so an object taken out from the map isn't refused for them
        Ok((mtime, c))
    }

    /// The current file's modification time, if there is one.
    pub fn modified(&self) -> Option<std::time::SystemTime> {
        fs::metadata(self.content_path()).and_then(|m| m.modified()).ok()
    }

    /// The home's write lock, if no one else holds it (`None`: another instance does). It is the OS's lock on
    /// [`LOCK`], so it goes with the process that held it.
    pub fn try_lock(&self) -> io::Result<Option<Lock>> {
        fs::create_dir_all(&self.dir)?;
        let f = fs::OpenOptions::new().create(true).truncate(false).write(true).open(self.dir.join(LOCK))?;
        match f.try_lock() {
            Ok(()) => Ok(Some(Lock(f))),
            Err(fs::TryLockError::WouldBlock) => Ok(None),
            Err(fs::TryLockError::Error(e)) => Err(e),
        }
    }

    /// Refuses ([`newer`]) if `content.bin` is a later version's now. The load refused one, but the file can change after
    /// it: a later version that was quitting as this one started saves once more, and one started beside this one writes
    /// as it loads (@engine-architect).
    fn not_newer(&self) -> io::Result<()> {
        self.no_later_home()?;
        self.not_newer_at(CONTENT)
    }

    /// Refuses ([`newer`]) if a later version keeps the home in this folder ([`LATER`]), whatever `content.bin` holds:
    /// that is the home from before it. One of its older saves is enough, the current one being damaged or gone.
    fn no_later_home(&self) -> io::Result<()> {
        self.not_newer_at(LATER)?;
        (1..=KEEP).try_for_each(|k| self.not_newer_at(&format!("{LATER}.{k}")))?;
        self.not_newer_at(&format!("{LATER}.opened"))
    }

    /// Refuses ([`newer`]) if the file `name` starts as a later version's content does; a missing file doesn't.
    fn not_newer_at(&self, name: &str) -> io::Result<()> {
        use std::io::Read;
        let mut head = Vec::new();
        match fs::File::open(self.dir.join(name)) {
            Ok(f) => f.take(18).read_to_end(&mut head)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        Content::newer_format(&head).map_or(Ok(()), |v| Err(newer(v)))
    }

    /// Writes [`OPENED`]: the content a home session opened from. Refused over a later version's home, so the session's
    /// saver doesn't start ([`Saver::start`]) and the page says its changes won't be saved.
    pub fn keep_opened(&self, opened: &Content) -> io::Result<()> {
        fs::create_dir_all(&self.dir)?;
        self.not_newer()?;
        atomic_write(&self.dir.join(OPENED), &opened.encode())
    }

    /// Saves `content` as the current home: the older saves move down one (the oldest beyond [`KEEP`] goes), then the
    /// new bytes replace `content.bin` atomically. Refused, with nothing moved, over a later version's home.
    pub fn save(&self, content: &Content) -> io::Result<()> {
        fs::create_dir_all(&self.dir)?;
        self.not_newer()?;
        let cur = self.content_path();
        if cur.exists() {
            for k in (1..KEEP).rev() {
                let from = self.older(k);
                if from.exists() {
                    fs::rename(&from, self.older(k + 1))?;
                }
            }
            fs::copy(&cur, self.older(1))?;
        }
        self.write_current(content)
    }

    fn write_current(&self, content: &Content) -> io::Result<()> {
        self.not_newer()?;
        atomic_write(&self.content_path(), &content.encode())
    }

    /// The settings file as it is now: the defaults without one or with lines it can't read (as [`Store::load`]), and
    /// an error when it is there but can't be read (a sharing violation, say), so a caller writing it back doesn't
    /// replace its keys with the defaults.
    pub fn read_settings(&self) -> io::Result<Settings> {
        match fs::read_to_string(self.dir.join(SETTINGS)) {
            Ok(t) => Ok(Settings::decode(&t)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Settings::default()),
            Err(e) => Err(e),
        }
    }

    /// Refused, as [`Store::save`] is, over a later version's home: its settings file is that version's too.
    pub fn save_settings(&self, s: &Settings) -> io::Result<()> {
        fs::create_dir_all(&self.dir)?;
        self.not_newer()?;
        atomic_write(&self.dir.join(SETTINGS), s.encode().as_bytes())
    }
}

/// Writes `bytes` to a temporary file beside `path`, flushes it, and renames it over `path`.
fn atomic_write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    let write = || {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, path)
    };
    // A write that fails leaves no part of a file behind.
    write().inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
}

// ---- saving a running home -----------------------------------------------------------------------------------

/// How often a running home saves while anything changed (design d1, 1.2).
pub const SAVE_EVERY: std::time::Duration = std::time::Duration::from_secs(30);

/// What a running home saves from: the session's newest snapshot, less the home's scenery (pe-world's
/// `preset::home::scenery_ids`) and the members' hands and bodies (`content_roots`).
struct Job {
    store: Store,
    shared: std::sync::Arc<crate::api::ApiShared>,
    exclude: Vec<pe_seams::ObjectId>,
    /// The bytes last saved, so an unchanged home writes nothing.
    last: std::sync::Mutex<Option<Vec<u8>>>,
    /// (Q6) `domain.toml`'s browsable as last written, and whether the carry-over of it has ended
    /// (`crate::address::carry_browsable` sets it: the world seen at the file's value, or already there, or given up).
    /// Until then nothing is written back, so a save before the carry can't undo the file (@design-reviewer's M).
    browsable: std::sync::Mutex<bool>,
    carried: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// (The Private item) `domain.toml`'s private and invited list as last written. The genesis set the world's from
    /// them, so there is no carry to wait for.
    private: std::sync::Mutex<(bool, Vec<pe_seams::MemberKey>)>,
    /// My Domain's page for this session, which says so for as long as saving fails ([`Saver::says_on`]).
    page: std::sync::OnceLock<std::sync::Arc<crate::mydomain::Service>>,
}

impl Job {
    /// The page's lasting line: why the home isn't being saved, or `None` once it is again.
    fn say(&self, line: Option<String>) {
        if let Some(p) = self.page.get() {
            p.warn(line);
        }
    }

    fn save_latest(&self, why: &str) {
        let (_, snap) = self.shared.wait_newer(0, std::time::Duration::ZERO);
        self.keep_browsable(snap.browsable());
        self.keep_private(snap.private(), snap.invited());
        let roots = snap.content_roots(&self.exclude);
        let content = match snap.content(&roots, pe_seams::Pos::ORIGIN) {
            Ok(c) => c,
            Err(e) => {
                crate::err!("home: not saved ({why}): {e:?}");
                return;
            }
        };
        let bytes = content.encode();
        let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        if last.as_deref() == Some(bytes.as_slice()) {
            return;
        }
        match self.store.save(&content) {
            Ok(()) => {
                let skipped = match content.skipped_rows {
                    0 => String::new(),
                    n => format!("; {n} script row(s) not saved yet (content v1 keeps engine components only)"),
                };
                crate::out!("home: saved {} top-level object(s) ({why}){skipped}", roots.len());
                *last = Some(bytes);
                self.say(None);
            }
            Err(e) => {
                crate::err!("home: not saved ({why}): {e}");
                self.say(Some(format!("Your changes here aren't being saved: {e}")));
            }
        }
    }
}

impl Job {
    /// (Q6) Writes the world's browsable `now` into `domain.toml` when it differs from the file's, once the carry-over
    /// has ended. The file is read again first, so a key another build wrote is kept.
    fn keep_browsable(&self, now: bool) {
        self.keep("browsable", &self.browsable, &self.carried, now, |s, v| s.browsable = v);
    }

    /// (The Private item) Writes the world's private and invited list into `domain.toml` when they differ from the
    /// file's.
    fn keep_private(&self, private: bool, invited: Vec<pe_seams::MemberKey>) {
        let now = (private, invited);
        self.keep("private", &self.private, &crate::home::DONE, now, |s, (p, i)| (s.private, s.invited) = (p, i));
    }

    /// Writes setting `name`'s world value `now` into `domain.toml` (by `write`) when it differs from `said`, the
    /// file's as last written, once `carried` says its carry-over has ended.
    fn keep<T: Clone + PartialEq + std::fmt::Debug>(
        &self,
        name: &str,
        said: &std::sync::Mutex<T>,
        carried: &std::sync::atomic::AtomicBool,
        now: T,
        write: impl FnOnce(&mut Settings, T),
    ) {
        if !carried.load(std::sync::atomic::Ordering::Acquire) {
            return;
        }
        let mut said = said.lock().unwrap_or_else(|e| e.into_inner());
        if now == *said {
            return;
        }
        // A file that is there but can't be read is left alone; `said` stands, so the next save tries again.
        let mut s = match self.store.read_settings() {
            Ok(s) => s,
            Err(e) => {
                crate::err!("home: {name} is {now:?}, but domain.toml couldn't be read, so it wasn't written: {e}");
                return;
            }
        };
        write(&mut s, now.clone());
        match self.store.save_settings(&s) {
            Ok(()) => {
                crate::out!("home: {name} is {now:?} now (domain.toml written)");
                *said = now;
            }
            Err(e) => crate::err!("home: {name} is {now:?}, but domain.toml wasn't written: {e}"),
        }
    }
}

/// A running home's saver: a thread that saves every [`SAVE_EVERY`] while anything changed, and a last save when the
/// session stops.
pub struct Saver {
    /// The home's write lock, released after the last save.
    _lock: Lock,
    job: std::sync::Arc<Job>,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Saver {
    /// Starts saving the home on `line` (built with `seed`) from `shared`'s snapshots into `store`. `opened` is the
    /// content the session started from, which counts as saved. `browsable` and `private` are `domain.toml`'s values
    /// and their carries' end flags. Refused while another instance holds the home's lock ([`LOCKED`]).
    pub fn start(
        store: Store,
        shared: std::sync::Arc<crate::api::ApiShared>,
        line: pe_seams::LineId,
        seed: u64,
        opened: &Content,
        browsable: (bool, std::sync::Arc<std::sync::atomic::AtomicBool>),
        private: (bool, Vec<pe_seams::MemberKey>),
    ) -> std::io::Result<Saver> {
        use std::sync::atomic::{AtomicBool, Ordering};
        let lock = store.try_lock()?.ok_or_else(|| io::Error::other(LOCKED))?;
        store.keep_opened(opened)?;
        let exclude = pe_world::preset::home::scenery_ids(line, seed).to_vec();
        let job = std::sync::Arc::new(Job {
            store,
            shared,
            exclude,
            last: std::sync::Mutex::new(Some(opened.encode())),
            browsable: std::sync::Mutex::new(browsable.0),
            carried: browsable.1,
            private: std::sync::Mutex::new(private),
            page: std::sync::OnceLock::new(),
        });
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let (j, s) = (job.clone(), stop.clone());
        let thread = std::thread::Builder::new().name("pe-home-save".into()).spawn(move || {
            let mut next = std::time::Instant::now() + SAVE_EVERY;
            while !s.load(Ordering::Acquire) {
                std::thread::sleep(std::time::Duration::from_millis(250));
                if std::time::Instant::now() >= next {
                    j.save_latest("autosave");
                    next = std::time::Instant::now() + SAVE_EVERY;
                }
            }
        })?;
        Ok(Saver { _lock: lock, job, stop, thread: Some(thread) })
    }

    /// From now on `page` says so while the home can't be saved.
    pub fn says_on(&self, page: std::sync::Arc<crate::mydomain::Service>) {
        let _ = self.job.page.set(page);
    }

    /// Saves now (a Leave, a Quit, a "Keep in My Domain").
    pub fn save_now(&self, why: &str) {
        self.job.save_latest(why);
    }

    /// Stops the thread, then saves the session's last state.
    pub fn stop(mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        self.job.save_latest("session end");
    }
}

fn unix_s() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The starter objects as a later version would save them: a content format above this build's (tests).
#[cfg(test)]
pub(crate) fn newer_home() -> Vec<u8> {
    let mut b = pe_world::preset::home::starter().encode();
    b[16..18].copy_from_slice(&(VERSION + 1).to_le_bytes());
    b
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pe-home-{name}-{}-{}", std::process::id(), unix_s()));
        let _ = fs::remove_dir_all(&d);
        d
    }

    /// (Q6) The saver writes the world's browsable back to `domain.toml` only once the carry-over has ended, then on
    /// each change; other keys in the file are kept. A change made before the first autosave is kept at stop
    /// (@design-reviewer's M on cf7a65e18: the carry decides, not a sample).
    #[test]
    fn the_saver_writes_browsable_back_once_the_carry_has_ended() {
        let dir = temp("browsable");
        let store = Store::at(dir.clone());
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(SETTINGS), "label = \"Robin\"\nbrowsable = true\nfuture = 7\n").unwrap();
        let line = pe_seams::LineId(pe_seams::Hash([4; 32]));
        let facts = crate::api::Facts { world_name: "Home".into(), line, rate: pe_seams::SimRate::DEFAULT, me: None };
        let w = pe_world::World::new(0, pe_world::BlobStore::default());
        let ports = crate::api::Ports::new(w.snapshot(pe_seams::Frame(0)), facts, || {});
        let carried = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let job = Job {
            store: store.clone(),
            shared: ports.shared.clone(),
            exclude: Vec::new(),
            last: std::sync::Mutex::new(None),
            browsable: std::sync::Mutex::new(true),
            carried: carried.clone(),
            private: std::sync::Mutex::new((true, Vec::new())),
            page: std::sync::OnceLock::new(),
        };
        let read = || store.read_settings().unwrap();
        // The carry hasn't ended (the world still says off): nothing is written.
        job.keep_browsable(false);
        assert!(read().browsable, "the carry is still under way: the file stands");
        // The carry ended (here it took), and the owner turned it off before the first autosave: the stop's save
        // writes it, the other keys kept.
        carried.store(true, std::sync::atomic::Ordering::Release);
        job.keep_browsable(true);
        assert!(read().browsable);
        // The stop's last save samples the world: off now.
        job.keep_browsable(false);
        let s = read();
        assert_eq!((s.browsable, s.label.as_str(), s.get("future")), (false, "Robin", Some("7")));
        job.keep_browsable(true);
        assert!(read().browsable, "and back on");
        // A domain.toml that is there but can't be read (here a folder) is an error, not the defaults, and the saver
        // writes nothing over it; a missing one reads as the defaults.
        fs::remove_file(dir.join(SETTINGS)).unwrap();
        assert_eq!(store.read_settings().unwrap(), Settings::default());
        fs::create_dir_all(dir.join(SETTINGS)).unwrap();
        assert!(store.read_settings().is_err());
        job.keep_browsable(false);
        assert!(dir.join(SETTINGS).is_dir(), "nothing written over an unreadable file");
        assert!(*job.browsable.lock().unwrap(), "and the next save tries again");
        let _ = fs::remove_dir_all(dir);
    }

    /// While a running home can't be saved (here a later version's file came in its place), its page says so, and stops
    /// once a save goes through (@engine-architect).
    #[test]
    fn a_running_home_that_can_t_be_saved_says_so_on_its_page_until_it_can() {
        let dir = temp("unsaved");
        let store = given(dir.clone());
        let line = pe_seams::LineId(pe_seams::Hash([4; 32]));
        let facts = crate::api::Facts { world_name: "Home".into(), line, rate: pe_seams::SimRate::DEFAULT, me: None };
        let mut w = pe_world::World::new(0, pe_world::BlobStore::default());
        w.set_frame(pe_seams::Frame(1));
        let ports = crate::api::Ports::new(w.snapshot(pe_seams::Frame(0)), facts, || {});
        let page = crate::mydomain::Service::new(true, store.clone(), ports.shared.clone(), Vec::new(), None);
        let page = std::sync::Arc::new(page);
        let job = Job {
            store: store.clone(),
            shared: ports.shared.clone(),
            exclude: Vec::new(),
            last: std::sync::Mutex::new(None),
            browsable: std::sync::Mutex::new(false),
            carried: std::sync::Arc::default(),
            private: std::sync::Mutex::new((true, Vec::new())),
            page: std::sync::OnceLock::from(page.clone()),
        };
        fs::write(dir.join(CONTENT), newer_home()).unwrap();
        job.save_latest("autosave");
        let line = page.page().status.expect("a line");
        assert!(line.contains("aren't being saved: a newer version"), "{line}");
        assert_eq!(fs::read(dir.join(CONTENT)).unwrap(), newer_home());
        fs::remove_file(dir.join(CONTENT)).unwrap();
        job.save_latest("autosave");
        assert_eq!(page.page().status, None);
        assert!(dir.join(CONTENT).exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn the_first_run_writes_the_courtyard_and_default_settings() {
        let dir = temp("first");
        let store = Store::at(dir.clone());
        let l = store.load().unwrap();
        assert_eq!(l.content, courtyard(), "a new home starts in the courtyard (v0.2.0), with no built-ins in it");
        let mut want = Settings::default();
        want.set(COURTYARD_KEY, "1");
        assert!(l.settings.domain.is_some(), "a new home gets its lasting domain id");
        want.domain = l.settings.domain;
        assert_eq!(l.settings, want);
        assert!(l.note.starts_with("new home"), "{}", l.note);
        assert!(dir.join(CONTENT).exists() && dir.join(SETTINGS).exists());
        let again = store.load().unwrap();
        assert_eq!((again.content, again.note.as_str()), (l.content, "opened"));
        assert_eq!(again.settings.domain, l.settings.domain, "and keeps it");
        let _ = fs::remove_dir_all(dir);
    }

    /// (Remembered domains) A home saved before domain ids gets one on its first load, written back, and keeps it on
    /// every load after; another home gets another.
    #[test]
    fn a_home_saved_before_ids_gets_a_lasting_domain_id_once() {
        let dir = temp("domain-id");
        let store = given(dir.clone());
        assert_eq!(Settings::decode(&fs::read_to_string(dir.join(SETTINGS)).unwrap()).domain, None, "saved before ids");
        let first = store.load().unwrap().settings.domain.expect("an id on first load");
        let written = Settings::decode(&fs::read_to_string(dir.join(SETTINGS)).unwrap()).domain;
        assert_eq!(written, Some(first), "written back");
        assert_eq!(store.load().unwrap().settings.domain, Some(first), "kept");
        let other = temp("domain-id-2");
        assert_ne!(Store::at(other.clone()).load().unwrap().settings.domain, Some(first), "another home, another id");
        // Settings that can't be written (a folder stands where the temporary file goes): the home opens all the same.
        let stuck = temp("domain-id-3");
        let store = given(stuck.clone());
        fs::create_dir_all(stuck.join(SETTINGS).with_extension(format!("tmp-{}", std::process::id()))).unwrap();
        assert!(store.load().expect("the home opens").settings.domain.is_some(), "with an id for this session");
        let _ = (fs::remove_dir_all(dir), fs::remove_dir_all(other), fs::remove_dir_all(stuck));
    }

    /// A home already given the courtyard (its settings say so), so a load leaves content without the courtyard's
    /// old court as saved.
    fn given(dir: PathBuf) -> Store {
        let store = Store::at(dir);
        let mut s = Settings::default();
        s.set(COURTYARD_KEY, "1");
        fs::create_dir_all(store.dir()).unwrap();
        store.save_settings(&s).unwrap();
        store
    }

    /// A home saved before v0.2.0 gets the courtyard once: appended after its own objects, which keep their places on
    /// the court (lowered with the old floor onto the court floor, 3.9 m below the origin); a home whose owner then
    /// removes it keeps it removed.
    #[test]
    fn an_older_home_gets_the_courtyard_once() {
        let dir = temp("older");
        let store = Store::at(dir.clone());
        let starter = pe_world::preset::home::starter();
        store.save(&starter).unwrap();
        let l = store.load().unwrap();
        // The row's last object, the slab at x 6.15 m, would start in the east bench: it goes onto the kept row.
        let mut want = starter.clone();
        assert_eq!(crate::mydomain::onto_the_court(&mut want), 1);
        assert_eq!(want.raise(COURT_FLOOR_Y), starter.tops().count());
        want.append(&courtyard());
        assert_eq!(l.content, want);
        assert!(l.note.ends_with("the courtyard added, 1 of its objects moved onto the court"), "{}", l.note);
        assert_eq!(l.settings.get(COURTYARD_KEY), Some("1"));
        assert!(
            court_y(&l.content).is_some_and(|y| (y - COURT_FLOOR_Y).abs() < 1e-6),
            "the court lies below the origin"
        );
        assert_eq!(store.load().unwrap().content, want, "saved, and not added twice");
        store.save(&starter).unwrap();
        assert_eq!(store.load().unwrap().content, starter, "removed by its owner, it stays removed");
        let _ = fs::remove_dir_all(dir);
    }

    /// An older home's objects off the court (on the old floor, now a terrace's hollow shell or the platform's
    /// underside) go onto the kept rows when it is given the courtyard, keeping their height over the floor; the rest
    /// stay put. All go down onto the court floor with the old floor (@vdw-physics's M1).
    #[test]
    fn an_older_home_s_objects_off_the_court_move_onto_it() {
        use pe_world::preset::courtyard::on_the_court;
        let dir = temp("off-court");
        let store = Store::at(dir.clone());
        let mut old = pe_world::preset::home::starter();
        let tops: Vec<u32> = old.tops().collect();
        assert!(old.move_top(tops[0], -12.0, -2.5) && old.move_top(tops[1], 9.0, 9.0));
        let at = |c: &Content, t: u32| c.top_view(t).unwrap().pos;
        let (heights, stay) = ([at(&old, tops[0])[1], at(&old, tops[1])[1]], at(&old, tops[2]));
        store.save(&old).unwrap();
        let l = store.load().unwrap();
        // The two, and the starter row's slab (6.15 m out, in the east bench).
        assert!(l.note.ends_with("the courtyard added, 3 of its objects moved onto the court"), "{}", l.note);
        for t in old.tops() {
            let p = at(&l.content, t);
            assert!(on_the_court(p[0], p[2]), "top {t} at {p:?}");
        }
        let lowered = heights.map(|y| y + COURT_FLOOR_Y);
        assert_eq!([at(&l.content, tops[0])[1], at(&l.content, tops[1])[1]], lowered, "heights over the floor kept");
        assert_eq!(at(&l.content, tops[2]), [stay[0], stay[1] + COURT_FLOOR_Y, stay[2]], "on the court, it stays put");
        assert_ne!(at(&l.content, tops[0]), at(&l.content, tops[1]), "each to its own spot");
        let _ = fs::remove_dir_all(dir);
    }

    /// A home given the courtyard before the origin moved (v0.2.0's first builds) has the court floor at its origin
    /// and two rings. It is lowered once, as a whole, by its top ring's height (2.6 m), so its platform comes to the
    /// origin as a new home's is; it keeps its two rings (the coordinator's ruling A, 2026-12-08), and its own objects
    /// keep their places on the court. Not again on the next load; and one whose owner removed the courtyard keeps the
    /// plain floor at the origin and isn't lowered.
    #[test]
    fn a_home_saved_with_the_origin_on_the_court_is_lowered_once() {
        let dir = temp("origin");
        let (store, old, box_) = old_origin_home(dir.clone());
        assert!(court_y(&old).is_some_and(|y| y.abs() < 1e-6), "the old court floor at the origin");
        let l = store.load().unwrap();
        assert!(l.note.ends_with(LOWERED), "{}", l.note);
        assert_lowered(&l.content, &box_);
        let again = store.load().unwrap();
        assert_eq!((again.content, again.note.as_str()), (l.content, "opened"), "lowered once");
        // The courtyard removed before the origin moved: the plain floor, at the origin, under its own objects.
        let dir2 = temp("origin-bare");
        let bare = given(dir2.clone());
        bare.save(&box_).unwrap();
        let l = bare.load().unwrap();
        assert_eq!((l.content, l.note.as_str()), (box_, "opened"));
        let _ = fs::remove_dir_all(dir);
        let _ = fs::remove_dir_all(dir2);
    }

    /// The content decides, not the settings (@engine-architect's M1): a lowered home whose `content.bin` is then
    /// damaged falls back to the save before the lowering, with the old court at the origin, and is lowered again; a
    /// kept object then rests on the court floor, not inside it.
    #[test]
    fn a_fallen_back_older_save_is_lowered_too_and_keeps_rest_on_the_court() {
        let dir = temp("origin-damaged");
        let (store, _, box_) = old_origin_home(dir.clone());
        let l = store.load().unwrap();
        assert_lowered(&l.content, &box_);
        fs::write(dir.join(CONTENT), b"not a home").unwrap();
        let l = store.load().unwrap();
        assert!(l.note.contains("opened the save before it (content.bin.1)"), "{}", l.note);
        assert!(l.note.ends_with(LOWERED), "{}", l.note);
        assert_lowered(&l.content, &box_);
        crate::mydomain::keep(&store, &box_).unwrap();
        let saved = store.load().unwrap().content;
        let kept = saved.tops().last().unwrap();
        let rests = box_.top_view(0).unwrap().pos[1] + OLD_COURT;
        assert!((saved.top_view(kept).unwrap().pos[1] - rests).abs() < 1e-6, "{:?}", saved.top_view(kept));
        let _ = fs::remove_dir_all(dir);
    }

    /// Where an older home's court lands once lowered: two rings below the origin.
    const OLD_COURT: f64 = -V0_2_0_TOP;

    /// An older home whose owner removed both terrace rings, its court and top both at the origin, is lowered once,
    /// like any other older home, and never again: two loads give one ambience and the court 2.6 m down
    /// (@neon-reviewer's 1: lowered by its own top, 0 m, it stayed at the origin and gained an ambience each load).
    #[test]
    fn an_older_home_without_its_rings_is_lowered_once() {
        use pe_world::preset::courtyard::{AMBIENCE, top_y, v0_2_0_court_only};
        let dir = temp("origin-court-only");
        let store = given(dir.clone());
        let old = v0_2_0_court_only();
        assert_eq!((court_y(&old), top_y(&old)), (Some(0.0), Some(0.0)), "the court and its top at the origin");
        store.save(&old).unwrap();
        let first = store.load().unwrap();
        assert!(first.note.ends_with(LOWERED), "{}", first.note);
        let second = store.load().unwrap();
        assert!(!second.note.contains("moved"), "{}", second.note);
        for l in [&first, &second] {
            assert!((court_y(&l.content).unwrap() - OLD_COURT).abs() < 1e-6, "{:?}", court_y(&l.content));
            let ambiences = l.content.tops().filter(|&t| l.content.top_view(t).unwrap().name == AMBIENCE).count();
            assert_eq!(ambiences, 1);
        }
        assert_eq!(second.content, first.content);
        let _ = fs::remove_dir_all(dir);
    }

    /// The load's note for an older home lowered.
    const LOWERED: &str =
        "moved 2.6 m down onto the courtyard's new origin, the platform's top, and given its dawn ambience";

    /// A home as v0.2.0's first builds saved it, laid out as they laid it (@neon-reviewer's 2): the `Courtyard` root at
    /// the origin with two rings (`v0_2_0_courtyard`: the court floor at the origin, the platform 2.6 m up), the
    /// arrival marker on that court, and a box on the court, with the courtyard key set. Returns the store, that
    /// content and the box alone.
    fn old_origin_home(dir: PathBuf) -> (Store, Content, Content) {
        let store = given(dir);
        let mut box_ = pe_world::preset::home::starter();
        box_.items.truncate(1);
        let mut old = pe_world::preset::courtyard::v0_2_0_courtyard();
        old.append(&box_);
        store.save(&old).unwrap();
        (store, old, box_)
    }

    /// `content` is [`old_origin_home`]'s, lowered: its platform at the origin (`top_y`), its court floor and
    /// arrival marker two rings below, the box on the court, then the dawn ambience added at its court's centre.
    fn assert_lowered(content: &Content, box_: &Content) {
        use pe_sim::Component;
        use pe_world::components::Sound;
        use pe_world::preset::courtyard::{AMBIENCE, dawn_ambience};
        let y = |c: &Content, t: u32| c.top_view(t).unwrap().pos[1];
        assert!((court_y(content).unwrap() - OLD_COURT).abs() < 1e-6, "{:?}", court_y(content));
        assert!(pe_world::preset::courtyard::top_y(content).unwrap().abs() < 1e-6, "its platform at the origin");
        let tops: Vec<u32> = content.tops().collect();
        assert_eq!(tops.len(), 4, "the courtyard, the arrival, the box and the ambience");
        assert!((y(content, tops[1]) - OLD_COURT).abs() < 1e-6, "the arrival");
        assert!((y(content, tops[2]) - (y(box_, 0) + OLD_COURT)).abs() < 1e-6, "the box on the court floor");
        let amb = content.top_view(tops[3]).unwrap();
        assert_eq!(amb.name, AMBIENCE);
        assert!(amb.pos[0] == 0.0 && (amb.pos[1] - OLD_COURT).abs() < 1e-6 && amb.pos[2] == 0.0, "{:?}", amb.pos);
        let want = dawn_ambience(OLD_COURT);
        let sound =
            |c: &Content, i: u32| c.items[i as usize].rows.iter().find(|r| r.0 == Sound::ID).map(|r| r.1.clone());
        assert_eq!(sound(content, tops[3]), sound(&want, 0), "the dawn sound, as a new courtyard has it");
    }

    #[test]
    fn a_save_keeps_the_last_five_older_saves() {
        let dir = temp("keep");
        let store = given(dir.clone());
        let starter = pe_world::preset::home::starter();
        store.save(&starter).unwrap();
        for k in 0..8 {
            let mut c = starter.clone();
            c.items.truncate(k + 1);
            store.save(&c).unwrap();
        }
        for k in 1..=KEEP {
            assert!(dir.join(format!("{CONTENT}.{k}")).exists(), "{k}");
        }
        assert!(!dir.join(format!("{CONTENT}.{}", KEEP + 1)).exists());
        assert_eq!(store.load().unwrap().content.items.len(), 8);
        let one = Content::decode(&fs::read(dir.join(format!("{CONTENT}.1"))).unwrap()).unwrap();
        assert_eq!(one.items.len(), 7, "content.bin.1 is the newest older save");
        let _ = fs::remove_dir_all(dir);
    }

    /// The save a session opened from outlives the rotation, and a damaged file falls back to it when every rotated
    /// save is gone or damaged too (@shader-reviewer's M1).
    #[test]
    fn the_opened_save_outlives_six_changed_saves() {
        let dir = temp("opened");
        let store = given(dir.clone());
        store.save(&pe_world::preset::home::starter()).unwrap();
        let opened = store.load().unwrap().content;
        store.keep_opened(&opened).unwrap();
        for k in 0..6 {
            let mut c = opened.clone();
            c.items.truncate(k + 1);
            store.save(&c).unwrap();
        }
        assert!((1..=KEEP).all(|k| {
            let b = fs::read(dir.join(format!("{CONTENT}.{k}"))).unwrap();
            Content::decode(&b).unwrap() != opened
        }));
        assert_eq!(Content::decode(&fs::read(dir.join(OPENED)).unwrap()).unwrap(), opened);
        for k in 1..=KEEP {
            fs::write(dir.join(format!("{CONTENT}.{k}")), b"damaged").unwrap();
        }
        fs::write(dir.join(CONTENT), b"damaged").unwrap();
        assert_eq!(store.peek().unwrap().1, opened, "peek falls back to it too, writing nothing");
        assert!(fs::read(dir.join(CONTENT)).unwrap() == b"damaged", "peek wrote nothing");
        let l = store.load().unwrap();
        assert_eq!(l.content, opened);
        assert!(l.note.contains(OPENED), "{}", l.note);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_damaged_file_opens_the_save_before_it_and_is_kept() {
        let dir = temp("damaged");
        let store = given(dir.clone());
        let starter = pe_world::preset::home::starter();
        store.save(&starter).unwrap();
        let mut smaller = starter.clone();
        smaller.items.truncate(1);
        store.save(&smaller).unwrap();
        fs::write(dir.join(CONTENT), b"not content").unwrap();
        let l = store.load().unwrap();
        assert_eq!(l.content, starter, "the save before the damaged one");
        assert!(l.note.contains("content.bin.1"), "{}", l.note);
        // With every save damaged, the home starts over, empty.
        for k in 1..=KEEP {
            fs::write(dir.join(format!("{CONTENT}.{k}")), b"damaged").unwrap();
        }
        fs::write(dir.join(CONTENT), b"not content").unwrap();
        let empty = store.load().unwrap();
        assert_eq!(empty.content, courtyard());
        assert!(empty.note.contains("started over in the courtyard"), "{}", empty.note);
        assert!(l.note.contains("content.bin.1"), "{}", l.note);
        let damaged = fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .any(|e| e.file_name().to_string_lossy().starts_with("content.bin.damaged-"));
        assert!(damaged);
        let _ = fs::remove_dir_all(dir);
    }

    /// (pe-review-astra's area 07, 1) With `content.bin` missing and a good older save, the home opens that save, as
    /// the map's read shows it, and writes it back as the current file: a recovery, not a first run.
    #[test]
    fn a_missing_file_with_an_older_save_opens_that_save_as_the_map_shows_it() {
        let dir = temp("missing");
        let store = given(dir.clone());
        let starter = pe_world::preset::home::starter();
        store.save(&starter).unwrap();
        let mut later = starter.clone();
        later.items.truncate(1);
        store.save(&later).unwrap();
        fs::remove_file(dir.join(CONTENT)).unwrap();
        assert_eq!(store.peek().unwrap().1, starter, "the map shows the save before");
        assert!(!dir.join(CONTENT).exists(), "peek wrote nothing");
        let l = store.load().unwrap();
        assert_eq!(l.content, starter, "and the home opens it, not a courtyard");
        assert!(l.note.contains("was missing") && l.note.contains("content.bin.1"), "{}", l.note);
        assert_eq!(Content::decode(&fs::read(dir.join(CONTENT)).unwrap()).unwrap(), starter, "written back");
        assert_eq!(store.peek().unwrap().1, store.load().unwrap().content, "and both still agree");
        let _ = fs::remove_dir_all(dir);
    }

    /// (pe-review-astra's area 07, 1) A write that fails while recovering from a damaged file leaves the damaged file
    /// in place, so the map and the next open still pick the same older save; once writing works, it opens.
    #[test]
    fn a_failed_write_while_recovering_leaves_the_damaged_file_and_the_same_pick() {
        let dir = temp("recover-fails");
        let store = given(dir.clone());
        let starter = pe_world::preset::home::starter();
        store.save(&starter).unwrap();
        store.save(&starter).unwrap();
        fs::write(dir.join(CONTENT), b"not content").unwrap();
        // atomic_write's temporary file can't be made where a folder of that name stands.
        let blocker = dir.join(CONTENT).with_extension(format!("tmp-{}", std::process::id()));
        fs::create_dir_all(&blocker).unwrap();
        assert!(store.load().is_err(), "the write failed");
        assert_eq!(fs::read(dir.join(CONTENT)).unwrap(), b"not content", "the damaged file is still there");
        assert_eq!(store.peek().unwrap().1, starter, "the map still shows the older save");
        fs::remove_dir_all(&blocker).unwrap();
        // The failed try left its copy of the damaged file. As if it had run at another second, that copy is used again.
        let copy = (fs::read_dir(&dir).unwrap().filter_map(Result::ok))
            .find(|e| e.file_name().to_string_lossy().starts_with("content.bin.damaged-"))
            .expect("the failed try's copy");
        fs::rename(copy.path(), dir.join(format!("{CONTENT}.damaged-7"))).unwrap();
        let l = store.load().unwrap();
        assert_eq!(l.content, starter, "{}", l.note);
        assert!(l.note.contains("didn't open") && l.note.contains("damaged-7"), "{}", l.note);
        let left: Vec<String> = (fs::read_dir(&dir).unwrap().filter_map(Result::ok))
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains("damaged") || n.contains("tmp"))
            .collect();
        assert_eq!(left, [format!("{CONTENT}.damaged-7")], "one copy, and no part of a file");
        let _ = fs::remove_dir_all(dir);
    }

    /// A home a later version saved (A9) is refused in words, and its folder stays exactly as it was: before, it was put
    /// aside as damaged and an older save opened, or a new home. Also when it is the newest save behind a damaged or a
    /// missing `content.bin` (@world-model).
    #[test]
    fn a_newer_version_s_home_is_refused_and_left_alone() {
        let files = |dir: &Path| -> std::collections::BTreeMap<String, Vec<u8>> {
            let all = fs::read_dir(dir).unwrap().map(|e| e.unwrap());
            all.map(|e| (e.file_name().to_string_lossy().into_owned(), fs::read(e.path()).unwrap())).collect()
        };
        let refused = |e: io::Error| {
            assert_eq!(e.kind(), io::ErrorKind::Unsupported);
            let e = e.to_string();
            assert!(e.contains("newer version") && e.contains(&format!("content format {}", VERSION + 1)), "{e}");
        };
        let newer_bytes = newer_home();
        let cases =
            ["current", "behind a damaged one", "behind a missing one", "in home.bin", "behind a damaged home.bin"];
        for case in cases {
            let dir = temp(&format!("newer-{}", case.replace(' ', "-")));
            let store = given(dir.clone());
            for _ in 0..3 {
                store.save(&pe_world::preset::home::starter()).unwrap();
            }
            if case == "current" {
                fs::write(dir.join(CONTENT), &newer_bytes).unwrap();
            } else if case == "in home.bin" {
                // The later version's own file, `content.bin` still the home from before it.
                fs::write(dir.join(LATER), &newer_bytes).unwrap();
            } else if case == "behind a damaged home.bin" {
                fs::write(dir.join(LATER), b"not content").unwrap();
                fs::write(dir.join(format!("{LATER}.1")), &newer_bytes).unwrap();
            } else {
                fs::write(dir.join(format!("{CONTENT}.1")), &newer_bytes).unwrap();
                fs::write(dir.join(CONTENT), b"not content").unwrap();
            }
            if case == "behind a missing one" {
                fs::remove_file(dir.join(CONTENT)).unwrap();
            }
            let before = files(&dir);
            refused(store.load().map(|l| l.note).expect_err(case));
            refused(store.peek().map(|p| p.0).expect_err(case));
            assert_eq!(files(&dir), before, "{case}: nothing written, renamed or replaced");
            let _ = fs::remove_dir_all(dir);
        }
        // It comes after this version loaded the home: nothing is written over it (@engine-architect).
        let dir = temp("newer-later");
        let store = given(dir.clone());
        store.save(&pe_world::preset::home::starter()).unwrap();
        let opened = store.load().unwrap().content;
        for at in [LATER, CONTENT] {
            fs::write(dir.join(at), &newer_bytes).unwrap();
            let before = files(&dir);
            for wrote in [
                store.save(&Content::default()),
                store.write_current(&opened),
                store.keep_opened(&opened),
                store.save_settings(&Settings::default()),
            ] {
                refused(wrote.expect_err("over a newer one"));
            }
            assert_eq!(files(&dir), before, "{at}");
            fs::remove_file(dir.join(at)).unwrap();
        }
        let _ = fs::remove_dir_all(dir);
        // With no settings file, none is written; and an older kept save alone (no `content.bin`) doesn't start a new
        // home, whose saves would push it out.
        for name in [CONTENT.to_string(), format!("{CONTENT}.1")] {
            let dir = temp("newer-bare");
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join(&name), &newer_bytes).unwrap();
            refused(Store::at(dir.clone()).load().map(|l| l.note).expect_err(&name));
            assert_eq!(files(&dir).into_keys().collect::<Vec<_>>(), [name]);
            let _ = fs::remove_dir_all(dir);
        }
    }

    /// A home from a kit of before 2026-12-17 can hold a copied `World settings` (A9): its `Access` row had 4 bytes
    /// then, and a second `Limits` row is refused at any size. Either refuses the whole home; the load takes them off,
    /// and so does the map's read.
    #[test]
    fn a_home_holding_another_domain_s_settings_still_opens() {
        use pe_world::components::ids;
        use pe_world::preset::home::home_on;
        let opens = |c: &Content| {
            let line = pe_world::preset::genesis_line(b"a home's record");
            home_on(line, 5, pe_world::BlobStore::default(), pe_seams::Pos::ORIGIN, c).map(|_| ())
        };
        let dir = temp("settings-row");
        let store = given(dir.clone());
        let starter = pe_world::preset::home::starter();
        let mut with = starter.clone();
        for row in [(ids::LIMITS, 520u32.to_le_bytes().to_vec()), (ids::ACCESS, 1u32.to_le_bytes().to_vec())] {
            with.items[0].rows.push(row);
        }
        with.items[0].rows.sort_by_key(|r| r.0);
        assert!(opens(&with).is_err(), "the control: as saved, the whole home is refused");
        store.save(&with).unwrap();
        assert_eq!(store.peek().unwrap().1, starter, "the map's read goes without the rows too");
        let l = store.load().unwrap();
        assert_eq!(l.content, starter, "the object stays, without the rows");
        assert!(l.note.contains("settings out of 1 of its objects"), "{}", l.note);
        opens(&l.content).expect("the home opens");
        let _ = fs::remove_dir_all(dir);
    }

    /// One writer at a time (@shader-reviewer's L4): a second lock on the same home is refused until the first goes.
    #[test]
    fn the_home_lock_admits_one_holder_at_a_time() {
        let dir = temp("lock");
        let store = Store::at(dir.clone());
        let first = store.try_lock().unwrap().expect("the first lock");
        assert!(store.try_lock().unwrap().is_none(), "a second holder is refused");
        assert!(Store::at(dir.clone()).try_lock().unwrap().is_none(), "through another Store too");
        drop(first);
        assert!(store.try_lock().unwrap().is_some(), "free again once dropped");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn settings_round_trip_and_keep_unknown_keys() {
        let keys = vec![pe_seams::MemberKey([1; 32]), pe_seams::MemberKey([0xab; 32])];
        let mut s = Settings {
            label: "Robin's \"place\"".into(),
            browsable: true,
            private: false,
            invited: keys.clone(),
            domain: Some([0x5a; 16]),
            other: Vec::new(),
        };
        s.set("visibility", "\"lan\"");
        let back = Settings::decode(&s.encode());
        assert_eq!(back, s);
        assert_eq!(back.get("visibility"), Some("\"lan\""));
        assert_eq!(Settings::decode("label = \nbrowsable = maybe\n= x\n"), Settings::default());
        // (Remembered domains) A domain id that isn't 32 hex digits reads as none, so the next load makes one.
        assert_eq!(Settings::decode("domain = 5a5a\n").domain, None);
        assert_eq!(Settings::decode(&format!("domain = {}\n", "zz".repeat(16))).domain, None);
        // (The Private item) A file from before Private reads as Private with no list; a key it can't read is skipped.
        let old = Settings::decode("label = \"Robin\"\nbrowsable = false\n");
        assert_eq!((old.private, old.invited.len()), (true, 0));
        let k = crate::recent::hex32(&keys[1].0);
        assert_eq!(Settings::decode(&format!("invited = zz,{k}, 12\n")).invited, [keys[1]]);
    }
}
