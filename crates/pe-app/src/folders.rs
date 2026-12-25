//! The folders on this PC the game may look in (M3 A3; the user: "reads directly from your pc (under certain granted
//! folders)"; their answer: a Gnosarium folder in Documents from the start, others with "Allow this folder").
//!
//! - **The game's own folder** ([`GAME_FOLDER`] in the player's Documents) is allowed from the start. It is made the
//!   first time it is opened or saved to, not before. The player can stop allowing it like any other.
//! - **Outside the allowed folders** the browser may show the names of folders, so the player can walk to one and allow
//!   it, and never a file.
//! - **Judged on the real path.** A path is resolved (links followed) before it is compared, and what is opened is the
//!   resolved path, so a link inside an allowed folder can't lead out of it.
//!   A hard link is not one to follow: it is the file itself, in the folder the player allowed.
//! - **Never the game's data folder**, even inside an allowed folder: it holds this player's identity key, and a file
//!   picked in the browser goes to everyone in the domain.
//! - **One list for the whole process** ([`shared`]): every connected session's browser uses it, so a folder the player
//!   stopped allowing in one is closed in all of them, and none can write an older list back.
//! - **Kept on this PC only**, in [`FILE`] beside the identity file, one `folder = "…"` line each. Nothing reads or
//!   changes the list but the player's own clicks: not a session, not pe-api, not another player.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use pe_import::browse::{EntryKind, Listing};

use crate::browse::{quoted, unquoted};
use crate::files::{self, Picked, name_of};

/// The list's file, beside the identity file.
pub const FILE: &str = "folders.toml";
/// The game's own folder, in Documents.
pub const GAME_FOLDER: &str = "Gnosarium";
/// The most folders the list holds.
pub const MAX_FOLDERS: usize = 64;

/// Where a folder stands for the browser.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Standing {
    /// Its folders' names may be shown, nothing else.
    Outside,
    /// Inside an allowed folder.
    Inside,
    /// An allowed folder itself.
    Allowed,
    /// The game's data folder, or inside it: never shown, never allowed.
    Never,
}

/// The allowed folders.
#[derive(Clone, Debug)]
pub struct Folders {
    /// The list's file; `None` keeps it in memory (a test's).
    file: Option<PathBuf>,
    /// The game's own folder and whether it is allowed; `None` with no Documents to put it in.
    game: Option<(PathBuf, bool)>,
    /// The others, resolved when they were allowed.
    allowed: Vec<PathBuf>,
    /// The game's data folder.
    data: PathBuf,
}

/// The list as the sessions share it.
pub type Shared = Arc<Mutex<Folders>>;

/// The process's one list for the data folder `data`, read from its file the first time it is asked for.
pub fn shared(data: &Path) -> Shared {
    static LISTS: Mutex<Vec<(PathBuf, Shared)>> = Mutex::new(Vec::new());
    // One folder, however it is spelled, has one list.
    let key = real(if data.as_os_str().is_empty() { Path::new(".") } else { data });
    let mut lists = LISTS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, l)) = lists.iter().find(|(d, _)| *d == key) {
        return l.clone();
    }
    let l = Arc::new(Mutex::new(Folders::load(data)));
    lists.push((key, l.clone()));
    l
}

/// The file `name`, as another file names it, from that file's own folder: one in it or in a folder below. `None` for
/// anything else. A file is a stranger's: `//server/share` would have Windows call that server, and sign in to it, as soon
/// as the path is looked up, so this asks nothing but the name itself, on every system alike.
pub fn beside(file: &Path, name: &str) -> Option<PathBuf> {
    let mut at = file.parent()?.to_path_buf();
    for part in name.split(['/', '\\']) {
        // Empty: an absolute path, a server's, or two slashes. A colon: a drive, or a stream of another file.
        let dots = part.trim_end_matches([' ', '.']).is_empty();
        let odd = part.contains(|c: char| c == ':' || c.is_control()) || files::is_device(part);
        if dots && part != "." || odd {
            return None;
        }
        if part != "." {
            at.push(part);
        }
    }
    (at != file.parent()?).then_some(at)
}

/// `path` with its links followed, or as it is when it can't be (it doesn't exist).
fn real(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// A path as a player reads it: Windows' resolved paths start with `\\?\`, which means nothing to them.
pub fn shown(path: &Path) -> String {
    let s = path.display().to_string();
    match s.strip_prefix(r"\\?\") {
        Some(rest) => rest.strip_prefix(r"UNC\").map_or_else(|| rest.to_string(), |r| format!(r"\\{r}")),
        None => s,
    }
}

/// Where a resolved `path` stands, given the resolved data folders and allowed folders.
fn judged(path: &Path, data: &[PathBuf], allowed: &[PathBuf]) -> Standing {
    if data.iter().any(|d| path.starts_with(d)) {
        Standing::Never
    } else if allowed.iter().any(|a| a == path) {
        Standing::Allowed
    } else if allowed.iter().any(|a| path.starts_with(a)) {
        Standing::Inside
    } else {
        Standing::Outside
    }
}

impl Folders {
    /// The list kept in the data folder `data`. A file that can't be read leaves only the game's own folder allowed.
    pub fn load(data: &Path) -> Folders {
        let documents = documents();
        Self::load_with(data, documents.as_deref())
    }

    fn load_with(data: &Path, documents: Option<&Path>) -> Folders {
        // `--identity identity.seed` names a file in the current folder: its parent is the empty path, which every path
        // starts with.
        let data = if data.as_os_str().is_empty() { Path::new(".") } else { data };
        let file = data.join(FILE);
        let mut f = Folders {
            game: documents.map(|d| (d.join(GAME_FOLDER), true)),
            allowed: Vec::new(),
            data: data.to_path_buf(),
            file: Some(file.clone()),
        };
        let text = match std::fs::read_to_string(&file) {
            Ok(t) => t,
            Err(e) => {
                if e.kind() != io::ErrorKind::NotFound {
                    crate::err!("pe-app: {FILE} can't be read ({e}); only the {GAME_FOLDER} folder is allowed");
                }
                return f;
            }
        };
        for line in text.lines() {
            match line.split_once('=').map(|(k, v)| (k.trim(), v.trim())) {
                Some(("game_folder", v)) => {
                    if let Some(g) = &mut f.game {
                        g.1 = v != "false";
                    }
                }
                Some(("folder", v)) if f.allowed.len() < MAX_FOLDERS => {
                    f.allowed.extend(unquoted(v).map(PathBuf::from).filter(|p| p.is_absolute()));
                }
                _ => {}
            }
        }
        f
    }

    /// Writes the list whole to a temporary file and renames it over the old one.
    fn save(&self) -> Result<(), String> {
        let Some(file) = &self.file else { return Ok(()) };
        let mut text = String::from("# The folders Gnosarium may look in. Change them in the game's file browser.\n");
        text += &format!("game_folder = {}\n", self.game.as_ref().is_none_or(|g| g.1));
        for p in &self.allowed {
            text += &format!("folder = {}\n", quoted(&p.to_string_lossy()));
        }
        let tmp = file.with_extension("toml.tmp");
        std::fs::create_dir_all(&self.data)
            .and_then(|()| std::fs::write(&tmp, text))
            .and_then(|()| std::fs::rename(&tmp, file))
            .map_err(|e| format!("the list of allowed folders wasn't saved: {e}"))
    }

    /// The allowed folders, the game's own first.
    pub fn list(&self) -> Vec<PathBuf> {
        let game = self.game.iter().filter(|g| g.1).map(|g| g.0.clone());
        game.chain(self.allowed.iter().cloned()).collect()
    }

    /// Where `path`, once resolved, stands.
    pub fn standing(&self, path: &Path) -> Standing {
        self.standing_of(&real(path))
    }

    fn standing_of(&self, path: &Path) -> Standing {
        self.judge()(path)
    }

    /// Judges resolved paths, the list itself resolved once.
    fn judge(&self) -> impl Fn(&Path) -> Standing {
        // A trial build's own folder is a copy of the player's real one, which has the same identity key.
        let mut data = crate::trial::theirs(&self.data);
        data.push(self.data.clone());
        let data: Vec<PathBuf> = data.iter().map(|d| real(d)).collect();
        let allowed: Vec<PathBuf> = self.list().iter().map(|p| real(p)).collect();
        move |path| judged(path, &data, &allowed)
    }

    /// Takes out of `l` what the player may not see: the game's data folder, and a file whose link leads out of the
    /// allowed folders (its name and size would tell of a file they never allowed).
    pub fn hide(&self, l: &mut Listing) {
        let judge = self.judge();
        let dir = real(&l.dir);
        let mut files = 0;
        l.entries.retain(|e| {
            // Only a link (on Windows a junction too) can lead elsewhere; the rest are where the folder is.
            let plain = std::fs::symlink_metadata(&e.path).is_ok_and(|m| !m.file_type().is_symlink());
            let at = if plain { dir.join(&e.name) } else { real(&e.path) };
            let keep = match e.kind {
                EntryKind::Folder => judge(&at) != Standing::Never,
                EntryKind::File => judge(&at) == Standing::Inside,
            };
            files += usize::from(!keep && e.kind == EntryKind::File);
            keep
        });
        l.other_files += files;
    }

    /// Makes the game's own folder if `path` is it and it isn't there yet.
    pub fn prepare(&self, path: &Path) {
        if let Some((game, true)) = &self.game
            && game == path
            && let Err(e) = std::fs::create_dir_all(game)
        {
            crate::err!("pe-app: the {GAME_FOLDER} folder can't be made ({e})");
        }
    }

    /// The player allows `path`, with everything in it.
    pub fn allow(&mut self, path: &Path) -> Result<(), String> {
        let at = std::fs::canonicalize(path).map_err(|e| e.to_string())?;
        match self.standing_of(&at) {
            Standing::Never => return Err("that's the game's own data; it stays private".into()),
            Standing::Allowed => return Ok(()),
            Standing::Inside | Standing::Outside => {}
        }
        let before = self.clone();
        if let Some((game, on)) = &mut self.game
            && real(game) == at
        {
            *on = true;
        } else {
            if at.to_str().is_none() {
                return Err("its name has characters the game can't keep".into());
            }
            if self.allowed.len() >= MAX_FOLDERS {
                return Err(format!("{MAX_FOLDERS} folders are allowed already"));
            }
            self.allowed.push(at);
        }
        self.save().inspect_err(|_| *self = before)
    }

    /// The player stops allowing `path`, one of [`Folders::list`]'s.
    pub fn forget(&mut self, path: &Path) -> Result<(), String> {
        let at = real(path);
        let before = self.clone();
        if let Some((game, on)) = &mut self.game
            && real(game) == at
        {
            *on = false;
        }
        self.allowed.retain(|p| real(p) != at);
        self.save().inspect_err(|_| *self = before)
    }

    /// Opens a file the player picked, if it is in an allowed folder once its links are followed.
    pub fn open(&self, path: &Path) -> Result<Picked, String> {
        let at = std::fs::canonicalize(path).map_err(|e| e.to_string())?;
        match self.standing_of(&at) {
            Standing::Inside => Ok(Picked { name: name_of(path), ..files::open(&at)? }),
            Standing::Never => Err("that's the game's own data; it stays private".into()),
            Standing::Outside | Standing::Allowed => Err("it's outside the folders you've allowed".into()),
        }
    }

    /// Writes `bytes` as a new file in `into`, an allowed folder or one inside it, or in the game's own folder without
    /// one; where it went.
    pub fn write(&self, into: Option<&Path>, suggested: &str, bytes: &[u8]) -> Result<PathBuf, String> {
        self.write_with(into, suggested, |f| io::Write::write_all(f, bytes))
    }

    /// [`Folders::write`] for what is too large to hold whole: `fill` writes it into the new file, a piece at a time. If
    /// it fails, the unfinished file is removed.
    pub fn write_with(
        &self,
        into: Option<&Path>,
        suggested: &str,
        fill: impl FnOnce(&mut std::fs::File) -> io::Result<()>,
    ) -> Result<PathBuf, String> {
        let (mut f, at) = self.new_file(into, suggested)?;
        if let Err(e) = fill(&mut f).and_then(|()| f.sync_all()) {
            drop(f);
            let _ = std::fs::remove_file(&at);
            return Err(e.to_string());
        }
        Ok(at)
    }

    /// Makes a new file for a copy out ([`files::save_in`]) in `into`, or in the game's own folder. Either is judged on
    /// its real path: the game's own folder may be a link too.
    fn new_file(&self, into: Option<&Path>, suggested: &str) -> Result<(std::fs::File, PathBuf), String> {
        let dir = match (into, &self.game) {
            (Some(dir), _) => dir,
            (None, Some((game, true))) => {
                self.prepare(game);
                game
            }
            (None, Some(_)) => return Err(format!("allow the {GAME_FOLDER} folder first, in the file browser")),
            (None, None) => return Err("this PC has no Documents folder to save in".into()),
        };
        let dir = std::fs::canonicalize(dir).map_err(|e| e.to_string())?;
        match self.standing_of(&dir) {
            Standing::Inside | Standing::Allowed => files::save_in(&dir, suggested),
            Standing::Never => Err("that's the game's own data; it stays private".into()),
            Standing::Outside => Err("it's outside the folders you've allowed".into()),
        }
    }
}

/// The player's Documents, wherever they keep it: on Windows it can be moved to another drive or to OneDrive, on Linux
/// `user-dirs.dirs` names it. The home folder's `Documents` where neither says.
fn documents() -> Option<PathBuf> {
    let home = pe_import::browse::home();
    known_documents(home.as_deref())
        .filter(|p| p.is_dir())
        .or_else(|| home.as_ref().map(|h| h.join("Documents")).filter(|p| p.is_dir()))
        .or(home)
}

#[cfg(windows)]
fn known_documents(_home: Option<&Path>) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::UI::Shell::{FOLDERID_Documents, SHGetKnownFolderPath};
    let mut p: *mut u16 = std::ptr::null_mut();
    // SAFETY: the id and the out pointer are valid for the call; no token means the calling user.
    let ok = unsafe { SHGetKnownFolderPath(&FOLDERID_Documents, 0, std::ptr::null_mut(), &mut p) } >= 0;
    let path = (ok && !p.is_null()).then(|| {
        // SAFETY: on success the shell gives a zero-terminated UTF-16 string, read up to its terminator.
        let s = unsafe {
            let n = (0..).take_while(|&i| *p.add(i) != 0).count();
            std::slice::from_raw_parts(p, n)
        };
        PathBuf::from(std::ffi::OsString::from_wide(s))
    });
    // SAFETY: the string is the caller's to free, whether the call succeeded or not; null is allowed.
    unsafe { CoTaskMemFree(p.cast()) };
    path
}

#[cfg(not(windows))]
fn known_documents(home: Option<&Path>) -> Option<PathBuf> {
    let home = home?;
    let config = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|p| p.is_absolute());
    let text = std::fs::read_to_string(config.unwrap_or_else(|| home.join(".config")).join("user-dirs.dirs")).ok()?;
    documents_in(&text, home)
}

/// `XDG_DOCUMENTS_DIR` in a `user-dirs.dirs` file: `"$HOME/…"` or an absolute path.
#[cfg_attr(windows, allow(dead_code))]
fn documents_in(text: &str, home: &Path) -> Option<PathBuf> {
    let v = text.lines().find_map(|l| l.trim().strip_prefix("XDG_DOCUMENTS_DIR="))?;
    let v = v.trim().strip_prefix('"')?.strip_suffix('"')?;
    match v.strip_prefix("$HOME") {
        Some(rest) => Some(home.join(rest.trim_start_matches('/'))),
        None => Some(PathBuf::from(v)).filter(|p| p.is_absolute()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A PC of its own: `data`, `Documents` and `other`, each with a file, and the folders as first loaded.
    fn pc(tag: &str) -> (PathBuf, Folders) {
        let d = std::env::temp_dir().join(format!("pe-app-folders-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        for f in ["data", "Documents", "other/deep"] {
            std::fs::create_dir_all(d.join(f)).unwrap();
        }
        std::fs::write(d.join("data/identity.seed"), b"secret").unwrap();
        std::fs::write(d.join("other/deep/cat.png"), b"cat").unwrap();
        let f = Folders::load_with(&d.join("data"), Some(&d.join("Documents")));
        (d, f)
    }

    #[test]
    fn only_the_games_own_folder_is_allowed_at_first_and_it_is_made_when_used() {
        let (d, f) = pc("first");
        let game = d.join("Documents").join(GAME_FOLDER);
        assert_eq!(f.list(), std::slice::from_ref(&game));
        assert!(!game.exists(), "not before it is used");
        assert_eq!(f.standing(&d.join("Documents")), Standing::Outside);
        assert!(f.open(&d.join("other/deep/cat.png")).is_err());
        let (_, at) = f.new_file(None, "cat.png").unwrap();
        assert_eq!(at, real(&game.join("cat.png")));
        assert_eq!(f.standing(&game), Standing::Allowed);
        assert_eq!(f.open(&at).unwrap().name, "cat.png");
        // A copy out that fails half way leaves nothing behind.
        let half = f.write_with(None, "half.bin", |f| {
            io::Write::write_all(f, b"half")?;
            Err(io::Error::other("the disk is full"))
        });
        assert_eq!(half, Err("the disk is full".into()));
        assert!(!game.join("half.bin").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn allowing_a_folder_lasts_covers_what_is_in_it_and_can_be_taken_back() {
        let (d, mut f) = pc("allow");
        let cat = d.join("other/deep/cat.png");
        f.allow(&d.join("other")).unwrap();
        f.allow(&d.join("other")).unwrap();
        let again = Folders::load_with(&d.join("data"), Some(&d.join("Documents")));
        assert_eq!(again.list().len(), 2, "kept, once: {:?}", again.list());
        assert_eq!(again.standing(&d.join("other/deep")), Standing::Inside);
        assert_eq!(again.open(&cat).unwrap().len, 3);
        // A path that only starts with the same letters, or climbs out again, isn't inside.
        std::fs::create_dir_all(d.join("other-two")).unwrap();
        assert_eq!(again.standing(&d.join("other-two")), Standing::Outside);
        assert_eq!(again.standing(&d.join("other/../Documents")), Standing::Outside);
        f.forget(&d.join("other")).unwrap();
        let game = d.join("Documents").join(GAME_FOLDER);
        f.forget(&game).unwrap();
        let again = Folders::load_with(&d.join("data"), Some(&d.join("Documents")));
        assert!(again.list().is_empty(), "{:?}", again.list());
        assert!(again.open(&cat).is_err() && again.new_file(None, "x").is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Two sessions' browsers in one process: a folder one of them stops allowing is closed in the other, whose next
    /// change doesn't bring it back.
    #[test]
    fn a_folder_taken_back_in_one_session_is_closed_in_every_other() {
        let (d, _) = pc("shared");
        let lock = |s: &Shared| s.lock().unwrap().clone();
        let (one, two) = (shared(&d.join("data")), shared(&d.join("other/../data")));
        one.lock().unwrap().allow(&d.join("other")).unwrap();
        let cat = d.join("other/deep/cat.png");
        assert!(lock(&two).open(&cat).is_ok());
        one.lock().unwrap().forget(&d.join("other")).unwrap();
        assert!(lock(&two).open(&cat).is_err());
        std::fs::create_dir_all(d.join("third")).unwrap();
        two.lock().unwrap().allow(&d.join("third")).unwrap();
        assert_eq!(Folders::load(&d.join("data")).standing(&d.join("other")), Standing::Outside);
        assert_eq!(Folders::load(&d.join("data")).standing(&d.join("third")), Standing::Allowed);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The identity key is never reachable, whatever the player allows around it.
    #[test]
    fn the_games_data_is_never_opened_or_allowed() {
        let (d, mut f) = pc("data");
        f.allow(&d).unwrap();
        assert_eq!(f.standing(&d.join("other")), Standing::Inside);
        assert_eq!(f.standing(&d.join("data")), Standing::Never);
        assert!(f.open(&d.join("data/identity.seed")).is_err());
        assert!(f.allow(&d.join("data")).is_err());
        assert!(f.write(Some(&d.join("data")), "x", b"x").is_err());
        // Nor is it listed in the folder above it.
        let mut l = pe_import::browse::list(&d, &|_| true);
        f.hide(&mut l);
        let names: Vec<_> = l.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["Documents", "other"]);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A trial build has a copy of the player's data: the folder it came from has the same key, and stays as closed as its own.
    #[test]
    fn a_trial_build_never_opens_the_real_data_folder_either() {
        let (d, _) = pc("trial");
        let theirs = d.join("data");
        let own = crate::trial::folder(&theirs);
        std::fs::create_dir_all(&own).unwrap();
        std::fs::write(own.join("identity.seed"), b"secret").unwrap();
        let mut f = Folders::load_with(&own, Some(&d.join("Documents")));
        // The folder that both lie in, as `AppData` would be.
        f.allowed.push(d.clone());
        assert_eq!(f.standing(&d.join("other/deep/cat.png")), Standing::Inside);
        for secret in [&theirs, &own] {
            assert_eq!(f.standing(secret), Standing::Never, "{}", secret.display());
            assert!(f.open(&secret.join("identity.seed")).is_err(), "{}", secret.display());
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    /// An identity file named without a folder keeps its data in the current one, not everywhere.
    #[test]
    fn a_bare_identity_file_leaves_the_rest_of_the_pc_open() {
        let (d, _) = pc("bare");
        let f = Folders::load_with(Path::new(""), Some(&d.join("Documents")));
        assert_eq!(f.standing(&d.join("other")), Standing::Outside);
        assert_eq!(f.standing(&std::env::current_dir().unwrap()), Standing::Never);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A junction, which anyone can make on Windows, is a link like any other: one to the game's data isn't listed.
    #[cfg(windows)]
    #[test]
    fn a_junction_to_the_games_data_is_not_listed_or_saved_through() {
        let (d, f) = pc("junction");
        let game = d.join("Documents").join(GAME_FOLDER);
        f.prepare(&game);
        // cmd takes a `/` for a switch, so its paths are spelled with the system's own separator.
        let join = |at: PathBuf, to: PathBuf| {
            let made = std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(at).arg(to).output().unwrap();
            assert!(made.status.success(), "{made:?}");
        };
        join(game.join("way in"), d.join("data"));
        join(game.join("way out"), d.join("other"));
        let mut l = pe_import::browse::list(&game, &|_| true);
        f.hide(&mut l);
        let names: Vec<_> = l.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["way out"]);
        assert_eq!(f.standing(&game.join("way out")), Standing::Outside);
        assert!(f.write(Some(&game.join("way in")), "x", b"x").is_err() && !d.join("data/x").exists());
        // The links go first, so clearing up can't reach through them.
        for link in ["way in", "way out"] {
            std::fs::remove_dir(game.join(link)).unwrap();
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A link in an allowed folder is judged by where it leads. (Making one on Windows takes a privilege.)
    #[cfg(unix)]
    #[test]
    fn a_link_cannot_lead_out_of_an_allowed_folder() {
        let (d, f) = pc("link");
        let game = d.join("Documents").join(GAME_FOLDER);
        f.prepare(&game);
        std::os::unix::fs::symlink(d.join("other"), game.join("way out")).unwrap();
        std::os::unix::fs::symlink(d.join("data/identity.seed"), game.join("cat.png")).unwrap();
        assert_eq!(f.standing(&game.join("way out")), Standing::Outside);
        assert!(f.open(&game.join("way out/deep/cat.png")).is_err());
        assert!(f.open(&game.join("cat.png")).is_err());
        std::fs::write(game.join("mine.png"), b"mine").unwrap();
        std::os::unix::fs::symlink(d.join("other/deep/cat.png"), game.join("theirs.png")).unwrap();
        let mut l = pe_import::browse::list(&game, &|_| true);
        f.hide(&mut l);
        let names: Vec<_> = l.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!((names, l.other_files), (vec!["way out", "mine.png"], 2), "no name or size of a file never allowed");
        // The game's own folder made a link to the game's data: nothing is saved there.
        std::fs::remove_dir_all(&game).unwrap();
        std::os::unix::fs::symlink(d.join("data"), &game).unwrap();
        assert!(f.write(None, "x", b"x").is_err() && !d.join("data/x").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The name alone decides, before the disk or the network is asked: these paths are never looked up.
    #[test]
    fn a_file_names_only_what_is_beside_or_below_it() {
        let obj = Path::new("models").join("chair.obj");
        for name in ["chair.mtl", "./chair.mtl", "a b/c.mtl", "a\\c.mtl", "..chair.mtl"] {
            let at = beside(&obj, name).unwrap_or_else(|| panic!("{name} is refused"));
            assert!(at.starts_with("models") && at.file_name().is_some(), "{name}: {at:?}");
        }
        assert_eq!(beside(&obj, "a\\c.mtl"), Some(Path::new("models").join("a").join("c.mtl")));
        for name in [
            "//203.0.113.9/s/x.mtl",
            "\\\\203.0.113.9\\s\\x.mtl",
            "\\\\?\\UNC\\203.0.113.9\\s\\x.mtl",
            "a//b.mtl",
            "/etc/x.mtl",
            "\\x.mtl",
            "C:/x.mtl",
            "C:x.mtl",
            "a.mtl:b",
            "../x.mtl",
            "a/../../x.mtl",
            "a\\..\\x.mtl",
            ".. /x.mtl",
            "a\0.mtl",
            "COM1.mtl",
            "COM¹.mtl",
            "CONIN$",
            "nul/x.mtl",
            "a/",
            ".",
            "",
        ] {
            assert_eq!(beside(&obj, name), None, "{name:?}");
        }
    }

    #[test]
    fn documents_come_from_the_systems_own_setting() {
        let home = std::env::temp_dir();
        let of = |t: &str| documents_in(t, &home);
        assert_eq!(of("# c\nXDG_DOCUMENTS_DIR=\"$HOME/Dokumente\"\n"), Some(home.join("Dokumente")));
        assert_eq!(of("XDG_DOWNLOAD_DIR=\"$HOME/x\"\n"), None);
        assert_eq!(of("XDG_DOCUMENTS_DIR=\"relative\"\n"), None);
        assert!(documents().is_some_and(|p| p.is_dir()), "this machine has somewhere");
    }

    #[test]
    fn a_resolved_windows_path_reads_like_an_ordinary_one() {
        assert_eq!(shown(Path::new(r"\\?\X:\models")), r"X:\models");
        assert_eq!(shown(Path::new(r"\\?\UNC\nas\models")), r"\\nas\models");
        assert_eq!(shown(Path::new("/home/a")), "/home/a");
    }
}
