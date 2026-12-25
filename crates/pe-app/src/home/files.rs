//! The files a home is in (regions, `41-saving-file.md` 5; the four rules are @engine-architect's). A home has one
//! file, `home.bin`, until that is [`PART`] long. Then it becomes a **part**, `home.bin.part-<where it starts>`, and a new
//! `home.bin` goes on. So the beginning of a large home can go without the rest being written again ([`Store::tidy`]).
//!
//! - **There is no list.** Each file but the first says which piece the one before it ends with ([`Follows`]). Only that makes a
//!   file a part of the home, never its name: beside a `home.bin` that was put back from a copy lie parts of what came after.
//! - **The old file has its second name, on the disk, before the new one takes the first.** On a drive that gives a file one
//!   name only it is renamed, and a crash then leaves parts and no `home.bin`: the newest part is the home ([`Store::newest_file`]).
//! - **A part is never written over.** A name that is taken by another file is freed by moving that aside.
//! - **How long a file gets is a wish.** If the change to a new one fails, the old one goes on growing.

use std::fs;
use std::io::{self, Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};

use pe_world::savelog::by_place::ByPlace;
use pe_world::savelog::table::{Bytes, TableError};
use pe_world::savelog::{self, Begin, FOLLOWS, Follows, NAMED, TAIL, Tail};

use super::{CONTENT, Store, atomic_write, unix_s};

/// How long a home's file gets.
pub(super) const PART: u64 = 64 << 20;
/// How long the parts that were cleared are kept, and those that belong to no home here, in seconds.
const KEPT: u64 = 24 * 60 * 60;

/// Where a file's bytes stand in the home: those from `head` on from place `from` on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Shift {
    from: u64,
    head: u64,
}

impl Shift {
    /// Of a file that starts with `head`.
    pub(super) fn of(head: &[u8]) -> Shift {
        Follows::of(head).map_or(Shift::default(), |f| Shift { from: f.begin.at, head: FOLLOWS as u64 })
    }

    /// Where place `at` of the home is in the file; `None` if it is in one before it.
    pub(super) fn in_file(&self, at: u64) -> Option<u64> {
        at.checked_sub(self.from).map(|n| n + self.head)
    }

    /// The place of byte `at` of the file.
    pub(super) fn in_home(&self, at: u64) -> u64 {
        at.saturating_sub(self.head) + self.from
    }
}

/// One of a home's files, open for reading.
struct One {
    file: fs::File,
    shift: Shift,
    follows: Option<Follows>,
    /// Where it ends in the home.
    to: u64,
    path: PathBuf,
}

impl One {
    fn open(path: &Path) -> io::Result<One> {
        let mut file = fs::File::open(path)?;
        let mut head = Vec::new();
        (&mut file).take(FOLLOWS as u64).read_to_end(&mut head)?;
        let shift = Shift::of(&head);
        let to = shift.in_home(file.metadata()?.len());
        Ok(One { file, shift, follows: Follows::of(&head), to, path: path.to_path_buf() })
    }

    fn raw(&self, at: u64, len: usize) -> io::Result<Vec<u8>> {
        let mut b = vec![0; len];
        let mut f = &self.file;
        f.seek(SeekFrom::Start(at))?;
        f.read_exact(&mut b)?;
        Ok(b)
    }

    /// Whether it is the file that `f` names as the one before.
    fn is_before(&self, f: &Follows) -> io::Result<bool> {
        let at = self.shift.in_file(f.before.from as u64).filter(|_| self.to == f.begin.at);
        let Some(at) = at else { return Ok(false) };
        match self.raw(at, TAIL) {
            Ok(b) => Ok(f.before.is(&b)),
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(false),
            Err(e) => Err(e),
        }
    }
}

/// A home on the disk, to read parts of: places in it are counted through all of its files.
pub(super) struct OnDisk {
    /// The oldest first.
    files: Vec<One>,
    pub(super) len: u64,
}

impl OnDisk {
    /// The home whose last file is at `path`, with the parts before that as far as they are there. A part that is there and can't be
    /// read just now, as while another program has it open, is an error and not one that is missing.
    pub(super) fn open(path: &Path) -> io::Result<OnDisk> {
        let last = One::open(path)?;
        let (len, mut follows) = (last.to, last.follows);
        let mut files = vec![last];
        let mut parts = if follows.is_some() { parts_beside(path)? } else { Vec::new() };
        while let Some(f) = follows {
            // By the name first, so that the others are hardly ever opened.
            parts.retain(|p| p.0 < f.begin.at);
            let (mut before, mut unread) = (None, None);
            for (_, p) in &parts {
                match One::open(p).and_then(|o| Ok(o.is_before(&f)?.then_some(o))) {
                    Ok(None) => continue,
                    Ok(one) => before = one,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                    // It may be the one, if no other is.
                    Err(e) => {
                        unread = unread.or(Some(e));
                        continue;
                    }
                }
                break;
            }
            let Some(one) = before else {
                match unread {
                    Some(e) => return Err(e),
                    None => break,
                }
            };
            follows = one.follows;
            files.insert(0, one);
        }
        Ok(OnDisk { files, len })
    }

    /// Where what is here of the home begins.
    pub(super) fn begin(&self) -> Begin {
        self.files[0].follows.map(|f| f.begin).unwrap_or_default()
    }

    /// Which home's file it is ([`savelog::At::file`]).
    pub(super) fn file(&self) -> Option<[u8; 16]> {
        let last = self.files.last()?;
        let long = last.file.metadata().ok()?.len().min(NAMED as u64);
        savelog::file_of(&last.raw(0, long as usize).ok()?)
    }

    pub(super) fn is_in_parts(&self) -> bool {
        self.files.len() > 1 || self.files[0].follows.is_some()
    }

    /// Of a home that begins at `begin`: that place, and where the file ends that it begins with, unless that is the last.
    pub(super) fn oldest(&self, begin: u64) -> Option<(Begin, u64)> {
        let (last, before) = self.files.split_last()?;
        let one = before.iter().find(|o| o.to > begin)?;
        let at = one.follows.map(|f| f.begin).unwrap_or_default();
        (at.at == begin && one.to < last.to).then_some((at, one.to))
    }

    /// The file that place `at` of the home is in, and where in it (tests).
    #[cfg(test)]
    pub(super) fn where_is(&self, at: u64) -> Option<(PathBuf, u64)> {
        let o = self.files.iter().find(|o| at < o.to)?;
        Some((o.path.clone(), o.shift.in_file(at)?))
    }

    /// The home up to `len`, to read places of.
    pub(super) fn by_place(&self, len: u64) -> Result<ByPlace<'_>, TableError> {
        ByPlace::open_from(self, self.begin(), len, self.file().ok_or(TableError::Bad)?)
    }

    /// All of it, as [`savelog::read`] reads a home in one file. An error of the disk is the outer one.
    pub(super) fn read(&self) -> io::Result<Result<savelog::Read, pe_world::content::ContentError>> {
        let begin = self.begin();
        if !self.is_in_parts() {
            return Ok(savelog::read(&self.bytes(0, self.len as usize)?));
        }
        let bytes = self.bytes(begin.at, (self.len - begin.at) as usize)?;
        Ok(savelog::read_from(&bytes, begin, self.file().unwrap_or_default()))
    }
}

impl Bytes for OnDisk {
    fn bytes(&self, at: u64, len: usize) -> io::Result<Vec<u8>> {
        // Before any memory is asked for: a damaged file can name any length.
        let end = at.checked_add(len as u64).filter(|end| *end <= self.len).ok_or(io::ErrorKind::UnexpectedEof)?;
        let mut out = Vec::with_capacity(len);
        let mut at = at;
        for o in &self.files {
            if at < end && at < o.to {
                let from = o.shift.in_file(at).ok_or(io::ErrorKind::UnexpectedEof)?;
                let to = end.min(o.to);
                out.extend(o.raw(from, (to - at) as usize)?);
                at = to;
            }
        }
        if at < end { Err(io::ErrorKind::UnexpectedEof.into()) } else { Ok(out) }
    }
}

/// The parts in the folder of `path`, with where they start by their names, the last first.
fn parts_beside(path: &Path) -> io::Result<Vec<(u64, PathBuf)>> {
    let all = match path.parent().map(fs::read_dir) {
        Some(Ok(all)) => all.collect::<io::Result<Vec<_>>>()?,
        Some(Err(e)) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => Vec::new(),
    };
    let starts = |e: &fs::DirEntry| {
        let name = e.file_name().into_string().ok()?;
        u64::from_str_radix(name.strip_prefix(CONTENT)?.strip_prefix(".part-")?, 16).ok()
    };
    let mut out: Vec<(u64, PathBuf)> = all.iter().filter_map(|e| Some((starts(e)?, e.path()))).collect();
    out.sort();
    out.reverse();
    Ok(out)
}

/// The home at `dir` as far as it is there, if a part of it is missing: which.
#[derive(Debug)]
pub(super) struct Lacks(PathBuf);

impl std::error::Error for Lacks {}

impl std::fmt::Display for Lacks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "only a part of this home is here. It is in several files, and the one before {} is missing. Put all files \
             whose names start with {CONTENT} here",
            self.0.file_name().unwrap_or_default().to_string_lossy()
        )
    }
}

impl Store {
    /// The file the home ends with: `home.bin`, or the newest part if a crash left no `home.bin`.
    pub(super) fn newest_file(&self) -> io::Result<PathBuf> {
        let path = self.content_path();
        if path.try_exists()? {
            return Ok(path);
        }
        Ok(parts_beside(&path)?.into_iter().next().map_or(path, |(_, part)| part))
    }

    /// Before anything is written: the part that is the home's last file is `home.bin` again.
    pub(super) fn name_newest(&self) -> io::Result<()> {
        let (path, newest) = (self.content_path(), self.newest_file()?);
        if newest != path {
            fs::rename(&newest, &path)?;
            super::growing::sync_folder(&path);
        }
        Ok(())
    }

    /// The home whose last file is at `path`, whole. The inner error is one of its bytes; [`Lacks`] is among the outer ones,
    /// since nothing may be written over such a home.
    pub(super) fn whole_at(&self, path: &Path) -> io::Result<Result<savelog::Read, pe_world::content::ContentError>> {
        let disk = OnDisk::open(path)?;
        let read = disk.read()?;
        self.count((disk.len - disk.begin().at) as usize);
        if let Ok(r) = &read
            && disk.begin().at > r.at.begin
        {
            return Err(io::Error::other(Lacks(disk.files[0].path.clone())));
        }
        Ok(read)
    }

    /// The home goes on in a new `home.bin` with the pieces `bytes`; the one there now, which ends at `follows` and is flushed,
    /// becomes a part. After an error it is `home.bin` still, or no file is and the parts are the home.
    pub(super) fn next_part(&self, follows: Follows, start: u64, bytes: &[u8]) -> io::Result<()> {
        let path = self.content_path();
        let fresh = path.with_extension("new");
        let all = [&follows.to_bytes()[..], bytes].concat();
        atomic_write(&fresh, &all)?;
        let put = || {
            if fs::read(&fresh)? != all {
                return Err(io::Error::other("the disk gave back other bytes than it was given"));
            }
            let part = self.dir().join(format!("{CONTENT}.part-{start:016x}"));
            let ours = One::open(&part).and_then(|o| o.is_before(&follows)).unwrap_or(false);
            if part.exists() && !ours {
                fs::rename(&part, self.dir().join(format!("{CONTENT}.found-{}-{start:x}", unix_s())))?;
            }
            // Else it got that name before a try that failed, and is this very file or as good as it.
            let linked = ours || fs::hard_link(&path, &part).is_ok();
            if !linked {
                fs::rename(&path, &part)?;
            }
            let second = || {
                fs::OpenOptions::new().write(true).open(&part)?.sync_all()?;
                super::growing::sync_folder(&part);
                fs::rename(&fresh, &path)
            };
            second().inspect_err(|_| {
                if !linked {
                    let _ = fs::rename(&part, &path);
                }
            })
        };
        put().inspect_err(|_| {
            let _ = fs::remove_file(&fresh);
        })?;
        super::growing::sync_folder(&path);
        Ok(())
    }

    /// Puts parts aside that no home here needs any more, and deletes those that were put aside a day ago. A home needs its
    /// parts from its beginning on; an older copy of it needs its own. If one can't be read well enough to tell, or lacks a part, nothing
    /// is touched: what it lacks may be right here, and only its name or the disk is in the way.
    pub(super) fn tidy(&self) -> io::Result<()> {
        let mut needed: Vec<PathBuf> = Vec::new();
        let went = format!("{CONTENT}.went-");
        let mut aside = Vec::new();
        for e in fs::read_dir(self.dir())? {
            let e = e?;
            let Ok(name) = e.file_name().into_string() else { continue };
            if let Some(at) = name.strip_prefix(&went) {
                aside.extend(at.split('-').nth(1).and_then(|s| s.parse::<u64>().ok()).map(|s| (s, e.path())));
            } else if name.starts_with(CONTENT) && !name.contains(".part-") {
                let disk = OnDisk::open(&e.path())?;
                if !disk.is_in_parts() {
                    continue;
                }
                // One whose table can't be read may begin anywhere: then it needs all there ever was.
                let begin = match disk.by_place(disk.len) {
                    Ok(p) => p.begin(),
                    Err(TableError::Bad) => 0,
                    Err(TableError::Io(e)) => return Err(e),
                };
                if disk.begin().at > begin {
                    return Ok(());
                }
                needed.extend(disk.files.iter().filter(|o| o.to > begin).map(|o| o.path.clone()));
            }
        }
        let now = unix_s();
        for (at, part) in parts_beside(&self.content_path())? {
            if !needed.contains(&part) {
                fs::rename(&part, self.dir().join(format!("{went}{at:x}-{now}")))?;
            }
        }
        for (_, old) in aside.iter().filter(|a| now.saturating_sub(a.0) > KEPT) {
            fs::remove_file(old)?;
        }
        Ok(())
    }
}

/// What the file after one that ends at `end`, with the piece `last` before that, starts with; `seq` is its first piece's number.
pub(super) fn follows(end: u64, seq: u64, last: Tail) -> Follows {
    Follows { begin: Begin { at: end, seq }, before: last }
}
