//! Files picked from this PC's disk, on their way into the world, and copies on their way out (M3 A3 and A2;
//! @ticket:primordial-engine/m2-in-game-file-browser-vr-windows-and-linux-and; the seam agreed by @voice-eng and
//! @xr-eng). The file browser ([`crate::archive`]) owns everything up to "the player chose this file"; an
//! [`ImportSink`] owns everything after it.
//!
//! - **An opened file, never a path.** Where a file was on this PC stays with the browser: a sink gets its name, its
//!   length and the open file, so no path can reach the world, a log or another player through one.
//! - **One table routes them.** The first sink that takes a file's extension gets it, and the browser lists only files
//!   some sink takes. The `.obj` importer is the browser's own and comes before every sink.
//! - **An object goes where it was asked for, or nowhere** ([`Here`]). Bringing a file in can take seconds, and the
//!   player may travel or leave meanwhile: it is then dropped, never put into the domain they are in by that time.
//! - **A copy out never overwrites.** [`save_in`] makes a new file under a safe name; a name already there gets
//!   " (2)", " (3)" and so on.

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use pe_world::content::Content;

use crate::mydomain::{Service, TakeOutPose};

/// A file the player chose, opened for reading.
#[derive(Debug)]
pub struct Picked {
    /// Its name alone, with no folder.
    pub name: String,
    pub len: u64,
    pub file: File,
}

/// The domain a file was picked in, for whoever brings it in. It may be kept as long as the work takes.
#[derive(Clone)]
pub struct Here {
    domain: Arc<Service>,
    /// Set as the session stops.
    halt: Arc<AtomicBool>,
}

impl Here {
    pub fn new(domain: Arc<Service>, halt: Arc<AtomicBool>) -> Here {
        Here { domain, halt }
    }

    pub fn domain(&self) -> &Service {
        &self.domain
    }

    /// Whether the player is still in it.
    pub fn present(&self) -> bool {
        !self.halt.load(Ordering::Acquire)
            && crate::mydomain::installed().is_some_and(|d| Arc::ptr_eq(&d, &self.domain))
    }

    /// Puts `piece` in front of the player ([`Service::insert_made`]) if they are still in this domain; otherwise
    /// nothing is inserted anywhere, and the error says why.
    pub fn insert(&self, doing: &str, name: &str, piece: &Content, from: TakeOutPose) -> Result<String, String> {
        if !self.present() {
            return Err(format!("You left before {name} was ready"));
        }
        self.domain.insert_made(doing, name, piece, Some(from))
    }
}

/// Something that turns chosen files into objects.
pub trait ImportSink: Send {
    /// Whether it takes files with this extension (lower case, without the dot; empty for a name without one).
    fn takes(&self, ext: &str) -> bool;
    /// Take `files`, putting what they become into `here`, in front of the player, who stood at `from`; one result
    /// each, in order: the line [`Here::insert`] gave, whose change the browser then follows, or an error in player
    /// words.
    /// Called on the browser's worker thread, never the render or the simulation thread. Work of more than a few
    /// seconds belongs on a thread of the sink's own, or the browser stops answering.
    fn picked(&mut self, files: Vec<Picked>, here: &Here, from: TakeOutPose) -> Vec<Result<String, String>>;
    /// What the player is to know of the files that the last [`ImportSink::picked`] put in, if anything. It asks nothing: they
    /// are in.
    fn still_tells(&mut self) -> Option<&'static str> {
        None
    }
}

/// The sinks of a session, in the order they are asked.
pub type Sinks = Vec<Box<dyn ImportSink>>;

/// A path's last part, as shown to the player and given to a sink.
pub fn name_of(path: &Path) -> String {
    path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned())
}

/// Opens a chosen file. Only an ordinary file: opening a pipe or a device could wait for ever.
pub fn open(path: &Path) -> Result<Picked, String> {
    let ordinary = std::fs::metadata(path).map_err(|e| e.to_string())?.is_file();
    if !ordinary {
        return Err("it isn't an ordinary file".into());
    }
    let file = File::open(path).map_err(|e| e.to_string())?;
    let len = file.metadata().map_err(|e| e.to_string())?.len();
    Ok(Picked { name: name_of(path), len, file })
}

/// The longest file name [`safe_name`] makes, in bytes: under every file system's 255, with room for " (999)".
const MAX_NAME: usize = 200;

/// `suggested` as a file name safe on Windows and Linux alike, whoever wrote it: only its last part, no reserved
/// characters or device names, no leading dot (it would be hidden), its extension kept when it is cut short.
pub fn safe_name(suggested: &str) -> String {
    let last = suggested.rsplit(['/', '\\']).next().unwrap_or("");
    let clean: String = last.chars().map(|c| if c.is_control() || "<>:\"|?*".contains(c) { '_' } else { c }).collect();
    let clean = clean.trim_start_matches(['.', ' ']).trim_end_matches(['.', ' ']);
    let (stem, ext) = match clean.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() && e.len() <= 16 => (s, format!(".{e}")),
        _ => (clean, String::new()),
    };
    let mut end = stem.len().min(MAX_NAME - ext.len());
    while !stem.is_char_boundary(end) {
        end -= 1;
    }
    let stem = stem[..end].trim_end_matches(['.', ' ']);
    match (stem.is_empty(), is_device(stem)) {
        (true, _) => format!("file{ext}"),
        (_, true) => format!("_{stem}{ext}"),
        _ => format!("{stem}{ext}"),
    }
}

/// Whether Windows may take a file's name for a device's: `CON.txt` is the console, whatever its extension. It reads a
/// raised 1, 2 or 3 as the digit.
pub fn is_device(name: &str) -> bool {
    let base = name.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let numbered = |p: &str| {
        base.strip_prefix(p)
            .is_some_and(|n| matches!(n, "¹" | "²" | "³") || n.len() == 1 && n.as_bytes()[0].is_ascii_digit())
    };
    ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&base.as_str()) || numbered("COM") || numbered("LPT")
}

/// Makes a new file in `folder` for a copy out, under `suggested`'s [`safe_name`] or the next free one, and says
/// which. Never opens a file that was already there, nor writes through a link left in its place.
pub fn save_in(folder: &Path, suggested: &str) -> Result<(File, PathBuf), String> {
    let name = safe_name(suggested);
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) => (s.to_string(), format!(".{e}")),
        None => (name.clone(), String::new()),
    };
    for n in 1..=999 {
        let path = folder.join(if n == 1 { name.clone() } else { format!("{stem} ({n}){ext}") });
        match File::options().write(true).create_new(true).open(&path) {
            Ok(f) => return Ok((f, path)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    Err(format!("there are too many files named {name} already"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pe-app-files-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn a_picked_file_carries_its_name_alone_and_only_an_ordinary_file_opens() {
        let d = scratch("open");
        std::fs::write(d.join("song.ogg"), b"abc").unwrap();
        let mut p = open(&d.join("song.ogg")).unwrap();
        assert_eq!((p.name.as_str(), p.len), ("song.ogg", 3));
        let mut s = String::new();
        p.file.read_to_string(&mut s).unwrap();
        assert_eq!(s, "abc");
        assert!(open(&d).is_err(), "a folder");
        assert!(open(&d.join("gone")).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_saved_name_is_safe_whoever_wrote_it() {
        for (given, safe) in [
            ("cat.png", "cat.png"),
            ("../../etc/passwd", "passwd"),
            ("..\\..\\start.bat", "start.bat"),
            ("C:evil.txt", "C_evil.txt"),
            ("a<b>|c?.png", "a_b__c_.png"),
            (".bashrc", "bashrc"),
            ("..", "file"),
            ("", "file"),
            ("name. . ", "name"),
            ("CON", "_CON"),
            ("nul.txt", "_nul.txt"),
            ("com1.tar.gz", "_com1.tar.gz"),
            ("lpt².txt", "_lpt².txt"),
            ("conout$", "_conout$"),
            ("comet.png", "comet.png"),
            ("name...png", "name.png"),
            ("line\nbreak.txt", "line_break.txt"),
        ] {
            assert_eq!(safe_name(given), safe, "{given:?}");
        }
        let long = safe_name(&format!("{}.png", "é".repeat(400)));
        assert!(long.len() <= MAX_NAME && long.ends_with(".png"), "{}", long.len());
    }

    #[test]
    fn a_copy_out_never_overwrites() {
        let d = scratch("save");
        std::fs::write(d.join("cat.png"), b"mine").unwrap();
        let (mut f, at) = save_in(&d, "cat.png").unwrap();
        f.write_all(b"theirs").unwrap();
        assert_eq!(name_of(&at), "cat (2).png");
        assert_eq!(name_of(&save_in(&d, "x/cat.png").unwrap().1), "cat (3).png");
        assert_eq!(std::fs::read(d.join("cat.png")).unwrap(), b"mine");
        assert!(save_in(&d.join("gone"), "cat.png").is_err());
        let _ = std::fs::remove_dir_all(&d);
    }
}
