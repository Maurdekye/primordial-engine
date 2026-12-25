//! This build is for the user's own test of regions, and may not touch what they really play with. It has a data folder of its own
//! beside theirs ([`folder`]), and copies theirs there at its first start ([`begin`]). Whatever it does, their folder stays as it is,
//! to the byte: from it, it only reads.
//!
//! - **Everything the game keeps for a player lies beside the identity file,** so one place decides
//!   ([`crate::net::default_identity_path`]). `--identity` still names another, and then nothing is copied.
//! - **Copied, never linked:** saves are written on at their end, and a link would write into theirs.
//! - **Left out** is what each game makes anew ([`ANEW`]).
//! - **Not while their game runs,** which could be saving just then: this one says so and ends. It holds that game's lock as long as
//!   it copies, without writing to it.
//! - **All of it or nothing:** it copies to a folder of another name first, which gets its own once all of it is there.

use std::fs::{self, File, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// What the name of this build's folder has behind that of the real one.
const OWN: &str = " (regions test 2)";
/// The same while it's being copied.
const PART: &str = " (regions test 2, being copied)";
/// The folder of the test build before this one. Nothing is taken from it, since what is in it is older than what the player has now.
const EARLIER: &str = " (regions test)";
/// What isn't copied: the logs of earlier runs, what a session left on disk for itself, and what the script builds keep to be faster.
const ANEW: [&str; 4] = ["logs", "spill", "identity.seed.b/target", "identity.seed.lock"];
/// `PE_TRIAL_AS_PLAYER=1`: a run without a window counts as a player's here, for the test of the first start. It has to set where the data folder is as well.
pub const AS_PLAYER: &str = "PE_TRIAL_AS_PLAYER";
/// For so long the finished copy is tried to be given its name again: a virus scanner may still have one of the new files open.
const NAMED_WITHIN: Duration = Duration::from_secs(10);
/// How deep folders may lie in each other: a link to a folder above itself would never end.
const DEEPEST: u32 = 40;

/// What the window's title and the console say this build is, with the commit it came from.
pub fn name() -> String {
    format!("Primordial Engine: test version of regions, {}", crate::net::source_commit())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Began {
    /// This build has started before: nothing is copied any more.
    Before,
    /// There is no data of a player on this PC.
    New,
    Copied {
        files: u64,
        bytes: u64,
    },
}

fn beside(real: &Path, more: &str) -> PathBuf {
    let mut name = real.file_name().unwrap_or_default().to_owned();
    name.push(more);
    real.with_file_name(name)
}

/// This build's own data folder, for the real one.
pub fn folder(real: &Path) -> PathBuf {
    beside(real, OWN)
}

/// The folders beside this build's own one that have the same identity key in them: the real one, a copy that was cut off, and that of the test build before. The
/// file browser keeps them as closed as its own. None for a folder that `--identity` named.
pub fn theirs(own: &Path) -> Vec<PathBuf> {
    let name = own.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let Some(real) = name.strip_suffix(OWN).filter(|n| !n.is_empty()) else { return Vec::new() };
    let real = own.with_file_name(real);
    vec![beside(&real, PART), beside(&real, EARLIER), real]
}

/// Before anything else reads or writes a player's data: gives this build its own folder, the first time with a copy of `real`.
pub fn begin(real: &Path) -> io::Result<Began> {
    let own = folder(real);
    if own.try_exists()? {
        return Ok(Began::Before);
    }
    if !real.try_exists()? {
        return Ok(Began::New);
    }
    let _held = hold(real)?;
    let part = beside(real, PART);
    // From a start that ended while it was copying.
    if part.try_exists()? {
        fs::remove_dir_all(&part)?;
    }
    crate::out!("Copying your domains for this test version. This can take a while.");
    let mut done = (0, 0);
    copy(real, &part, real, 0, &mut done)?;
    let until = Instant::now() + NAMED_WITHIN;
    while let Err(e) = fs::rename(&part, &own) {
        if Instant::now() >= until {
            return Err(io::Error::new(e.kind(), format!("{} couldn't get its name: {e}", part.display())));
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    Ok(Began::Copied { files: done.0, bytes: done.1 })
}

/// The lock that their game has while it runs (`net::hold_identity`), opened to read alone. `None` where no game has ever made one.
fn hold(real: &Path) -> io::Result<Option<File>> {
    let f = match File::open(real.join("identity.seed.lock")) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    match f.try_lock() {
        Ok(()) => Ok(Some(f)),
        Err(TryLockError::WouldBlock) => Err(io::Error::other(
            "Primordial Engine is running. Close it first: this test build copies your domains at its first start.",
        )),
        Err(TryLockError::Error(e)) => Err(e),
    }
}

fn copy(from: &Path, to: &Path, real: &Path, depth: u32, done: &mut (u64, u64)) -> io::Result<()> {
    let said = |p: &Path, e: io::Error| io::Error::new(e.kind(), format!("{} couldn't be copied: {e}", p.display()));
    if depth > DEEPEST {
        return Err(io::Error::other(format!("{}: too many folders in each other", from.display())));
    }
    fs::create_dir_all(to).map_err(|e| said(to, e))?;
    for entry in fs::read_dir(from).map_err(|e| said(from, e))? {
        let entry = entry.map_err(|e| said(from, e))?;
        let (path, target) = (entry.path(), to.join(entry.file_name()));
        if path.strip_prefix(real).is_ok_and(|p| ANEW.iter().any(|a| p == Path::new(a))) {
            continue;
        }
        // Follows a link: a home may lie on another drive, and its files are read from there.
        let is = fs::metadata(&path).map_err(|e| said(&path, e))?;
        if is.is_dir() {
            copy(&path, &target, real, depth + 1, done)?;
        } else {
            done.1 += fs::copy(&path, &target).map_err(|e| said(&path, e))?;
            done.0 += 1;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::io::Write;
    use std::time::SystemTime;

    use super::*;

    /// A player's folder, named as this test.
    fn player(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pe-trial-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        let real = d.join("Primordial Engine");
        for (file, text) in [
            ("identity.seed", "seed"),
            ("identity.seed.lock", ""),
            ("identity.seed.b/modules/a.wasm", "module"),
            ("identity.seed.b/target/huge", "made anew"),
            ("settings.txt", "voice.volume = 200\n"),
            ("domains/home/domain.toml", "name = \"Home\"\n"),
            ("domains/home/content.pehome", "piece 1\n"),
            ("domains/home/older/content.1", "piece 0\n"),
            ("logs/pe-app-1.log", "old"),
            ("spill/1", "a session's"),
        ] {
            let f = real.join(file);
            fs::create_dir_all(f.parent().unwrap()).unwrap();
            fs::write(f, text).unwrap();
        }
        real
    }

    /// Every file and folder below `d`: what is in it, and when it was last written.
    fn all(d: &Path) -> BTreeMap<PathBuf, (Option<Vec<u8>>, SystemTime)> {
        let mut out = BTreeMap::new();
        for e in fs::read_dir(d).unwrap() {
            let p = e.unwrap().path();
            let (m, dir) = (fs::metadata(&p).unwrap(), p.is_dir());
            out.insert(p.clone(), ((!dir).then(|| fs::read(&p).unwrap()), m.modified().unwrap()));
            if dir {
                out.extend(all(&p));
            }
        }
        out
    }

    /// Red if it links instead of copying, or plays in the real folder.
    #[test]
    fn what_the_test_build_does_leaves_the_real_folder_as_it_was_to_the_byte() {
        let real = player("byte");
        let before = all(&real);
        assert_eq!(begin(&real).unwrap(), Began::Copied { files: 6, bytes: 4 + 6 + 19 + 14 + 8 + 8 });
        let own = folder(&real);
        assert!(own != real && own.parent() == real.parent());
        for left_out in ANEW {
            assert!(real.join(left_out).exists() && !own.join(left_out).exists(), "{left_out}");
        }
        // As the game does: a save written on at its end, one replaced, one deleted, and new files.
        let home = own.join("domains/home");
        let mut save = fs::OpenOptions::new().append(true).open(home.join("content.pehome")).unwrap();
        save.write_all(b"piece 2\n").unwrap();
        drop(save);
        fs::write(home.join("domain.toml"), "range = 2\n").unwrap();
        fs::remove_file(home.join("older/content.1")).unwrap();
        fs::create_dir_all(own.join("logs")).unwrap();
        fs::write(own.join("logs/new.log"), "new").unwrap();
        assert_eq!(fs::read(home.join("content.pehome")).unwrap(), b"piece 1\npiece 2\n");
        // The next start goes on with that, and copies nothing.
        assert_eq!(begin(&real).unwrap(), Began::Before);
        assert_eq!(fs::read(home.join("content.pehome")).unwrap(), b"piece 1\npiece 2\n");
        assert!(all(&real) == before, "the real folder is the same");
        let _ = fs::remove_dir_all(real.parent().unwrap());
    }

    #[test]
    fn a_copy_that_was_cut_off_begins_again_and_a_new_player_begins_without_one() {
        let real = player("again");
        let part = beside(&real, PART);
        fs::create_dir_all(part.join("domains")).unwrap();
        fs::write(part.join("domains/half"), "half").unwrap();
        assert!(matches!(begin(&real).unwrap(), Began::Copied { files: 6, .. }));
        assert!(!part.exists() && !folder(&real).join("domains/half").exists());
        let nobody = real.with_file_name("Nobody");
        assert_eq!(begin(&nobody).unwrap(), Began::New);
        assert!(!nobody.exists() && !folder(&nobody).exists());
        let _ = fs::remove_dir_all(real.parent().unwrap());
    }

    /// Red without the lock: a save that is being written just then would be copied in halves.
    #[test]
    fn nothing_is_copied_while_the_real_game_runs() {
        let real = player("runs");
        let running = crate::net::hold_identity(&real.join("identity.seed"), std::time::Duration::ZERO).unwrap();
        assert!(running.is_some());
        let e = begin(&real).unwrap_err().to_string();
        assert!(e.contains("Close it first"), "{e}");
        assert!(!folder(&real).exists() && !beside(&real, PART).exists());
        drop(running);
        assert!(matches!(begin(&real).unwrap(), Began::Copied { .. }));
        let _ = fs::remove_dir_all(real.parent().unwrap());
    }
}
