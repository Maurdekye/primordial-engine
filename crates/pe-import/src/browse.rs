//! The in-game file browser's folder listing (M3 A3; the browser itself is an artifact object, ruling D1): the places
//! to start from, and one folder's entries that something in the game can use. Windows and Linux alike, through
//! `std::fs` only.
//!
//! - **Roots:** the home folder, then on Windows every drive letter that exists, on Linux `/`.
//! - **A listing:** folders first, then the files whose extension the caller takes (lower-cased; `.obj` for the
//!   importer, others for other sinks), each group sorted by name without regard to case. Hidden entries are left out
//!   (a leading `.`, and on Windows the hidden attribute). A file nothing takes is counted, not shown.
//! - **Never an error for the panel to handle:** an unreadable folder is a listing with `error` set and no entries,
//!   and entries that can't be read are counted, not shown. At most [`MAX_ENTRIES`] are kept; `truncated` says so.

use std::path::{Path, PathBuf};

/// The most entries a listing keeps.
pub const MAX_ENTRIES: usize = 5000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum EntryKind {
    Folder,
    File,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub path: PathBuf,
    pub kind: EntryKind,
    /// A file's size; `None` for a folder.
    pub bytes: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listing {
    pub dir: PathBuf,
    /// The folder above, if there is one.
    pub parent: Option<PathBuf>,
    pub entries: Vec<Entry>,
    /// Entries that couldn't be read (permissions, a broken link).
    pub unreadable: usize,
    /// Files nothing in the game takes, left out.
    pub other_files: usize,
    pub truncated: bool,
    /// Why the folder itself couldn't be listed.
    pub error: Option<String>,
}

/// A place to start browsing: its label and its path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Root {
    pub label: String,
    pub path: PathBuf,
}

/// The home folder (`USERPROFILE` on Windows, `HOME` elsewhere), if it is set and exists.
pub fn home() -> Option<PathBuf> {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(var).map(PathBuf::from).filter(|p| p.is_dir())
}

pub fn roots() -> Vec<Root> {
    let mut r: Vec<Root> = home().map(|path| Root { label: "Home".into(), path }).into_iter().collect();
    if cfg!(windows) {
        for d in b'A'..=b'Z' {
            let path = PathBuf::from(format!("{}:\\", d as char));
            if path.is_dir() {
                r.push(Root { label: format!("{}:", d as char), path });
            }
        }
    } else {
        r.push(Root { label: "/".into(), path: PathBuf::from("/") });
    }
    r
}

fn hidden(name: &str, _meta: &std::fs::Metadata) -> bool {
    if name.starts_with('.') {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
        if _meta.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0 {
            return true;
        }
    }
    false
}

/// A file name's extension, lower-cased; empty without one.
pub fn extension(name: &str) -> String {
    Path::new(name).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
}

impl Listing {
    /// A listing of `dir` with nothing in it.
    pub fn empty(dir: &Path) -> Listing {
        Listing {
            dir: dir.to_path_buf(),
            parent: dir.parent().map(Path::to_path_buf),
            entries: Vec::new(),
            unreadable: 0,
            other_files: 0,
            truncated: false,
            error: None,
        }
    }
}

/// Lists `dir` for the browser, with the files whose [`extension`] `takes` accepts.
pub fn list(dir: &Path, takes: &dyn Fn(&str) -> bool) -> Listing {
    let mut l = Listing::empty(dir);
    let rd = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) => {
            l.error = Some(e.to_string());
            return l;
        }
    };
    for e in rd {
        let Ok(e) = e else {
            l.unreadable += 1;
            continue;
        };
        let name = e.file_name().to_string_lossy().into_owned();
        // `metadata` follows a link, so a linked folder lists as a folder; a broken link is unreadable.
        let Ok(meta) = std::fs::metadata(e.path()) else {
            l.unreadable += 1;
            continue;
        };
        if hidden(&name, &meta) {
            continue;
        }
        let kind = if meta.is_dir() {
            EntryKind::Folder
        } else if meta.is_file() && takes(&extension(&name)) {
            EntryKind::File
        } else {
            l.other_files += usize::from(meta.is_file());
            continue;
        };
        if l.entries.len() == MAX_ENTRIES {
            l.truncated = true;
            break;
        }
        let bytes = (kind == EntryKind::File).then_some(meta.len());
        l.entries.push(Entry { path: e.path(), name, kind, bytes });
    }
    l.entries.sort_by(|a, b| a.kind.cmp(&b.kind).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    l
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pe-import-browse-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn folders_then_the_files_taken_sorted_without_case_and_nothing_hidden_or_else() {
        let d = scratch("list");
        for f in ["b.OBJ", "a.obj", "notes.txt", ".hidden.obj", "C.obj"] {
            std::fs::write(d.join(f), b"v 0 0 0\n").unwrap();
        }
        for f in ["zeta", "Alpha", ".git"] {
            std::fs::create_dir(d.join(f)).unwrap();
        }
        let l = list(&d, &|e| e == "obj");
        let names: Vec<_> = l.entries.iter().map(|e| (e.name.as_str(), e.kind)).collect();
        use EntryKind::*;
        assert_eq!(names, vec![("Alpha", Folder), ("zeta", Folder), ("a.obj", File), ("b.OBJ", File), ("C.obj", File)]);
        assert_eq!(l.entries[2].bytes, Some(8));
        assert_eq!(l.parent.as_deref(), d.parent());
        assert_eq!((l.unreadable, l.other_files, l.truncated, l.error.is_none()), (0, 1, false, true));
        let all = list(&d, &|_| true);
        assert_eq!((all.entries.len(), all.other_files), (6, 0), "a sink that takes everything sees notes.txt too");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_missing_folder_is_a_listing_with_its_error() {
        let l = list(Path::new("/this/folder/does/not/exist/pe-import"), &|_| true);
        assert!(l.entries.is_empty());
        assert!(l.error.is_some());
    }

    #[test]
    fn the_roots_start_with_home_and_exist() {
        let r = roots();
        assert!(!r.is_empty());
        assert!(r.iter().all(|r| r.path.is_dir()));
        if let Some(h) = home() {
            assert_eq!(r[0], Root { label: "Home".into(), path: h });
        }
    }
}
