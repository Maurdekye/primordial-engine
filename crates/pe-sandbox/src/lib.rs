//! Runs a program that reads a stranger's file (the video decoder's `ffmpeg`), so that breaking into it gains nothing: it
//! has one open file, read-only, two pipes to write to, and a limit on memory and processor. It can open no other file,
//! reach no network, start or touch no other process.
//!
//! - **Set before its first instruction, or it doesn't run.** [`start`] has no way around it: where a layer it must have
//!   can't be set, it fails and says why. [`start_limited`] has limits and no walls, and is only for the game's own program.
//! - **Windows:** a less privileged AppContainer with no capabilities and nowhere to write, one of its own for each child
//!   that runs at once; a token whose groups can only deny; and a job object it is created in: one process, a memory limit, a
//!   share of the processor, no clipboard or desktop, ended with the game (windows.rs).
//! - **Linux:** a seccomp filter that names what is allowed, resource limits, and Landlock under it where the kernel has it
//!   (linux.rs). The program must be statically linked: the filter refuses every `open`, the loader's too.
//! - **What it doesn't cover:** a fault in the system's kernel, and what the program is allowed to say. Its output and its
//!   messages are a stranger's too.

use std::ffi::OsString;
use std::fs::File;
use std::io;
use std::path::Path;
use std::time::Duration;

#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod imp;
#[cfg(windows)]
#[path = "windows.rs"]
mod imp;
#[cfg(not(any(windows, target_os = "linux")))]
mod imp {
    use super::*;

    /// No sandbox here, so nothing runs.
    pub enum Running {}

    impl Running {
        pub fn id(&self) -> u32 {
            match *self {}
        }
        pub fn kill(&mut self) {
            match *self {}
        }
        pub fn wait(&mut self, _: Duration) -> io::Result<Option<i64>> {
            match *self {}
        }
    }

    pub fn start(_: &Path, _: &[OsString], _: File, _: &Limits, _: Layers) -> Result<Child, Error> {
        Err(Error::NoSandbox("this system has none the game can set up".into()))
    }

    pub fn forget() {}
}

/// What a child may use.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Bytes.
    pub memory: u64,
    /// Processors' worth of time.
    pub processors: u32,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits { memory: 512 << 20, processors: 2 }
    }
}

/// The layers of the sandbox: all of them, but in a test that shows what one is for.
#[derive(Clone, Copy, Debug)]
pub struct Layers {
    /// Windows: the container. Linux: the system-call filter.
    pub walls: bool,
    /// Windows: the container is a less privileged one.
    pub lesser: bool,
    /// Windows: its token's groups can only deny.
    pub reduced: bool,
    /// Windows: the container has no place of its own to write to.
    pub sealed: bool,
    /// Windows: no other child is in the same container.
    pub own: bool,
    /// Windows: the part of the kernel that draws windows (`win32k`) doesn't answer it.
    pub windowless: bool,
    /// Linux: Landlock, where the kernel has it.
    pub landlock: bool,
    /// Windows: the job's limits. Linux: the resource limits.
    pub limits: bool,
}

impl Layers {
    const ALL: Layers = Layers {
        walls: true,
        lesser: true,
        reduced: true,
        sealed: true,
        own: true,
        windowless: true,
        landlock: true,
        limits: true,
    };

    /// None but the limits.
    const LIMITS: Layers = Layers {
        walls: false,
        lesser: false,
        reduced: false,
        sealed: false,
        own: false,
        windowless: false,
        landlock: false,
        limits: true,
    };
}

/// Why nothing was started.
#[derive(Debug)]
pub enum Error {
    /// A part of the sandbox can't be set up here.
    NoSandbox(String),
    /// The program itself didn't start.
    Program(io::Error),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::NoSandbox(why) => write!(f, "its sandbox can't be set up: {why}"),
            Error::Program(e) => write!(f, "it didn't start: {e}"),
        }
    }
}

impl std::error::Error for Error {}

/// A program running in the sandbox. Dropping it ends it.
pub struct Child {
    /// What it writes. Read both, or it waits for ever on a full pipe. **Only [`Child::wait`] says that the child has
    /// ended.** The pipes may stay open after it: on Windows another program the game starts at the same moment can hold
    /// them too.
    pub stdout: Option<File>,
    pub stderr: Option<File>,
    running: imp::Running,
}

impl Child {
    /// The system's number for it, for logs.
    pub fn id(&self) -> u32 {
        self.running.id()
    }

    pub fn kill(&mut self) {
        self.running.kill();
    }

    /// Its exit code once it has ended, waiting up to `long`; `None` while it runs. A crash is a code other than 0.
    pub fn wait(&mut self, long: Duration) -> io::Result<Option<i64>> {
        self.running.wait(long)
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Starts `program` in the sandbox with `input` as its standard input: the only file it has, which must be open for reading
/// alone. Two children never share one opened file: they would move each other's place in it.
///
/// On Linux, call it from a thread that lives as long as the child should: the kernel ends the child with that thread.
pub fn start(program: &Path, args: &[OsString], input: File, limits: &Limits) -> Result<Child, Error> {
    imp::start(program, args, input, limits, Layers::ALL)
}

/// Starts `program`, which needs the graphics card, with limits and **no walls**: a driver can't be reached from inside them.
/// It ends with the game, may start nothing else, and has its limits on memory and processor, but the rights of a program
/// of the player's.
///
/// So it is only for the game's own program with input that the game is about to use in just the same way: the trial of a
/// player's shader, whose text the same driver would otherwise compile in the game itself. Breaking into this one gains
/// nothing that breaking into the game wouldn't.
///
/// On Linux the limit on memory counts what it claims to write to (`RLIMIT_DATA`), so not the large ranges a driver only
/// sets aside, nor what it has on the card. Whether Windows counts some of that is still to be measured. On
/// Linux its processors are a request, which it could take back, and it has the game's environment. The thread that calls
/// this must live as long as the child, as with [`start`].
pub fn start_limited(program: &Path, args: &[OsString], input: File, limits: &Limits) -> Result<Child, Error> {
    imp::start(program, args, input, limits, Layers::LIMITS)
}

/// [`start`] with only some of its layers.
#[cfg(feature = "test-util")]
pub fn start_with(
    program: &Path,
    args: &[OsString],
    input: File,
    limits: &Limits,
    layers: Layers,
) -> Result<Child, Error> {
    imp::start(program, args, input, limits, layers)
}

/// Takes away what the sandbox registered with the system (Windows' container profile), when nothing runs in it.
pub fn forget() {
    imp::forget();
}
