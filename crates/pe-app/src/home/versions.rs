//! Saved versions of domains beside the home (`saved-versions-design.md`, @domain-eng; the user's choice, 2026-12-22: "her
//! own version"): when a player was cut off and the others leave before the two worlds are one again, the player goes
//! back to their own version, and the others' is kept here.
//!
//! - **A folder for each**: `domains/saved/<domain id>/<version id>/`, with the home's files in it ([`Store`]), so the
//!   safe writing, the older files and the damage checks are the home's. Its `domain.toml` also says what it is ([`About`]).
//! - **Not the home's own**: a version never gets the courtyard, is never made from an older game's file and never
//!   starts over. One that can't be read is listed as that, and nothing in its folder is changed.
//! - **It is there whole or not at all**: the first save goes to a folder that ends in [`PART`], which gets its name
//!   once that is on the disk. A version that is deleted loses its name first ([`GONE`]). What a crash leaves of either
//!   goes at the next start ([`Versions::tidy`]).
//! - **Nothing here touches the home's folder**, and older versions of the game look at neither.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use pe_physics::Keyframe;
use pe_seams::{LineId, MemberKey};
use pe_world::WorldSnapshot;
use pe_world::content::Content;

use super::growing::{Running, Wrote, sync_folder};
use super::{CONTENT, Lock, Newest, Settings, Store, quote, refusal, unhex16, unix_s, unquote};

/// The folder of all versions, beside the home's.
const DIR: [&str; 2] = ["domains", "saved"];
/// What the name of a folder ends in while the first save is written.
const PART: &str = "part";
/// What it ends in while the version is being removed.
const GONE: &str = "gone";
/// The most people a version names.
pub const PEOPLE: usize = 8;

/// Which version of a domain, drawn at random when it is first saved.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct VersionId(pub [u8; 16]);

/// A version, by its domain and which one of that it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Version {
    pub domain: [u8; 16],
    pub id: VersionId,
}

pub(super) fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

/// Whose world a version is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Whose {
    /// The one the others were in while this player was cut off.
    Others,
    /// This player's own, of a domain that isn't their home.
    Own,
}

/// Which place a version is of, if it holds only some cells of a domain ([`super::sides`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    /// What it is called: its largest named thing. Empty if it has none.
    pub name: String,
    /// The two versions of one joining have the same, drawn at random.
    pub pair: [u8; 16],
    /// When this side ended, in seconds since 1970 by this PC's clock: to show.
    pub until: u64,
}

/// What a version's settings file says of it beside the domain's own settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct About {
    pub whose: Whose,
    /// When it was last saved, in seconds since 1970 by this PC's clock: to show and to sort by, nothing goes by it.
    pub saved: u64,
    /// Who was in it, by key and name, [`PEOPLE`] at the most.
    pub people: Vec<(MemberKey, String)>,
    /// It was kept for a merge that wasn't over at its last save.
    pub merging: bool,
    /// How many parts of files hadn't arrived at its last save.
    pub missing: usize,
    /// It is of one place alone.
    pub place: Option<Place>,
}

impl About {
    fn write(&self, s: &mut Settings) {
        s.other.retain(|(k, _)| !["version", "person_", "place_"].iter().any(|of| k.starts_with(of)));
        if let Some(p) = &self.place {
            s.set("place_name", &quote(&p.name));
            s.set("place_pair", &hex(&p.pair));
            s.set("place_until", &p.until.to_string());
        }
        s.set("version", if self.whose == Whose::Others { "others" } else { "own" });
        s.set("version_saved", &self.saved.to_string());
        s.set("version_merging", &self.merging.to_string());
        s.set("version_missing", &self.missing.to_string());
        for (i, (key, name)) in self.people.iter().take(PEOPLE).enumerate() {
            s.set(&format!("person_{i}"), &format!("{} {}", crate::recent::hex32(&key.0), quote(name)));
        }
    }

    /// `None` for settings that name no version. A person's line that can't be read is left out.
    fn read(s: &Settings) -> Option<About> {
        let whose = match s.get("version")? {
            "others" => Whose::Others,
            "own" => Whose::Own,
            _ => return None,
        };
        let person = |i: usize| {
            let (key, name) = s.get(&format!("person_{i}"))?.split_once(' ')?;
            Some((MemberKey(crate::recent::unhex32(key)?), unquote(name.trim())?))
        };
        let place = s.get("place_pair").and_then(unhex16).map(|pair| Place {
            name: s.get("place_name").and_then(unquote).unwrap_or_default(),
            pair,
            until: s.get("place_until").and_then(|v| v.parse().ok()).unwrap_or(0),
        });
        Some(About {
            whose,
            place,
            saved: s.get("version_saved").and_then(|v| v.parse().ok()).unwrap_or(0),
            people: (0..PEOPLE).filter_map(person).collect(),
            merging: s.get("version_merging") == Some("true"),
            missing: s.get("version_missing").and_then(|v| v.parse().ok()).unwrap_or(0),
        })
    }
}

/// How well a version can be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Health {
    Whole,
    /// Part of its file is damaged, or it opens as an older save of it.
    Hurt,
    /// Nothing of it can be read.
    Lost,
    /// A later version of the game saved it.
    Newer,
}

/// A version as the list shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listed {
    pub version: Version,
    pub label: String,
    pub about: About,
    /// How many bytes its folder takes.
    pub bytes: u64,
    pub health: Health,
    /// Whether this player's own can be merged later.
    pub later: super::apart::Later,
}

/// What a version's file was when it was last read whole, so that a list costs a look at each file: its time and length.
type Seen = HashMap<PathBuf, (Option<SystemTime>, u64, Health)>;

/// All saved versions of this player's domains.
#[derive(Clone, Debug)]
pub struct Versions {
    dir: PathBuf,
    seen: Arc<Mutex<Seen>>,
}

/// Why a version can't be deleted or written now.
pub const IN_USE: &str = "it's open, here or in a second copy of the game";

fn in_use() -> io::Error {
    io::Error::new(io::ErrorKind::ResourceBusy, IN_USE)
}

impl Versions {
    /// Those beside the identity file `identity`.
    pub fn beside(identity: &Path) -> Versions {
        Versions::in_data(&identity.parent().map_or_else(PathBuf::new, Path::to_path_buf))
    }

    /// Those in the data folder `dir`.
    pub fn in_data(dir: &Path) -> Versions {
        Versions::at(DIR.iter().fold(dir.to_path_buf(), |p, d| p.join(d)))
    }

    /// Those in `dir` itself (tests).
    pub fn at(dir: PathBuf) -> Versions {
        Versions { dir, seen: Default::default() }
    }

    /// Where they are.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The version's write lock, for as long as it is open. Refused while somebody else has it, and for one that isn't there.
    pub fn lock(&self, v: &Version) -> io::Result<Lock> {
        if !self.folder(v).is_dir() {
            return Err(io::Error::new(io::ErrorKind::NotFound, "it isn't there any more"));
        }
        self.store(v).try_lock()?.ok_or_else(in_use)
    }

    fn folder(&self, v: &Version) -> PathBuf {
        self.dir.join(hex(&v.domain)).join(hex(&v.id.0))
    }

    /// The version's files.
    pub fn store(&self, v: &Version) -> Store {
        Store::at(self.folder(v))
    }

    /// The folders of all versions, and those that only a crash can have left. In no order.
    fn folders(&self) -> io::Result<(Vec<Version>, Vec<PathBuf>)> {
        let (mut all, mut left) = (Vec::new(), Vec::new());
        let entries = |dir: &Path| -> io::Result<Vec<fs::DirEntry>> {
            match fs::read_dir(dir) {
                Ok(d) => d.collect(),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
                Err(e) => Err(e),
            }
        };
        for d in entries(&self.dir)? {
            let Some(domain) = d.file_name().to_str().and_then(unhex16) else { continue };
            for v in entries(&d.path())? {
                let name = v.file_name();
                let Some(name) = name.to_str() else { continue };
                match name.split_once('.') {
                    None => all.extend(unhex16(name).map(|id| Version { domain, id: VersionId(id) })),
                    Some((id, PART | GONE)) if unhex16(id).is_some() => left.push(v.path()),
                    Some(_) => {}
                }
            }
        }
        Ok((all, left))
    }

    /// Removes what a crash left of a first save or of a removal, unless another game on this PC is still at it. Gives how
    /// many went.
    pub fn tidy(&self) -> io::Result<usize> {
        let mut gone = 0;
        for dir in self.folders()?.1 {
            // The lock is let go of before its folder goes: Windows removes no open file.
            if Store::at(dir.clone()).try_lock()?.map(drop).is_some() {
                fs::remove_dir_all(&dir)?;
                gone += 1;
            }
        }
        Ok(gone)
    }

    /// How many versions were kept for a merge that the end of the game cut off, each told of once: only as the game
    /// starts, when nobody is merging here. One that another game on this PC has open is that game's.
    ///
    /// One of a place goes instead, untold: an admin's yes is signed only once both are saved and say no more that a merge is under
    /// way ([`super::sides`]), so nothing was joined.
    pub fn cut_off(&self) -> io::Result<usize> {
        let mut n = 0;
        for v in self.folders()?.0 {
            let store = self.store(&v);
            let Ok(mut settings) = store.read_settings() else { continue };
            let Some(about) = About::read(&settings).filter(|a| a.merging) else { continue };
            if let Ok(Some(lock)) = store.try_lock() {
                if about.place.is_some() {
                    drop(lock);
                    self.delete(&v)?;
                    continue;
                }
                About { merging: false, ..about }.write(&mut settings);
                store.save_settings(&settings)?;
                n += 1;
            }
        }
        Ok(n)
    }

    /// The folders of this domain's, each with its id.
    pub(super) fn of_domain(&self, domain: &[u8; 16]) -> Vec<([u8; 16], PathBuf)> {
        let all = self.folders().map(|f| f.0).unwrap_or_default();
        all.into_iter().filter(|v| v.domain == *domain).map(|v| (v.id.0, self.folder(&v))).collect()
    }

    /// All saved versions, newest first. One whose settings can't be read isn't left out: it is listed as `Lost`.
    pub fn list(&self) -> io::Result<Vec<Listed>> {
        let mut out = Vec::new();
        let all = self.folders()?.0;
        let paths: Vec<PathBuf> = all.iter().map(|v| self.folder(v)).collect();
        self.seen.lock().unwrap_or_else(|e| e.into_inner()).retain(|p, _| paths.contains(p));
        for (version, dir) in all.into_iter().zip(paths) {
            let store = Store::at(dir.clone());
            let settings = store.read_settings().ok();
            let about = settings.as_ref().and_then(About::read);
            let health = if about.is_some() { self.health_of(&store) } else { Health::Lost };
            let bytes = fs::read_dir(&dir).map_or(0, |d| {
                d.filter_map(|f| f.ok()?.metadata().ok()).filter(fs::Metadata::is_file).map(|m| m.len()).sum()
            });
            let none =
                About { whose: Whose::Others, saved: 0, people: Vec::new(), merging: false, missing: 0, place: None };
            out.push(Listed {
                version,
                label: settings.map(|s| s.label).unwrap_or_default(),
                about: about.unwrap_or(none),
                bytes,
                health,
                later: super::apart::later(&dir),
            });
        }
        out.sort_by(|a, b| b.about.saved.cmp(&a.about.saved).then(a.version.cmp(&b.version)));
        Ok(out)
    }

    /// Reads the version's file whole if it isn't the one read last.
    pub(super) fn health_of(&self, store: &Store) -> Health {
        let path = store.content_path();
        let now = fs::metadata(&path).ok().map(|m| (m.modified().ok(), m.len()));
        let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        if let (Some((time, len)), Some(was)) = (now, seen.get(store.dir()))
            && time.is_some()
            && (was.0, was.1) == (time, len)
        {
            return was.2;
        }
        let health = match store.newest(CONTENT) {
            Ok(Newest::Itself(_)) => Health::Whole,
            Ok(Newest::Mended { .. } | Newest::Older { .. }) => Health::Hurt,
            Ok(Newest::None(_)) => Health::Lost,
            Err(e) if refusal(&e).is_some() => Health::Newer,
            // Another program holds it: that says nothing of the file, so it is looked at again next time.
            Err(_) => return Health::Hurt,
        };
        if let Some((time, len)) = now {
            seen.insert(store.dir().to_path_buf(), (time, len, health));
        }
        health
    }

    /// The version's content and settings, for a session of its own. Writes nothing: what is damaged stays as it is until
    /// that session saves.
    pub fn open(&self, v: &Version) -> io::Result<(Content, Settings, Health)> {
        let store = self.store(v);
        let settings = store.read_settings()?;
        let (mut content, health) = match store.newest(CONTENT)? {
            Newest::Itself(c) => (c, Health::Whole),
            Newest::Mended { content, .. } | Newest::Older { content, .. } => (content, Health::Hurt),
            Newest::None(why) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    why.unwrap_or_else(|| format!("its {CONTENT} is missing")),
                ));
            }
        };
        content.strip_settings();
        Ok((content, settings, health))
    }

    /// Removes a version for good. Refused while it is open.
    pub fn delete(&self, v: &Version) -> io::Result<()> {
        let dir = self.folder(v);
        if !dir.exists() {
            return Ok(());
        }
        // Taken to know that nobody has it, and let go of before the folder gets another name, which Windows gives no
        // folder with an open file in it.
        self.store(v).try_lock()?.map(drop).ok_or_else(in_use)?;
        let gone = dir.with_extension(GONE);
        fs::rename(&dir, &gone)?;
        sync_folder(&dir);
        if Store::at(gone.clone()).try_lock()?.map(drop).is_none() {
            // Somebody took it in that moment, which only Linux allows: it is theirs, and gets its name back.
            fs::rename(&gone, &dir)?;
            return Err(in_use());
        }
        fs::remove_dir_all(&gone)
    }

    /// Saves the world `snap` as a new version of the domain that `settings` names, and gives its saver, which goes on
    /// with it. `built` is the world's line and the seed it was built with. Whatever fails, nothing of it is in the list
    /// then.
    pub fn create(
        &self,
        settings: &Settings,
        about: About,
        built: (LineId, u64),
        snap: &Arc<WorldSnapshot>,
        physics: Option<&Arc<Keyframe>>,
    ) -> io::Result<Keeper> {
        self.create_with(settings, about, built, snap, physics, &[])
    }

    /// The same with what this player's own version is merged from later ([`super::apart`]) beside it. `apart`: that, or whether there is none since they came in after the others had parted. Whether it is there: not if there is nothing to write. If the disk doesn't take it, nothing is saved
    /// at all, so that whoever was to go stays, and it is tried again.
    pub fn create_own(
        &self,
        settings: &Settings,
        about: About,
        built: (LineId, u64),
        snap: &Arc<WorldSnapshot>,
        physics: Option<&Arc<Keyframe>>,
        apart: Result<&super::apart::Parts, bool>,
    ) -> io::Result<(Keeper, bool)> {
        if let Ok(parts) = apart {
            let writes = |dir: &Path| parts.write(&dir.join(super::apart::FILE), snap);
            match self.create_beside(settings, about.clone(), built, snap, physics, &writes) {
                Ok(keeper) => return Ok((keeper, true)),
                // What can't be put together today can't be in a minute either ([`super::apart::Parts::write`]).
                Err(e) if e.kind() == io::ErrorKind::Other => {
                    crate::err!(
                        "versions: with what it is merged from later it couldn't be saved ({e}): once more without that"
                    );
                }
                Err(e) => return Err(e),
            }
        }
        if apart.is_ok() || apart.is_err_and(|came_after| !came_after) {
            return Ok((self.create(settings, about, built, snap, physics)?, false));
        }
        let says = super::apart::says_came_after()?;
        let beside = [(super::apart::FILE, &says[..])];
        Ok((self.create_with(settings, about, built, snap, physics, &beside)?, false))
    }

    /// The same with `files` beside it, by name.
    pub(super) fn create_with(
        &self,
        settings: &Settings,
        about: About,
        built: (LineId, u64),
        snap: &Arc<WorldSnapshot>,
        physics: Option<&Arc<Keyframe>>,
        files: &[(&str, &[u8])],
    ) -> io::Result<Keeper> {
        self.create_beside(settings, about, built, snap, physics, &|dir| {
            files.iter().try_for_each(|(name, bytes)| super::atomic_write(&dir.join(name), bytes))
        })
    }

    /// The same with whatever `more` writes into the folder.
    fn create_beside(
        &self,
        settings: &Settings,
        about: About,
        built: (LineId, u64),
        snap: &Arc<WorldSnapshot>,
        physics: Option<&Arc<Keyframe>>,
        more: &dyn Fn(&Path) -> io::Result<()>,
    ) -> io::Result<Keeper> {
        let domain = settings.domain.ok_or_else(|| io::Error::other("the domain has no lasting id"))?;
        let mut id = [0; 16];
        getrandom::fill(&mut id).map_err(|_| io::Error::other("no randomness from the OS"))?;
        let version = Version { domain, id: VersionId(id) };
        let dir = self.folder(&version);
        let part = dir.with_extension(PART);
        let store = Store::at(part.clone());
        let first = || -> io::Result<(Running, About)> {
            let lock = store.try_lock()?.ok_or_else(in_use)?;
            let mut running = Running::new(&store, built)?;
            let wrote = running.save(&store, snap, physics, false)?;
            more(&part)?;
            let about = About { saved: unix_s(), missing: wrote.map_or(0, |w| w.missing), ..about };
            // Nobody gets into a copy by what was set for another world (design, 6): it is Private, with nobody invited.
            let mut settings =
                Settings { label: settings.label.clone(), domain: settings.domain, ..Settings::default() };
            about.write(&mut settings);
            store.save_settings(&settings)?;
            drop(lock);
            fs::rename(&part, &dir)?;
            sync_folder(&dir);
            Ok((running, about))
        };
        let (mut running, about) = first().inspect_err(|_| {
            let _ = fs::remove_dir_all(&part);
            // The domain's folder too if this was to be its first: it goes only if nothing is in it.
            let _ = dir.parent().map(fs::remove_dir);
        })?;
        let store = Store::at(dir);
        running.follow(&store);
        // It is there by now, so whoever holds it for a moment doesn't make this fail: the next save takes it.
        let lock = store.try_lock().ok().flatten();
        Ok(Keeper { version, store, running, about, lock })
    }
}

/// A session that has a version open saved something in it: when, and what files still lacked. Does nothing for a home.
pub(super) fn saved_now(store: &Store, missing: usize) -> io::Result<()> {
    let mut settings = store.read_settings()?;
    if let Some(about) = About::read(&settings) {
        About { saved: unix_s(), missing, ..about }.write(&mut settings);
        store.save_settings(&settings)?;
    }
    Ok(())
}

/// What a session with this version open is called: without the people, since a card has room for a short name.
pub fn title(settings: &Settings) -> String {
    match About::read(settings) {
        Some(a) => format!("{}, {}", settings.label, name(&About { people: Vec::new(), ..a })),
        None => settings.label.clone(),
    }
}

/// What a version is called in a line the player reads.
pub fn name(a: &About) -> String {
    let who: Vec<&str> = a.people.iter().map(|p| p.1.as_str()).filter(|n| !n.is_empty()).collect();
    if let Some(p) = &a.place {
        let place = if p.name.is_empty() { "a place".into() } else { format!("the place around {}", p.name) };
        return match (a.whose, who.first()) {
            (Whose::Others, Some(one)) => format!("{place} as {one} had it"),
            (Whose::Others, None) => format!("{place} as those had it who came back"),
            (Whose::Own, _) => format!("{place} as it was here"),
        };
    }
    match (a.whose, who.split_last()) {
        (Whose::Own, _) => "your version".into(),
        (Whose::Others, None) => "the others' version".into(),
        (Whose::Others, Some((one, []))) => format!("the others' version (with {one})"),
        (Whose::Others, Some((last, rest))) => format!("the others' version (with {} and {last})", rest.join(", ")),
    }
}

impl Keeper {
    /// Writes `bytes` as the file `name` beside the version's own.
    pub(super) fn put(&self, name: &str, bytes: &[u8]) -> io::Result<()> {
        super::atomic_write(&self.store.dir().join(name), bytes)
    }

    /// Notes when the side it is of ended.
    pub(super) fn ended(&mut self, until: u64) -> io::Result<()> {
        let place = self.about.place.clone().map(|p| Place { until, ..p });
        self.tell(About { place, ..self.about.clone() })
    }
}

/// Saves one version, and keeps everybody else from writing it for as long as it is there.
pub struct Keeper {
    pub version: Version,
    store: Store,
    running: Running,
    about: About,
    /// `None` if somebody else had it just as the version got its name.
    lock: Option<Lock>,
}

impl Keeper {
    pub fn about(&self) -> &About {
        &self.about
    }

    /// Saves what changed since the last save; `people` are those in the world now. `last` once the session is over or the
    /// merge is: then with the domain's steps, too.
    pub fn save(
        &mut self,
        snap: &Arc<WorldSnapshot>,
        physics: Option<&Arc<Keyframe>>,
        people: &[(MemberKey, String)],
        last: bool,
    ) -> io::Result<Option<Wrote>> {
        if self.lock.is_none() {
            self.lock = Some(self.store.try_lock()?.ok_or_else(in_use)?);
        }
        let wrote = self.running.save(&self.store, snap, physics, last)?;
        let mut about = self.about.clone();
        for p in people {
            // Whoever was in it stays named, those who are here first.
            about.people.retain(|q| q.0 != p.0);
        }
        about.people = people.iter().cloned().chain(about.people).take(PEOPLE).collect();
        if let Some(w) = &wrote {
            (about.saved, about.missing) = (unix_s(), w.missing);
        }
        self.tell(about)?;
        Ok(wrote)
    }

    /// Whether it is kept for a merge that is under way, for whoever finds it after a crash.
    pub fn merging(&mut self, now: bool) -> io::Result<()> {
        self.tell(About { merging: now, ..self.about.clone() })
    }

    fn tell(&mut self, about: About) -> io::Result<()> {
        if about != self.about {
            let mut settings = self.store.read_settings()?;
            about.write(&mut settings);
            self.store.save_settings(&settings)?;
            self.about = about;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use pe_seams::{Frame, Hash, Pos};
    use pe_world::World;
    use pe_world::components::Who;

    use super::*;

    const LINE: LineId = LineId(Hash([4; 32]));

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pe-versions-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn world(c: &Content) -> World {
        pe_world::preset::home::home_on(LINE, 5, pe_world::BlobStore::default(), Pos::ORIGIN, c).unwrap().world
    }

    fn snap(c: &Content) -> Arc<WorldSnapshot> {
        world(c).snapshot(Frame(0))
    }

    fn settings() -> Settings {
        Settings {
            label: "Ann's garden".into(),
            domain: Some([7; 16]),
            who: Who::Anyone,
            browsable: true,
            ..Settings::default()
        }
    }

    fn about() -> About {
        let ben = (MemberKey([2; 32]), "Ben \"B\" = 1".to_string());
        About { whose: Whose::Others, saved: 0, people: vec![ben], merging: true, missing: 0, place: None }
    }

    /// Every file in `dir` and below it, with its bytes.
    fn files(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
        let mut out = Vec::new();
        for e in fs::read_dir(dir).into_iter().flatten().filter_map(Result::ok) {
            if e.path().is_dir() {
                out.extend(files(&e.path()));
            } else {
                out.push((e.path(), fs::read(e.path()).unwrap()));
            }
        }
        out.sort();
        out
    }

    /// The top-level objects' places, in their order along x.
    fn places(c: &Content) -> Vec<[f64; 3]> {
        let mut at: Vec<_> = c.tops().filter_map(|t| c.top_view(t)).map(|v| v.pos).collect();
        at.sort_by(|a, b| a.partial_cmp(b).unwrap());
        at
    }

    /// A version is saved, listed, saved on, opened and removed, and every file of the home beside it stays byte for byte as
    /// it was.
    #[test]
    fn a_version_is_kept_beside_the_home_and_never_touches_it() {
        let dir = temp("beside");
        let identity = dir.join("identity.key");
        let home = Store::beside(&identity);
        home.load().unwrap();
        let before = files(home.dir());
        assert!(before.len() >= 3);

        let all = Versions::beside(&identity);
        assert_eq!(all.list().unwrap(), []);
        let mut c = pe_world::test_util::big_home(4, 1, 2);
        let mut k = all.create(&settings(), about(), (LINE, 5), &snap(&c), None).unwrap();
        let v = k.version;
        let first = all.list().unwrap();
        assert_eq!((first.len(), first[0].version, first[0].health), (1, v, Health::Whole));
        assert_eq!((first[0].label.as_str(), &first[0].about.people), ("Ann's garden", &about().people));
        assert!(first[0].about.merging && first[0].about.saved > 0 && first[0].bytes > 1000);
        assert_eq!(places(&all.open(&v).unwrap().0), places(&c));

        // It goes on: only what changed is added, and who came is named.
        let was = fs::metadata(all.store(&v).content_path()).unwrap().len();
        assert!(c.move_top(0, 30.0, 30.0));
        let cleo = (MemberKey([3; 32]), "Cleo".to_string());
        assert!(k.save(&snap(&c), None, std::slice::from_ref(&cleo), false).unwrap().is_some());
        let now = fs::metadata(all.store(&v).content_path()).unwrap().len();
        assert!(now > was && now < was + 2000, "{was} and then {now}");
        let (content, s, health) = all.open(&v).unwrap();
        assert_eq!((places(&content), health), (places(&c), Health::Whole));
        assert_eq!((s.domain, s.label.as_str()), (Some([7; 16]), "Ann's garden"));
        assert_eq!(all.list().unwrap()[0].about.people, [cleo, about().people[0].clone()]);
        k.merging(false).unwrap();
        assert!(!all.list().unwrap()[0].about.merging);
        // A game that ends in the middle of a merge tells of it once, at the next start.
        k.merging(true).unwrap();
        assert_eq!(all.cut_off().unwrap(), 0, "it is still at it");

        // Open, it stays; closed, it goes, and nothing of it is left.
        assert_eq!(all.delete(&v).unwrap_err().kind(), io::ErrorKind::ResourceBusy);
        assert_eq!(all.list().unwrap().len(), 1);
        drop(k);
        assert_eq!((all.cut_off().unwrap(), all.cut_off().unwrap()), (1, 0));
        all.delete(&v).unwrap();
        assert_eq!(all.list().unwrap(), []);
        assert_eq!(files(&dir.join("domains").join("saved")), []);
        assert_eq!(files(home.dir()), before, "the home's files are as they were");
        let _ = fs::remove_dir_all(dir);
    }

    /// A room that comes with the game, and not only a home, can be saved as a version and opens again with all that is solid in it: whoever is sent out of one has built there (the user, 2026-12-28). Red with
    /// one of its objects taken for scenery and left out.
    #[test]
    fn a_room_that_comes_with_the_game_opens_again_as_a_version() {
        use pe_world::components::ids;
        use pe_world::preset::{Preset, Session, m1_session};
        let dir = temp("rooms");
        let all = Versions::beside(&dir.join("identity.key"));
        let solids = |w: &World| {
            let mut all: BTreeMap<Vec<u8>, usize> = BTreeMap::new();
            w.store().rows(ids::COLLIDER).for_each(|(_, row)| *all.entry(row.to_vec()).or_default() += 1);
            all
        };
        for preset in [Preset::BallPit { balls: 20 }, Preset::Plane, Preset::Tower, Preset::Gym, Preset::Mercaz] {
            let of = Session {
                seed: 5,
                origin: Pos::ORIGIN,
                preset,
                line: LINE,
                rate: pe_seams::SimRate::DEFAULT,
                gravity: [0.0, -9.81, 0.0],
                agree: vec![0; 32],
                members: Vec::new(),
            };
            let room = m1_session(&of, pe_world::BlobStore::default()).expect("a room");
            let about = About { whose: Whose::Own, people: Vec::new(), merging: false, ..about() };
            let kept = all.create(&settings(), about, (LINE, 5), &room.snapshot(Frame(0)), None).unwrap();
            let v = kept.version;
            drop(kept);
            let (content, _, health) = all.open(&v).unwrap();
            assert_eq!(health, Health::Whole);
            let (was, is) = (solids(&room), solids(&world(&content)));
            assert!(!was.is_empty(), "{preset:?}: it tests nothing");
            let gone: usize = was.iter().map(|(row, n)| n.saturating_sub(is.get(row).copied().unwrap_or(0))).sum();
            assert_eq!(gone, 0, "{preset:?}: of {} solid things", was.values().sum::<usize>());
        }
        let _ = fs::remove_dir_all(dir);
    }

    /// A crash before the first save has its name leaves nothing in the list, and what it left goes at the next start, but not
    /// while another game is still writing it.
    #[test]
    fn half_a_version_is_never_listed() {
        let dir = temp("half");
        let all = Versions::at(dir.clone());
        let c = pe_world::test_util::big_home(4, 0, 0);
        let k = all.create(&settings(), about(), (LINE, 5), &snap(&c), None).unwrap();
        let whole = all.folder(&k.version);
        drop(k);
        for ending in [PART, GONE] {
            let other = all.folder(&Version { domain: [7; 16], id: VersionId([9; 16]) }).with_extension(ending);
            fs::create_dir_all(&other).unwrap();
            for (path, bytes) in files(&whole) {
                fs::write(other.join(path.file_name().unwrap()), bytes).unwrap();
            }
            assert_eq!(all.list().unwrap().len(), 1, "one that ends in {ending}");
            let writing = Store::at(other.clone()).try_lock().unwrap().unwrap();
            assert_eq!(all.tidy().unwrap(), 0, "it is being written");
            assert!(other.exists());
            drop(writing);
            assert_eq!(all.tidy().unwrap(), 1);
            assert!(!other.exists() && whole.exists());
        }
        // A first save that fails leaves nothing behind either.
        let blocked = Versions::at(dir.join("a file"));
        fs::write(dir.join("a file"), "x").unwrap();
        assert!(blocked.create(&settings(), about(), (LINE, 5), &snap(&c), None).is_err());
        let none = Settings { domain: None, ..settings() };
        assert!(all.create(&none, about(), (LINE, 5), &snap(&c), None).is_err());
        assert_eq!((all.list().unwrap().len(), all.folders().unwrap().1), (1, vec![]));
        let _ = fs::remove_dir_all(dir);
    }

    /// A damaged version, a later game's, and one whose settings are gone are listed as what they are, and looking at them
    /// changes nothing. Newest first.
    #[test]
    fn a_version_that_can_t_be_read_is_listed_as_that() {
        let dir = temp("hurt");
        let all = Versions::at(dir.clone());
        let c = pe_world::test_util::big_home(900, 0, 0);
        let made: Vec<Version> = (0..5)
            .map(|k| {
                let kept = all.create(&settings(), about(), (LINE, 5), &snap(&c), None).unwrap();
                let v = kept.version;
                drop(kept);
                let store = all.store(&v);
                let mut s = store.read_settings().unwrap();
                s.set("version_saved", &(1000 + k).to_string());
                store.save_settings(&s).unwrap();
                v
            })
            .collect();
        let edit = |v: &Version, f: &dyn Fn(&mut Vec<u8>)| {
            let path = all.store(v).content_path();
            let mut b = fs::read(&path).unwrap();
            f(&mut b);
            fs::write(path, b).unwrap();
        };
        edit(&made[1], &|b| {
            let middle = b.len() / 2;
            b[middle] ^= 1;
        });
        edit(&made[2], &|b| b.truncate(30));
        edit(&made[3], &|b| *b = super::super::newer_home());
        fs::remove_file(all.store(&made[4]).dir().join(super::super::SETTINGS)).unwrap();
        let before = files(&dir);
        for _ in 0..2 {
            let list = all.list().unwrap();
            let said: Vec<(Version, Health)> = list.iter().map(|l| (l.version, l.health)).collect();
            let want = [
                (made[3], Health::Newer),
                (made[2], Health::Lost),
                (made[1], Health::Hurt),
                (made[0], Health::Whole),
                (made[4], Health::Lost),
            ];
            assert_eq!(said, want);
        }
        assert!(all.open(&made[1]).is_ok_and(|o| o.2 == Health::Hurt));
        assert!(all.open(&made[2]).is_err() && all.open(&made[3]).is_err_and(|e| refusal(&e).is_some()));
        assert_eq!(files(&dir), before, "reading changes nothing");
        let _ = fs::remove_dir_all(dir);
    }
}
