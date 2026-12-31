//! My Domain's files (design domain-eng d1, 1.2; @coordinator-opus): the local home domain, kept in
//! `domains/home/` beside the identity file (the per-user data folder, app.md 4 step 2).
//!
//! - **`home.bin`**: the home's content, the player's own objects, as a file that only grows (pe-world's `savelog`): a
//!   save adds what changed, so it costs the same in a home of any size. A home in one piece (`content::Content`, as test
//!   builds wrote it before v0.3.0) is read too, and written as a growing one at the next save. The first run finds
//!   none and starts the home in the courtyard: the player chooses what else goes in it, from the built-ins that ship
//!   with the game (crate::mydomain's Built-ins tab; the user's rulings, 11-28).
//! - **`content.bin`** is the home as versions up to v0.2.1 kept it (content format 1). This one reads it once, to make
//!   `home.bin` from it, and never writes it: older versions go on opening it, and can't harm the newer home (release
//!   compatibility, A9; @world-model). **`home.from`** says which `content.bin` that was, so a change an older version
//!   makes to it later is noticed.
//! - **`domain.toml`**: the home's label and settings, a few `key = value` lines (strings quoted, `true`/`false`).
//!   Keys this build doesn't know are kept as they are, so an older build never drops a newer one's settings.
//! - **A save is whole or not there**: what is in the file is never written again, and a save that was cut off is left
//!   out ([`growing`]). Every save since the file's base can still be read from it.
//! - **A new base** replaces the file when a home opens whose base is over a day old, and when more of the file is out of
//!   date than not ([`growing`]). [`KEEP`] older files stay beside it, one of them at least a day old if there is one:
//!   what a player deleted, a picture too, stays in those until two newer bases have come. The full history is the M3+
//!   store's.
//! - **A damaged spot** costs what was written there: everything else in `home.bin` opens, what the file before it still
//!   has comes back, the page says so, and the damaged file is kept as below.
//! - **A damaged file never loses the home:** if `home.bin` doesn't decode, the newest older save that does is
//!   used, `content.bin` and its older saves last, and the damaged file is kept beside it as
//!   `home.bin.damaged-<unix seconds>` for a person to look at. Only when nothing decodes does the home start over.
//! - **A newer file isn't a damaged one** (release compatibility, A9): a home a later version saved doesn't open here,
//!   with a message that says so ([`Refused`]), and nothing in its folder is written, renamed or replaced.
//! - **One writer at a time** ([`LOCK`]): a home session takes `home.lock` (an OS file lock, so a crash releases it)
//!   before it reads the home, and its saver holds it while it runs; a write away from home takes it for that write. A second pe-app instance with the
//!   same identity then can't save over the first: its home session opens the home without writing ([`Store::read`]), runs
//!   unsaved and says so, and its writes are
//!   refused (@shader-reviewer's L4).
//! - **Swappable:** @fable-reviewer's git layout (M3+) replaces these files; nothing outside this module knows them.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use pe_world::components::{SimRange, Who};
use pe_world::content::{Content, ContentError, VERSION};
use pe_world::preset::courtyard::{COURT_FLOOR_Y, V0_2_0_TOP, court_y, courtyard, dawn_ambience};
use pe_world::preset::home::has_ground;

pub mod apart;
pub mod far;
mod files;
mod growing;
pub mod kept;
mod list;
pub mod merging;
pub mod packed;
pub mod places;
pub mod real;
pub mod sides;
pub mod versions;

/// The settings key saying the home has been given the courtyard (v0.2.0), once.
pub(crate) const COURTYARD_KEY: &str = "courtyard";
/// How near the origin a courtyard's court floor must be to count as placed before the origin moved (it was exactly
/// 0 then; now it is 3.9 m below).
const OLD_COURT_TOLERANCE: f64 = 0.01;

/// The home's folder, relative to the per-user data folder.
pub const DIR: [&str; 2] = ["domains", "home"];
/// The content file.
pub const CONTENT: &str = "home.bin";
/// The home as versions up to v0.2.1 kept it (module doc), with older saves of its own; read, never written.
pub const BEFORE: &str = "content.bin";
/// Which [`BEFORE`] this home was made from, or the player was last told of: its hash, or that there was none
/// ([`Store::before`], [`Store::told`]).
pub const FROM: &str = "home.from";
/// The settings file.
pub const SETTINGS: &str = "domain.toml";
/// How many older files are kept beside the current one.
pub const KEEP: usize = 2;
/// How many older saves test builds from before the file grew kept: they are read as well, until enough newer files are
/// there.
const OLDEST: usize = 5;
/// How far a file's time must be from the clock before a read can be kept by it: two saves within one tick of the file
/// clock leave the same time (15.6 ms on Windows). Under the page's refresh, so a save costs it one more read at most.
const TICK: std::time::Duration = std::time::Duration::from_millis(100);
/// The save a session opened from, which those builds kept too.
const OPENED: &str = "home.bin.opened";
/// `home.bin.before-update-<unix s>`: the home as it was before its file got a form that earlier versions of the game can't
/// read. No save replaces it.
const BEFORE_UPDATE: &str = "before-update";
/// The file whose OS lock marks the one writer of the home (module doc).
pub const LOCK: &str = "home.lock";

/// The home's write lock, held until dropped ([`Store::try_lock`]).
#[derive(Debug)]
pub struct Lock(fs::File);

/// Let go of by name, not only by closing the file: on Linux a program that is being started has a copy of every open
/// file for a moment, and the lock would last as long as that copy.
impl Drop for Lock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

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
    /// (The Private item) Who may join or browse the home: the invited for a new home (the user's 2 b, "home starts
    /// Private"), and for a `domain.toml` written before the setting existed, which never chose. Written as
    /// `private = true` or `false`, and for friends `friends = true` too, so a build from before friends were a choice
    /// opens such a home as invite only, never wider.
    pub who: Who,
    /// (The Private item) The home's invited list, kept here because its `World settings` root is scenery, which the
    /// save never keeps (@design-reviewer's H1): an invite lasts until an admin removes it, across openings. Written as
    /// `invited = <hex key>,<hex key>`; a key it can't read is skipped.
    pub invited: Vec<pe_seams::MemberKey>,
    /// Those of `invited` whom an admin invited by name, in a line of their own: `invited_by_name = <hex key>,...`. A
    /// file from before there was one names nobody.
    pub by_name: Vec<pe_seams::MemberKey>,
    /// The home's own network level ([`crate::address::HomeReach`]): LAN and VPN until its player chooses Anyone in the
    /// home itself. Written as `network = anyone`, only then.
    pub reach: pe_world::components::Reach,
    /// (Remembered domains) The home's lasting domain id, which every session of it carries in its genesis record and
    /// cards: made on the first load that finds none (a new home, or one saved before ids) and kept from then on.
    /// Written as `domain = <32 hex>`.
    pub domain: Option<[u8; 16]>,
    /// (Regions) How small something may look before it is gone, thousandths of a degree (pe-world's `SimRange`); 0 for no limit. The home's `World settings` root is
    /// scenery, so it is kept here. Written as `angle = 1000`. A new home starts with [`crate::genesis::new_range`]; one whose file says nothing, `None`, is from before there was an
    /// angle and opens without a limit.
    pub angle: Option<u32>,
    /// How large a thing may be there with a range (`SimRange::largest`), metres from its middle; 0, the default, for any size.
    /// Written as `largest = 1024`, only if it isn't 0.
    pub largest: u32,
    /// Lines this build doesn't read, kept in order.
    pub other: Vec<(String, String)>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            label: DEFAULT_LABEL.into(),
            browsable: false,
            who: Who::Invited,
            invited: Vec::new(),
            by_name: Vec::new(),
            reach: pe_world::components::Reach::Lan,
            domain: None,
            angle: None,
            largest: 0,
            other: Vec::new(),
        }
    }
}

impl Settings {
    /// Private and the invited list, as the world takes and gives them.
    pub fn access(&self) -> pe_world::preset::HomeAccess {
        let (invited, by_name) = (self.invited.clone(), self.by_name.clone());
        let (angle, largest) = (self.angle, self.largest);
        pe_world::preset::HomeAccess { who: self.who, invited, by_name, angle, largest, ..Default::default() }
    }

    fn set_access(&mut self, a: pe_world::preset::HomeAccess) {
        (self.who, self.invited, self.by_name) = (a.who, a.invited, a.by_name);
        (self.angle, self.largest) = (a.angle, a.largest);
    }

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
            self.who != Who::Anyone
        ));
        if self.who == Who::Friends {
            s.push_str("friends = true\n");
        }
        for (name, keys) in [("invited", &self.invited), ("invited_by_name", &self.by_name)] {
            if !keys.is_empty() {
                let keys: Vec<String> = keys.iter().map(|k| crate::recent::hex32(&k.0)).collect();
                s.push_str(&format!("{name} = {}\n", keys.join(",")));
            }
        }
        if self.reach != pe_world::components::Reach::Lan {
            s.push_str(&format!("network = {}\n", self.reach.as_str()));
        }
        if let Some(d) = &self.domain {
            s.push_str(&format!("domain = {}\n", d.iter().map(|b| format!("{b:02x}")).collect::<String>()));
        }
        if let Some(angle) = self.angle {
            s.push_str(&format!("angle = {angle}\n"));
        }
        if self.largest > 0 {
            s.push_str(&format!("largest = {}\n", self.largest));
        }
        for (k, v) in &self.other {
            s.push_str(&format!("{k} = {v}\n"));
        }
        s
    }

    /// Reads [`Settings::encode`]'s lines; a line it can't read is skipped, a missing key keeps its default.
    pub fn decode(text: &str) -> Settings {
        let (mut s, mut private, mut friends) = (Settings::default(), true, false);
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
                // One that this build can't read is none, as in a home from before there was one.
                "angle" => s.angle = v.parse().ok().filter(|a| *a <= pe_seams::presence::Reach::MOST_ANGLE),
                // As the test builds before v0.4.0 wrote it, in cells: 2 was near, 4 far, and 8 everything.
                "range" => {
                    s.angle = match v.parse().unwrap_or(0) {
                        2 => Some(2_000),
                        4 => Some(1_000),
                        n => Some(SimRange::of_cells(n).angle).filter(|a| *a > 0 && n < 8),
                    }
                }
                "largest" => s.largest = v.parse().unwrap_or(0),
                "network" => s.reach = pe_world::components::Reach::parse(v).unwrap_or(s.reach),
                "private" => private = v != "false",
                "friends" => friends = v == "true",
                "invited" | "invited_by_name" => {
                    let keys = v.split(',').filter_map(|k| crate::recent::unhex32(k.trim())).map(pe_seams::MemberKey);
                    *(if k == "invited" { &mut s.invited } else { &mut s.by_name }) = keys.collect();
                }
                _ if !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') => {
                    s.other.push((k.into(), v.into()));
                }
                _ => {}
            }
        }
        s.who = match (private, friends) {
            (false, _) => Who::Anyone,
            (true, true) => Who::Friends,
            (true, false) => Who::Invited,
        };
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
    /// An older version of the game changed its own home ([`BEFORE`]) since the player was last told ([`Store::told`]);
    /// that isn't in `content`.
    pub older_played: bool,
    /// Part of the home's file was damaged: `content` is all that could still be read.
    pub mended: bool,
    /// The older version's home as this found it ([`Store::before`]); `None` if it couldn't be read.
    pub before: Option<String>,
}

/// Which content [`Store::load`] opens and [`Store::peek`] shows ([`Store::pick`]).
enum Pick {
    /// `home.bin` decodes.
    Current(Content),
    /// Part of `home.bin` is damaged: what the rest holds, with this many objects from the file before it.
    Mended { content: Content, back: usize },
    /// An older save of it, `home.bin` being damaged (why) or missing (`None`).
    Older { name: String, content: Content, damaged: Option<String> },
    /// The home as an older version kept it, or an older save of that (`name`): no `home.bin`, or a damaged one (why).
    Before { name: String, content: Content, damaged: Option<String> },
    /// No content file and no older save: the first run.
    New,
    /// A content file is damaged (why) and no save decodes.
    Over(String),
}

/// The newest save that decodes among one file and its older saves ([`Store::newest`]).
enum Newest {
    /// The file itself.
    Itself(Content),
    /// The file itself, less a damaged part ([`Pick::Mended`]).
    Mended { content: Content, back: usize },
    /// An older save, the file being damaged (why) or missing (`None`).
    Older { name: String, content: Content, damaged: Option<String> },
    /// None decodes; why the file itself doesn't, if it is there.
    None(Option<String>),
}

/// The error for a home that another build saved and this one can't read ([`ContentError::other_build`]): [`Store::load`]
/// and [`Store::peek`] give it instead of opening or showing the home, and [`Store::save`] instead of writing over it.
/// Trying again won't help. It is known by its type ([`refusal`]), not by the error's kind, which Windows also gives when a
/// drive doesn't support an operation (@engine-architect).
#[derive(Debug)]
pub struct Refused(pub ContentError);

impl std::error::Error for Refused {}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.0 {
            ContentError::Newer(v) => write!(
                f,
                "a newer version of Primordial Engine saved this home (content format {v}; this version reads up to \
                 {VERSION}), so only that version or a later one opens it"
            ),
            e => write!(f, "this version can't read this home: {e}. The version that saved it still opens it"),
        }
    }
}

fn refused(e: ContentError) -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, Refused(e))
}

/// What `e` refuses the home for, if it is [`Refused`].
pub fn refusal(e: &io::Error) -> Option<&ContentError> {
    e.get_ref()?.downcast_ref::<Refused>().map(|r| &r.0)
}

/// The home's folder on disk.
#[derive(Clone, Debug)]
pub struct Store {
    dir: PathBuf,
    /// The home's file as last read or written, in a store that remembers it ([`Store::remembering`]).
    memory: Option<std::sync::Arc<growing::Memory>>,
    /// [`Store::with_tables`].
    tables: bool,
    /// How small something may look in a home that begins here ([`Settings::angle`]).
    new_range: Option<u32>,
    /// How long one file of a home with tables gets before the home goes on in another ([`files`]).
    part: u64,
}

/// The saved home as [`Store::current`] finds it.
pub enum Here {
    /// This store remembers its file and lists it: a write adds only what it changes.
    Listed,
    /// Read whole, and saved whole ([`Store::save`]): its file is in the old form, or this store remembers nothing.
    Read(Box<Content>),
}

/// The home's file was replaced under its lock, which no version of the game does.
fn replaced() -> io::Error {
    io::Error::other("its file was replaced just now; try again")
}

/// Which state of the saved home was read ([`Store::mark`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    /// The file's modification time.
    Time(SystemTime),
    /// The growing file's last piece, by its hash: every save adds one, and another file has another even where its name
    /// and its count are the same (an older copy put back that went on elsewhere).
    Pieces(pe_world::savelog::Tail),
}

impl Store {
    /// The home beside the identity file `identity` (`<its folder>/domains/home`).
    pub fn beside(identity: &Path) -> Store {
        let base = identity.parent().map_or_else(PathBuf::new, Path::to_path_buf);
        Store::at(DIR.iter().fold(base, |p, d| p.join(d)))
    }

    /// A home in `dir` itself (tests).
    pub fn at(dir: PathBuf) -> Store {
        Store { dir, memory: None, tables: false, new_range: crate::genesis::new_range(), part: files::PART }
    }

    /// This store, remembering the home between its reads and writes, and its clones with it: for a home that isn't running,
    /// whose player keeps and moves objects from elsewhere. The whole file is read at most once, then only what was added.
    pub fn remembering(mut self) -> Store {
        self.memory = Some(Default::default());
        self
    }

    /// This store, writing a home of which one place can be read without the rest, for regions. The present form of the file
    /// stays the game's until that is finished; whichever form a home has, both read it and add to it.
    pub fn with_tables(mut self) -> Store {
        self.tables = true;
        self
    }

    /// This store, with files of another length (tests).
    #[cfg(test)]
    pub(crate) fn in_files_of(mut self, part: u64) -> Store {
        self.part = part;
        self
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub(crate) fn content_path(&self) -> PathBuf {
        self.dir.join(CONTENT)
    }

    fn older(&self, k: usize) -> PathBuf {
        self.dir.join(format!("{CONTENT}.{k}"))
    }

    /// The home's content and settings, for whoever holds the home's lock ([`Store::try_lock`]), since it writes: a home
    /// an older version kept becomes `home.bin` ([`BEFORE`]), and the changes below are saved. With no content file (the
    /// first run) it is the courtyard (`pe_world::preset::courtyard`), written at once so the home exists from now on; a
    /// home saved before the courtyard gets it added once (`COURTYARD_KEY`), and a home whose courtyard has the court floor at the origin
    /// (saved before the origin moved to the platform's top) is lowered onto it. An error, with nothing written, when a
    /// later version saved it, or another build this one can't read ([`Refused`]).
    pub fn load(&self) -> io::Result<Loaded> {
        fs::create_dir_all(&self.dir)?;
        let l = self.open(true)?;
        if let Some(m) = &self.memory {
            m.settled.store(true, std::sync::atomic::Ordering::Release);
            if l.mended {
                m.mended.store(true, std::sync::atomic::Ordering::Release);
            }
        }
        Ok(l)
    }

    /// The part of the home around the place where its player arrives, if it is a home that things are there in only so far
    /// ([`Settings::angle`]) and its file can be read by place. `None`: it is to be opened whole, which every home can be. Nothing
    /// is written.
    pub fn load_part(&self) -> io::Result<Option<Loaded>> {
        let settings = self.read_settings()?;
        // The last two happen once to every home, by the whole of it.
        // Where it has no limit, or so small an angle that everybody is everywhere, all of it is near.
        let is_near = |a: &u32| matches!(pe_seams::presence::Reach::of_angle(*a), pe_seams::presence::Reach::Cells(_));
        let Some(angle) = settings.angle.filter(|a| settings.domain.is_some() && self.tables && is_near(a)) else {
            return Ok(None);
        };
        let near = |at| places::first_zone(at, angle);
        let content = match growing::open_part(&self.content_path(), |f| self.is_own(f), &near) {
            Ok(Some(c)) if c.unread.is_empty() && c.skipped_rows == 0 => c,
            Ok(_) => return Ok(None),
            // Whatever is wrong, opening the whole says it and mends it.
            Err(e) => {
                crate::err!("home: it can't be opened in part, so all of it is read: {e}");
                return Ok(None);
            }
        };
        let note = format!("opened with the {} objects around the arrival point", content.items.len());
        Ok(Some(Loaded { content, settings, note, older_played: false, mended: false, before: None }))
    }

    /// The home for a write from elsewhere, under the home's lock: as [`Store::load`] opens it, or, in a store that
    /// remembers a home it has loaded, that one with what was added since.
    pub fn current(&self) -> io::Result<Here> {
        if self.memory.as_ref().is_some_and(|m| m.settled.load(std::sync::atomic::Ordering::Acquire))
            && self.listed()?
        {
            return Ok(Here::Listed);
        }
        let content = self.load()?.content;
        Ok(if self.listed()? { Here::Listed } else { Here::Read(Box::new(content)) })
    }

    /// Whether this store remembers the home as its file is now, so that its list ([`Store::icons`]) is that file's.
    pub fn listed(&self) -> io::Result<bool> {
        Ok(self.followed(|_| ())?.is_some())
    }

    /// The map's icons of the home as this store last knew it. Waits for no disk.
    pub fn icons(&self) -> Vec<crate::mydomain::MapItem> {
        let icons = |m: &growing::Memory| m.icons.lock().unwrap_or_else(|e| e.into_inner()).values().cloned().collect();
        self.memory.as_deref().map_or_else(Vec::new, icons)
    }

    /// What `f` makes of the remembered home and its list, as its file is now; `None` when it isn't [`Store::listed`].
    fn with_list<T>(&self, f: impl FnOnce(&mut list::List, &pe_world::savelog::State) -> T) -> io::Result<Option<T>> {
        let Some(m) = &self.memory else { return Ok(None) };
        self.followed(|r| f(&mut m.list.lock().unwrap_or_else(|e| e.into_inner()), &r.state))
    }

    /// Where `piece` goes in a [`Here::Listed`] home: what `mydomain::spot::find` gives for the whole of it, from what is
    /// near the places it tries.
    pub fn place(&self, piece: &Content, wanted: Option<[f64; 2]>) -> io::Result<[f64; 3]> {
        let (at, looked) = self.with_list(|l, s| l.place(s, piece, wanted))?.ok_or_else(replaced)?;
        if let Some(m) = &self.memory {
            m.looked(looked);
        }
        Ok(at)
    }

    /// The number of the object in a [`Here::Listed`] home that `picked` is, if it is still as the map showed it. By the
    /// file's own entry; the list only says where to look when the pick is from before the home had numbers.
    pub fn find(&self, picked: &crate::mydomain::Picked) -> io::Result<Option<u64>> {
        use crate::mydomain::{Key, item_of};
        let found = self.with_list(|l, s| {
            let n = match picked.item.key {
                Key::Kept(n) => Some(n),
                _ => l.find(|i| picked.is(i)),
            }?;
            picked.is(&item_of(Key::Kept(n), s.top_view(n)?)).then_some(n)
        })?;
        Ok(found.flatten())
    }

    /// Object `n` of a [`Here::Listed`] home with everything under it, as `me` may have it.
    pub fn part(&self, n: u64, me: Option<pe_seams::MemberKey>) -> io::Result<Content> {
        self.with_list(|l, s| l.subtree(s, n, me))?.flatten().ok_or_else(replaced)
    }

    /// Adds `piece`'s objects to a [`Here::Listed`] home, under its lock, and writes only them.
    pub fn add(&self, piece: &Content) -> io::Result<()> {
        let add = |s: &pe_world::savelog::State| {
            let mut c = s.add(piece);
            if self.tables {
                c.mark_new(s);
            }
            Some((c.change, c.next))
        };
        self.direct(add)?.ok_or_else(replaced)
    }

    /// Moves top-level object `n` of a [`Here::Listed`] home, under its lock, to `at` ([`Content::move_top`]) and writes
    /// only it. Whether it is one that can be moved.
    pub fn move_top(&self, n: u64, at: [f64; 2]) -> io::Result<bool> {
        Ok(self.direct(|s| Some((s.move_top(n, at[0], at[1])?, s.next)))?.is_some())
    }

    /// The same home as [`Store::load`] opens, with nothing written: for a session while another instance holds the lock.
    pub fn read(&self) -> io::Result<Loaded> {
        self.open(false)
    }

    fn open(&self, write: bool) -> io::Result<Loaded> {
        // The same pick as `peek`, so what the map shows is what opens (pe-review-astra's area 07, 1). Before anything
        // is written, the settings file too: a later version's home is left as it is.
        let mut pick = self.pick()?;
        // A settings root copied into a home before 2026-12-17: the edit path refuses its rows, and the whole home with
        // them (A9). Off before anything is written, so `home.bin` never holds them (@engine-architect).
        let settings_rows = match &mut pick {
            Pick::Current(c)
            | Pick::Mended { content: c, .. }
            | Pick::Older { content: c, .. }
            | Pick::Before { content: c, .. } => c.strip_settings(),
            Pick::New | Pick::Over(_) => 0,
        };
        // The file is kept as it is before anything goes over it if this build can't read a part of it, such as its scripts:
        // the next save, here or by an object kept from another domain, won't have that part. And if it is from before this
        // build's components, with a value in it that no object may have now, put right as it was read.
        let changed = match &pick {
            Pick::Current(c) => Some((CONTENT, c)),
            Pick::Older { name, content: c, .. } => Some((name.as_str(), c)),
            _ => None,
        };
        let changed = changed.filter(|(_, c)| c.corrected > 0 || !c.unread.is_empty());
        let corrected = match changed {
            Some((from, c)) if write => {
                let kept = self.keep_aside(from, "whole")?;
                if !c.unread.is_empty() {
                    crate::err!("home: a part of {from} can't be read here; kept as {}", kept.display());
                }
                (c.corrected > 0).then(|| {
                    let n = c.corrected;
                    let kept = kept.display();
                    format!(
                        "put {n} of its objects right, which held a value they can't have now; {from} is kept as {kept}"
                    )
                })
            }
            _ => None,
        };
        let mut settings = match fs::read_to_string(self.dir.join(SETTINGS)) {
            Ok(t) => Settings::decode(&t),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                // Only a home that begins now. One that lost this file, or comes from an older version, has no limit.
                let angle = self.new_range.filter(|_| matches!(pick, Pick::New));
                let s = Settings { angle, ..Settings::default() };
                if write {
                    self.save_settings(&s)?;
                }
                s
            }
            Err(e) => return Err(e),
        };
        // The older version's home as it is now (@engine-architect).
        let (before, older_played) = if matches!(pick, Pick::Current(_) | Pick::Mended { .. } | Pick::Older { .. }) {
            // This home no longer needs that file, so one that can't be read doesn't keep it shut; whether it changed isn't
            // known then. A change is only noticed here: a load for a write from away has nobody to tell ([`Store::told`]).
            let before = self.before().ok();
            let known = fs::read_to_string(self.dir.join(FROM)).ok();
            let changed = known.is_some() && before.is_some() && known != before;
            (before, changed)
        } else {
            // `home.from` is written before `home.bin`: a stop between them leaves no `home.bin`, and the next open does it
            // again, so no `home.bin` stands without the one it came from.
            let before = self.before()?;
            if write {
                atomic_write(&self.dir.join(FROM), before.as_bytes())?;
            }
            (Some(before), false)
        };
        // A damaged file is copied aside, never renamed: the replacement then goes over it atomically, so a stop or a
        // failed write in between leaves the damaged file where it was and the next open picks the same save again.
        let mended = matches!(pick, Pick::Mended { .. });
        let (mut content, mut note) = match pick {
            Pick::Current(c) => (c, "opened".to_string()),
            Pick::New => {
                let c = courtyard();
                if write {
                    self.save(&c)?;
                }
                (c, "new home: the courtyard".to_string())
            }
            Pick::Mended { content: c, back } => {
                let aside = self.replace_damaged(write, Some("part of it is damaged".into()), &c)?;
                (c, format!("{aside}; opened all that could be read, {back} object(s) from the file before it"))
            }
            Pick::Older { name, content: c, damaged } => {
                let aside = self.replace_damaged(write, damaged, &c)?;
                (c, format!("{aside}; opened the save before it ({name})"))
            }
            Pick::Before { name, content: c, damaged: None } => {
                if write {
                    self.write_current(&c)?;
                }
                (c, format!("moved here from an older version's {name}, which stays as it was"))
            }
            Pick::Before { name, content: c, damaged } => {
                let aside = self.replace_damaged(write, damaged, &c)?;
                (c, format!("{aside}; opened an older version's {name}"))
            }
            Pick::Over(why) => {
                let c = courtyard();
                let aside = self.replace_damaged(write, Some(why), &c)?;
                (c, format!("{aside}; no older save did either: started over in the courtyard"))
            }
        };
        if let Some(corrected) = corrected {
            note.push_str("; ");
            note.push_str(&corrected);
        }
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
            if write {
                self.save(&content)?;
            }
            note.push_str("; the courtyard added");
            if moved > 0 {
                note.push_str(&format!(", {moved} of its objects moved onto the court"));
            }
        } else if let Some(court) = court_y(&content)
            && court.abs() < OLD_COURT_TOLERANCE
        {
            content.raise(-V0_2_0_TOP);
            content.append(&dawn_ambience(court - V0_2_0_TOP));
            if write {
                self.save(&content)?;
            }
            note.push_str(&format!(
                "; moved {V0_2_0_TOP:.1} m down onto the courtyard's new origin, the platform's top, \
                 and given its dawn ambience"
            ));
        }
        if settings.get(COURTYARD_KEY).is_none() {
            settings.set(COURTYARD_KEY, "1");
            if write {
                self.save_settings(&settings)?;
            }
        }
        // (Remembered domains) A home without a lasting id (new, or saved before ids) gets one now, kept from then on.
        if settings.domain.is_none() {
            settings.domain = Some(crate::genesis::fresh_domain().map_err(|e| io::Error::other(e.to_string()))?);
            // The home still opens when it can't be written: this id then lasts for this session only, as it does in a session
            // that writes nothing.
            if write && let Err(e) = self.save_settings(&settings) {
                let at = self.dir.join(SETTINGS);
                crate::err!(
                    "home: couldn't write the domain's lasting id to {}: {e}; the next load makes another",
                    at.display()
                );
            }
        }
        if older_played {
            note.push_str(&format!("; an older version changed its own {BEFORE} since, which isn't in this home"));
        }
        Ok(Loaded { content, settings, note, older_played, mended, before })
    }

    /// Keeps `before` ([`Loaded::before`]) as the older version's home the player knows of ([`FROM`]): for the home session,
    /// under its lock, once its page has the line about [`Loaded::older_played`]. A failure is no reason to stop: at worst
    /// the page says it again.
    pub fn told(&self, before: &str) {
        let path = self.dir.join(FROM);
        if !fs::read_to_string(&path).is_ok_and(|k| k == before) {
            let _ = atomic_write(&path, before.as_bytes());
        }
    }

    /// Puts `c` in the place of a `home.bin` that is missing or `damaged` (why), the damaged one copied aside first, and
    /// says which it was. Writes nothing unless `write`.
    fn replace_damaged(&self, write: bool, damaged: Option<String>, c: &Content) -> io::Result<String> {
        let there = self.content_path().exists();
        let kept = if write && there { Some(self.keep_damaged()?) } else { None };
        if write {
            self.write_current(c)?;
        }
        Ok(match (damaged, kept) {
            (None, _) => format!("{CONTENT} was missing"),
            (Some(why), None) => format!("{} didn't open ({why})", if there { CONTENT } else { BEFORE }),
            (Some(why), Some(kept)) => {
                format!("{CONTENT} didn't open ({why}); kept the damaged file as {}", kept.display())
            }
        })
    }

    /// The older version's `content.bin` as `home.from` names it: the hash of its bytes, damaged or not, or `none`.
    fn before(&self) -> io::Result<String> {
        match self.bytes(&self.dir.join(BEFORE)) {
            Ok(b) => {
                let hash = pe_world::components::BlobRef::of(&b).hash;
                Ok(hash.iter().map(|b| format!("{b:02x}")).collect())
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok("none".into()),
            Err(e) => Err(e),
        }
    }

    /// Which content the home opens, reading only: `home.bin` or the newest older save of it that decodes; else, as an
    /// older version kept it, `content.bin` or the newest older save of that; else a new courtyard (no file at all) or a
    /// start over (only damaged ones). [`Store::load`] and [`Store::peek`] both go by it. An error ([`Refused`]) when the
    /// save it comes to is another build's: an older save behind that one isn't this home as its player left it, and a
    /// new home would push it out of the kept saves.
    fn pick(&self) -> io::Result<Pick> {
        let damaged = match self.newest(CONTENT)? {
            Newest::Itself(c) => return Ok(Pick::Current(c)),
            Newest::Mended { content, back } => return Ok(Pick::Mended { content, back }),
            Newest::Older { name, content, damaged } => return Ok(Pick::Older { name, content, damaged }),
            Newest::None(damaged) => damaged,
        };
        Ok(match self.newest(BEFORE)? {
            Newest::Itself(content) | Newest::Mended { content, .. } => {
                Pick::Before { name: BEFORE.into(), content, damaged }
            }
            Newest::Older { name, content, .. } => Pick::Before { name, content, damaged },
            Newest::None(theirs) => damaged.or(theirs).map_or(Pick::New, Pick::Over),
        })
    }

    /// The names of `file`'s copies from before an update ([`BEFORE_UPDATE`]), the newest first.
    fn before_update(&self, file: &str) -> Vec<String> {
        let prefix = format!("{file}.{BEFORE_UPDATE}-");
        let names =
            fs::read_dir(&self.dir).into_iter().flatten().filter_map(|e| e.ok()?.file_name().into_string().ok());
        let mut all: Vec<(u64, String)> =
            names.filter_map(|n| Some((n.strip_prefix(&prefix)?.parse().ok()?, n))).collect();
        all.sort();
        all.into_iter().rev().map(|(_, n)| n).collect()
    }

    /// The newest save that decodes of the home kept in `file` (`CONTENT` or `BEFORE`): the file itself, its older saves
    /// `.1` to `.5`, then the one the last home session opened from (`.opened`), then the ones from before an update.
    fn newest(&self, file: &str) -> io::Result<Newest> {
        if file == CONTENT
            && let Some(c) = self.followed(|r| self.whole(r))?
        {
            return Ok(Newest::Itself(c));
        }
        let path = if file == CONTENT { self.newest_file()? } else { self.dir.join(file) };
        let damaged = match self.found(&path) {
            Ok(f) => match f {
                Ok(growing::Found { log: Some(mut log), .. }) if log.damaged => {
                    // What the file before it still has, if this one goes on from it.
                    let one = self.found(&self.dir.join(format!("{file}.1"))).ok();
                    let one = one.and_then(|f| f.ok()?.log).filter(|o| !o.damaged);
                    let back = one.map_or(0, |o| log.fill_from(&o));
                    return Ok(Newest::Mended { content: log.content(), back });
                }
                Ok(f) => {
                    if let Some(log) = f.log.filter(|_| file == CONTENT) {
                        self.remember(&log);
                    }
                    return Ok(Newest::Itself(f.content));
                }
                Err(e) if e.other_build() => return Err(refused(e)),
                Err(e) => Some(e.to_string()),
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        let kept = self.before_update(file);
        for name in (1..=OLDEST).map(|k| format!("{file}.{k}")).chain([format!("{file}.opened")]).chain(kept) {
            let Ok(f) = self.found(&self.dir.join(&name)) else { continue };
            match f {
                Ok(f) => return Ok(Newest::Older { name, content: f.content, damaged }),
                Err(e) if e.other_build() => return Err(refused(e)),
                Err(_) => {}
            }
        }
        Ok(Newest::None(damaged))
    }

    /// Copies the damaged `home.bin` aside as `home.bin.damaged-<unix s>`; the file itself stays until its replacement is
    /// written over it.
    fn keep_damaged(&self) -> io::Result<PathBuf> {
        self.keep_aside(CONTENT, "damaged")
    }

    /// Copies `home.bin` aside as `home.bin.whole-<unix s>`, for a home this build didn't open whole or put right:
    /// the next save won't have it as it was, and the older saves are overwritten after a few more.
    pub fn keep_whole(&self) -> io::Result<PathBuf> {
        self.keep_aside(CONTENT, "whole")
    }

    /// Copies all of the home's files as they are into a folder `unread-<unix s>` beside them, and says where. Those that nothing is
    /// written to any more are the same files with one more name, if the disk can do that.
    fn keep_all(&self) -> io::Result<PathBuf> {
        let into = self.dir.join(format!("unread-{}", unix_s()));
        fs::create_dir_all(&into)?;
        let mut any = false;
        for e in fs::read_dir(&self.dir)? {
            let e = e?;
            let name = e.file_name();
            let part = name.to_string_lossy().strip_prefix(CONTENT).map(|rest| rest.starts_with(".part-"));
            let to = into.join(&name);
            match part {
                Some(true) if fs::hard_link(e.path(), &to).is_ok() => {}
                Some(true) => atomic_write(&to, &fs::read(e.path())?)?,
                Some(false) if name == *CONTENT => {
                    atomic_write(&to, &fs::read(e.path())?)?;
                    any = true;
                }
                _ => {}
            }
        }
        if !any {
            return Err(io::ErrorKind::NotFound.into());
        }
        self.keep_few_unread();
        Ok(into)
    }

    /// Of the copies that [`Store::keep_all`] made the first stays, which has the least written over, and the newest three.
    fn keep_few_unread(&self) {
        let Ok(all) = fs::read_dir(&self.dir) else { return };
        let when = |e: &fs::DirEntry| e.file_name().to_str()?.strip_prefix("unread-")?.parse::<u64>().ok();
        let mut all: Vec<_> = all.filter_map(|e| e.ok()).filter_map(|e| Some((when(&e)?, e.path()))).collect();
        all.sort();
        for (_, old) in all.iter().take(all.len().saturating_sub(3)).skip(1) {
            if let Err(e) = fs::remove_dir_all(old) {
                crate::err!("home: {} wasn't deleted: {e}", old.display());
            }
        }
    }

    /// Copies `file` of the home aside as `home.bin.<why>-<unix s>`, whole and flushed. A copy with the same bytes, kept
    /// before (by a recovery that then failed, say, as on a full disk), is used again, so retries don't pile up copies.
    fn keep_aside(&self, file: &str, why: &str) -> io::Result<PathBuf> {
        let bytes = fs::read(self.dir.join(file))?;
        let prefix = format!("{CONTENT}.{why}-");
        for e in fs::read_dir(&self.dir)?.filter_map(Result::ok) {
            if e.file_name().to_string_lossy().starts_with(&prefix)
                && e.metadata().is_ok_and(|m| m.len() == bytes.len() as u64)
                && fs::read(e.path()).is_ok_and(|b| b == bytes)
            {
                return Ok(e.path());
            }
        }
        // Two within a second don't take each other's place.
        let mut names = (unix_s()..).map(|at| self.dir.join(format!("{prefix}{at}")));
        let kept = names.find(|n| !n.exists()).expect("a time without one");
        atomic_write(&kept, &bytes)?;
        Ok(kept)
    }

    /// The saved home without writing anything (the page's read; @shader-reviewer's M2): what
    /// [`Store::pick`] picks, else an empty home. With its [`Mark`], so a caller can keep it until the file changes: where
    /// that is the file's time, `None` with no file, and within `TICK` of the time itself, when another save could still
    /// leave the same time behind; the caller then reads it again.
    /// An error when the file is there but can't be read (another program holds it): what the home holds isn't known; and
    /// when another build saved it that this one can't read ([`Refused`]).
    pub fn peek(&self) -> io::Result<(Option<Mark>, Content)> {
        self.peek_at(SystemTime::now)
    }

    /// [`Store::peek`] with the clock given, asked after the file's time is read and before its bytes are.
    fn peek_at(&self, now: impl FnOnce() -> SystemTime) -> io::Result<(Option<Mark>, Content)> {
        let mtime = self.modified();
        let now = now();
        let mtime = mtime.filter(|&m| now.duration_since(m).unwrap_or_else(|e| e.duration()) >= TICK);
        // Both of one moment. The steps `open` takes on such a home change none that this version has written.
        if let Some((at, c)) = self.followed(|r| (r.tail, self.whole(r)))? {
            return Ok((Some(Mark::Pieces(at)), c));
        }
        let mut c = match self.pick()? {
            Pick::Current(c)
            | Pick::Mended { content: c, .. }
            | Pick::Older { content: c, .. }
            | Pick::Before { content: c, .. } => c,
            Pick::New | Pick::Over(_) => Content::default(),
        };
        c.strip_settings(); // as `load` does, so an object taken out from the map isn't refused for them
        if let Some((at, c)) = self.followed(|r| (r.tail, self.whole(r)))? {
            return Ok((Some(Mark::Pieces(at)), c));
        }
        Ok((mtime.map(Mark::Time), c))
    }

    /// Which state of the home its file has now, without reading what is known of it.
    pub fn mark(&self) -> Option<Mark> {
        match self.followed(|r| r.tail) {
            Ok(Some(at)) => Some(Mark::Pieces(at)),
            _ => self.modified().map(Mark::Time),
        }
    }

    /// Whether a write from elsewhere found the home's file damaged and mended it, once: the next opening finds it whole and
    /// has nothing to tell.
    pub fn was_mended(&self) -> bool {
        self.memory.as_ref().is_some_and(|m| m.mended.swap(false, std::sync::atomic::Ordering::AcqRel))
    }

    /// How many bytes of the home a store that remembers has read from the disk (tests).
    #[cfg(test)]
    pub(crate) fn bytes_read(&self) -> u64 {
        self.memory.as_ref().map_or(0, |m| m.bytes.load(std::sync::atomic::Ordering::Relaxed))
    }

    /// How many of the home's objects this store has gone over, each time counted (tests).
    #[cfg(test)]
    pub(crate) fn looked_at(&self) -> u64 {
        self.memory.as_ref().map_or(0, |m| m.looked_at.load(std::sync::atomic::Ordering::Relaxed))
    }

    /// Whether the kept list is the one built from the whole home (tests).
    #[cfg(test)]
    pub(crate) fn list_is_right(&self) -> bool {
        let both = self.with_list(|kept, s| (kept.ground(s), kept.clone())).unwrap().expect("a remembered home");
        let new = self.followed(|r| {
            let mut new = list::List::of(r);
            (new.ground(&r.state), new)
        });
        both == new.unwrap().expect("a remembered home")
    }

    /// The whole home as content, counted.
    fn whole(&self, r: &pe_world::savelog::Read) -> Content {
        if let Some(m) = &self.memory {
            m.looked(r.state.objects.len());
        }
        r.state.content().0
    }

    /// The current file's modification time, if there is one: `home.bin`'s, or before there is one, the older version's.
    pub fn modified(&self) -> Option<std::time::SystemTime> {
        let of = |file: &str| fs::metadata(self.dir.join(file)).and_then(|m| m.modified()).ok();
        of(CONTENT).or_else(|| of(BEFORE))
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

    /// Refuses ([`Refused`]) if `home.bin` is a later version's now: a backstop behind the lock, since the load refused
    /// one already (@engine-architect).
    fn not_newer(&self) -> io::Result<()> {
        use std::io::Read;
        let mut head = Vec::new();
        match fs::File::open(self.content_path()) {
            Ok(f) => self.count(f.take(18).read_to_end(&mut head)?),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        }
        pe_world::savelog::newer_format(&head).map_or(Ok(()), |v| Err(refused(ContentError::Newer(v))))
    }

    /// Saves `content` as the current home, for a home that isn't running: what changed is added to `home.bin`, or the
    /// file is written anew, the one before it kept. Refused, with nothing moved, over a later version's home.
    pub fn save(&self, content: &Content) -> io::Result<()> {
        self.put(content, true).map(drop)
    }

    /// [`Store::save`] over a missing or damaged `home.bin`, which takes no older file's place.
    fn write_current(&self, content: &Content) -> io::Result<()> {
        self.put(content, false).map(drop)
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
        fs::rename(&tmp, path)?;
        growing::sync_folder(path);
        Ok(())
    };
    // A write that fails leaves no part of a file behind.
    write().inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
}

/// What the page says of a home this build didn't open whole ([`pe_world::content::Content::place`],
/// [`Content::unread`]) or put right as it read it ([`Content::corrected`]), if so, with where the file is `kept` as it
/// was.
pub fn changed_line(content: &Content, placed: &pe_world::content::Placed, kept: Option<&Path>) -> Option<String> {
    let mut said = Vec::new();
    if !placed.left.is_empty() {
        let mut names: Vec<String> = Vec::new();
        for l in &placed.left {
            let name = content.item_view(l.item).map(|v| v.name).filter(|n| !n.is_empty());
            let name = name.unwrap_or_else(|| "an object without a name".into());
            if !names.contains(&name) {
                names.push(name);
            }
        }
        let more = names.len().saturating_sub(NAMED);
        names.truncate(NAMED);
        let more = if more > 0 { format!(" and {more} more") } else { String::new() };
        let what = if placed.left.len() == 1 { "One object".into() } else { format!("{} objects", placed.left.len()) };
        said.push(format!(
            "{what} of My Domain couldn't be opened, so you don't see it here: {}{more}.",
            names.join(", ")
        ));
    }
    if content.corrected > 0 {
        let what = if content.corrected == 1 { "One object".into() } else { format!("{} objects", content.corrected) };
        said.push(format!("{what} of My Domain held a value it can't have now, and got the nearest one that works."));
    }
    // One by one, or the section they are in as a whole.
    match content.unread.len() + placed.refused.len() {
        0 => {}
        1 if !content.unread.iter().any(|u| u == "scripts") => {
            said.push("A script of My Domain couldn't be read, so it isn't here.".to_string());
        }
        _ => said.push("Scripts of My Domain couldn't be read, so they aren't here.".to_string()),
    }
    if said.is_empty() {
        return None;
    }
    if let Some(name) = kept.and_then(Path::file_name) {
        said.push(format!("The file as it was is kept as {} in the home's folder.", name.to_string_lossy()));
    }
    Some(said.join(" "))
}

/// How many objects [`changed_line`] names.
const NAMED: usize = 3;

// ---- saving a running home -----------------------------------------------------------------------------------

/// How often a running home saves while anything changed (design d1, 1.2).
pub const SAVE_EVERY: std::time::Duration = std::time::Duration::from_secs(30);

/// What a running home saves from: the session's newest snapshot, less the home's scenery (pe-world's
/// `preset::home::scenery_ids`) and the members' hands and bodies (`content_roots`).
pub struct Job {
    store: Store,
    /// While the world that is shown isn't the player's own ([`merging`]).
    hold: std::sync::Arc<merging::Hold>,
    shared: std::sync::Arc<crate::api::ApiShared>,
    exclude: Vec<pe_seams::ObjectId>,
    /// The home's line and the seed it was built with, by which its objects' ids are known.
    built: (pe_seams::LineId, u64),
    /// The content the session opened with, until its first save.
    opened: std::sync::Mutex<Option<std::sync::Arc<Content>>>,
    /// The file as this session writes it, from its first save on. Held through a save: two at a time (the autosave and
    /// a "Keep in My Domain") would both write at the same place.
    running: std::sync::Mutex<Option<growing::Running>>,
    /// Held while `domain.toml` is read, changed and written back: the saver's thread and a caller of
    /// [`Saver::save_now`] would otherwise each write a file without the other's setting (@design-reviewer).
    writing: std::sync::Mutex<()>,
    /// (Q6) `domain.toml`'s browsable as last written, and whether the carry-over of it has ended
    /// (`crate::address::carry_browsable` sets it: the world seen at the file's value, or already there, or given up).
    /// Until then nothing is written back, so a save before the carry can't undo the file (@design-reviewer's M).
    browsable: std::sync::Mutex<bool>,
    carried: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// (The Private item) `domain.toml`'s word on who may join, and its invited list, as last written. The genesis set
    /// the world's from them, so there is no carry to wait for.
    who: std::sync::Mutex<pe_world::preset::HomeAccess>,
    /// `domain.toml`'s network level as last written, and the home's own now. Never the world's: another admin's change
    /// holds for the session, not for the home.
    reach: std::sync::Mutex<pe_world::components::Reach>,
    own_reach: crate::address::HomeReach,
    /// My Domain's page for this session, which says so for as long as saving fails ([`Saver::says_on`]).
    page: std::sync::OnceLock<std::sync::Arc<crate::mydomain::Service>>,
    /// Whether the last save failed, so the page's line is this job's to take down.
    failing: std::sync::atomic::AtomicBool,
    /// Whether what is in the home now failed to be saved; its settings alone don't count ([`Saver::unsaved`]).
    unsaved: std::sync::atomic::AtomicBool,
    /// For whoever plays in a part of the home ([`Saver::file`]).
    file: places::Shared,
    /// The game had a fault in the middle of a save: what it knew of the file may be half changed, so that is read again before the next.
    again: std::sync::atomic::AtomicBool,
    /// The next save has one (tests).
    #[cfg(test)]
    faults: std::sync::atomic::AtomicBool,
    /// No place can be read from the file by itself.
    #[cfg(test)]
    refuses: std::sync::atomic::AtomicBool,
}

/// How long a save waits for the simulation's state.
const STATE_WAIT: std::time::Duration = std::time::Duration::from_secs(1);

/// Why the last save of a session is made.
const SESSION_END: &str = "session end";

impl Job {
    /// The page's lasting line while the home isn't being saved: why, or `None` once it is again. Another line there (an
    /// older version's changes, say) stays.
    fn say(&self, line: Option<String>) {
        let was = self.failing.swap(line.is_some(), std::sync::atomic::Ordering::AcqRel);
        if let Some(p) = self.page.get()
            && (was || line.is_some())
        {
            p.warn(line);
        }
    }

    /// Saves the newest snapshot if it changed. An error says what isn't saved, objects or settings, in the page's words.
    fn save_latest(&self, why: &str) -> Result<(), String> {
        loop {
            let Some(times) = self.hold.free() else {
                // The network level is the home's, whatever world is shown.
                let unkept = self.keep_reach().map(|e| format!("Your domain's settings aren't being saved: {e}"));
                return unkept.map_or(Ok(()), Err);
            };
            // With no answer in time, the things alone: the piles stay as they were saved, and one that no longer fits its
            // things is refused as the home opens.
            let (snap, physics, old) = match self.shared.state_to_save(STATE_WAIT) {
                Some(s) => {
                    self.hold.said(times);
                    (s.world, s.physics, s.old)
                }
                None => {
                    let snap = self.shared.wait_newer(0, std::time::Duration::ZERO).1;
                    // What is old in it isn't known then: nothing of a part is saved by guess.
                    if self.hold.unsaid() || !snap.is_whole() {
                        let line = "Your changes here aren't being saved: the game didn't answer in time";
                        self.unsaved.store(true, std::sync::atomic::Ordering::Release);
                        self.say(Some(line.into()));
                        return Err(line.into());
                    }
                    (snap, None, Default::default())
                }
            };
            // Else another world was shown meanwhile.
            if let Some(r) = self.save_state(&snap, physics.as_ref(), why, Some(times), &old) {
                return r;
            }
        }
    }

    /// Saves `snap`, which is of the player's own world though the saver is held ([`merging`]).
    fn save_own(
        &self,
        snap: &std::sync::Arc<pe_world::WorldSnapshot>,
        physics: Option<&std::sync::Arc<pe_physics::Keyframe>>,
    ) -> Result<(), String> {
        self.save_state(snap, physics, "its own version", None, &Default::default()).unwrap_or(Ok(()))
    }

    /// `times`: how often the saver had been held before `snap` was taken, `None` for one that is the player's own world for
    /// sure. `None` comes back, and nothing is saved, if it was held since.
    fn save_state(
        &self,
        snap: &std::sync::Arc<pe_world::WorldSnapshot>,
        physics: Option<&std::sync::Arc<pe_physics::Keyframe>>,
        why: &str,
        times: Option<u64>,
        old: &std::collections::BTreeSet<pe_seams::CellKey>,
    ) -> Option<Result<(), String>> {
        // Looked at again behind the lock: a save that had begun when the player went over to another world may have that
        // one's state by now.
        let mut running = self.running.lock().unwrap_or_else(|e| e.into_inner());
        if times.is_some() && self.hold.free() != times {
            return None;
        }
        // A setting that can't be written is said too, though no object changed (@neon-reviewer).
        let (a, b) = (self.keep_browsable(snap.browsable()), self.keep_who(snap.home_access()));
        let unkept = a.or(b).or(self.keep_reach()).map(|e| format!("Your domain's settings aren't being saved: {e}"));
        let last = why == SESSION_END;
        // A fault would end the thread that saves, and nobody would hear of it: nothing would be saved from then on.
        let save = std::panic::AssertUnwindSafe(|| self.save_objects(&mut running, snap, physics, last, old));
        let saved = std::panic::catch_unwind(save).unwrap_or_else(|_| {
            *running = None;
            self.again.store(true, std::sync::atomic::Ordering::Release);
            Err(io::Error::other("the game had a fault while saving them; it tries again"))
        });
        Some(match saved {
            Ok(wrote) => {
                // Only a note on the page: a save that leaves scripts out has gone through, so the player may go on (Leave,
                // another domain).
                if let Some(p) = self.page.get() {
                    p.note(still_building(pe_world::savelog::unsaved_scripts(snap, &self.exclude)));
                }
                if let Some(w) = wrote {
                    let _writing = self.writing.lock().unwrap_or_else(|e| e.into_inner());
                    if let Err(e) = versions::saved_now(&self.store, w.missing) {
                        crate::err!("home: when it was saved wasn't noted: {e}");
                    }
                    let skipped = match w.skipped {
                        0 => String::new(),
                        n => format!("; {n} row(s) of scripts still being built, not saved yet"),
                    };
                    let missing = match w.missing {
                        0 => String::new(),
                        n => format!("; {n} part(s) of files not here yet, saved once they are"),
                    };
                    crate::out!(
                        "home: saved {} object(s) and {} pile(s) and took out {} ({} bytes, {why}){skipped}{missing}",
                        w.objects,
                        w.piles,
                        w.gone,
                        w.bytes
                    );
                }
                self.unsaved.store(false, std::sync::atomic::Ordering::Release);
                self.say(unkept.clone());
                unkept.map_or(Ok(()), Err)
            }
            Err(e) => {
                crate::err!("home: not saved ({why}): {e}");
                self.unsaved.store(true, std::sync::atomic::Ordering::Release);
                let line = format!("Your changes here aren't being saved: {e}");
                self.say(Some(line.clone()));
                Err(line)
            }
        })
    }

    fn save_objects(
        &self,
        running: &mut Option<growing::Running>,
        snap: &std::sync::Arc<pe_world::WorldSnapshot>,
        physics: Option<&std::sync::Arc<pe_physics::Keyframe>>,
        last: bool,
        old: &std::collections::BTreeSet<pe_seams::CellKey>,
    ) -> io::Result<Option<growing::Wrote>> {
        self.open_file(running)?;
        #[cfg(test)]
        assert!(!self.faults.swap(false, std::sync::atomic::Ordering::AcqRel), "a test wants it so");
        let Some(r) = running.as_mut() else { return Ok(None) };
        let notes = self.file.take_notes();
        r.set_past(&self.file.past(snap.steps()));
        r.note(&notes);
        r.leave_out(old);
        let wrote = r.save(&self.store, snap, physics, last);
        self.file.gives(r);
        match &wrote {
            Ok(_) if r.has_all() => self.file.is_saved(snap, old),
            Ok(_) => {}
            // They are said again: it doesn't matter how often, and what counts is the last.
            Err(_) => self.file.put_back(notes),
        }
        wrote
    }

    /// The home's file as this session writes it, opened if it isn't yet.
    fn running(&self) -> io::Result<std::sync::MutexGuard<'_, Option<growing::Running>>> {
        let mut running = self.running.lock().unwrap_or_else(|e| e.into_inner());
        self.open_file(&mut running)?;
        Ok(running)
    }

    fn open_file(&self, running: &mut Option<growing::Running>) -> io::Result<()> {
        if running.is_none() && self.again.load(std::sync::atomic::Ordering::Acquire) {
            // As it is on the disk by now: what this session wrote before the fault is in it.
            let content = self.store.read()?.content;
            *running = Some(growing::Running::open(&self.store, &content, self.built, self.exclude.clone())?);
            self.again.store(false, std::sync::atomic::Ordering::Release);
        }
        if running.is_none() {
            let mut opened = self.opened.lock().unwrap_or_else(|e| e.into_inner());
            let empty = Content::default();
            let content = opened.as_deref().unwrap_or(&empty);
            *running = Some(growing::Running::open(&self.store, content, self.built, self.exclude.clone())?);
            *opened = None;
        }
        Ok(())
    }
}

/// What My Domain's page says while the home has data of scripts whose first version is still being built: no save keeps it.
fn still_building(some: bool) -> Option<String> {
    some.then(|| "A script in your domain is still being built. It's saved once it runs.".into())
}

impl Job {
    /// (Q6) Writes the world's browsable `now` into `domain.toml` when it differs from the file's, once the carry-over
    /// has ended. The file is read again first, so a key another build wrote is kept.
    fn keep_browsable(&self, now: bool) -> Option<io::Error> {
        self.keep("browsable", &self.browsable, &self.carried, now, |s, v| s.browsable = v)
    }

    /// (The Private item) Writes who may join the world, and its invited list, into `domain.toml` when they differ from
    /// the file's.
    fn keep_who(&self, now: pe_world::preset::HomeAccess) -> Option<io::Error> {
        self.keep("who may join", &self.who, &crate::home::DONE, now, Settings::set_access)
    }

    /// Writes the home's own network level into `domain.toml` when it differs from the file's.
    fn keep_reach(&self) -> Option<io::Error> {
        let now = *self.own_reach.lock().unwrap_or_else(|e| e.into_inner());
        self.keep("network", &self.reach, &crate::home::DONE, now, |s, r| s.reach = r)
    }

    /// Writes setting `name`'s world value `now` into `domain.toml` (by `write`) when it differs from `said`, the
    /// file's as last written, once `carried` says its carry-over has ended. Why it couldn't, if it couldn't.
    fn keep<T: Clone + PartialEq + std::fmt::Debug>(
        &self,
        name: &str,
        said: &std::sync::Mutex<T>,
        carried: &std::sync::atomic::AtomicBool,
        now: T,
        write: impl FnOnce(&mut Settings, T),
    ) -> Option<io::Error> {
        if !carried.load(std::sync::atomic::Ordering::Acquire) {
            return None;
        }
        let mut said = said.lock().unwrap_or_else(|e| e.into_inner());
        if now == *said {
            return None;
        }
        let _writing = self.writing.lock().unwrap_or_else(|e| e.into_inner());
        // A file that is there but can't be read is left alone; `said` stands, so the next save tries again.
        let mut s = match self.store.read_settings() {
            Ok(s) => s,
            Err(e) => {
                crate::err!("home: {name} is {now:?}, but domain.toml couldn't be read, so it wasn't written: {e}");
                return Some(e);
            }
        };
        write(&mut s, now.clone());
        match self.store.save_settings(&s) {
            Ok(()) => {
                crate::out!("home: {name} is {now:?} now (domain.toml written)");
                *said = now;
                None
            }
            Err(e) => {
                crate::err!("home: {name} is {now:?}, but domain.toml wasn't written: {e}");
                Some(e)
            }
        }
    }
}

/// A running home's saver: a thread that saves every [`SAVE_EVERY`] while anything changed (the home's own network
/// level at once), and a last save when the session stops.
pub struct Saver {
    /// The home's write lock, released after the last save.
    _lock: Lock,
    job: std::sync::Arc<Job>,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Saver {
    /// Starts saving the home on `line` (built with `seed`) from `shared`'s snapshots into `store`. `opened` is the
    /// content the session started from, which counts as saved. `browsable` and `who` are `domain.toml`'s values
    /// and their carries' end flags; `own_reach` is the home's own network level, `domain.toml`'s now. `lock` is the
    /// home's, held since before `opened` was read ([`Store::load`]).
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        store: Store,
        lock: Lock,
        shared: std::sync::Arc<crate::api::ApiShared>,
        line: pe_seams::LineId,
        seed: u64,
        opened: std::sync::Arc<Content>,
        browsable: (bool, std::sync::Arc<std::sync::atomic::AtomicBool>),
        who: pe_world::preset::HomeAccess,
        own_reach: crate::address::HomeReach,
    ) -> std::io::Result<Saver> {
        use std::sync::atomic::{AtomicBool, Ordering};
        // A later version's home is known at once, so the page says that nothing will be saved.
        store.not_newer()?;
        let exclude = pe_world::preset::home::scenery_ids().to_vec();
        let reach = *own_reach.lock().unwrap_or_else(|e| e.into_inner());
        let job = std::sync::Arc::new(Job {
            store,
            hold: Default::default(),
            shared,
            exclude,
            built: (line, seed),
            opened: std::sync::Mutex::new(Some(opened)),
            running: Default::default(),
            writing: Default::default(),
            browsable: std::sync::Mutex::new(browsable.0),
            carried: browsable.1,
            who: std::sync::Mutex::new(who),
            reach: std::sync::Mutex::new(reach),
            own_reach,
            page: std::sync::OnceLock::new(),
            failing: Default::default(),
            unsaved: Default::default(),
            file: Default::default(),
            again: Default::default(),
            #[cfg(test)]
            faults: Default::default(),
            #[cfg(test)]
            refuses: Default::default(),
        });
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let (j, s) = (job.clone(), stop.clone());
        let thread = std::thread::Builder::new().name("pe-home-save".into()).spawn(move || {
            let mut next = std::time::Instant::now() + SAVE_EVERY;
            let mut failed = false;
            while !s.load(Ordering::Acquire) {
                std::thread::sleep(std::time::Duration::from_millis(250));
                if std::time::Instant::now() >= next {
                    let _ = j.save_latest("autosave");
                    next = std::time::Instant::now() + SAVE_EVERY;
                    failed = false;
                } else if !failed {
                    // The network level is written at once: a home set back to LAN and VPN stays so after a crash
                    // (@design-reviewer). A failed write waits for the autosave, which tries again and says so.
                    failed = j.keep_reach().is_some();
                }
            }
        })?;
        Ok(Saver { _lock: lock, job, stop, thread: Some(thread) })
    }

    /// From now on `page` says so while the home can't be saved.
    pub fn says_on(&self, page: std::sync::Arc<crate::mydomain::Service>) {
        let _ = self.job.page.set(page);
    }

    /// The home's file as the giver of places that aren't loaded (regions, [`places`]).
    pub fn file(&self) -> io::Result<places::FileSide> {
        places::FileSide::start(self.job.clone())
    }

    /// Which holds this saver while another world than the player's own is shown.
    pub fn hold(&self) -> std::sync::Arc<merging::Hold> {
        self.job.hold.clone()
    }

    /// What saves the home, for [`merging::Own::Home`].
    pub fn own(&self) -> merging::Own {
        merging::Own::Home(self.job.clone())
    }

    /// Whether changes made in the home aren't being saved now.
    pub fn unsaved(&self) -> bool {
        self.job.unsaved.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Saves now. An error says what isn't saved, so a caller about to close the home can keep it open instead.
    pub fn save_now(&self, why: &str) -> Result<(), String> {
        self.job.save_latest(why)
    }

    /// Stops the thread, then saves the session's last state.
    pub fn stop(mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        let _ = self.job.save_latest(SESSION_END);
    }
}

pub(crate) fn unix_s() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The home a file holds, in one piece or growing, and whether part of the file is damaged, so that this is only what
/// could still be read: for a reader of a copy somewhere (the Archive).
pub fn read_copy(bytes: &[u8]) -> Result<(Content, bool), ContentError> {
    growing::decode(bytes).map(|f| (f.content, f.log.is_some_and(|l| l.damaged)))
}

/// The most a home's file that starts with `head` can hold for a home of `most` bytes: a growing one also holds what is
/// out of date, up to as much again or [`growing::STALE`], whichever is more, before it is written anew.
pub fn file_limit(head: &[u8], most: u64) -> u64 {
    if pe_world::savelog::is_log(head) { most + most.max(growing::STALE) } else { most }
}

/// [`read_copy`] of one that reads (tests).
#[cfg(test)]
pub(crate) fn content_of(bytes: &[u8]) -> Content {
    read_copy(bytes).expect("a home").0
}

/// The starter objects as a later version would save them: a content format above this build's (tests).
#[cfg(test)]
pub(crate) fn newer_home() -> Vec<u8> {
    let mut b = pe_world::preset::home::starter().encode();
    b[16..18].copy_from_slice(&(VERSION + 1).to_le_bytes());
    b
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// The file of a domain that starts empty, saved when a test says so, and giving places from it.
    pub(crate) struct TestFile {
        dir: PathBuf,
        job: std::sync::Arc<Job>,
    }

    impl TestFile {
        /// `built`: the line and the seed of the world it is of.
        pub(crate) fn new(name: &str, built: (pe_seams::LineId, u64)) -> TestFile {
            let dir = temp(name);
            let w = pe_world::World::new(0, pe_world::BlobStore::default());
            let (_, mut job) = saver_of(&w, &Store::at(dir.clone()).with_tables());
            job.built = built;
            TestFile { dir, job: std::sync::Arc::new(job) }
        }

        /// From now on no place can be read from it by itself (case 43).
        pub(crate) fn refuses(&self) {
            self.job.refuses.store(true, std::sync::atomic::Ordering::Release);
        }

        /// The same of a home, whose scenery stands in no file.
        pub(crate) fn of_home(name: &str, built: (pe_seams::LineId, u64)) -> TestFile {
            let dir = temp(name);
            let w = pe_world::World::new(0, pe_world::BlobStore::default());
            let (_, mut job) = saver_of(&w, &Store::at(dir.clone()).with_tables());
            (job.built, job.exclude) = (built, pe_world::preset::home::scenery_ids().to_vec());
            TestFile { dir, job: std::sync::Arc::new(job) }
        }

        /// Reads these cells by themselves for the world `now`. Why they can't be, if so.
        pub(crate) fn reads(
            &self,
            now: &pe_world::WorldSnapshot,
            cells: &[(pe_seams::CellKey, bool)],
        ) -> Result<pe_world::savelog::SavedPlace, String> {
            let mut running = self.job.running.lock().unwrap();
            running.as_mut().ok_or("it isn't open")?.place(now, cells, &|_| true).map_err(|e| e.to_string())
        }

        pub(crate) fn elsewhere(&self) -> places::FromFile {
            places::FromFile::waiting(places::FileSide::start(self.job.clone()).unwrap())
        }

        pub(crate) fn save(&self, state: &crate::api::ToSave) {
            let mut running = self.job.running.lock().unwrap();
            self.job.save_objects(&mut running, &state.world, state.physics.as_ref(), false, &state.old).unwrap();
        }

        /// Each saved object without a parent, by its id: where the file, read whole, has it.
        pub(crate) fn places(&self) -> std::collections::BTreeMap<pe_seams::ObjectId, [f64; 3]> {
            // Not while others' places are being written to it.
            let _running = self.job.running.lock().unwrap();
            Self::places_in(&self.dir)
        }

        /// Whether the bytes of `r` are in it.
        pub(crate) fn has(&self, r: &pe_world::BlobRef) -> bool {
            let _running = self.job.running.lock().unwrap();
            let read = pe_world::savelog::read(&fs::read(self.dir.join(CONTENT)).unwrap()).unwrap();
            read.state.blobs.contains_key(&r.hash)
        }

        fn places_in(dir: &Path) -> std::collections::BTreeMap<pe_seams::ObjectId, [f64; 3]> {
            let r = pe_world::savelog::read(&fs::read(dir.join(CONTENT)).unwrap()).unwrap();
            assert!(!r.damaged);
            let place = |e: &pe_world::savelog::Entry| -> Option<[f64; 3]> {
                let row = e.rows.iter().find(|r| r.0 == pe_sim::ComponentId::TRANSFORM)?;
                Some(bytemuck::pod_read_unaligned::<pe_sim::Transform>(&row.1).pos)
            };
            let tops = r.state.objects.values().filter(|e| e.parent.is_none());
            let all: Vec<_> = tops.filter_map(|e| Some((e.id, place(e)?))).collect();
            let n = all.len();
            let by: std::collections::BTreeMap<_, _> = all.into_iter().collect();
            assert_eq!(by.len(), n, "nothing is in it twice");
            by
        }

        pub(crate) fn remove(self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pe-home-{name}-{}-{}", std::process::id(), unix_s()));
        let _ = fs::remove_dir_all(&d);
        d
    }

    /// Two saves within one tick of the file clock leave one time, so [`Store::peek`] gives a time to keep its read by
    /// only once the clock is well past it (or well before it: a clock set back). Red with the time always given.
    #[test]
    fn a_home_saved_just_now_is_read_again() {
        let dir = temp("tick");
        let store = Store::at(dir.clone());
        store.save(&pe_world::preset::home::starter()).unwrap();
        let at = store.modified().expect("the file's time");
        let ms = std::time::Duration::from_millis;
        let kept_by = |now: SystemTime| store.peek_at(|| now).unwrap().0;
        assert_eq!([at, at + ms(16), at - ms(16)].map(kept_by), [None; 3], "another save could have this time too");
        assert_eq!([at + ms(200), at - ms(200)].map(kept_by), [Some(Mark::Time(at)); 2], "no later save can");
        let _ = fs::remove_dir_all(dir);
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
            hold: Default::default(),
            shared: ports.shared.clone(),
            exclude: Vec::new(),
            built: (line, 0),
            opened: Default::default(),
            running: Default::default(),
            writing: Default::default(),
            browsable: std::sync::Mutex::new(true),
            carried: carried.clone(),
            who: std::sync::Mutex::new(Settings::default().access()),
            reach: std::sync::Mutex::new(pe_world::components::Reach::Lan),
            own_reach: std::sync::Arc::new(std::sync::Mutex::new(pe_world::components::Reach::Lan)),
            page: std::sync::OnceLock::new(),
            failing: Default::default(),
            unsaved: Default::default(),
            file: Default::default(),
            again: Default::default(),
            #[cfg(test)]
            faults: Default::default(),
            #[cfg(test)]
            refuses: Default::default(),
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
        // The home's own network level: none written while it is LAN and VPN, then the player's choice, and back.
        use pe_world::components::Reach;
        assert!(job.keep_reach().is_none());
        assert_eq!((read().reach, read().encode().contains("network")), (Reach::Lan, false));
        *job.own_reach.lock().unwrap() = Reach::Anyone;
        assert!(job.keep_reach().is_none());
        assert_eq!((read().reach, read().label.as_str(), read().get("future")), (Reach::Anyone, "Robin", Some("7")));
        *job.own_reach.lock().unwrap() = Reach::Lan;
        assert!(job.keep_reach().is_none());
        assert_eq!(read().reach, Reach::Lan);
        // Two threads that write different settings at once keep both: the second waits for the first's file.
        let (reading, begun) = std::sync::mpsc::channel();
        std::thread::scope(|t| {
            let first = t.spawn(|| {
                job.keep("who may join", &job.who, &crate::home::DONE, Default::default(), |s, to| {
                    reading.send(()).unwrap();
                    std::thread::sleep(std::time::Duration::from_millis(300));
                    s.set_access(to);
                })
            });
            begun.recv().unwrap();
            assert!(job.keep_browsable(false).is_none());
            assert!(first.join().unwrap().is_none());
        });
        assert_eq!((read().who, read().browsable), (Who::Anyone, false), "neither is lost");
        job.keep_browsable(true);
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

    /// The page of a running home whose world is `w`, and what saves it to `store`.
    pub(super) fn saver_of(w: &pe_world::World, store: &Store) -> (std::sync::Arc<crate::mydomain::Service>, Job) {
        let line = pe_seams::LineId(pe_seams::Hash([4; 32]));
        let facts = crate::api::Facts { world_name: "Home".into(), line, rate: pe_seams::SimRate::DEFAULT, me: None };
        let ports = crate::api::Ports::new(w.snapshot(w.frame()), facts, || {});
        let page = crate::mydomain::Service::new(true, store.clone(), ports.shared.clone(), Vec::new(), None);
        let page = std::sync::Arc::new(page);
        let job = Job {
            store: store.clone(),
            hold: Default::default(),
            shared: ports.shared.clone(),
            exclude: Vec::new(),
            built: (line, 0),
            opened: Default::default(),
            running: Default::default(),
            writing: Default::default(),
            browsable: std::sync::Mutex::new(false),
            carried: std::sync::Arc::default(),
            who: std::sync::Mutex::new(Settings::default().access()),
            reach: std::sync::Mutex::new(pe_world::components::Reach::Lan),
            own_reach: std::sync::Arc::new(std::sync::Mutex::new(pe_world::components::Reach::Lan)),
            page: std::sync::OnceLock::from(page.clone()),
            failing: Default::default(),
            unsaved: Default::default(),
            file: Default::default(),
            again: Default::default(),
            #[cfg(test)]
            faults: Default::default(),
            #[cfg(test)]
            refuses: Default::default(),
        };
        (page, job)
    }

    /// A home with a script is saved with it, and its page has nothing to say about that.
    #[test]
    fn a_home_with_a_script_is_saved_with_it() {
        use pe_world::edit::{Actor, AssetTarget, Op, Row, Target, Transaction};
        let dir = temp("scripted");
        let store = given(dir.clone());
        let keys = pe_seams::test_util::TestKeys::new(5, 1);
        let mut author = pe_seams::test_util::EntryBuilder::new(&keys, 0);
        let mut w = pe_world::World::new(0, pe_world::BlobStore::default());
        w.set_member(keys.key(0), pe_world::perm::EDITOR | pe_world::perm::ADMIN);
        let mut run = |w: &mut pe_world::World, ops| {
            let (label, preconditions, inline, blobs) = (None, vec![], vec![], vec![]);
            let t = Transaction { inline, actor: Actor::Person, label, preconditions, ops, blobs };
            let e = author.next(pe_seams::Class::Edit, w.frame(), bytes::Bytes::from(t.encode()));
            let (o, _) = w.apply_edit(w.frame(), &e);
            assert!(matches!(o, pe_seams::Outcome::Applied { .. }), "refused: {o:?}");
        };
        let archive: bytes::Bytes = pe_api::builds::archive_of("// a script").expect("packs").into();
        let v = pe_seams::Hash(pe_world::BlobRef::of(&archive).hash);
        let hash = |b| pe_seams::Hash([b; 32]);
        // A local one is there at once: nobody has to build it first.
        let commit = Op::commit_script(AssetTarget::New(0), None, archive, hash(1), hash(2), hash(3), w.frame().0);
        let tag = pe_world::script::tag_desc(&v);
        let row = Row { component: tag.id(), instance: 0, bytes: vec![] };
        run(&mut w, vec![Op::Register { components: vec![tag], modes: vec![] }, commit.as_local()]);
        run(&mut w, vec![Op::Create { new: 0, parent: Target::Root, index: None, rows: vec![row] }]);
        let (page, job) = saver_of(&w, &store);
        for _ in 0..2 {
            assert_eq!(job.save_latest("Leave"), Ok(()), "the second time with nothing new to write");
            assert_eq!(page.page().status, None);
        }
        let kept = store.load().unwrap().content;
        assert_eq!(kept.scripts.scripts.len(), 1, "with its script");
        assert_eq!(kept.scripts.rows.len(), 1, "and the script's row on its object");
        // Any other lasting line stays, and what fails is said first.
        page.warn(Some("another line".into()));
        assert_eq!(job.save_latest("Leave"), Ok(()));
        assert_eq!(page.page().status.as_deref(), Some("another line"));
        fs::write(dir.join(CONTENT), newer_home()).unwrap();
        assert!(job.save_latest("Leave").is_err());
        assert!(page.page().status.is_some_and(|l| l.contains("aren't being saved")));
        let _ = fs::remove_dir_all(dir);
    }

    /// The game has a fault in the middle of a save. The player is told, and the next save has everything, each thing once. Red with the fault let through:
    /// the thread that saves would end, and nothing would be saved from then on. And with the home opened anew from nothing.
    #[test]
    fn a_fault_while_saving_is_told_and_the_next_save_has_everything() {
        use pe_sim::Transform;
        let dir = temp("fault");
        let store = Store::at(dir.clone()).with_tables();
        let mut w = pe_world::World::new(0, pe_world::BlobStore::default());
        let (page, job) = saver_of(&w, &store);
        let make = |w: &mut pe_world::World, n: u128| {
            let x = pe_seams::ObjectId::from_u128((0xF0 + n) << 100);
            w.set_frame(pe_seams::Frame(w.frame().0 + 60));
            w.create(x, None, pe_seams::MemberKey::LOGIC, pe_world::GENESIS).unwrap();
            w.insert(x, Transform { pos: [n as f64, 1.0, 0.0], ..Transform::IDENTITY }).unwrap();
            x
        };
        let save = |w: &pe_world::World| {
            job.save_state(&w.snapshot(w.frame()), None, "autosave", None, &Default::default()).expect("not held")
        };
        let mut all = vec![make(&mut w, 1)];
        save(&w).unwrap();
        all.push(make(&mut w, 2));
        job.faults.store(true, std::sync::atomic::Ordering::Release);
        assert!(save(&w).is_err());
        assert!(job.unsaved.load(std::sync::atomic::Ordering::Acquire));
        assert!(page.page().status.is_some_and(|l| l.contains("aren't being saved: the game had a fault")));
        all.push(make(&mut w, 3));
        save(&w).unwrap();
        assert_eq!(page.page().status, None);
        let whole = pe_world::savelog::read(&fs::read(store.content_path()).unwrap()).unwrap();
        let mut saved: Vec<_> = whole.state.objects.values().map(|e| e.id).collect();
        saved.sort();
        assert_eq!(saved, all);
        let _ = fs::remove_dir_all(dir);
    }

    /// While a running home can't be saved (here a later version's file came in its place), its page says so, and stops
    /// once a save goes through (@engine-architect).
    #[test]
    fn a_running_home_that_can_t_be_saved_says_so_on_its_page_until_it_can() {
        let dir = temp("unsaved");
        let store = given(dir.clone());
        let mut w = pe_world::World::new(0, pe_world::BlobStore::default());
        w.set_frame(pe_seams::Frame(1));
        let (page, job) = saver_of(&w, &store);
        fs::write(dir.join(CONTENT), newer_home()).unwrap();
        let _ = job.save_latest("autosave");
        let line = page.page().status.expect("a line");
        assert!(line.contains("aren't being saved: a newer version"), "{line}");
        let unsaved = || job.unsaved.load(std::sync::atomic::Ordering::Acquire);
        assert!(unsaved(), "the world says it too (Saver::unsaved)");
        assert_eq!(fs::read(dir.join(CONTENT)).unwrap(), newer_home());
        fs::remove_file(dir.join(CONTENT)).unwrap();
        let _ = job.save_latest("autosave");
        assert_eq!(page.page().status, None);
        assert!(!unsaved() && dir.join(CONTENT).exists());
        // Nothing changed since: nothing is written.
        let was = fs::read(dir.join(CONTENT)).unwrap();
        let _ = job.save_latest("autosave");
        assert_eq!(fs::read(dir.join(CONTENT)).unwrap(), was);
        // The same for a setting that can't be written (a folder in the file's place), with no object changed.
        fs::remove_file(dir.join(SETTINGS)).unwrap();
        fs::create_dir(dir.join(SETTINGS)).unwrap();
        job.carried.store(true, std::sync::atomic::Ordering::Release);
        *job.browsable.lock().unwrap() = !job.shared.wait_newer(0, std::time::Duration::ZERO).1.browsable();
        let _ = job.save_latest("autosave");
        assert!(page.page().status.is_some_and(|l| l.contains("settings aren't being saved")));
        assert!(!unsaved(), "what was built is saved");
        fs::remove_dir(dir.join(SETTINGS)).unwrap();
        let _ = job.save_latest("autosave");
        assert_eq!(page.page().status, None);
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

    /// (Regions) A new home starts with an angle, and one from before there was any, or that lost its settings, says nothing of it: it opens without a limit. What was chosen stays, also no
    /// limit, and what the test builds wrote in cells is read.
    #[test]
    fn a_new_home_starts_with_an_angle_and_an_old_one_without() {
        assert_eq!([true, false].map(crate::genesis::range_of_new), [Some(1_000), None]);
        let dir = temp("new-range");
        let store = || Store { new_range: Some(1_000), ..Store::at(dir.clone()) };
        assert_eq!(store().load().unwrap().settings.angle, Some(1_000));
        assert_eq!(store().load().unwrap().settings.angle, Some(1_000), "written down");
        for chosen in [Some(100), Some(15_000), Some(0), None] {
            let mut s = store().read_settings().unwrap();
            s.angle = chosen;
            store().save_settings(&s).unwrap();
            assert_eq!(store().load().unwrap().settings.angle, chosen);
        }
        for (cells, angle) in [(2, Some(2_000)), (4, Some(1_000)), (3, Some(1_270)), (8, None), (0, None)] {
            assert_eq!(Settings::decode(&format!("range = {cells}")).angle, angle, "{cells} cells");
        }
        fs::remove_file(dir.join(SETTINGS)).unwrap();
        assert_eq!(store().load().unwrap().settings.angle, None, "a home without its settings isn't a new one");
        let old = temp("old-range");
        given(old.clone());
        let store = Store { new_range: Some(1_000), ..Store::at(old.clone()) };
        assert_eq!(store.load().unwrap().settings.angle, None, "saved before there was one");
        let _ = (fs::remove_dir_all(dir), fs::remove_dir_all(old));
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

    /// What two released versions saved, as this one opens it: "0.2.1" and "0.3.0".
    pub(crate) fn as_older_versions_saved() -> [(&'static str, Content); 2] {
        let v0_2_1: &[u8] = include_bytes!("../../pe-world/tests/data/home-v0.2.1.bin");
        let v0_3_0: &[u8] = include_bytes!("../../pe-world/tests/data/home-v0.3.0.bin");
        [("0.2.1", BEFORE, v0_2_1), ("0.3.0", CONTENT, v0_3_0)].map(|(version, name, saved)| {
            let dir = temp(&format!("opened-{version}"));
            let store = given(dir.clone());
            fs::write(dir.join(name), saved).unwrap();
            if name == CONTENT {
                fs::write(dir.join(FROM), "none").unwrap();
            }
            let l = store.load().unwrap();
            assert_eq!(l.settings.angle, None, "it says nothing of an angle");
            assert!(!l.content.items.is_empty() && l.content.unread.is_empty(), "{}", l.note);
            let _ = fs::remove_dir_all(dir);
            (version, l.content)
        })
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
        assert_eq!((again.content.items, again.note.as_str()), (l.content.items, "opened"), "lowered once");
        // The courtyard removed before the origin moved: the plain floor, at the origin, under its own objects.
        let dir2 = temp("origin-bare");
        let bare = given(dir2.clone());
        bare.save(&box_).unwrap();
        let l = bare.load().unwrap();
        assert_eq!((l.content.items, l.note.as_str()), (box_.items, "opened"));
        let _ = fs::remove_dir_all(dir);
        let _ = fs::remove_dir_all(dir2);
    }

    /// The content decides, not the settings (@engine-architect's M1): a lowered home whose `home.bin` is then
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
        assert!(l.note.contains("opened the save before it (home.bin.1)"), "{}", l.note);
        assert!(l.note.ends_with(LOWERED), "{}", l.note);
        assert_lowered(&l.content, &box_);
        // Asked for on the court: this fixture has no outer ground, so past its rings the plain floor, lower, counts.
        let at = crate::mydomain::keep(&store, &box_, Some([3.0, 3.0])).unwrap();
        let saved = store.load().unwrap().content;
        let kept = saved.tops().last().unwrap();
        let ground = crate::mydomain::spot::ground_at(&saved, at[0], at[2]).expect("ground under it");
        assert!(ground > OLD_COURT - 0.1, "on the lowered court or above it: {ground}");
        let rests = box_.top_view(0).unwrap().pos[1] + ground;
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
        // In one piece, as every version that made such a home saved it.
        fs::write(store.content_path(), old.encode()).unwrap();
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

    /// Puts `c` beside the home as its older file `k`.
    fn older_file(store: &Store, k: usize, c: &Content) {
        fs::write(store.older(k), c.encode()).unwrap();
    }

    /// The first `n` items of a content whose objects have nothing under them.
    fn first(c: &Content, n: usize) -> Content {
        let mut c = c.clone();
        c.items.truncate(n);
        c
    }

    /// A save adds to the file and leaves what is in it; one that changes nothing writes nothing.
    #[test]
    fn a_save_only_adds_to_the_file() {
        let dir = temp("adds");
        let store = given(dir.clone());
        let starter = pe_world::preset::home::starter();
        store.save(&starter).unwrap();
        let one = fs::read(dir.join(CONTENT)).unwrap();
        let mut moved = starter.clone();
        assert!(moved.move_top(0, 5.0, 5.0));
        store.save(&moved).unwrap();
        let two = fs::read(dir.join(CONTENT)).unwrap();
        assert!(two.starts_with(&one) && two.len() - one.len() < 2000, "{} and {}", one.len(), two.len());
        store.save(&moved).unwrap();
        assert_eq!(fs::read(dir.join(CONTENT)).unwrap(), two);
        assert_eq!((content_of(&one), content_of(&two)), (starter, moved), "both can be read from it");
        assert_eq!(names(&dir), [SETTINGS, CONTENT]);
        let _ = fs::remove_dir_all(dir);
    }

    /// (@engine-architect) A save that was cut off is taken off the file before the next is added, whatever is left of it:
    /// the next one opens, and nothing is said to be damaged. Red without the `set_len`.
    #[test]
    fn a_save_that_was_cut_off_is_gone_before_the_next() {
        let dir = temp("cut");
        let store = given(dir.clone());
        let mut c = pe_world::preset::home::starter();
        store.save(&c).unwrap();
        let good = fs::read(dir.join(CONTENT)).unwrap();
        assert!(c.move_top(0, 5.0, 5.0));
        store.save(&c).unwrap();
        let whole = fs::read(dir.join(CONTENT)).unwrap();
        for cut in [good.len() + 1, good.len() + 60, whole.len() - 1] {
            fs::write(dir.join(CONTENT), &whole[..cut]).unwrap();
            assert_eq!(store.peek().unwrap().1, content_of(&good));
            assert!(c.move_top(1, 7.0, cut as f64 / 1000.0));
            store.save(&c).unwrap();
            let l = store.load().unwrap();
            assert_eq!((l.content, l.note.as_str(), l.mended), (c.clone(), "opened", false), "cut at {cut}");
        }
        let _ = fs::remove_dir_all(dir);
    }

    /// (@engine-architect's High) A damaged spot in the file costs what was written there: the rest opens, the page is told, and the damaged file is kept.
    #[test]
    fn a_damaged_spot_costs_only_what_was_written_there() {
        let dir = temp("spot");
        let store = given(dir.clone());
        let mut c = pe_world::test_util::big_home(4000, 0, 0);
        store.save(&c).unwrap();
        for k in 0..5 {
            assert!(c.move_top(3990 + k, 80.0, f64::from(k)));
            store.save(&c).unwrap();
        }
        let good = fs::read(dir.join(CONTENT)).unwrap();
        let mut bad = good.clone();
        bad[good.len() / 2] ^= 1;
        fs::write(dir.join(CONTENT), &bad).unwrap();
        let l = store.load().unwrap();
        assert!(l.mended && l.note.contains("part of it is damaged"), "{}", l.note);
        assert!((1500..4000).contains(&l.content.items.len()), "{}", l.content.items.len());
        for k in 0..5 {
            let there =
                l.content.tops().filter_map(|t| l.content.top_view(t)).any(|v| v.pos == [80.0, 0.0, f64::from(k)]);
            assert!(there, "{k}: a later save is read behind the damage");
        }
        let kept = names(&dir).into_iter().find(|n| n.starts_with("home.bin.damaged-")).expect("a copy");
        assert_eq!(fs::read(dir.join(kept)).unwrap(), bad);
        assert!(!store.load().unwrap().mended, "said once: the file is whole again");

        // With a file before it, what the spot held in the base comes back from there.
        store.save(&c).unwrap();
        let p = store.put(&c, true).unwrap();
        store.new_base(p.log.at.next_file(), &p.state.base(), p.state.next, true).unwrap();
        let mut bad = fs::read(dir.join(CONTENT)).unwrap();
        let mid = bad.len() / 2;
        bad[mid] ^= 1;
        fs::write(dir.join(CONTENT), &bad).unwrap();
        let l = store.load().unwrap();
        assert!(l.mended && !l.note.contains(" 0 object(s)"), "{}", l.note);
        assert_eq!(l.content.items.len(), 4000);
        let _ = fs::remove_dir_all(dir);
    }

    /// The piles of its home at save `k`: ten of a hundred objects each, and every one says `k` throughout, so that one
    /// from another save, or a part of one, shows. For the file, what the physics wrote is any bytes.
    fn piles_of(k: u32) -> Vec<pe_world::piles::Pile> {
        use pe_world::piles::{On, Pile};
        let pile = |p: u64| Pile {
            members: (100 * p..100 * (p + 1)).collect(),
            on: vec![On::Scenery(0)],
            bytes: k.to_le_bytes().repeat(5_000),
        };
        (0..10).map(pile).collect()
    }

    /// The program of [`a_killed_program_never_costs_the_home`]: saves without pause, every fifth time as a new base, and
    /// says each number once its save is done.
    fn save_until_killed(dir: &Path) -> ! {
        use std::io::Write;
        let tables = std::env::var_os(TABLES).is_some();
        let store = Store::at(dir.to_path_buf());
        if std::env::var_os(TABLES).is_some_and(|t| t == IN_FILES) {
            save_in_files_until_killed(&store.with_tables().in_files_of(FILE));
        }
        let store = if tables { store.with_tables() } else { store };
        // Every object moves with every save, so a save is large, and one that counted in part would show.
        let mut c = pe_world::test_util::big_home(KILLED, 0, 0);
        let mut out = io::stdout();
        for k in 1u32..=u32::MAX {
            (0..KILLED).for_each(|n| assert!(c.move_top(n, f64::from(k), 0.0)));
            c.piles = piles_of(k);
            writeln!(out, "\nsaving {k}").and_then(|()| out.flush()).unwrap();
            let p = store.put(&c, true).unwrap();
            let mut log = p.log;
            if k % 5 == 0 {
                log = store.new_base(log.at.next_file(), &p.state.base(), p.state.next, true).unwrap();
            }
            if tables && k % 3 > 0 {
                use pe_world::savelog::by_place::{Stand, update};
                let cell = pe_seams::Pos::ORIGIN.cell(i32::try_from(k % 9).unwrap()).unwrap();
                let since = log.unlisted().unwrap();
                let stand = p.state.objects.keys().map(|n| (*n, Stand::In(cell))).collect();
                log.table(&store, |disk, len, at| update(disk, len, at, &since, &stand, 0)).unwrap();
            }
            writeln!(out, "\nsaved {k}").and_then(|()| out.flush()).unwrap();
        }
        unreachable!()
    }

    /// The same for a home in several files, as a running home saves it. With every save each object moves, so files begin and
    /// go all the time.
    fn save_in_files_until_killed(store: &Store) -> ! {
        use std::io::Write;
        let line = pe_seams::LineId(pe_seams::Hash([4; 32]));
        let exclude = pe_world::preset::home::scenery_ids().to_vec();
        let mut c = pe_world::test_util::big_home(KILLED, 0, 0);
        store.put(&c, true).unwrap();
        let mut r = growing::Running::open(store, &c, (line, 5), exclude).unwrap();
        let mut out = io::stdout();
        for k in 1u32..=u32::MAX {
            (0..KILLED).for_each(|n| assert!(c.move_top(n, f64::from(k), 0.0)));
            let blobs = pe_world::BlobStore::default();
            let w = pe_world::preset::home::home_on(line, 5, blobs, pe_seams::Pos::ORIGIN, &c).unwrap().world;
            let snap = w.snapshot(pe_seams::Frame(0));
            writeln!(out, "\nsaving {k}").and_then(|()| out.flush()).unwrap();
            r.save(store, &snap, None, false).unwrap();
            writeln!(out, "\nsaved {k}").and_then(|()| out.flush()).unwrap();
        }
        unreachable!()
    }

    /// (@engine-architect) On the real disk: a program that saves without pause is killed at a random moment, over and
    /// over in one folder. Each time the home opens whole, as the last save it had reported or the one after.
    #[test]
    fn a_killed_program_never_costs_the_home() {
        if let Some(dir) = std::env::var_os(SAVES_IN) {
            save_until_killed(Path::new(&dir));
        }
        for how in ["", "1", IN_FILES] {
            kills(25, how);
        }
    }

    /// [`a_killed_program_never_costs_the_home`] at length, for a change to how the home is written: minutes.
    #[test]
    #[ignore = "minutes long"]
    fn three_hundred_kills_never_cost_the_home() {
        for how in ["", "1", IN_FILES] {
            let inside = kills(300, how);
            assert!(inside >= 30, "only {inside} kills came during a save, which proves little");
        }
    }

    /// The folder a program started by [`kills`] saves in.
    const SAVES_IN: &str = "PE_HOME_SAVES_IN";
    /// Set for one that writes tables of contents too.
    const TABLES: &str = "PE_HOME_TABLES";
    /// What it is set to for one whose home is in several files, each about this long.
    const IN_FILES: &str = "in files";
    const FILE: u64 = 400_000;
    /// The objects of its home.
    const KILLED: u32 = 1000;

    /// Gives how many of the kills came during a save.
    fn kills(rounds: u32, how: &str) -> u32 {
        use std::io::BufRead;
        let (tables, in_files) = (!how.is_empty(), how == IN_FILES);
        let dir = temp(&format!("killed-{rounds}-{}", how.replace(' ', "-")));
        let store = given(dir.clone());
        let store = if tables { store.with_tables() } else { store };
        let (mut inside, mut cut, mut by_place, mut went, mut x) = (0, 0, 0, 0, 0x9e37_79b9_7f4a_7c15u64);
        for round in 0..rounds {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "home::tests::a_killed_program_never_costs_the_home", "--nocapture"])
                .env(SAVES_IN, &dir)
                .envs(tables.then_some((TABLES, how)))
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap();
            let mut out = io::BufReader::new(child.stdout.take().unwrap());
            let (first, saved) = std::sync::mpsc::channel();
            let read = std::thread::spawn(move || {
                let (mut s, mut line) = (String::new(), 0);
                while out.read_line(&mut s).is_ok_and(|n| n > 0) {
                    if s[line..].starts_with("saved ") {
                        let _ = first.send(());
                    }
                    line = s.len();
                }
                s
            });
            // However slow this machine is, the time runs from its first save on.
            let long = std::time::Duration::from_secs(120);
            saved.recv_timeout(long).unwrap_or_else(|e| panic!("round {round}: it saved nothing: {e}"));
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            std::thread::sleep(std::time::Duration::from_micros(x % 200_000));
            child.kill().unwrap();
            child.wait().unwrap();
            let said = read.join().unwrap();
            // A line may be cut off too; only a whole one is a report.
            let whole = said.rfind('\n').map_or("", |n| &said[..n]);
            let last: Option<u32> = whole.lines().filter_map(|l| l.strip_prefix("saved ")?.parse().ok()).next_back();
            let begun = whole.lines().filter(|l| l.starts_with("saving ")).count();
            inside += u32::from(begun > whole.lines().filter(|l| l.starts_with("saved ")).count());
            let Some(last) = last else { continue }; // killed before its first save was done
            let disk = files::OnDisk::open(&store.newest_file().unwrap()).unwrap();
            let r = disk.read().unwrap().unwrap_or_else(|e| panic!("round {round}: {e}"));
            cut += u32::from((r.good as u64) < disk.len);
            went += u32::from(disk.begin().seq > 0);
            // By its table too wherever that is the last whole thing in the file: falling back would hide a fault there.
            if r.at.table.is_some_and(|t| t > 0 && t == r.tail.from as u64) {
                let mut o = disk.by_place(disk.len).unwrap_or_else(|e| panic!("round {round}: its table: {e:?}"));
                let cells: Vec<_> = (0..9).map(|l| pe_seams::Pos::ORIGIN.cell(l).unwrap()).collect();
                assert_eq!(o.near(&cells).unwrap().state, r.state, "round {round}");
                by_place += 1;
            }
            let l = store.load().unwrap();
            assert!(!l.mended && l.note == "opened", "round {round}: {}", l.note);
            let at: Vec<f64> = l.content.tops().filter_map(|t| l.content.top_view(t)).map(|v| v.pos[0]).collect();
            assert_eq!(at.len(), KILLED as usize, "round {round}");
            assert!(at[0] == f64::from(last) || at[0] == f64::from(last + 1), "round {round}: {} after {last}", at[0]);
            assert!(at.iter().all(|x| *x == at[0]), "round {round}: part of a save counted");
            let piles = if in_files { Vec::new() } else { piles_of(at[0] as u32) };
            assert!(l.content.piles == piles, "round {round}: the piles are of the same save");
        }
        eprintln!("{rounds} kills, {inside} of them during a save, {cut} of those left part of one in the file");
        if tables {
            eprintln!("{by_place} of them opened by the table");
            assert!(by_place * 8 > rounds, "only {by_place} of {rounds} ended with a table, which proves little");
        }
        if in_files {
            eprintln!("in {went} of them the home's beginning had gone");
            assert!(went * 4 > rounds, "only {went} of {rounds}, which proves little");
        }
        let _ = fs::remove_dir_all(dir);
        inside
    }

    /// A home that is saved in files of 60 kB: what it holds is where it was last put, whole and by place, for this session and
    /// the next, while its oldest files go and it takes no more than about twice what counts.
    #[test]
    fn a_large_home_is_in_several_files() {
        let t = InFiles::new("in-files");
        let (mut c, mut r) = t.start(400);
        let mut most = 0;
        for k in 0..400u32 {
            // Three quarters of them never move, so what still counts has to be saved again.
            assert!(c.move_top(k * 7 % 100, f64::from(k), -300.0));
            if k % 5 == 0 {
                (0..60).for_each(|n| assert!(c.move_top(n, f64::from(k), -300.0)));
            }
            t.save(&mut r, &c);
            if k % 97 == 0 {
                r = t.open(&c);
            }
            if k % 20 == 0 {
                t.is(&c, &format!("save {k}"));
            }
            let parts = names(&t.dir).into_iter().filter(|n| n == CONTENT || n.contains(".part-"));
            let now: u64 = parts.map(|n| fs::metadata(t.dir.join(n)).unwrap().len()).sum();
            most = most.max(now);
        }
        t.is(&c, "in the end");
        let disk = files::OnDisk::open(&t.dir.join(CONTENT)).unwrap();
        let live = pe_world::savelog::encode(
            &mut pe_world::savelog::At::first([1; 8]),
            &disk.read().unwrap().unwrap().state.base(),
            0,
            0,
            true,
        );
        println!("{} bytes count, the home took up to {most}", live.len());
        assert!(disk.begin().seq > 0, "its beginning went");
        assert!(most < 4 * live.len() as u64 + 5 * InFiles::LONG, "{most} for {}", live.len());
    }

    /// (@engine-architect) What can happen to a home in several files: an older `home.bin` is put back beside
    /// later parts, there is none at all, it is copied without its parts, or the newest table is damaged. Red without the
    /// piece before that each file names, with parts taken for no home, with a beginning that only the table says.
    #[test]
    fn a_home_in_several_files_is_known_by_what_they_hold() {
        let t = InFiles::new("in-files-odd");
        let (mut c, mut r) = t.start(400);
        let parts = || names(&t.dir).into_iter().filter(|n| n.contains(".part-")).count();
        let mut k = 0;
        // Things that are new to the file every time: nothing goes.
        let mut go_on = |c: &mut Content, r: &mut growing::Running, until: usize| {
            while parts() < until {
                k += 1;
                (0..50).for_each(|n| assert!(c.move_top((50 * k + n) % 400, f64::from(k), 300.0)));
                t.save(r, c);
            }
        };
        go_on(&mut c, &mut r, 1);
        let (then, was) = (fs::read(t.dir.join(CONTENT)).unwrap(), c.clone());
        go_on(&mut c, &mut r, 2);
        drop(r);
        // Without a `home.bin` the newest part is the home, as it was when that ended, and never a new courtyard.
        fs::remove_file(t.dir.join(CONTENT)).unwrap();
        assert_eq!(t.store.load().unwrap().content.items.len(), 400);
        // An older one is put back: the later part isn't its own.
        fs::write(t.dir.join(CONTENT), &then).unwrap();
        t.is(&was, "the older one");
        let mut c = was;
        let mut r = t.open(&c);
        go_on(&mut c, &mut r, 3);
        t.is(&c, "as it went on from there");

        // A copy of the last file alone says so, and stays as it is.
        let alone = temp("in-files-alone");
        fs::create_dir_all(&alone).unwrap();
        fs::copy(t.dir.join(CONTENT), alone.join(CONTENT)).unwrap();
        let had = fs::read(alone.join(CONTENT)).unwrap();
        let store = Store::at(alone.clone()).with_tables();
        let said = store.load().expect_err("it isn't all here").to_string();
        assert!(said.contains("only a part of this home is here"), "{said}");
        assert!(store.save(&c).is_err());
        assert!(fs::read(alone.join(CONTENT)).unwrap() == had);
        let _ = fs::remove_dir_all(alone);

        // Its beginning goes; then the newest table is hurt. What went isn't missed, and nothing is lost.
        for k in 0..200 {
            (0..60).for_each(|n| assert!(c.move_top(n, f64::from(k), -300.0)));
            t.save(&mut r, &c);
        }
        let disk = files::OnDisk::open(&t.dir.join(CONTENT)).unwrap();
        assert!(disk.begin().seq > 0, "its beginning went");
        let table = disk.read().unwrap().unwrap().at.table.expect("a table");
        let (path, at) = disk.where_is(table).expect("it is there");
        drop(disk);
        let mut hurt = fs::read(&path).unwrap();
        hurt[at as usize + 200] ^= 1;
        fs::write(&path, &hurt).unwrap();
        let l = t.store.load().unwrap();
        assert_eq!(l.content.items.len(), 400, "{}", l.note);
    }

    /// (@chunks-reviewer) Another program has one of the home's parts open just now, or one is really gone. Nothing is put aside then, or the
    /// home would lack what lies right beside it; and it opens whole once the part can be read again. Red with a part that can't be read
    /// taken for none, and with what is there put aside though a part is missing.
    #[test]
    fn nothing_is_put_aside_while_a_part_can_t_be_read() {
        let t = InFiles::new("in-files-held");
        let (mut c, mut r) = t.start(400);
        let parts = || names(&t.dir).into_iter().filter(|n| n.contains(".part-")).collect::<Vec<_>>();
        let mut k = 0;
        // Things that are new to the file every time: nothing goes.
        while parts().len() < 3 {
            k += 1;
            (0..50).for_each(|n| assert!(c.move_top((50 * k + n) % 400, f64::from(k), 300.0)));
            t.save(&mut r, &c);
        }
        drop(r);
        let had = parts();
        t.store.tidy().unwrap();
        assert_eq!(parts(), had, "it needs all of them");
        let middle = t.dir.join(&had[1]);
        let away = t.dir.join("away");
        fs::rename(&middle, &away).unwrap();
        let left: Vec<String> = [&had[0], &had[2]].map(String::clone).into();
        t.store.tidy().unwrap();
        assert_eq!(parts(), left, "one is missing");
        // A folder can't be read as a file, whoever asks.
        fs::create_dir(&middle).unwrap();
        assert!(t.store.tidy().is_err() && t.store.load().is_err());
        assert_eq!(parts(), had);
        fs::remove_dir(&middle).unwrap();
        fs::rename(&away, &middle).unwrap();
        t.is(&c, "it can be read again");
    }

    /// A home in files of 60 kB.
    struct InFiles {
        dir: PathBuf,
        store: Store,
    }

    impl InFiles {
        const LONG: u64 = 60_000;

        fn new(name: &str) -> InFiles {
            let dir = temp(name);
            InFiles { store: given(dir.clone()).with_tables().in_files_of(InFiles::LONG), dir }
        }

        fn world(c: &Content) -> std::sync::Arc<pe_world::WorldSnapshot> {
            let (line, blobs) = (pe_seams::LineId(pe_seams::Hash([4; 32])), pe_world::BlobStore::default());
            let w = pe_world::preset::home::home_on(line, 5, blobs, pe_seams::Pos::ORIGIN, c).unwrap().world;
            w.snapshot(pe_seams::Frame(0))
        }

        fn open(&self, c: &Content) -> growing::Running {
            let line = pe_seams::LineId(pe_seams::Hash([4; 32]));
            let exclude = pe_world::preset::home::scenery_ids().to_vec();
            growing::Running::open(&self.store, c, (line, 5), exclude).unwrap()
        }

        /// A home of `n` things, saved once.
        fn start(&self, n: u32) -> (Content, growing::Running) {
            let mut c = Content::default();
            c.append(&pe_world::test_util::big_home(n, 0, 0));
            let mut r = self.open(&c);
            self.save(&mut r, &c);
            (c, r)
        }

        fn save(&self, r: &mut growing::Running, c: &Content) {
            r.save(&self.store, &InFiles::world(c), None, false).unwrap();
        }

        /// The home on the disk is `c`: read whole, by place where its last save allows it, and as it opens.
        fn is(&self, c: &Content, what: &str) {
            let at = |c: &Content| c.tops().filter_map(|t| c.top_view(t)).map(|v| v.pos).collect::<Vec<_>>();
            let l = self.store.load().unwrap();
            assert!(!l.mended && l.note == "opened", "{what}: {}", l.note);
            assert_eq!(at(&l.content), at(c), "{what}");
            let disk = files::OnDisk::open(&self.dir.join(CONTENT)).unwrap();
            let whole = disk.read().unwrap().unwrap();
            if let Ok(mut p) = disk.by_place(whole.good as u64) {
                let all: Vec<_> = (0..8i128)
                    .map(|k| pe_seams::CellKey {
                        level: pe_seams::cubes::TOP_LEVEL - 1,
                        c: std::array::from_fn(|a| -((k >> a) & 1)),
                    })
                    .collect();
                assert_eq!(p.near(&all).unwrap().state.objects, whole.state.objects, "{what}");
            }
        }
    }

    impl Drop for InFiles {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    /// (@design-reviewer, M1) An older copy put back, whose next base has the name and the count of the one it replaced:
    /// the list and the page's mark are the new file's, not those of the home before. Red without `at = None` in `followed`.
    #[test]
    fn another_file_with_the_same_name_and_count_gets_a_list_of_its_own() {
        let dir = temp("same-name");
        let other = given(dir.clone());
        let store = other.clone().remembering();
        let mut c = pe_world::preset::home::starter();
        let base = |c: &Content| {
            let p = other.put(c, true).unwrap();
            other.new_base(p.log.at.next_file(), &p.state.base(), p.state.next, true).unwrap().at
        };
        let first = base(&c);
        assert!(matches!(store.current().unwrap(), Here::Listed));
        let (icons, mark) = (store.icons(), store.mark());
        fs::copy(dir.join(format!("{CONTENT}.1")), dir.join(CONTENT)).unwrap();
        assert!(c.move_top(0, 50.0, 0.0));
        assert_eq!(base(&c), first, "the same name and count");
        assert!(matches!(store.current().unwrap(), Here::Listed));
        assert!(store.list_is_right());
        assert!(store.icons() != icons && store.icons().iter().any(|i| i.at == [50.0, 0.0]));
        assert_ne!(store.mark(), mark);
        let _ = fs::remove_dir_all(dir);
    }

    /// (@design-reviewer, M2) A name and a mesh whose bytes come one save after the object, from another instance, and a
    /// name that comes with an object of its own: the list has them then. Red without `arrived` in `relist`.
    #[test]
    fn bytes_that_come_after_their_object_reach_the_list() {
        use pe_world::components::{Collider, RigidBody, shape_kind};
        use pe_world::savelog;
        let dir = temp("late-bytes");
        let store = given(dir.clone()).remembering();
        store.save(&pe_world::test_util::big_home(3, 0, 0)).unwrap();
        let other = store.clone().remembering();
        assert!(matches!(store.current().unwrap(), Here::Listed) && matches!(other.current().unwrap(), Here::Listed));
        let row = |c: pe_sim::ComponentId, bytes: &[u8]| pe_world::edit::Row {
            component: c,
            instance: 0,
            bytes: bytes.to_vec(),
        };
        let piece = |name: &str| {
            use pe_sim::Component;
            let mut b = pe_world::content::Builder::default();
            let mesh = b.blob(pe_world::preset::courtyard::MESHES[0].1[0].blob);
            let shape = Collider { kind: shape_kind::MESH, mesh, ..Collider::default() };
            let rows = [
                row(pe_sim::ComponentId::TRANSFORM, bytemuck::bytes_of(&pe_sim::Transform::local([9.0, 0.0, 9.0]))),
                row(Collider::ID, bytemuck::bytes_of(&shape)),
                row(RigidBody::ID, bytemuck::bytes_of(&RigidBody::default_of(pe_world::components::body_kind::STATIC))),
            ];
            b.top(&rows, name);
            b.finish()
        };
        let named = |s: &Store| s.icons().iter().filter(|i| i.name == "Late").count();
        let late = piece("Late");
        // The object without its bytes, then the bytes alone.
        let mut bytes = Vec::new();
        let without = |s: &savelog::State| {
            let mut c = s.add(&late);
            bytes = std::mem::take(&mut c.change.blobs);
            Some((c.change, c.next))
        };
        other.direct(without).unwrap().unwrap();
        assert!(matches!(store.current().unwrap(), Here::Listed) && store.list_is_right());
        assert_eq!((bytes.len(), named(&store)), (2, 0));
        other.direct(|s| Some((savelog::Change { blobs: bytes, ..Default::default() }, s.next))).unwrap().unwrap();
        assert!(matches!(store.current().unwrap(), Here::Listed) && store.list_is_right() && other.list_is_right());
        assert_eq!((named(&store), named(&other)), (1, 1));
        // The bytes come with another object that names them too.
        let two = piece("Two");
        other
            .direct(|s| {
                let mut c = s.add(&two);
                c.change.blobs.clear();
                Some((c.change, c.next))
            })
            .unwrap()
            .unwrap();
        assert!(store.listed().unwrap() && !store.icons().iter().any(|i| i.name == "Two"));
        store.add(&two).unwrap();
        assert_eq!(store.icons().iter().filter(|i| i.name == "Two").count(), 2);
        assert!(store.list_is_right());
        let _ = fs::remove_dir_all(dir);
    }

    /// (@engine-architect) A file put in the home's place while it runs is kept aside before the home is written there again:
    /// an older copy, shorter or longer, one that went on elsewhere from the same file, or something else. Red with
    /// `stands` looking at the header and the length only.
    #[test]
    fn a_file_put_in_a_running_home_s_place_is_kept_aside() {
        let line = pe_seams::LineId(pe_seams::Hash([4; 32]));
        let exclude = pe_world::preset::home::scenery_ids().to_vec();
        for (k, case) in ["shorter", "longer", "gone on elsewhere", "something else"].into_iter().enumerate() {
            let dir = temp(&format!("in-place-{k}"));
            let store = given(dir.clone());
            let mut c = pe_world::preset::home::starter();
            store.save(&c).unwrap();
            let shorter = fs::read(dir.join(CONTENT)).unwrap();
            let mut there = c.clone();
            assert!(there.move_top(0, 1.0, 1.0));
            store.save(&there).unwrap();
            for x in 2..6 {
                assert!(there.move_top(0, f64::from(x), 1.0));
                store.save(&there).unwrap();
            }
            let elsewhere = fs::read(dir.join(CONTENT)).unwrap();
            fs::write(dir.join(CONTENT), &shorter).unwrap();
            assert!(c.move_top(0, 7.0, 7.0));
            store.save(&c).unwrap();
            let put = match case {
                "shorter" => shorter,
                "gone on elsewhere" => elsewhere,
                "longer" => {
                    let other = given(temp(&format!("in-place-{k}-other")));
                    other.save(&pe_world::test_util::big_home(400, 0, 0)).unwrap();
                    let b = fs::read(other.dir().join(CONTENT)).unwrap();
                    let _ = fs::remove_dir_all(other.dir());
                    b
                }
                _ => b"notes".to_vec(),
            };
            let blobs = pe_world::BlobStore::default();
            let w = pe_world::preset::home::home_on(line, 5, blobs, pe_seams::Pos::ORIGIN, &c).unwrap().world;
            let snap = w.snapshot(pe_seams::Frame(0));
            let mut r = growing::Running::open(&store, &c, (line, 5), exclude.clone()).unwrap();
            fs::write(dir.join(CONTENT), &put).unwrap();
            assert!(r.save(&store, &snap, None, false).unwrap().is_some(), "{case}");
            assert_eq!(content_of(&fs::read(dir.join(CONTENT)).unwrap()).items.len(), c.items.len(), "{case}");
            let kept = names(&dir).into_iter().find(|n| n.starts_with("home.bin.found-"));
            assert_eq!(fs::read(dir.join(kept.expect(case))).unwrap(), put, "{case}");
            let _ = fs::remove_dir_all(dir);
        }
    }

    /// (@engine-architect) Where the objects a session made can't be told from the saved ones one by one, the home is written
    /// anew, and no object is in it twice.
    #[test]
    fn a_home_whose_objects_can_t_be_matched_is_written_anew() {
        let dir = temp("adrift");
        let store = given(dir.clone());
        let line = pe_seams::LineId(pe_seams::Hash([4; 32]));
        let exclude = pe_world::preset::home::scenery_ids().to_vec();
        let c = pe_world::preset::home::starter();
        let blobs = pe_world::BlobStore::default();
        let w = pe_world::preset::home::home_on(line, 5, blobs, pe_seams::Pos::ORIGIN, &c).unwrap().world;
        let snap = w.snapshot(pe_seams::Frame(0));
        let mut ids = pe_world::preset::home::content_ids(line, 5, &c);
        ids.pop();
        let mut r = growing::Running::of(store.put(&c, true).unwrap(), &ids, exclude, [0.0; 2]);
        for _ in 0..2 {
            r.save(&store, &snap, None, false).unwrap();
            assert_eq!(store.load().unwrap().content.items.len(), c.items.len());
        }
        let _ = fs::remove_dir_all(dir);
    }

    /// (@engine-architect) What this version couldn't read back isn't written: the save fails, and the file stays as it was.
    #[test]
    fn a_save_that_could_not_be_read_back_fails_and_writes_nothing() {
        let dir = temp("unsound");
        let store = given(dir.clone());
        let c = pe_world::preset::home::starter();
        store.save(&c).unwrap();
        let was = fs::read(dir.join(CONTENT)).unwrap();
        let mut bad = c.clone();
        bad.items[0].rows.reverse(); // rows out of their order
        assert!(store.save(&bad).is_err());
        assert_eq!(fs::read(dir.join(CONTENT)).unwrap(), was);
        fs::remove_file(dir.join(CONTENT)).unwrap();
        assert!(store.save(&bad).is_err());
        assert_eq!(names(&dir), [SETTINGS], "nor as a new file");
        let _ = fs::remove_dir_all(dir);
    }

    /// Another program holds the file for itself (a backup, a virus scanner): the save fails, says so, and the next one
    /// holds everything.
    #[cfg(windows)]
    #[test]
    fn a_file_another_program_holds_is_saved_once_it_lets_go() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = temp("held");
        let store = given(dir.clone());
        let mut c = pe_world::preset::home::starter();
        store.save(&c).unwrap();
        assert!(c.move_top(0, 5.0, 5.0));
        let held = fs::File::options().read(true).share_mode(0).open(dir.join(CONTENT)).unwrap();
        assert!(store.save(&c).is_err());
        drop(held);
        store.save(&c).unwrap();
        assert_eq!(store.load().unwrap().content, c);
        let _ = fs::remove_dir_all(dir);
    }

    /// Two older files are kept when a new base takes the place of one, and one of them is at least a day old once there
    /// is one. What older test builds kept goes with the second.
    #[test]
    fn one_older_file_is_at_least_a_day_old() {
        let dir = temp("ages");
        let store = given(dir.clone());
        let starter = pe_world::preset::home::starter();
        let age = |k: usize, hours: u64| {
            let f = fs::File::options().write(true).open(store.older(k)).unwrap();
            f.set_modified(SystemTime::now() - std::time::Duration::from_secs(hours * 3600)).unwrap();
        };
        let base = |n: usize| {
            // In one piece, as a test build left it: the next save writes it anew and keeps it.
            fs::write(dir.join(CONTENT), first(&starter, n).encode()).unwrap();
            store.save(&starter).unwrap();
        };
        let held = |k: usize| content_of(&fs::read(store.older(k)).unwrap()).items.len();
        older_file(&store, 5, &starter);
        base(1);
        assert_eq!((held(1), store.older(2).exists(), store.older(5).exists()), (1, false, true));
        age(1, 2);
        base(2);
        assert_eq!((held(1), held(2)), (2, 1), "the only older one stays, though it is young");
        assert!(!store.older(5).exists());
        age(1, 2);
        base(3);
        assert_eq!((held(1), held(2)), (3, 1), "two hours old: the older one stays");
        age(1, 25);
        base(4);
        assert_eq!((held(1), held(2)), (4, 3), "a day old: it takes the place");
        // Each of these was of another form, so it also stays for good.
        let (kept, rest): (Vec<_>, Vec<_>) = names(&dir).into_iter().partition(|n| n.contains(BEFORE_UPDATE));
        assert_eq!(rest, [SETTINGS, CONTENT, "home.bin.1", "home.bin.2"], "and no part of a file");
        assert_eq!(kept.len(), 4, "{kept:?}");
        let _ = fs::remove_dir_all(dir);
    }

    /// A running home: what a session saves is in the file, also after its file was taken away behind its back, and a home
    /// with no older file gets a new base at the opening after something was saved.
    #[test]
    fn a_running_home_saves_into_its_file_and_gets_a_new_base() {
        let dir = temp("running");
        let store = given(dir.clone());
        let line = pe_seams::LineId(pe_seams::Hash([4; 32]));
        let open = |c: &Content| {
            let blobs = pe_world::BlobStore::default();
            pe_world::preset::home::home_on(line, 5, blobs, pe_seams::Pos::ORIGIN, c).unwrap().world
        };
        let exclude = pe_world::preset::home::scenery_ids().to_vec();
        // As a world gives it back: that rounds a place on the negative side in its last bits, once. With its things' ids:
        // a home that has none yet gets them with its next save.
        let start = open(&pe_world::preset::home::starter());
        let start = Content::whole(&start, &start.content_roots(&exclude), pe_seams::Pos::ORIGIN, None).unwrap();
        store.save(&start).unwrap();
        let w = open(&start);
        let snap = w.snapshot(pe_seams::Frame(0));
        let run = |c: &Content| growing::Running::open(&store, c, (line, 5), exclude.clone()).unwrap();
        let mut r = run(&start);
        let was = fs::read(dir.join(CONTENT)).unwrap();
        assert!(r.save(&store, &snap, None, false).unwrap().is_none(), "as it was opened");
        assert_eq!(fs::read(dir.join(CONTENT)).unwrap(), was);
        fs::remove_file(dir.join(CONTENT)).unwrap();
        assert!(r.save(&store, &snap, None, false).unwrap().is_some_and(|w| w.objects == start.items.len()));
        assert_eq!(content_of(&fs::read(dir.join(CONTENT)).unwrap()), start);
        // One object moved in a home that isn't running, and it opens again.
        let mut moved = start.clone();
        assert!(moved.move_top(0, 5.0, 5.0));
        store.save(&moved).unwrap();
        let grown = fs::read(dir.join(CONTENT)).unwrap();
        let snap = open(&moved).snapshot(pe_seams::Frame(0));
        let mut r = run(&moved);
        assert!(r.save(&store, &snap, None, false).unwrap().is_some(), "a new base");
        assert_eq!(fs::read(store.older(1)).unwrap(), grown, "and the file before it");
        assert_eq!(content_of(&fs::read(dir.join(CONTENT)).unwrap()), moved);
        let _ = fs::remove_dir_all(dir);
    }

    /// A running home with a table: after every save a place in it reads as the world has it, also what a group took along
    /// that was moved, and the whole reads as before.
    #[test]
    fn a_running_home_keeps_its_table() {
        use pe_world::savelog::by_place::ByPlace;
        let dir = temp("tables");
        let store = given(dir.clone());
        let line = pe_seams::LineId(pe_seams::Hash([4; 32]));
        let open = |c: &Content| {
            let blobs = pe_world::BlobStore::default();
            pe_world::preset::home::home_on(line, 5, blobs, pe_seams::Pos::ORIGIN, c).unwrap().world
        };
        let exclude = pe_world::preset::home::scenery_ids().to_vec();
        let mut c = pe_world::preset::home::starter();
        c.append(&pe_world::test_util::big_home(40, 3, 5));
        c.append(&pe_world::test_util::group(5));
        let start = open(&c);
        let mut c = Content::whole(&start, &start.content_roots(&exclude), pe_seams::Pos::ORIGIN, None).unwrap();
        store.save(&c).unwrap();
        // The home had no table so far, and gets a new base with one.
        let store = store.with_tables();
        let mut r = growing::Running::open(&store, &c, (line, 5), exclude.clone()).unwrap();
        let tops: Vec<u32> = c.tops().collect();
        for k in 0..tops.len() + 1 {
            if let Some(&t) = k.checked_sub(1).and_then(|k| tops.get(k)) {
                assert!(c.move_top(t, 40.0 * k as f64, -300.0));
            }
            let w = open(&c);
            let snap = w.snapshot(pe_seams::Frame(0));
            r.save(&store, &snap, None, false).unwrap();
            let bytes = fs::read(dir.join(CONTENT)).unwrap();
            let whole = pe_world::savelog::read(&bytes).unwrap();
            assert!(!whole.damaged && whole.at.table.is_some_and(|t| t > 0), "move {k}");
            let places = pe_world::places::Places::new(&w);
            let mut file = ByPlace::open(&bytes, bytes.len() as u64).unwrap_or_else(|e| panic!("move {k}: {e:?}"));
            let ids: std::collections::BTreeMap<_, _> = whole.state.objects.values().map(|e| (e.id, e)).collect();
            let cells: std::collections::BTreeSet<_> = ids.keys().filter_map(|x| places.cell(*x)).collect();
            for cell in cells {
                let part = file.near(&[cell]).unwrap();
                let there: std::collections::BTreeSet<_> = part.state.objects.values().map(|e| e.id).collect();
                for x in ids.keys().filter(|x| places.cell(**x) == Some(cell)) {
                    assert!(there.contains(x), "move {k}: {x:?} is in {cell:?}");
                }
                assert!(part.state.objects.values().all(|e| ids[&e.id] == e), "move {k}");
            }
            let all: Vec<_> =
                (0..8).map(|k: i128| pe_seams::CellKey { level: 64, c: [0, 1, 2].map(|a| -((k >> a) & 1)) }).collect();
            assert_eq!(file.near(&all).unwrap().state, whole.state, "move {k}");
        }
        let _ = fs::remove_dir_all(dir);
    }

    /// A session asks the running home's file for a place and gets it as it was saved last, with the step at which time stopped;
    /// and what isn't in the file yet can't go from memory. Red with every cell let go, and with the file read as it was opened.
    #[test]
    fn a_running_home_gives_places_from_its_file() {
        let dir = temp("places");
        let store = given(dir.clone());
        let line = pe_seams::LineId(pe_seams::Hash([4; 32]));
        let exclude = pe_world::preset::home::scenery_ids().to_vec();
        let open = |c: &Content| {
            let blobs = pe_world::BlobStore::default();
            pe_world::preset::home::home_on(line, 0, blobs, pe_seams::Pos::ORIGIN, c).unwrap().world
        };
        let mut c = Content::default();
        c.append(&pe_world::test_util::big_home(40, 3, 5));
        let start = open(&c);
        let c = Content::whole(&start, &start.content_roots(&exclude), pe_seams::Pos::ORIGIN, None).unwrap();
        store.save(&c).unwrap();
        let mut w = open(&c);
        let (_, mut job) = saver_of(&w, &store.clone().with_tables());
        (job.built, job.exclude) = ((line, 0), exclude);
        job.opened = std::sync::Mutex::new(Some(std::sync::Arc::new(c)));
        let job = std::sync::Arc::new(job);
        let file = places::FileSide::start(job.clone()).unwrap();
        assert!(file.saved().is_none() && !file.gives_places(), "nothing was saved yet");
        let unsaved = |w: &pe_world::World| {
            let u = w.snapshot(w.frame()).unsaved(&file.saved().expect("saved").0);
            (u.changed, u.crossed)
        };

        let save = |w: &pe_world::World| {
            let snap = w.snapshot(w.frame());
            job.save_objects(&mut job.running.lock().unwrap(), &snap, None, false, &Default::default()).unwrap();
            snap
        };
        let ask = |id: u64, now: &std::sync::Arc<pe_world::WorldSnapshot>, cell| {
            file.ask(places::Ask {
                id,
                cells: vec![(cell, true)],
                holds: std::sync::Arc::new(|_: &_| true),
                leave: std::sync::Arc::new(|_: &_| false),
                now: now.clone(),
                build: Box::new(|place| Ok((place, 0))),
            });
            let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
            loop {
                if let Some(a) = file.answers().pop() {
                    assert_eq!(a.id, id);
                    break a.place;
                }
                assert!(std::time::Instant::now() < until, "no answer");
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };
        let x = w.content_roots(&job.exclude)[7];
        let place = |w: &pe_world::World| w.store().world_transform(x).map(|t| t.pos);
        for k in 0..3 {
            let snap = save(&w);
            assert_eq!(unsaved(&w), Default::default(), "save {k}");
            let cell = w.places().cell(x).expect("a place");
            let stored = ask(k, &snap, cell).unwrap_or_else(|e| panic!("save {k}: {e}"));
            assert_eq!((stored.stopped, stored.awake), (w.steps(), 0));
            assert!(stored.cells.iter().any(|(c, _)| *c == cell));
            let saved = stored.place.downcast::<pe_world::savelog::SavedPlace>().expect("a place");
            assert_eq!(place(&saved.world), place(&w), "save {k}");

            // It goes far away: neither where it was nor where it is can go before the next save.
            let mut t = *w.store().get::<pe_sim::Transform>(x).expect("a place");
            t.pos[0] += 200.0;
            w.set_frame(pe_seams::Frame(w.frame().0 + 60));
            w.insert(x, t).unwrap();
            let there = w.places().cell(x).expect("a place");
            assert_ne!(there, cell);
            assert_eq!(unsaved(&w), ([].into(), [cell, there].into()), "save {k}");
        }
        // While no table can be written, places can't be read, though all is saved. With the next one they can, also if nothing else was to be saved.
        let running = || job.running.lock().unwrap();
        let fails = pe_world::savelog::table::TableError::Io(io::Error::other("a test wants it so"));
        running().as_mut().unwrap().fails_a_table(fails);
        save(&w);
        assert_eq!((unsaved(&w), file.gives_places()), (Default::default(), false));
        assert!(running().as_mut().unwrap().wakes());
        let snap = save(&w);
        assert!(file.gives_places());
        ask(3, &snap, w.places().cell(x).expect("a place")).unwrap_or_else(|e| panic!("{e}"));
        let _ = fs::remove_dir_all(dir);
    }

    /// (Case 43, @provenance-eng) A home that v0.3.0 saved, with a range and two players in it, 250 m from its court. A box hangs on the court's sound, which has a light that everybody has, and both
    /// were saved since the table of contents was written. A place reads from the file by itself, an empty one too: whatever was saved since then comes along with each.
    #[test]
    fn a_place_of_a_real_home_reads_by_itself_while_others_are_in_it() {
        use pe_seams::{MemberKey, ObjectId, Pos};
        use pe_world::components::{Collider, Light, RigidBody, body_kind, light_kind, shape_kind};
        const SAVED: &[u8] = include_bytes!("../../pe-world/tests/data/home-v0.3.0.bin");
        let line = pe_seams::LineId(pe_seams::Hash([4; 32]));
        let exclude = pe_world::preset::home::scenery_ids().to_vec();
        let dir = temp("real-place");
        let store = given(dir.clone()).with_tables();
        fs::write(dir.join(CONTENT), SAVED).unwrap();
        fs::write(dir.join(FROM), "none").unwrap();
        let l = store.load().unwrap();
        let blobs = pe_world::BlobStore::default();
        let mut w = pe_world::preset::home::home_on(line, 0, blobs, Pos::ORIGIN, &l.content).unwrap().world;
        let mut r = growing::Running::open(&store, &l.content, (line, 0), exclude.clone()).unwrap();
        let at = |x: f64| Pos::ORIGIN.checked_add(pe_seams::Offset([x, 0.2, 0.0])).expect("in range");
        let [me, friend] = [MemberKey([1; 32]), MemberKey([2; 32])];
        let mut wrong = Vec::new();
        let mut step = |w: &mut pe_world::World, what: &str| {
            w.set_frame(pe_seams::Frame(w.frame().0 + 60));
            let snap = w.snapshot(w.frame());
            r.save(&store, &snap, None, false).unwrap();
            // Where the two stand, and an empty one beside them, small as a finger; and a box's own.
            let cells = [(at(252.2), -13), (at(251.5), -12), (at(252.0), -5), (at(1.0), -5)];
            for (p, level) in cells {
                let cell = p.cell(level).expect("a cell");
                for within in [false, true] {
                    if let Err(e) = r.place(&snap, &[(cell, within)], &|_| true) {
                        wrong.push(format!("{what}, {cell:?} within {within}: {e}"));
                    }
                }
            }
        };
        step(&mut w, "as it was");
        w.set_sim_range(2).expect("its settings");
        w.set_member(me, pe_world::perm::EDITOR | pe_world::perm::ADMIN);
        w.set_member(friend, pe_world::perm::EDITOR);
        pe_world::test_util::stand_at(&mut w, 2, &[(me, at(251.5)), (friend, at(252.2))], pe_seams::Frame(70));
        step(&mut w, "with a range and two players");
        w.hold_all(pe_seams::Frame(80));
        step(&mut w, "with all of it here");
        let snap = w.snapshot(w.frame());
        let sound =
            w.content_roots(&exclude).into_iter().find(|x| snap.name(*x).is_some_and(|n| n.ends_with("ambience")));
        let sound = sound.expect("the court's sound");
        let sun = Light { kind: light_kind::DIRECTIONAL, intensity: 0.0, ..Light::default() };
        w.insert(sound, sun).unwrap();
        step(&mut w, "the sound has a light");
        for (k, by) in [me, friend].into_iter().enumerate() {
            // As an edit makes one: a number as small as those of a file is no object's.
            let chain = pe_seams::ChainId(pe_seams::Hash([9; 32]));
            let x = ObjectId::created(line, by, chain, 5, k as u32);
            w.create(x, Some(sound), by, pe_world::GENESIS).unwrap();
            w.insert(x, pe_sim::Transform::at(at(250.0 + k as f64))).unwrap();
            let body = RigidBody { kind: body_kind::DYNAMIC, density: 300.0, ..RigidBody::DYNAMIC_DEFAULT };
            w.insert(x, body).unwrap();
            w.insert(x, Collider { kind: shape_kind::BOX, size: [0.25; 3], ..Collider::default() }).unwrap();
            step(&mut w, &format!("a box by {k}"));
            let mut t = *w.store().get::<pe_sim::Transform>(x).unwrap();
            t.pos[0] += 3.0;
            w.insert(x, t).unwrap();
            step(&mut w, &format!("and moved, by {k}"));
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
        let _ = fs::remove_dir_all(dir);
    }

    /// A home in which things are there only so far opens with what is near the place where its player arrives. What they do goes
    /// into the file, which keeps the rest; what comes to them from elsewhere is known by its number there; and the next
    /// session finds all of it. Red with the content of a part taken for all there is, and with what comes numbered anew.
    #[test]
    fn a_home_opens_with_what_is_near_and_keeps_the_rest() {
        use pe_sim::Transform;
        let dir = temp("in-part");
        let store = Store::at(dir.clone()).with_tables();
        let line = pe_seams::LineId(pe_seams::Hash([4; 32]));
        let exclude = pe_world::preset::home::scenery_ids().to_vec();
        let open = |c: &Content| {
            let blobs = pe_world::BlobStore::default();
            pe_world::preset::home::home_on(line, 0, blobs, pe_seams::Pos::ORIGIN, c).unwrap().world
        };
        // Three hundred metres of lanterns, all of them loaded for now.
        let mut lanterns = pe_world::test_util::big_home(400, 20, 3);
        (0..400).for_each(|n| assert!(lanterns.move_top(n, 3.0 * f64::from(n % 100), f64::from(n / 100))));
        let mut c = Content::default();
        c.append(&lanterns);
        fs::create_dir_all(&dir).unwrap();
        let settings = Settings { angle: Some(4_366), domain: Some([7; 16]), ..Settings::default() };
        assert_eq!(Settings::decode(&settings.encode()).angle, Some(4_366));
        store.save_settings(&settings).unwrap();
        let w = open(&c);
        let mut r = growing::Running::open(&store, &c, (line, 0), exclude.clone()).unwrap();
        r.save(&store, &w.snapshot(w.frame()), None, true).unwrap();
        let whole = |store: &Store| pe_world::savelog::read(&fs::read(store.content_path()).unwrap()).unwrap();
        let before = whole(&store).state;
        assert_eq!(before.objects.len(), 480);

        let part = store.load_part().unwrap().expect("it can be opened in part").content;
        assert!(part.items.len() > 50 && part.items.len() < 400, "{} objects", part.items.len());
        let mut p = open(&part);
        assert!(!p.here().is_all());
        let at = |w: &pe_world::World, x| w.store().world_transform(x).map(|t| (t.pos - pe_seams::Pos::ORIGIN).0);
        let mine = p.content_roots(&exclude);
        for x in &mine {
            assert_eq!(at(&p, *x), at(&w, *x));
        }
        // Whatever isn't here is in a cell that isn't, and none of those is said to be.
        for x in w.content_roots(&exclude).into_iter().filter(|x| !mine.contains(x)) {
            assert!(!p.here().has(&w.places().cell(x).expect("a place")), "{x:?} at {:?}", at(&w, x));
        }

        let mut r = growing::Running::open(&store, &part, (line, 0), exclude.clone()).unwrap();
        r.save(&store, &p.snapshot(p.frame()), None, false).unwrap();
        assert_eq!(whole(&store).state.objects, before.objects, "nothing was done yet");
        // One goes a little further, and one from far away comes along with another player.
        let (near, far) = (mine[3], w.content_roots(&exclude).into_iter().find(|x| !mine.contains(x)).expect("one"));
        let mut t = *p.store().get::<Transform>(near).expect("a place");
        t.pos[1] += 0.5;
        p.set_frame(pe_seams::Frame(60));
        p.insert(near, t).unwrap();
        let home = |x| p.places().cell(x);
        let cell = home(near).expect("a place");
        let mut came = w.part([far]).unwrap();
        came.insert(far, Transform { pos: [t.pos[0], 0.2, t.pos[2] + 0.5], ..t }).unwrap();
        p.put_in(&came, &[far].into()).unwrap();
        assert_eq!(p.places().cell(far), Some(cell), "beside the other one");
        r.save(&store, &p.snapshot(p.frame()), None, true).unwrap();
        let after = whole(&store).state;
        assert_eq!(after.objects.len(), 480, "nobody is in it twice, and nobody is gone");
        let changed: Vec<_> = after.objects.iter().filter(|(n, e)| before.objects.get(n) != Some(e)).collect();
        let ids: std::collections::BTreeSet<_> = changed.iter().map(|(_, e)| e.id).collect();
        assert_eq!(ids, [near, far].into(), "under the numbers they had");

        // The next one has both where they are now.
        let again = open(&store.load_part().unwrap().expect("again").content);
        assert_eq!((at(&again, near), at(&again, far)), (at(&p, near), at(&p, far)));
        // A home from somebody else's machine is read whole first, whatever its table says.
        let own = dir.join("home.own");
        fs::remove_file(&own).unwrap();
        assert!(store.load_part().unwrap().is_none());
        let c = store.load().unwrap().content;
        let mut r = growing::Running::open(&store, &c, (line, 0), exclude.clone()).unwrap();
        r.save(&store, &open(&c).snapshot(pe_seams::Frame(0)), None, true).unwrap();
        let part = store.load_part().unwrap().expect("with a new base it's this one's").content;
        // While a part is here the table turns out to be wrong for good: the file isn't written anew from that part, and what is done from then on
        // is in it as well.
        let mut p = open(&part);
        let mut r = growing::Running::open(&store, &part, (line, 0), exclude.clone()).unwrap();
        r.save(&store, &p.snapshot(p.frame()), None, false).unwrap();
        r.fails_a_table(pe_world::savelog::table::TableError::Bad);
        let x = p.content_roots(&exclude)[3];
        // Opened whole it was given the courtyard.
        let all = whole(&store).state.objects.len();
        assert_eq!(all, 480 + pe_world::preset::courtyard::courtyard().items.len());
        for k in 1..4 {
            let mut t = *p.store().get::<Transform>(x).expect("a place");
            t.pos[1] += 0.5;
            p.set_frame(pe_seams::Frame(60 * k));
            p.insert(x, t).unwrap();
            r.save(&store, &p.snapshot(p.frame()), None, k == 3).unwrap();
            assert_eq!(whole(&store).state.objects.len(), all, "what isn't here stays in the file");
        }
        assert!(store.load_part().unwrap().is_none(), "only the whole file says where everything is");
        let again = open(&store.load().unwrap().content);
        assert_eq!(at(&again, x), at(&p, x), "what was done after the table was given up");
        // With all of it there, the home opens whole.
        store.save_settings(&Settings { angle: Some(0), ..settings }).unwrap();
        assert!(store.load_part().unwrap().is_none());
        assert!(store.load().unwrap().content.items.len() >= 480);
        let _ = fs::remove_dir_all(dir);
    }

    /// (@chunks-reviewer) A home without a table gets a new file with the first save, for which a machine that has every cell writes as if
    /// it had to have them all. What a friend does far away before the next save goes into the file all the same, and that save leaves it there.
    /// Red with the new file's state taken for what is here: nothing would be written, and it would count as done. And with what others did
    /// forgotten as soon as it is written: a new file would be without it.
    #[test]
    fn what_a_friend_does_right_after_the_first_table_is_written() {
        use pe_seams::Frame;
        use pe_sim::Transform;
        use pe_world::here::{CellState, Here, Known};
        use pe_world::savelog::{Age, FromFar, Past, Told};
        let dir = temp("first-table");
        let store = given(dir.clone());
        let line = pe_seams::LineId(pe_seams::Hash([4; 32]));
        let exclude = pe_world::preset::home::scenery_ids().to_vec();
        let open = |c: &Content| {
            let blobs = pe_world::BlobStore::default();
            pe_world::preset::home::home_on(line, 0, blobs, pe_seams::Pos::ORIGIN, c).unwrap().world
        };
        let mut c = Content::default();
        c.append(&pe_world::test_util::big_home(40, 0, 0));
        let start = open(&c);
        let c = Content::whole(&start, &start.content_roots(&exclude), pe_seams::Pos::ORIGIN, None).unwrap();
        store.save(&c).unwrap();
        let store = store.with_tables();
        let mut w = open(&c);
        // Everything is here, cell by cell.
        let mut here = Here::only_from(pe_seams::cubes::TOP_LEVEL);
        let known = Known { state: CellState::Whole { since: Frame(0) }, within: false };
        w.store().objects().filter_map(|x| w.places().cell(x)).for_each(|cell| here.set(cell, known));
        w.set_here(here);
        let snap = w.snapshot(w.frame());
        assert!(!snap.is_whole());
        let mut r = growing::Running::open(&store, &c, (line, 0), exclude.clone()).unwrap();
        r.save(&store, &snap, None, false).unwrap().expect("a new file");

        let x = w.content_roots(&exclude)[7];
        let cell = w.places().cell(x).expect("a place");
        let mut theirs = w.clone();
        theirs.set_frame(Frame(600));
        let mut t = *theirs.store().get::<Transform>(x).expect("a place");
        t.pos[1] += 0.05;
        theirs.insert(x, t).unwrap();
        assert_eq!(theirs.places().cell(x), Some(cell));
        let in_file = || {
            let whole = pe_world::savelog::read(&fs::read(store.content_path()).unwrap()).unwrap();
            let c = whole.state.content().0;
            let at = open(&c).store().world_transform(x).map(|t| (t.pos - pe_seams::Pos::ORIGIN).0);
            at.expect("it is in the file")
        };
        let there = theirs.store().world_transform(x).map(|t| (t.pos - pe_seams::Pos::ORIGIN).0).expect("a place");
        assert!((in_file()[1] - there[1]).abs() > 0.04);
        let age = Age { past: Past::new(), real: true, step: theirs.steps(), sure: true };
        let given = FromFar { world: theirs.part([x]).unwrap(), piles: Vec::new() };
        let wrote = r.far(&store, &given, &[Told { cell, within: false, age }], theirs.steps()).unwrap();
        assert!(wrote.older.is_empty() && wrote.bytes > 0, "it was taken for older than what this machine has");
        assert!((in_file()[1] - there[1]).abs() < 0.001);
        // This machine still has it as it was.
        r.save(&store, &snap, None, true).unwrap();
        assert!((in_file()[1] - there[1]).abs() < 0.001, "and its own save went over it");

        // They make something where nothing was, and then the table turns out to be wrong for good. All of this machine's own is here, but the
        // file isn't written anew from that.
        let new = pe_seams::ObjectId::from_u128(0xF1 << 100);
        theirs.set_frame(Frame(700));
        theirs.create(new, None, pe_seams::MemberKey::LOGIC, pe_world::GENESIS).unwrap();
        theirs.insert(new, Transform { pos: [5000.0, 1.0, 0.0], ..Transform::IDENTITY }).unwrap();
        theirs.insert(new, pe_world::components::Light::default()).unwrap();
        let cell = theirs.places().cell(new).expect("a place");
        let age = Age { past: Past::new(), real: true, step: theirs.steps(), sure: true };
        let given = FromFar { world: theirs.part([new]).unwrap(), piles: Vec::new() };
        let wrote = r.far(&store, &given, &[Told { cell, within: false, age }], theirs.steps()).unwrap();
        assert!(wrote.older.is_empty() && wrote.bytes > 0);
        let is_there = || {
            let whole = pe_world::savelog::read(&fs::read(store.content_path()).unwrap()).unwrap();
            whole.state.objects.values().any(|e| e.id == new)
        };
        assert!(is_there());
        r.fails_a_table(pe_world::savelog::table::TableError::Bad);
        for k in 1..4 {
            w.set_frame(Frame(700 + 60 * k));
            r.save(&store, &w.snapshot(w.frame()), None, false).unwrap();
            assert!(is_there(), "save {k} left out what a friend made");
        }
        let _ = fs::remove_dir_all(dir);
    }

    /// A home that a build saved which kept only what was near, with places in it that a friend had told of: it opens whole, each thing once and as the friend
    /// left it, and is saved whole from then on. Red with the home opened in part, or with a friend's things taken for the owner's older ones.
    #[test]
    fn a_home_with_a_friend_s_far_places_opens_whole_and_goes_on() {
        use pe_seams::Frame;
        use pe_sim::Transform;
        use pe_world::here::{CellState, Here, Known};
        use pe_world::savelog::{Age, FromFar, Past, Told};
        let dir = temp("friend-far");
        let line = pe_seams::LineId(pe_seams::Hash([4; 32]));
        let exclude = pe_world::preset::home::scenery_ids().to_vec();
        let open = |c: &Content| {
            let blobs = pe_world::BlobStore::default();
            let h = pe_world::preset::home::home_on(line, 0, blobs, pe_seams::Pos::ORIGIN, c).unwrap();
            assert!(h.left.whole(), "nothing is left out");
            h.world
        };
        // Everything is here, cell by cell, as where a player has a range.
        let by_cell = |w: &mut pe_world::World| {
            let mut here = Here::only_from(pe_seams::cubes::TOP_LEVEL);
            let known = Known { state: CellState::Whole { since: Frame(0) }, within: false };
            w.store().objects().filter_map(|x| w.places().cell(x)).for_each(|cell| here.set(cell, known));
            w.set_here(here);
        };
        let at =
            |w: &pe_world::World, x| (w.store().world_transform(x).expect("it is here").pos - pe_seams::Pos::ORIGIN).0;
        let near = |a: [f64; 3], b: [f64; 3]| a.iter().zip(b).all(|(a, b)| (a - b).abs() < 0.001);
        let all = |w: &pe_world::World| w.content_roots(&exclude);

        // As that build left it.
        let store = given(dir.clone());
        let mut c = Content::default();
        c.append(&pe_world::test_util::big_home(40, 0, 0));
        let start = open(&c);
        let c = Content::whole(&start, &all(&start), pe_seams::Pos::ORIGIN, None).unwrap();
        store.save(&c).unwrap();
        let settings = store.load().unwrap().settings;
        store.save_settings(&Settings { angle: Some(4_366), ..settings }).unwrap();
        let store = store.with_tables();
        let mut w = open(&c);
        by_cell(&mut w);
        let before = all(&w);
        let mut r = growing::Running::open(&store, &c, (line, 0), exclude.clone()).unwrap();
        r.save(&store, &w.snapshot(w.frame()), None, false).unwrap().expect("a new file");
        let (moved, new) = (before[7], pe_seams::ObjectId::from_u128(0xF1 << 100));
        let mut theirs = w.clone();
        theirs.set_frame(Frame(600));
        let mut t = *theirs.store().get::<Transform>(moved).expect("a place");
        t.pos[1] += 0.05;
        theirs.insert(moved, t).unwrap();
        theirs.create(new, None, pe_seams::MemberKey::LOGIC, pe_world::GENESIS).unwrap();
        theirs.insert(new, Transform { pos: [5000.0, 1.0, 0.0], ..Transform::IDENTITY }).unwrap();
        theirs.insert(new, pe_world::components::Light::default()).unwrap();
        for x in [moved, new] {
            let cell = theirs.places().cell(x).expect("a place");
            let age = Age { past: Past::new(), real: true, step: theirs.steps(), sure: true };
            let given = FromFar { world: theirs.part([x]).unwrap(), piles: Vec::new() };
            let wrote = r.far(&store, &given, &[Told { cell, within: false, age }], theirs.steps()).unwrap();
            assert!(wrote.older.is_empty() && wrote.bytes > 0);
        }
        // The owner quits, and still has the one as it was and nothing of the other. That build named to its saver what was old in its world, and saved none of that.
        w.set_frame(Frame(660));
        r.leave_out(&[moved, new].map(|x| theirs.places().cell(x).expect("a place")).into());
        r.save(&store, &w.snapshot(w.frame()), None, true).unwrap();
        drop(r);

        // Twice, since what the first session writes is another kind of file again.
        let mut there = at(&theirs, moved);
        let mut want: std::collections::BTreeSet<_> = before.iter().copied().chain([new]).collect();
        for round in 0..2u64 {
            let l = store.load().unwrap();
            assert!(!l.older_played && !l.mended && l.content.unread.is_empty(), "{}", l.note);
            let mut w = open(&l.content);
            let has = all(&w);
            assert_eq!(has.iter().copied().collect::<std::collections::BTreeSet<_>>(), want, "round {round}");
            assert_eq!(has.len(), want.len(), "each once");
            assert!(near(at(&w, moved), there), "round {round}: {:?}, {there:?}", at(&w, moved));
            by_cell(&mut w);
            let mut r = growing::Running::open(&store, &l.content, (line, 0), exclude.clone()).unwrap();
            r.save(&store, &w.snapshot(w.frame()), None, true).unwrap();
            w.set_frame(Frame(60));
            let mut t = *w.store().get::<Transform>(moved).expect("a place");
            t.pos[1] += 0.05;
            w.insert(moved, t).unwrap();
            let made = pe_seams::ObjectId::from_u128((0xF2 + u128::from(round)) << 100);
            w.create(made, None, pe_seams::MemberKey::LOGIC, pe_world::GENESIS).unwrap();
            w.insert(made, Transform { pos: [-3000.0, 1.0, 0.0], ..Transform::IDENTITY }).unwrap();
            w.insert(made, pe_world::components::Light::default()).unwrap();
            there = at(&w, moved);
            want.insert(made);
            r.save(&store, &w.snapshot(w.frame()), None, true).unwrap();
        }
        let _ = fs::remove_dir_all(dir);
    }

    /// A place is read, woken at the next frame once that was stepped, and put in; where that comes too late, it is woken anew.
    /// Nothing is asked for twice, and what can't be read is left alone for a while. Red with a place put in that came too late, and with one asked for again while it is on its way.
    #[test]
    fn a_place_is_read_woken_and_put_in_once() {
        use pe_seams::{Frame, NotPutIn, Sealed};
        /// Woken at these frames, put in as of those.
        #[derive(Default)]
        struct Replica {
            kept: Vec<Frame>,
            woken: std::cell::RefCell<Vec<Frame>>,
            came: Vec<Frame>,
            late: u32,
            present: Frame,
        }
        impl pe_seams::Places for Replica {
            fn builds(&self) -> pe_seams::BuildPlace {
                Box::new(|place| Ok((place, 0)))
            }
            fn keep_state(&mut self, f: Frame) {
                self.kept.push(f);
            }
            fn wake(&self, place: &Sealed, wakes: Frame) -> Option<pe_seams::WakePlace> {
                assert!(place.is::<pe_world::savelog::SavedPlace>() && wakes < self.present);
                self.woken.borrow_mut().push(wakes);
                Some(Box::new(move || Some(Box::new(wakes) as Sealed)))
            }
            fn put_in(&mut self, woken: Sealed) -> Result<usize, NotPutIn> {
                if self.late > 0 {
                    self.late -= 1;
                    return Err(NotPutIn::When);
                }
                self.came.push(*woken.downcast::<Frame>().map_err(|_| NotPutIn::NoPlace)?);
                Ok(1)
            }
        }
        let dir = temp("fetches");
        let store = given(dir.clone());
        let line = pe_seams::LineId(pe_seams::Hash([4; 32]));
        let exclude = pe_world::preset::home::scenery_ids().to_vec();
        let mut c = Content::default();
        c.append(&pe_world::test_util::big_home(40, 0, 0));
        let open = |c: &Content| {
            let blobs = pe_world::BlobStore::default();
            pe_world::preset::home::home_on(line, 0, blobs, pe_seams::Pos::ORIGIN, c).unwrap().world
        };
        let start = open(&c);
        let c = Content::whole(&start, &start.content_roots(&exclude), pe_seams::Pos::ORIGIN, None).unwrap();
        store.save(&c).unwrap();
        let w = open(&c);
        let (_, mut job) = saver_of(&w, &store.with_tables());
        (job.built, job.exclude) = ((line, 0), exclude);
        job.opened = std::sync::Mutex::new(Some(std::sync::Arc::new(c)));
        let job = std::sync::Arc::new(job);
        let snap = w.snapshot(w.frame());
        job.save_objects(&mut job.running.lock().unwrap(), &snap, None, false, &Default::default()).unwrap();
        let x = w.content_roots(&job.exclude)[7];
        let cell = w.places().cell(x).expect("a place");
        let mut f = places::Fetches::new(places::FileSide::start(job.clone()).unwrap());
        let mut r = Replica { late: 1, present: Frame(100), ..Replica::default() };
        let ms = |t: i64| pe_seams::HostTime(t * 1_000_000);
        let moment = |frame, now| places::Moment { frame, now, as_of: Some(Frame(90)), there: &|_| false };
        // Somebody else was there after the domain's first step.
        let which = || places::Which {
            holds: std::sync::Arc::new(|_: &_| true),
            leave: std::sync::Arc::new(|_: &_| false),
            lost: std::sync::Arc::new(|_: &_, stopped| stopped <= 1),
            stands: false,
            whose: None,
        };
        let want = |f: &mut places::Fetches, r: &mut Replica, t: i64| f.want((cell, true), which(), &snap, r, ms(t));
        assert!(want(&mut f, &mut r, 0) && want(&mut f, &mut r, 0) && f.is_coming(&cell));
        let run = |f: &mut places::Fetches, r: &mut Replica, ends: &dyn Fn(&Replica) -> bool, t: i64| {
            let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
            while !ends(r) {
                assert!(std::time::Instant::now() < until, "it takes too long");
                let at = r.present;
                f.step(r, &moment(at, ms(t)));
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        };
        run(&mut f, &mut r, &|r| !r.kept.is_empty(), 1);
        for _ in 0..50 {
            let at = r.present;
            f.step(&mut r, &moment(at, ms(1)));
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert_eq!((r.kept.clone(), r.woken.borrow().len()), (vec![Frame(101)], 0), "that frame wasn't stepped yet");
        r.present = Frame(121);
        run(&mut f, &mut r, &|r| r.kept.contains(&Frame(122)), 2);
        assert_eq!((r.woken.borrow().clone(), r.came.clone()), (vec![Frame(101)], vec![]));
        r.present = Frame(140);
        run(&mut f, &mut r, &|r| !r.came.is_empty(), 3);
        assert_eq!((r.woken.borrow().clone(), r.came.clone()), (vec![Frame(101), Frame(122)], vec![Frame(122)]));
        assert!(!f.is_coming(&cell) && f.counts().places == 1 && f.counts().late == 1, "{:?}", f.counts());
        let starts = f.take_starts();
        let of = |s: &pe_world::presence::Start| match s {
            pe_world::presence::Start::Copy { cell, copy } => (*cell, copy.step, copy.hash != pe_seams::Hash::ZERO),
            s => panic!("{s:?}"),
        };
        assert!(starts.iter().map(of).any(|s| s == (cell, 0, true)), "its real state is lost: {starts:?}");

        // The file can't be read any more.
        *job.running.lock().unwrap() = None;
        fs::write(dir.join(CONTENT), newer_home()).unwrap();
        let mut f = places::Fetches::new(places::FileSide::start(job).unwrap());
        assert!(want(&mut f, &mut r, 5));
        let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
        // It is tried after 0, 1, 3, 7 and 11 s, and counts as on its way until then.
        let (mut t, mut tries) = (5, 1);
        while f.take_lines().is_empty() {
            assert!(std::time::Instant::now() < until, "nothing said");
            assert!(f.is_coming(&cell) && f.take_given_up().is_empty(), "at {t} ms");
            let at = r.present;
            f.step(&mut r, &moment(at, ms(t)));
            for (cube, which) in f.due(ms(t)) {
                assert!(f.want(cube, which, &snap, &mut r, ms(t)));
                tries += 1;
            }
            t += 20;
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(tries == 5 && t > 11_000 && f.take_given_up() == [cell], "{tries} by {t} ms");
        assert!(!want(&mut f, &mut r, t) && want(&mut f, &mut r, t + 61_000));
        let _ = fs::remove_dir_all(dir);
    }

    /// (Regions) A place where nobody is goes in as it stands, as of a frame that is settled: nothing is woken. As the real one, or as an older
    /// copy that stands in for it, of which its age is said. If somebody has come there meanwhile, it isn't put in. Red with
    /// what stands woken, with an older copy said to be the real one, and with it put in where somebody is by now.
    #[test]
    fn a_place_where_nobody_is_goes_in_as_it_stands() {
        use pe_seams::{CellKey, Frame, NotPutIn, Sealed};
        #[derive(Default)]
        struct Replica(Vec<(Frame, bool)>);
        impl pe_seams::Places for Replica {
            fn builds(&self) -> pe_seams::BuildPlace {
                Box::new(|place| Ok((place, 0)))
            }
            fn keep_state(&mut self, _: Frame) {
                panic!("nothing wakes");
            }
            fn wake(&self, _: &Sealed, _: Frame) -> Option<pe_seams::WakePlace> {
                panic!("nobody is there");
            }
            fn stands(&self, place: &Sealed, at: Frame, real: &dyn Fn(&CellKey) -> bool) -> Option<Sealed> {
                let place = place.downcast_ref::<pe_world::savelog::SavedPlace>()?;
                Some(Box::new((at, place.cells.iter().all(|(c, _)| real(c)))) as Sealed)
            }
            fn put_in(&mut self, place: Sealed) -> Result<usize, NotPutIn> {
                self.0.push(*place.downcast().map_err(|_| NotPutIn::NoPlace)?);
                Ok(1)
            }
        }
        let dir = temp("stands");
        let store = given(dir.clone());
        let line = pe_seams::LineId(pe_seams::Hash([4; 32]));
        let exclude = pe_world::preset::home::scenery_ids().to_vec();
        let open = |c: &Content| {
            let blobs = pe_world::BlobStore::default();
            pe_world::preset::home::home_on(line, 0, blobs, pe_seams::Pos::ORIGIN, c).unwrap().world
        };
        let mut c = Content::default();
        c.append(&pe_world::test_util::big_home(40, 0, 0));
        let start = open(&c);
        let c = Content::whole(&start, &start.content_roots(&exclude), pe_seams::Pos::ORIGIN, None).unwrap();
        store.save(&c).unwrap();
        let w = open(&c);
        let (_, mut job) = saver_of(&w, &store.with_tables());
        (job.built, job.exclude) = ((line, 0), exclude);
        job.opened = std::sync::Mutex::new(Some(std::sync::Arc::new(c)));
        let job = std::sync::Arc::new(job);
        let snap = w.snapshot(w.frame());
        job.save_objects(&mut job.running.lock().unwrap(), &snap, None, false, &Default::default()).unwrap();
        let cell = w.places().cell(w.content_roots(&job.exclude)[7]).expect("a place");
        for (lost, there) in [(false, false), (true, false), (false, true)] {
            let mut f = places::Fetches::new(places::FileSide::start(job.clone()).unwrap());
            let mut r = Replica::default();
            let which = places::Which {
                holds: std::sync::Arc::new(|_: &_| true),
                leave: std::sync::Arc::new(|_: &_| false),
                lost: std::sync::Arc::new(move |_: &_, _| lost),
                stands: true,
                whose: None,
            };
            let now = pe_seams::HostTime(0);
            assert!(f.want((cell, false), which, &snap, &mut r, now) && f.is_coming(&cell));
            let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
            while f.is_coming(&cell) {
                assert!(std::time::Instant::now() < until, "it takes too long");
                f.step(&mut r, &places::Moment { frame: Frame(100), now, as_of: Some(Frame(90)), there: &|_| there });
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            let put = if there { vec![] } else { vec![(Frame(90), !lost)] };
            assert_eq!(r.0, put, "lost: {lost}, somebody there: {there}");
            assert!(f.take_starts().is_empty(), "nobody is told as long as nobody uses it");
            let stood: Vec<_> = f.take_stood().into_iter().map(|s| (s.cell, s.hash != pe_seams::Hash::ZERO)).collect();
            assert_eq!(stood, if lost { vec![(cell, true)] } else { vec![] });
        }
        let _ = fs::remove_dir_all(dir);
    }

    /// (@chunks-reviewer) A group is moved, and what is in it goes along without being saved itself. Whatever goes wrong as that is
    /// saved, a place read from the file has what is there now, or the file says that only the whole of it can be read. Red
    /// with what a save would have changed taken over before it is on the disk, and with nothing said while there is no table.
    #[test]
    fn what_moves_while_something_goes_wrong_isn_t_lost() {
        use pe_world::savelog::by_place::ByPlace;
        use pe_world::savelog::table::TableError;
        let line = pe_seams::LineId(pe_seams::Hash([4; 32]));
        let exclude = pe_world::preset::home::scenery_ids().to_vec();
        let open = |c: &Content| {
            let blobs = pe_world::BlobStore::default();
            pe_world::preset::home::home_on(line, 5, blobs, pe_seams::Pos::ORIGIN, c).unwrap().world
        };
        let mut c = Content::default();
        c.append(&pe_world::test_util::big_home(30, 2, 5));
        c.append(&pe_world::test_util::group(5));
        let start = open(&c);
        let made = Content::whole(&start, &start.content_roots(&exclude), pe_seams::Pos::ORIGIN, None).unwrap();
        let group = made.tops().last().expect("the last one is the group");
        {
            // Else what is in it is a part of it, and nothing would have to be said when it moves.
            let (w, last) = (open(&made), made.items.len() as u32 - 1);
            let ids = pe_world::preset::home::content_ids(line, 5, &made);
            let (places, lamp) = (pe_world::places::Places::new(&w), ids[last as usize]);
            assert_eq!(places.home(lamp).and_then(|h| h.thing), Some(lamp), "a thing of its own");
        }
        for wrong in ["a base, first save", "a base", "a save", "a table", "a table that is wrong"] {
            let (dir, mut c) = (temp("goes-wrong"), made.clone());
            let store = Store::at(dir.clone()).with_tables();
            let running = |c: &Content| growing::Running::open(&store, c, (line, 5), exclude.clone()).unwrap();
            let snap = |c: &Content| open(c).snapshot(pe_seams::Frame(0));
            let mut r = running(&c);
            r.save(&store, &snap(&c), None, false).unwrap();
            assert!(c.move_top(group, 40.0, 0.0));
            r.save(&store, &snap(&c), None, true).unwrap();
            // The next session owes the file a new base, since there is no older one yet.
            let mut r = running(&c);
            let (in_base, fresh) = (wrong.starts_with("a base"), dir.join(CONTENT).with_extension("new"));
            if in_base {
                fs::create_dir(&fresh).unwrap();
            }
            if wrong != "a base, first save" {
                r.save(&store, &snap(&c), None, false).unwrap();
            }
            if wrong == "a base" {
                r.owes_a_base();
            }
            let bytes = || fs::read(dir.join(CONTENT)).unwrap();
            let check = |c: &Content, what: &str| {
                let (w, bytes) = (open(c), bytes());
                let whole = pe_world::savelog::read(&bytes).unwrap().state;
                let places = pe_world::places::Places::new(&w);
                let mut seen = 0;
                let mut f = match ByPlace::open(&bytes, bytes.len() as u64) {
                    Err(TableError::Bad) => return seen,
                    f => f.unwrap(),
                };
                for (n, e) in whole.objects.iter().filter(|(_, e)| e.parent.is_some()) {
                    let part = f.near(&[places.cell(e.id).expect("a place")]).unwrap();
                    assert!(part.state.objects.values().any(|x| x.id == e.id), "{wrong}, {what}: {:?} is lost", e.id);
                    // Not only taken along by the group, which comes with every place as long as no table has it.
                    // The table names things. What is a part of one lies where that one does.
                    let thing = places.home(e.id).and_then(|h| h.thing).expect("a thing");
                    let n = whole.objects.iter().find(|(_, x)| x.id == thing).map_or(n, |(n, _)| n);
                    assert!(part.things.contains(n), "{wrong}, {what}: {:?} lies elsewhere by the table", e.id);
                    seen += 1;
                }
                seen
            };
            if wrong.starts_with("a table") {
                // At a save that moves nothing unseen, so the file says nothing of it.
                assert!(c.move_top(0, 1.0, -300.0));
                r.fails_a_table(match wrong {
                    "a table" => TableError::Io(std::io::Error::other("a test wants it so")),
                    _ => TableError::Bad,
                });
                r.save(&store, &snap(&c), None, false).unwrap();
                assert_eq!(check(&c, "without a table"), 15);
            }
            assert!(c.move_top(group, 300.0, -300.0));
            if wrong == "a save" {
                // The file can't be written, and the group is back where it was by the next save, but for a little.
                let path = dir.join(CONTENT);
                let may = fs::metadata(&path).unwrap().permissions();
                let mut may_not = may.clone();
                may_not.set_readonly(true);
                fs::set_permissions(&path, may_not).unwrap();
                // Root writes all the same.
                if fs::OpenOptions::new().write(true).open(&path).is_err() {
                    assert!(r.save(&store, &snap(&c), None, false).is_err());
                }
                fs::set_permissions(&path, may).unwrap();
            }
            r.save(&store, &snap(&c), None, false).unwrap();
            let seen = check(&c, "at once");
            // One that is wrong for good goes with the whole file, at the next save.
            assert!(wrong != "a table that is wrong" || seen == 15, "{seen} are read");
            assert!(c.move_top(group, -300.0, 300.0));
            r.save(&store, &snap(&c), None, false).unwrap();
            check(&c, "one save later");
            assert_eq!(r.wakes(), wrong == "a table", "none is tried at every save");
            // Once nothing is wrong any more, places are read again.
            let _ = fs::remove_dir(&fresh);
            assert!(c.move_top(group, 80.0, 80.0));
            r.save(&store, &snap(&c), None, false).unwrap();
            assert_eq!(check(&c, "in the end"), 15, "{wrong}");
            let _ = fs::remove_dir_all(dir);
        }
    }

    /// What a session's first save costs in a file with a table, which then goes over all there is, and the next one.
    #[test]
    #[ignore = "a measurement (run in release)"]
    fn the_first_table_of_a_session() {
        let line = pe_seams::LineId(pe_seams::Hash([4; 32]));
        let exclude = pe_world::preset::home::scenery_ids().to_vec();
        // 100,000 objects take over two hours on GitHub's machines, and the landing checks run this too: only by hand.
        let by_hand = std::env::var_os("PE_HUGE_HOME").map(|_| 100_000u32);
        for n in [1_000u32, 4_000].into_iter().chain(by_hand) {
            let dir = temp("first-table");
            let store = Store::at(dir.clone()).with_tables();
            let open = |c: &Content| {
                let blobs = pe_world::BlobStore::default();
                pe_world::preset::home::home_on(line, 5, blobs, pe_seams::Pos::ORIGIN, c).unwrap().world
            };
            let mut c = Content::default();
            c.append(&pe_world::test_util::big_home(n, 0, 0));
            let mut r = growing::Running::open(&store, &c, (line, 5), exclude.clone()).unwrap();
            r.save(&store, &open(&c).snapshot(pe_seams::Frame(0)), None, true).unwrap();
            fs::copy(dir.join(CONTENT), store.older(1)).unwrap();
            let mut r = growing::Running::open(&store, &c, (line, 5), exclude.clone()).unwrap();
            let mut took = Vec::new();
            for k in 0..3 {
                assert!(c.move_top(0, f64::from(k), -300.0));
                let snap = open(&c).snapshot(pe_seams::Frame(0));
                let from = std::time::Instant::now();
                r.save(&store, &snap, None, false).unwrap();
                took.push(from.elapsed().as_secs_f64() * 1000.0);
            }
            println!("{n} objects: the first three saves of a session take {took:.1?} ms");
            let _ = fs::remove_dir_all(dir);
        }
    }

    /// (@engine-architect, @vdw-physics) A new base is due, and the simulation doesn't say what the piles are: the save goes
    /// into the file as it is, and its piles stay. Red when the base is written all the same.
    #[test]
    fn a_new_base_waits_for_the_piles() {
        let dir = temp("base-piles");
        let store = given(dir.clone());
        let line = pe_seams::LineId(pe_seams::Hash([4; 32]));
        let open = |c: &Content| {
            let blobs = pe_world::BlobStore::default();
            pe_world::preset::home::home_on(line, 5, blobs, pe_seams::Pos::ORIGIN, c).unwrap().world
        };
        let exclude = pe_world::preset::home::scenery_ids().to_vec();
        let start = open(&pe_world::preset::home::starter()).snapshot(pe_seams::Frame(0));
        let mut start = start.content(&start.content_roots(&exclude), pe_seams::Pos::ORIGIN, None).unwrap();
        let on = vec![pe_world::piles::On::Scenery(0)];
        start.piles = vec![pe_world::piles::Pile { members: vec![0], on, bytes: vec![7; 40] }];
        store.save(&start).unwrap();
        let mut moved = start.clone();
        assert!(moved.move_top(0, 5.0, 5.0));
        // Something was saved since the base, so the next opening owes a new one.
        store.save(&moved).unwrap();
        let mut r = growing::Running::open(&store, &moved, (line, 5), exclude).unwrap();
        let was = fs::read(dir.join(CONTENT)).unwrap();
        let mut again = moved.clone();
        assert!(again.move_top(0, 6.0, 5.0));
        let snap = open(&again).snapshot(pe_seams::Frame(0));
        assert!(r.save(&store, &snap, None, false).unwrap().is_some(), "the move is saved");
        let now = fs::read(dir.join(CONTENT)).unwrap();
        assert!(now.len() > was.len() && now.starts_with(&was), "added to the same file");
        assert_eq!(content_of(&now).piles, start.piles);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_damaged_file_opens_the_save_before_it_and_is_kept() {
        let dir = temp("damaged");
        let store = given(dir.clone());
        let starter = pe_world::preset::home::starter();
        older_file(&store, 1, &starter);
        fs::write(dir.join(CONTENT), b"not content").unwrap();
        let l = store.load().unwrap();
        assert_eq!(l.content, starter, "the save before the damaged one");
        assert!(l.note.contains("home.bin.1"), "{}", l.note);
        // With every save damaged, the home starts over, empty.
        for k in 1..=OLDEST {
            fs::write(dir.join(format!("{CONTENT}.{k}")), b"damaged").unwrap();
        }
        fs::write(dir.join(CONTENT), b"not content").unwrap();
        // But for the one a test build's last session opened from.
        fs::write(dir.join(OPENED), starter.encode()).unwrap();
        assert_eq!(store.peek().unwrap().1, starter);
        fs::remove_file(dir.join(OPENED)).unwrap();
        let empty = store.load().unwrap();
        assert_eq!(empty.content, courtyard());
        assert!(empty.note.contains("started over in the courtyard"), "{}", empty.note);
        assert!(l.note.contains("home.bin.1"), "{}", l.note);
        let damaged = fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .any(|e| e.file_name().to_string_lossy().starts_with("home.bin.damaged-"));
        assert!(damaged);
        let _ = fs::remove_dir_all(dir);
    }

    /// (pe-review-astra's area 07, 1) With `home.bin` missing and a good older save, the home opens that save, as
    /// the map's read shows it, and writes it back as the current file: a recovery, not a first run.
    #[test]
    fn a_missing_file_with_an_older_save_opens_that_save_as_the_map_shows_it() {
        let dir = temp("missing");
        let store = given(dir.clone());
        let starter = pe_world::preset::home::starter();
        older_file(&store, 1, &starter);
        assert_eq!(store.peek().unwrap().1, starter, "the map shows the save before");
        assert!(!dir.join(CONTENT).exists(), "peek wrote nothing");
        let l = store.load().unwrap();
        assert_eq!(l.content, starter, "and the home opens it, not a courtyard");
        assert!(l.note.contains("was missing") && l.note.contains("home.bin.1"), "{}", l.note);
        assert_eq!(content_of(&fs::read(dir.join(CONTENT)).unwrap()), starter, "written back");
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
        older_file(&store, 1, &starter);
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
            .find(|e| e.file_name().to_string_lossy().starts_with("home.bin.damaged-"))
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
    /// missing `home.bin` (@world-model).
    #[test]
    fn a_newer_version_s_home_is_refused_and_left_alone() {
        let files = |dir: &Path| -> std::collections::BTreeMap<String, Vec<u8>> {
            let all = fs::read_dir(dir).unwrap().map(|e| e.unwrap());
            all.map(|e| (e.file_name().to_string_lossy().into_owned(), fs::read(e.path()).unwrap())).collect()
        };
        let refused = |e: io::Error| {
            assert_eq!(refusal(&e), Some(&ContentError::Newer(VERSION + 1)));
            let e = e.to_string();
            assert!(e.contains("newer version") && e.contains(&format!("content format {}", VERSION + 1)), "{e}");
        };
        let newer_bytes = newer_home();
        let cases = ["current", "behind a damaged one", "behind a missing one", "in an older version's file"];
        for case in cases {
            let dir = temp(&format!("newer-{}", case.replace(' ', "-")));
            let store = given(dir.clone());
            for _ in 0..3 {
                store.save(&pe_world::preset::home::starter()).unwrap();
            }
            if case == "current" {
                fs::write(dir.join(CONTENT), &newer_bytes).unwrap();
            } else if case == "in an older version's file" {
                // No build writes this one; if it is there, it isn't this build's to replace.
                fs::remove_file(dir.join(CONTENT)).unwrap();
                (1..=KEEP).for_each(|k| drop(fs::remove_file(dir.join(format!("{CONTENT}.{k}")))));
                fs::write(dir.join(BEFORE), &newer_bytes).unwrap();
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
        fs::write(dir.join(CONTENT), &newer_bytes).unwrap();
        let before = files(&dir);
        for wrote in
            [store.save(&Content::default()), store.write_current(&opened), store.save_settings(&Settings::default())]
        {
            refused(wrote.expect_err("over a newer one"));
        }
        assert_eq!(files(&dir), before);
        let _ = fs::remove_dir_all(dir);
        // With no settings file, none is written; and an older kept save alone (no `home.bin`) doesn't start a new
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

    /// A home with scripts this build can't read opens without them, and its file is kept whole, once, before anything is
    /// written over it, also when the write is an object kept from another domain.
    #[test]
    fn a_home_with_scripts_nobody_here_can_read_keeps_its_file() {
        let dir = temp("unread");
        let store = given(dir.clone());
        let mut c = pe_world::preset::home::starter();
        c.steps = 7;
        let mut file = c.encode();
        let at = file.windows(5).rposition(|w| w == b"steps").unwrap();
        file[at..at + 5].copy_from_slice(b"later");
        pe_world::test_util::rehash(&mut file);
        fs::write(dir.join(CONTENT), &file).unwrap();
        assert_eq!(store.read().unwrap().content.unread, ["later"]);
        let whole = || names(&dir).into_iter().filter(|n| n.starts_with("home.bin.whole-")).collect::<Vec<_>>();
        assert!(whole().is_empty(), "reading writes nothing");
        crate::mydomain::keep(&store, &pe_world::preset::home::starter().subtree(0, None).unwrap(), None).unwrap();
        let kept = whole();
        assert_eq!(kept.len(), 1);
        assert_eq!(fs::read(dir.join(&kept[0])).unwrap(), file);
        assert!(store.load().unwrap().content.unread.is_empty());
        assert_eq!(whole(), kept, "once");
        let _ = fs::remove_dir_all(dir);
    }

    /// A home from a kit of before 2026-12-17 can hold a copied `World settings` (A9): its `Access` row had 4 bytes
    /// then, and a second `Limits` row is refused at any size. A home would open without an object that has either; the
    /// load takes them off, and so does the map's read.
    #[test]
    fn a_home_holding_another_domain_s_settings_still_opens() {
        use pe_world::components::ids;
        use pe_world::preset::home::home_on;
        let whole = |c: &Content| {
            let line = pe_world::preset::genesis_line(b"a home's record");
            home_on(line, 5, pe_world::BlobStore::default(), pe_seams::Pos::ORIGIN, c).expect("opens").left.whole()
        };
        let open = |name: &str, file: &[u8]| {
            let dir = temp(name);
            let store = given(dir.clone());
            fs::write(dir.join(BEFORE), file).unwrap();
            (store.peek().unwrap().1, store.load().unwrap(), dir)
        };
        let rows = [(ids::LIMITS, 520u32.to_le_bytes().to_vec()), (ids::ACCESS, 1u32.to_le_bytes().to_vec())];
        let with = pe_world::test_util::format_1_with(V0_2_0, &rows);
        assert!(!whole(&Content::decode(&with).unwrap()), "the control: as saved, the object is left out");
        let (peeked, l, dir) = open("settings-row", &with);
        let (peeked_without, without, other) = open("no-settings-row", V0_2_0);
        assert_eq!(peeked, peeked_without, "the map's read goes without the rows too");
        assert_eq!(l.content, without.content, "the object stays, without the rows");
        assert!(l.note.contains("settings out of 1 of its objects"), "{}", l.note);
        assert!(whole(&l.content), "nothing is left out");
        assert_eq!(names(&dir), [BEFORE, SETTINGS, CONTENT, FROM], "written once, and");
        let kept = content_of(&fs::read(dir.join(CONTENT)).unwrap());
        assert_eq!(kept, l.content, "home.bin itself never holds them");
        let _ = (fs::remove_dir_all(dir), fs::remove_dir_all(other));
    }

    /// The bytes of a home v0.2.0 saved (pe-world's fixture: a courtyard and the starter objects).
    const V0_2_0: &[u8] = include_bytes!("../../pe-world/tests/data/home-v0.2.0.bin");

    fn names(dir: &Path) -> Vec<String> {
        let all = fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned());
        let mut all: Vec<String> = all.collect();
        all.sort();
        all
    }

    /// A home v0.2.0 kept becomes `home.bin` with every object and blob, once, and its own file is never written: not by
    /// the upgrade, nor by the saves after it. So that version goes on opening it (A9, content format 2).
    #[test]
    fn an_older_version_s_home_moves_into_home_bin_and_stays_as_it_was() {
        older_home_moves("0.2.0", V0_2_0);
        // This one the released v0.2.1 program saved itself.
        older_home_moves("0.2.1", include_bytes!("../../pe-world/tests/data/home-v0.2.1.bin"));
    }

    fn older_home_moves(version: &str, old: &[u8]) {
        let dir = temp(&format!("upgrade-{version}"));
        let store = given(dir.clone());
        fs::write(dir.join(BEFORE), old).unwrap();
        let was = Content::decode(old).unwrap();
        assert_eq!(store.peek().unwrap().1, was, "the map shows it before the upgrade");
        let settings = fs::read(dir.join(SETTINGS)).unwrap();
        let read = store.read().unwrap();
        assert_eq!(read.content.blobs, was.blobs);
        assert!(read.settings.domain.is_some(), "a lasting id, for this session");
        assert_eq!(names(&dir), [BEFORE, SETTINGS], "and reading writes nothing");
        assert_eq!(fs::read(dir.join(SETTINGS)).unwrap(), settings, "nor the settings");
        let l = store.load().unwrap();
        assert!(l.note.starts_with("moved here from an older version's content.bin") && !l.older_played, "{}", l.note);
        assert!(!was.items.is_empty() && l.content.items.len() >= was.items.len());
        assert_eq!(names(&dir), [BEFORE, SETTINGS, CONTENT, FROM]);
        store.save(&Content::default()).unwrap();
        store.save(&l.content).unwrap();
        assert_eq!(fs::read(dir.join(BEFORE)).unwrap(), old, "byte for byte");
        let again = store.load().unwrap();
        assert_eq!((again.content, again.note.as_str(), again.older_played), (l.content, "opened", false));
        let _ = fs::remove_dir_all(dir);
    }

    /// A home the released v0.3.0 program saved itself, in two sessions: the courtyard, a leaning tower of six boxes that its own MCP
    /// interface built, and two boxes 40 m and 200 m away. It opens with everything where that program said that it was, and the first
    /// save writes it anew, with that program's file kept beside it. From then on nothing changes its id or its place by
    /// being opened, also in a home that is read by place, where it opens with what is near and lacks nothing it doesn't know of.
    #[test]
    fn a_home_v0_3_0_saved_opens_as_it_was_and_goes_on() {
        const SAVED: &[u8] = include_bytes!("../../pe-world/tests/data/home-v0.3.0.bin");
        // Where v0.3.0 said that the tower's boxes were, a while before it saved them.
        const TOWER: [[f64; 3]; 6] = [
            [1.5063, -3.5952, 6.0008],
            [1.4998, -3.0979, 6.0016],
            [1.5248, -2.6002, 5.9910],
            [1.6213, -2.1021, 5.9707],
            [1.5664, -1.6027, 6.0273],
            [1.5796, -1.1033, 5.9706],
        ];
        let line = pe_seams::LineId(pe_seams::Hash([4; 32]));
        let exclude = pe_world::preset::home::scenery_ids().to_vec();
        let open = |c: &Content| {
            let blobs = pe_world::BlobStore::default();
            let h = pe_world::preset::home::home_on(line, 0, blobs, pe_seams::Pos::ORIGIN, c).unwrap();
            assert!(h.left.whole(), "nothing is left out");
            h.world
        };
        // Every object of the home, by its id: its name and where it is.
        let all = |w: &pe_world::World| -> std::collections::BTreeMap<pe_seams::ObjectId, (String, [f64; 3])> {
            let snap = w.snapshot(w.frame());
            let below = w.content_roots(&exclude).into_iter().flat_map(|x| w.store().subtree(x));
            let at = |x| (w.store().world_transform(x).expect("a place").pos - pe_seams::Pos::ORIGIN).0;
            below.map(|x| (x, (snap.name(x).unwrap_or_default(), at(x)))).collect()
        };
        for tables in [false, true] {
            let dir = temp(&format!("v0.3.0-{tables}"));
            let store = given(dir.clone());
            let store = if tables { store.with_tables() } else { store };
            fs::write(dir.join(CONTENT), SAVED).unwrap();
            fs::write(dir.join(FROM), "none").unwrap();
            let theirs = pe_world::savelog::read(SAVED).unwrap();
            assert!(
                theirs.old && !theirs.damaged && theirs.state.objects.len() == 298,
                "{}",
                theirs.state.objects.len()
            );
            let l = store.load().unwrap();
            assert!(!l.older_played && l.content.items.len() >= 298 && l.content.unread.is_empty(), "{}", l.note);
            let w = open(&l.content);
            let was = all(&w);
            let find = |name: &str| was.values().find(|o| o.0 == name).unwrap_or_else(|| panic!("no {name}")).1;
            for (n, said) in TOWER.iter().enumerate() {
                let at = find(&format!("Tower {n}"));
                assert!(at.iter().zip(said).all(|(a, b)| (a - b).abs() < 0.02), "box {n} is at {at:?}, not {said:?}");
            }
            assert_eq!([find("At 40 m")[0], find("At 200 m")[0]], [40.0, 200.0]);

            let mut r = growing::Running::open(&store, &l.content, (line, 0), exclude.clone()).unwrap();
            r.save(&store, &w.snapshot(w.frame()), None, true).unwrap();
            drop(r);
            let now = pe_world::savelog::read(&fs::read(dir.join(CONTENT)).unwrap()).unwrap();
            assert!(!now.old && !now.damaged && now.state.objects.len() >= 298);
            let kept = names(&dir).into_iter().any(|n| fs::read(dir.join(n)).is_ok_and(|b| b == SAVED));
            assert!(kept, "the older version's file stays beside it: {:?}", names(&dir));
            // Once it is in the form that version can't read, its own file stays for good, however often it is written anew.
            for _ in 0..3 {
                let p = store.put(&store.load().unwrap().content, true).unwrap();
                store.new_base(p.log.at.next_file(), &p.state.base(), p.state.next, true).unwrap();
            }
            let copies = || store.before_update(CONTENT);
            assert_eq!(copies().len(), 1, "{:?}", names(&dir));
            assert!(copies().iter().all(|n| fs::read(dir.join(n)).unwrap() == SAVED), "byte for byte");
            assert!(all(&open(&store.load().unwrap().content)) == was, "each with its id, where it was");

            if tables {
                let settings = store.read_settings().unwrap();
                let settings =
                    Settings { angle: Some(4_366), domain: Some(settings.domain.unwrap_or([7; 16])), ..settings };
                store.save_settings(&settings).unwrap();
                // A file written as a whole has no table of contents yet. It gets one with the first save, also with one that has nothing to
                // write: from then on places may go from memory.
                assert!(store.load_part().unwrap().is_none(), "without a table it opens whole");
                let l = store.load().unwrap();
                let mut w = open(&l.content);
                let mut r = growing::Running::open(&store, &l.content, (line, 0), exclude.clone()).unwrap();
                w.set_frame(pe_seams::Frame(60));
                let snap = w.snapshot(pe_seams::Frame(60));
                let cell = w.places().cell(*was.keys().next().expect("something")).expect("a place");
                let place = |r: &mut growing::Running| r.place(&snap, &[(cell, false)], &|_| false);
                assert!(
                    place(&mut r).is_err_and(|e| e.not_yet && !e.for_good),
                    "before the first save it isn't damaged"
                );
                assert!(r.save(&store, &snap, None, true).unwrap().is_none(), "nothing has changed");
                assert!(!place(&mut r).is_err_and(|e| e.not_yet));
                drop(r);
                let part = store.load_part().unwrap().expect("it can be opened in part").content;
                let p = open(&part);
                let near = all(&p);
                assert!((0..6).all(|n| near.values().any(|o| o.0 == format!("Tower {n}"))), "the tower is near");
                assert!(near.iter().all(|(x, o)| was.get(x) == Some(o)), "what is here is where it was");
                for (x, o) in was.iter().filter(|(x, _)| !near.contains_key(x)) {
                    assert!(!p.here().has(&w.places().cell(*x).expect("a place")), "{} lacks, unsaid", o.0);
                }

                // With everything newer unreadable, it is what opens, and it stays where it is.
                for n in [CONTENT.to_string(), format!("{CONTENT}.1"), format!("{CONTENT}.2")] {
                    fs::write(dir.join(n), b"not a home").unwrap();
                }
                let l = store.load().unwrap();
                assert!(l.note.contains(BEFORE_UPDATE), "{}", l.note);
                assert!(all(&open(&l.content)) == was, "the home from before the update, whole");
                assert_eq!(copies().len(), 1, "{:?}", names(&dir));
            }
            let _ = fs::remove_dir_all(dir);
        }
    }

    /// A stop after `home.from` and before `home.bin`: the next open upgrades again, and nobody is told that an older
    /// version changed anything (@engine-architect).
    #[test]
    fn an_upgrade_that_stopped_halfway_is_done_again() {
        let dir = temp("upgrade-stopped");
        let store = given(dir.clone());
        fs::write(dir.join(BEFORE), V0_2_0).unwrap();
        let blocker = dir.join(CONTENT).with_extension(format!("tmp-{}", std::process::id()));
        atomic_write(&dir.join(FROM), store.before().unwrap().as_bytes()).unwrap();
        fs::create_dir_all(&blocker).unwrap();
        assert!(store.load().is_err(), "home.bin can't be written");
        fs::remove_dir_all(&blocker).unwrap();
        assert!(!dir.join(CONTENT).exists());
        let l = store.load().unwrap();
        assert!(l.note.starts_with("moved here") && !l.older_played, "{}", l.note);
        assert!(!store.load().unwrap().older_played);
        let _ = fs::remove_dir_all(dir);
    }

    /// Someone goes back to an older version, which changes its own file: this one opens its own home all the same, says
    /// so once, and touches neither's. And a new home, with an older version run after it.
    #[test]
    fn an_older_version_s_changes_are_noticed_once_and_left_in_its_file() {
        for upgraded in [true, false] {
            let dir = temp(if upgraded { "older-played" } else { "older-played-new" });
            let store = given(dir.clone());
            if upgraded {
                fs::write(dir.join(BEFORE), V0_2_0).unwrap();
            }
            store.load().unwrap();
            let theirs = pe_world::test_util::format_1(&pe_world::preset::home::starter());
            fs::write(dir.join(BEFORE), &theirs).unwrap();
            // Something kept from another domain before My Domain opens again: the change is still to be told
            // (@engine-architect).
            crate::mydomain::keep(&store, &pe_world::preset::home::starter(), None).unwrap();
            let mine = content_of(&fs::read(dir.join(CONTENT)).unwrap());
            assert!(store.read().unwrap().older_played, "a session that can't write says so too");
            let l = store.load().unwrap();
            assert!(l.older_played && l.note.contains("an older version changed"), "{}", l.note);
            assert_eq!(l.content, mine);
            assert_eq!(fs::read(dir.join(BEFORE)).unwrap(), theirs);
            store.told(&l.before.unwrap());
            assert!(!store.load().unwrap().older_played, "once");
            let _ = fs::remove_dir_all(dir);
        }
    }

    /// An older version's file that can't be read keeps no good `home.bin` shut, nor is it taken for a changed one
    /// (@engine-architect).
    #[test]
    fn an_unreadable_older_version_s_home_keeps_nothing_shut() {
        let dir = temp("before-unreadable");
        let store = given(dir.clone());
        fs::write(dir.join(BEFORE), V0_2_0).unwrap();
        let mine = store.load().unwrap().content;
        let from = fs::read(dir.join(FROM)).unwrap();
        fs::remove_file(dir.join(BEFORE)).unwrap();
        fs::create_dir(dir.join(BEFORE)).unwrap(); // a folder: it is there, and no read of it works
        for l in [store.read().unwrap(), store.load().unwrap()] {
            assert_eq!((l.content, l.note.as_str(), l.older_played, l.before), (mine.clone(), "opened", false, None));
        }
        assert_eq!(fs::read(dir.join(FROM)).unwrap(), from);
        // With no home of this version's yet, it may be the player's whole home: nothing starts over in its place.
        fs::remove_file(dir.join(CONTENT)).unwrap();
        (1..=KEEP).for_each(|k| drop(fs::remove_file(store.older(k))));
        assert!(store.load().is_err() && !dir.join(CONTENT).exists());
        let _ = fs::remove_dir_all(dir);
    }

    /// `home.bin` damaged straight after the upgrade, with no older save of its own yet: the home from before it opens,
    /// not a courtyard, and the damaged file is kept (@world-model, @engine-architect).
    #[test]
    fn a_damaged_home_bin_falls_back_to_the_older_version_s_home() {
        let dir = temp("damaged-upgrade");
        let store = given(dir.clone());
        fs::write(dir.join(BEFORE), V0_2_0).unwrap();
        let mine = store.load().unwrap().content;
        let _ = fs::remove_file(dir.join(format!("{CONTENT}.1")));
        fs::write(dir.join(CONTENT), b"not content").unwrap();
        let l = store.load().unwrap();
        assert_eq!(l.content, mine);
        assert!(l.note.contains("didn't open") && l.note.contains("content.bin") && !l.older_played, "{}", l.note);
        assert!(names(&dir).iter().any(|n| n.starts_with("home.bin.damaged-")));
        assert_eq!(fs::read(dir.join(BEFORE)).unwrap(), V0_2_0);
        // Nothing decodes at all: the courtyard, and the older version's damaged file is still its own.
        fs::write(dir.join(CONTENT), b"not content").unwrap();
        let _ = fs::remove_file(dir.join(format!("{CONTENT}.1")));
        fs::write(dir.join(BEFORE), b"nor this").unwrap();
        let l = store.load().unwrap();
        assert_eq!(l.content, courtyard());
        assert!(l.note.contains("started over"), "{}", l.note);
        assert_eq!(fs::read(dir.join(BEFORE)).unwrap(), b"nor this");
        let _ = fs::remove_dir_all(dir);
    }

    /// One bit flipped in `home.bin`, in its component table or in a row, is damage, not another build's home: the newest
    /// older save opens and the damaged file is kept (@world-model). Without the hash, the first locked the player out of a
    /// home that had good older saves, and the second opened with a wrong value.
    #[test]
    fn a_flipped_bit_opens_the_save_before_it() {
        let good = pe_world::preset::home::starter();
        let bytes = good.encode();
        for at in [58, 74, bytes.len() / 2] {
            let dir = temp(&format!("flipped-{at}"));
            let store = given(dir.clone());
            older_file(&store, 1, &good);
            let mut b = bytes.clone();
            b[at] ^= 1;
            fs::write(dir.join(CONTENT), &b).unwrap();
            assert_eq!(store.peek().unwrap().1, good, "byte {at}: the map shows it");
            let l = store.load().unwrap();
            assert_eq!(l.content, good, "byte {at}");
            assert!(l.note.contains("home.bin.1") && l.note.contains("damaged"), "{}", l.note);
            let kept = names(&dir).into_iter().find(|n| n.starts_with("home.bin.damaged-")).expect("a copy");
            assert_eq!(fs::read(dir.join(kept)).unwrap(), b);
            let _ = fs::remove_dir_all(dir);
        }
    }

    /// A home with a component in a layout this build can't read (saved by another test kit, say) is refused by name, not
    /// set aside as damaged.
    #[test]
    fn a_home_in_an_unknown_layout_is_refused_and_left_alone() {
        let dir = temp("other-layout");
        let store = given(dir.clone());
        let mut bytes = pe_world::preset::home::starter().encode();
        // The first component's schema hash: after the magic (16), the version (2), the hash (32), the count (8), its id (16).
        bytes[74] ^= 1;
        pe_world::test_util::rehash(&mut bytes);
        fs::write(dir.join(CONTENT), &bytes).unwrap();
        let before = names(&dir);
        let e = store.load().map(|l| l.note).unwrap_err();
        assert!(refusal(&e) == Some(&ContentError::Layout("Transform")) && e.to_string().contains("Transform"), "{e}");
        assert_eq!((names(&dir), fs::read(dir.join(CONTENT)).unwrap()), (before, bytes));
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

    /// A lock let go of is free at once, though a program just being started still has a copy of its file, as on Linux:
    /// a keep in that moment was refused, as if another game had the home open. Red without [`Lock`]'s `drop`.
    #[test]
    fn a_lock_let_go_of_is_free_though_its_file_has_a_copy() {
        let dir = temp("lock-copy");
        let store = Store::at(dir.clone());
        let lock = store.try_lock().unwrap().expect("the lock");
        let copy = lock.0.try_clone().unwrap();
        assert!(store.try_lock().unwrap().is_none(), "held");
        drop(lock);
        assert!(store.try_lock().unwrap().is_some(), "free, with the copy still open");
        drop(copy);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn settings_round_trip_and_keep_unknown_keys() {
        let keys = vec![pe_seams::MemberKey([1; 32]), pe_seams::MemberKey([0xab; 32])];
        let mut s = Settings {
            label: "Robin's \"place\"".into(),
            browsable: true,
            who: Who::Anyone,
            invited: keys.clone(),
            by_name: vec![keys[1]],
            reach: pe_world::components::Reach::Anyone,
            domain: Some([0x5a; 16]),
            angle: Some(2_000),
            largest: 1024,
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
        assert_eq!((old.who, old.invited.len()), (Who::Invited, 0));
        // Friends: an older build, which reads `private` alone, takes the home for invite only. Its player opening the
        // home to anyone there holds here too.
        for who in Who::ALL {
            let (text, read) = (Settings { who, ..old.clone() }.encode(), |t: &str| Settings::decode(t).who);
            assert_eq!((read(&text), text.contains("private = true")), (who, who != Who::Anyone), "{text}");
        }
        assert_eq!(Settings::decode("private = false\nfriends = true\n").who, Who::Anyone);
        assert_eq!(Settings::decode("private = true\nfriends = perhaps\n").who, Who::Invited);
        let k = crate::recent::hex32(&keys[1].0);
        let listed = Settings::decode(&format!("invited = zz,{k}, 12\n"));
        assert_eq!((listed.invited, listed.by_name), (vec![keys[1]], vec![]), "nobody by name in an older file");
    }
}
