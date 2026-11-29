//! Loading Valve's library only as the bytes its pinned SHA-256 names (AV1 ruling C11; the gap
//! docs/steam-audio-trial.md noted: the trial verified the file, then loaded its path, which another process could
//! have replaced in between).
//!
//! - **Windows:** the file is opened with read sharing only and hashed through that handle, which stays open until
//!   the library is loaded. While it is open nobody can write, rename or delete the file, and a writer that already
//!   had it open makes the open fail. Once loaded, the image mapping keeps it unwritable. The load uses the same
//!   canonical path.
//! - **Linux:** the file's bytes are read once, hashed in memory, written to a sealed memfd (no write, grow or
//!   shrink), and the loader opens `/proc/self/fd/<memfd>`, so it maps exactly the bytes that were hashed.
//!
//! Redirecting the path through a parent folder would take write access to the folder that holds the executable,
//! which already lets an attacker replace pe-app itself: outside what this check defends.

use std::fs::File;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// A verified library, held so the bytes the loader opens are the bytes that were hashed. Keep it alive until the
/// library is loaded.
pub(super) struct Pinned {
    load: PathBuf,
    _hold: File,
}

impl Pinned {
    /// The path to hand the loader.
    pub(super) fn load_path(&self) -> &Path {
        &self.load
    }
}

/// Verifies `path` against `sha256` (lowercase hex) and pins it for loading.
pub(super) fn pin(path: &Path, sha256: &str) -> Result<Pinned, String> {
    let path = path.canonicalize().map_err(|e| format!("{}: {e}", path.display()))?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 0x1;
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(&path)
            .map_err(|e| format!("{}: {e} (open for read with read sharing only)", path.display()))?;
        let digest = hash(&mut file).map_err(|e| format!("{}: {e}", path.display()))?;
        check(&path, &digest, sha256)?;
        Ok(Pinned { load: path, _hold: file })
    }
    #[cfg(target_os = "linux")]
    {
        let bytes = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let digest = format!("{:x}", Sha256::digest(&bytes));
        check(&path, &digest, sha256)?;
        let memfd = sealed_memfd(&bytes).map_err(|e| format!("{}: sealed copy: {e}", path.display()))?;
        use std::os::fd::AsRawFd;
        let load = PathBuf::from(format!("/proc/self/fd/{}", memfd.as_raw_fd()));
        Ok(Pinned { load, _hold: memfd })
    }
}

fn check(path: &Path, digest: &str, sha256: &str) -> Result<(), String> {
    if digest == sha256 {
        Ok(())
    } else {
        Err(format!("{} does not match the pinned binary (SHA-256 {digest})", path.display()))
    }
}

#[cfg(windows)]
fn hash(file: &mut File) -> std::io::Result<String> {
    use std::io::Read;
    let mut hash = Sha256::new();
    let mut buffer = [0; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hash.update(&buffer[..read]);
    }
    Ok(format!("{:x}", hash.finalize()))
}

#[cfg(target_os = "linux")]
fn sealed_memfd(bytes: &[u8]) -> std::io::Result<File> {
    use std::io::Write;
    use std::os::fd::FromRawFd;
    // SAFETY: a valid NUL-terminated name and flags; the fd is owned by the File from here.
    let fd = unsafe { libc::memfd_create(c"pe-phonon".as_ptr(), libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let mut file = unsafe { File::from_raw_fd(fd) };
    file.write_all(bytes)?;
    let seals = libc::F_SEAL_WRITE | libc::F_SEAL_GROW | libc::F_SEAL_SHRINK | libc::F_SEAL_SEAL;
    // SAFETY: fcntl on an fd this File owns.
    if unsafe { libc::fcntl(fd, libc::F_ADD_SEALS, seals) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(file)
}

#[cfg(not(any(windows, target_os = "linux")))]
compile_error!("the Steam Audio trial builds for Windows and Linux x64 only (pe-app's Cargo.toml)");

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str, bytes: &[u8]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pe-pinned-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("lib.bin");
        std::fs::write(&path, bytes).unwrap();
        path
    }

    fn sha(bytes: &[u8]) -> String {
        format!("{:x}", Sha256::digest(bytes))
    }

    #[test]
    fn a_file_that_does_not_match_is_refused() {
        let path = temp("mismatch", b"not phonon");
        let err = pin(&path, &sha(b"phonon")).err().expect("refused");
        assert!(err.contains("does not match"), "{err}");
    }

    #[test]
    fn the_loader_reads_the_hashed_bytes_even_if_the_file_changes() {
        let bytes = b"the pinned library".to_vec();
        let path = temp("pinned", &bytes);
        let pinned = pin(&path, &sha(&bytes)).unwrap();
        // Try to replace the file while it is pinned.
        let replaced = std::fs::write(&path, b"something else");
        if cfg!(windows) {
            assert!(replaced.is_err(), "Windows: the held handle denies writers");
        }
        assert_eq!(std::fs::read(pinned.load_path()).unwrap(), bytes, "the loader's path gives the hashed bytes");
    }
}
