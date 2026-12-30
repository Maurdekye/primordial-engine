//! The sandbox on Linux, set by the child itself between `fork` and `exec`, so the program it becomes has never been
//! outside it.
//!
//! - **The filter** (seccomp) names the system calls the program may make, some only with harmless arguments; every other one
//!   is refused, those no one has thought of yet included. No `open` of any kind, so it needs a statically linked program:
//!   [`start`] refuses another. `io_uring`, which does files and network where no filter sees, isn't on the list.
//! - `execve` is allowed: it is how the program starts, and whatever is started inherits all of this.
//! - **With limits alone** ([`crate::start_limited`]) the program has a filter of its own, which only refuses new processes.
//! - **Limits:** address space, no files written, no core file, few files open, some of the processors, a lower priority.
//! - **Landlock** (kernel 5.13 and later) refuses every file but the program itself. A second layer: the filter refuses them
//!   already, so a kernel without it does.

use std::ffi::OsString;
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use libc::{c_long, c_ulong, sock_filter};

use crate::{Child, Error, Layers, Limits};

pub struct Running(std::process::Child);

impl Running {
    pub fn id(&self) -> u32 {
        self.0.id()
    }

    pub fn kill(&mut self) {
        let _ = self.0.kill();
        // Killed, it is gone at once: this leaves no zombie.
        let _ = self.0.wait();
    }

    pub fn wait(&mut self, long: Duration) -> io::Result<Option<i64>> {
        let until = Instant::now() + long;
        loop {
            if let Some(s) = self.0.try_wait()? {
                // A signal as shells say it.
                return Ok(Some(s.code().map_or_else(|| 128 + i64::from(s.signal().unwrap_or(0)), i64::from)));
            }
            if Instant::now() >= until {
                return Ok(None);
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

// ---- the filter -----------------------------------------------------------------------------------------------------

/// The machine a system call's number is for (`AUDIT_ARCH_*`).
#[cfg(target_arch = "x86_64")]
const ARCH: u32 = 0xc000_003e;
#[cfg(target_arch = "aarch64")]
const ARCH: u32 = 0xc000_00b7;

/// The calls a decoder makes, whatever their arguments: its memory, its open files, its threads' waiting, the time.
const ALLOWED: &[c_long] = &[
    libc::SYS_read,
    libc::SYS_write,
    libc::SYS_readv,
    libc::SYS_writev,
    libc::SYS_pread64,
    libc::SYS_lseek,
    libc::SYS_close,
    // A second number for a file it has: how `ffmpeg` opens its input.
    libc::SYS_dup,
    libc::SYS_fstat,
    libc::SYS_munmap,
    libc::SYS_mremap,
    libc::SYS_madvise,
    libc::SYS_brk,
    libc::SYS_futex,
    libc::SYS_sched_yield,
    libc::SYS_sched_getaffinity,
    libc::SYS_clock_gettime,
    libc::SYS_clock_getres,
    libc::SYS_clock_nanosleep,
    libc::SYS_nanosleep,
    libc::SYS_gettimeofday,
    libc::SYS_getrusage,
    libc::SYS_times,
    libc::SYS_getpid,
    libc::SYS_gettid,
    libc::SYS_uname,
    libc::SYS_sysinfo,
    libc::SYS_getrandom,
    libc::SYS_rt_sigaction,
    libc::SYS_rt_sigprocmask,
    libc::SYS_rt_sigreturn,
    libc::SYS_sigaltstack,
    libc::SYS_restart_syscall,
    libc::SYS_set_robust_list,
    libc::SYS_set_tid_address,
    libc::SYS_rseq,
    libc::SYS_membarrier,
    libc::SYS_ppoll,
    libc::SYS_exit,
    libc::SYS_exit_group,
    libc::SYS_execve,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_poll,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_arch_prctl,
    #[cfg(target_arch = "x86_64")]
    libc::SYS_time,
];

/// The filter's answers: allowed, ended on the spot, or refused with an error number.
const ALLOW: u32 = 0x7fff_0000;
const END: u32 = 0x8000_0000;
const fn refuse(e: i32) -> u32 {
    0x0005_0000 | e as u32
}

/// Offsets in what a filter is given: the call's number, the machine, its arguments' halves (both machines keep the low half
/// first).
const NR: u32 = 0;
const MACHINE: u32 = 4;
const fn low(arg: u32) -> u32 {
    16 + 8 * arg
}
const fn high(arg: u32) -> u32 {
    low(arg) + 4
}

/// A classic BPF instruction.
const fn op(code: u16, jt: u8, jf: u8, k: u32) -> sock_filter {
    sock_filter { code, jt, jf, k }
}
/// Load the word at `k`.
const LOAD: u16 = 0x20;
/// Answer `k`.
const ANSWER: u16 = 0x06;
/// Skip `jt` instructions if the loaded word equals `k`, has any of its bits, or is at least it; else skip `jf`.
const IF_IS: u16 = 0x15;
const IF_HAS: u16 = 0x45;
const IF_FROM: u16 = 0x35;

/// The whole filter.
fn filter() -> Vec<sock_filter> {
    let nr = |n: c_long| n as u32;
    let mut f = vec![op(LOAD, 0, 0, MACHINE), op(IF_IS, 1, 0, ARCH), op(ANSWER, 0, 0, END), op(LOAD, 0, 0, NR)];
    // On x86-64 the x32 calls, a second set of numbers for the same machine; no machine has others this high.
    f.extend([op(IF_FROM, 0, 1, 0x4000_0000), op(ANSWER, 0, 0, END)]);
    for &n in ALLOWED {
        f.extend([op(IF_IS, 0, 1, nr(n)), op(ANSWER, 0, 0, ALLOW)]);
    }
    // Refused, but in a way the C library knows to do without: `clone3`'s flags are behind a pointer a filter can't read, so
    // the older call; no terminal.
    f.extend([op(IF_IS, 0, 1, nr(libc::SYS_clone3)), op(ANSWER, 0, 0, refuse(libc::ENOSYS))]);
    f.extend([op(IF_IS, 0, 1, nr(libc::SYS_ioctl)), op(ANSWER, 0, 0, refuse(libc::ENOTTY))]);
    // Threads, never processes.
    f.extend([
        op(IF_IS, 0, 4, nr(libc::SYS_clone)),
        op(LOAD, 0, 0, low(0)),
        op(IF_HAS, 0, 1, libc::CLONE_THREAD as u32),
        op(ANSWER, 0, 0, ALLOW),
        op(ANSWER, 0, 0, refuse(libc::EPERM)),
    ]);
    // Memory, never as code: nothing it is fed is ever run.
    for n in [libc::SYS_mmap, libc::SYS_mprotect] {
        f.extend([
            op(IF_IS, 0, 4, nr(n)),
            op(LOAD, 0, 0, low(2)),
            op(IF_HAS, 1, 0, libc::PROT_EXEC as u32),
            op(ANSWER, 0, 0, ALLOW),
            op(ANSWER, 0, 0, refuse(libc::EACCES)),
        ]);
    }
    // Reading a limit, never setting one: no new value.
    f.extend([
        op(IF_IS, 0, 6, nr(libc::SYS_prlimit64)),
        op(LOAD, 0, 0, low(2)),
        op(IF_IS, 0, 3, 0),
        op(LOAD, 0, 0, high(2)),
        op(IF_IS, 0, 1, 0),
        op(ANSWER, 0, 0, ALLOW),
        op(ANSWER, 0, 0, refuse(libc::EPERM)),
    ]);
    // A thread's name.
    f.extend([
        op(IF_IS, 0, 4, nr(libc::SYS_prctl)),
        op(LOAD, 0, 0, low(0)),
        op(IF_IS, 0, 1, libc::PR_SET_NAME as u32),
        op(ANSWER, 0, 0, ALLOW),
        op(ANSWER, 0, 0, refuse(libc::EPERM)),
    ]);
    // An open file's flags, and a second number for one it has already (`dup` by its other name).
    f.extend([
        op(IF_IS, 0, 6, nr(libc::SYS_fcntl)),
        op(LOAD, 0, 0, low(1)),
        op(IF_IS, 2, 0, libc::F_GETFL as u32),
        op(IF_IS, 1, 0, libc::F_GETFD as u32),
        op(IF_IS, 0, 1, libc::F_DUPFD_CLOEXEC as u32),
        op(ANSWER, 0, 0, ALLOW),
        op(ANSWER, 0, 0, refuse(libc::EPERM)),
    ]);
    // `fstat` by its other name: of an open file, not of a path. (With a path in it the call still answers whether there is
    // such a file; the child has no one to tell but the game.)
    f.extend([
        op(IF_IS, 0, 4, nr(libc::SYS_newfstatat)),
        op(LOAD, 0, 0, low(3)),
        op(IF_HAS, 0, 1, libc::AT_EMPTY_PATH as u32),
        op(ANSWER, 0, 0, ALLOW),
        op(ANSWER, 0, 0, refuse(libc::EACCES)),
    ]);
    f.push(op(ANSWER, 0, 0, refuse(libc::EPERM)));
    f
}

/// The filter for limits alone: whatever the program likes but another program, which would outlive the game.
fn no_processes() -> Vec<sock_filter> {
    let nr = |n: c_long| n as u32;
    let mut f = vec![op(LOAD, 0, 0, MACHINE), op(IF_IS, 1, 0, ARCH), op(ANSWER, 0, 0, END), op(LOAD, 0, 0, NR)];
    f.extend([op(IF_FROM, 0, 1, 0x4000_0000), op(ANSWER, 0, 0, END)]);
    f.extend([op(IF_IS, 0, 1, nr(libc::SYS_clone3)), op(ANSWER, 0, 0, refuse(libc::ENOSYS))]);
    #[cfg(target_arch = "x86_64")]
    for n in [libc::SYS_fork, libc::SYS_vfork] {
        f.extend([op(IF_IS, 0, 1, nr(n)), op(ANSWER, 0, 0, refuse(libc::EPERM))]);
    }
    f.extend([
        op(IF_IS, 0, 3, nr(libc::SYS_clone)),
        op(LOAD, 0, 0, low(0)),
        op(IF_HAS, 1, 0, libc::CLONE_THREAD as u32),
        op(ANSWER, 0, 0, refuse(libc::EPERM)),
        op(ANSWER, 0, 0, ALLOW),
    ]);
    f
}

// ---- Landlock ---------------------------------------------------------------------------------------------------------

/// `struct landlock_ruleset_attr`, as far as its version 6.
#[repr(C)]
struct Ruleset {
    files: u64,
    network: u64,
    scoped: u64,
}

/// `struct landlock_path_beneath_attr`, which is packed.
#[repr(C, packed)]
struct Beneath {
    allowed: u64,
    parent: i32,
}

const EXECUTE: u64 = 1;
const READ_FILE: u64 = 1 << 2;

/// Rules that refuse every file but reading and running `program`, and on newer kernels every TCP port and every signal out
/// of the sandbox. `None` where the kernel has no Landlock.
fn landlock(program: &File) -> Result<Option<OwnedFd>, Error> {
    let unset = |what: &str| Error::NoSandbox(format!("{what}: {}", io::Error::last_os_error()));
    // SAFETY: with no attributes and this flag the call only says the version it has.
    let version = unsafe { libc::syscall(libc::SYS_landlock_create_ruleset, std::ptr::null::<u8>(), 0usize, 1u32) };
    if version < 1 {
        return Ok(None);
    }
    // The rights each version added: 13 at first, then moving, cutting short, and device calls.
    let bits = match version {
        1 => 13,
        2 => 14,
        3 | 4 => 15,
        _ => 16,
    };
    let rules = Ruleset { files: (1 << bits) - 1, network: 3, scoped: 3 };
    // As much of it as the version knows.
    let size: usize = match version {
        1..=3 => 8,
        4 | 5 => 16,
        _ => 24,
    };
    // SAFETY: a structure of at least `size` bytes; then one rule, on a file that is open. The new descriptor is ours alone.
    unsafe {
        let fd = libc::syscall(libc::SYS_landlock_create_ruleset, &raw const rules, size, 0u32);
        if fd < 0 {
            return Err(unset("Landlock's rules"));
        }
        let fd = OwnedFd::from_raw_fd(fd as i32);
        let one = Beneath { allowed: EXECUTE | READ_FILE, parent: program.as_raw_fd() };
        if libc::syscall(libc::SYS_landlock_add_rule, fd.as_raw_fd(), 1u32, &raw const one, 0u32) < 0 {
            return Err(unset("Landlock's rule for the program"));
        }
        Ok(Some(fd))
    }
}

// ---- the start --------------------------------------------------------------------------------------------------------

/// Whether an ELF program does without a loader (`PT_INTERP`): one that asks for it opens its libraries, which the filter
/// refuses.
fn is_static(program: &File) -> io::Result<bool> {
    use std::os::unix::fs::FileExt;
    let mut head = [0u8; 64];
    program.read_exact_at(&mut head, 0)?;
    // A 64-bit, little-endian ELF: the only kind either machine runs here.
    if head[0] != 0x7f || head[1..6] != *b"ELF\x02\x01" {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let at = |i: usize| u64::from_le_bytes(head[i..i + 8].try_into().expect("eight bytes"));
    let half = |i: usize| u64::from(u16::from_le_bytes([head[i], head[i + 1]]));
    let (table, size, n) = (at(32), half(54), half(56));
    for i in 0..n {
        let mut kind = [0u8; 4];
        let place = table.checked_add(i * size).ok_or(io::ErrorKind::InvalidData)?;
        program.read_exact_at(&mut kind, place)?;
        if u32::from_le_bytes(kind) == 3 {
            return Ok(false);
        }
    }
    Ok(true)
}

pub fn forget() {}

/// `n` of the processors the game may use, the next ones for each child so that two rarely share; all, if it has no more.
fn some_processors(n: u32) -> io::Result<libc::cpu_set_t> {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let n = n.max(1) as usize;
    // SAFETY: a set is numbers alone, so zeros are an empty one; the call fills it, at its size; every index is within it.
    unsafe {
        let mut all: libc::cpu_set_t = std::mem::zeroed();
        if libc::sched_getaffinity(0, size_of_val(&all), &mut all) < 0 {
            return Err(io::Error::last_os_error());
        }
        let ours: Vec<usize> = (0..libc::CPU_SETSIZE as usize).filter(|&c| libc::CPU_ISSET(c, &all)).collect();
        if ours.len() <= n {
            return Ok(all);
        }
        let from = NEXT.fetch_add(n, Ordering::Relaxed);
        let mut some: libc::cpu_set_t = std::mem::zeroed();
        for i in 0..n {
            libc::CPU_SET(ours[(from + i) % ours.len()], &mut some);
        }
        Ok(some)
    }
}

/// Marks an error of a step that sets the sandbox up, apart from one of `exec` itself: a number is all the child can say.
const UNSET: i32 = 1 << 16;

fn unset() -> io::Error {
    io::Error::from_raw_os_error(UNSET | io::Error::last_os_error().raw_os_error().unwrap_or(0))
}

/// Why the child didn't start, from what it said.
fn why(e: io::Error) -> Error {
    match e.raw_os_error() {
        Some(c) if c >= UNSET => {
            Error::NoSandbox(format!("this kernel refuses a part of it: {}", io::Error::from_raw_os_error(c - UNSET)))
        }
        _ => Error::Program(e),
    }
}

pub fn start(program: &Path, args: &[OsString], input: File, limits: &Limits, layers: Layers) -> Result<Child, Error> {
    let file = File::open(program).map_err(Error::Program)?;
    // With limits alone it may load libraries, write its driver's cache and have files.
    let alone = layers.limits && !layers.walls && !layers.landlock;
    if !alone && !is_static(&file).map_err(Error::Program)? {
        return Err(Error::NoSandbox("the program is not statically linked, so it can't start in one".into()));
    }
    let filter = match layers.walls {
        true => filter(),
        false if alone => no_processes(),
        false => Vec::new(),
    };
    let landlock = if layers.landlock { landlock(&file)? } else { None };
    let (memory, limited) = (limits.memory, layers.limits);
    let processors =
        some_processors(limits.processors).map_err(|e| Error::NoSandbox(format!("the processors it may use: {e}")))?;
    let mut command = Command::new(program);
    if !alone {
        // With limits alone it keeps the game's: what is in it may say which card and driver are used.
        command.env_clear();
    }
    command.args(args).stdin(input).stdout(Stdio::piped()).stderr(Stdio::piped());
    // SAFETY: gives this process's own number.
    let game = unsafe { libc::getpid() };
    // Lower than the game's as a rule. Nobody may raise a priority again, so where the game's own is lower still, it stays.
    // SAFETY: asks for this thread's own, which the child begins with.
    let nice = unsafe { libc::getpriority(libc::PRIO_PROCESS, 0) }.max(10);
    // SAFETY: after `fork` only system calls, on values made before it: no allocation, no lock. An error is a number.
    unsafe {
        command.pre_exec(move || {
            let ok = |r: c_long| if r < 0 { Err(unset()) } else { Ok(()) };
            // Ended with the thread that started it; and at once, if that has gone since the fork.
            ok(libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL as c_ulong, 0, 0, 0).into())?;
            if libc::getppid() != game {
                libc::_exit(1);
            }
            // Nothing of the game's comes along, whatever forgot to say so.
            ok(libc::syscall(libc::SYS_close_range, 3u32, u32::MAX, libc::CLOSE_RANGE_CLOEXEC))?;
            if limited {
                let most = |n: u64| libc::rlimit { rlim_cur: n, rlim_max: n };
                ok(libc::setrlimit(if alone { libc::RLIMIT_DATA } else { libc::RLIMIT_AS }, &most(memory)).into())?;
                ok(libc::setrlimit(libc::RLIMIT_CORE, &most(0)).into())?;
                if !alone {
                    ok(libc::setrlimit(libc::RLIMIT_FSIZE, &most(0)).into())?;
                    ok(libc::setrlimit(libc::RLIMIT_NOFILE, &most(16)).into())?;
                }
                // The filter refuses to change it back; the one for limits alone doesn't.
                ok(libc::sched_setaffinity(0, size_of_val(&processors), &processors).into())?;
                ok(libc::setpriority(libc::PRIO_PROCESS, 0, nice).into())?;
            }
            ok(libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0).into())?;
            if let Some(rules) = &landlock {
                ok(libc::syscall(libc::SYS_landlock_restrict_self, rules.as_raw_fd(), 0u32))?;
            }
            if !filter.is_empty() {
                let f = libc::sock_fprog { len: filter.len() as u16, filter: filter.as_ptr().cast_mut() };
                // `SECCOMP_SET_MODE_FILTER`. The last step: what follows is the `exec`.
                ok(libc::syscall(libc::SYS_seccomp, 1u32, 0u32, &raw const f))?;
            }
            Ok(())
        });
    }
    let mut child = command.spawn().map_err(why)?;
    let ours = |fd: Option<OwnedFd>| fd.map(File::from);
    let (stdout, stderr) = (ours(child.stdout.take().map(Into::into)), ours(child.stderr.take().map(Into::into)));
    Ok(Child { stdout, stderr, running: Running(child) })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the filter answers to a call, by running it: every jump lands inside, and every path ends in an answer.
    fn answer(f: &[sock_filter], arch: u32, nr: c_long, args: [u64; 6]) -> u32 {
        let mut data = [0u32; 16];
        (data[0], data[1]) = (nr as u32, arch);
        for (i, a) in args.iter().enumerate() {
            (data[4 + 2 * i], data[5 + 2 * i]) = (*a as u32, (*a >> 32) as u32);
        }
        let (mut at, mut word) = (0usize, 0u32);
        loop {
            let i = f[at];
            at += 1;
            let yes = match i.code {
                LOAD => {
                    word = data[i.k as usize / 4];
                    continue;
                }
                ANSWER => return i.k,
                IF_IS => word == i.k,
                IF_HAS => word & i.k != 0,
                IF_FROM => word >= i.k,
                c => panic!("{c:#x}"),
            };
            at += usize::from(if yes { i.jt } else { i.jf });
        }
    }

    #[test]
    fn a_step_refused_is_told_from_a_program_that_doesn_t_start() {
        let e = why(io::Error::from_raw_os_error(UNSET | libc::ENOSYS));
        assert!(matches!(&e, Error::NoSandbox(s) if s.contains("os error 38")), "{e}");
        assert!(matches!(why(io::Error::from_raw_os_error(libc::ENOENT)), Error::Program(_)));
    }

    #[test]
    fn the_filter_allows_only_what_it_names() {
        let f = filter();
        let ask = |nr, args| answer(&f, ARCH, nr, args);
        for &n in ALLOWED {
            assert_eq!(ask(n, [0; 6]), ALLOW, "{n}");
        }
        // Every number there is or may be: the rest is refused, but for four that no arguments at all make harmless.
        let some = [libc::SYS_mmap, libc::SYS_mprotect, libc::SYS_prlimit64];
        for n in (0..1_000).filter(|n| !ALLOWED.contains(n) && !some.contains(n)) {
            assert_ne!(ask(n, [0; 6]), ALLOW, "{n}");
        }
        for n in [libc::SYS_openat, libc::SYS_openat2, libc::SYS_socket, libc::SYS_kill, libc::SYS_io_uring_setup] {
            assert_eq!(ask(n, [u64::MAX; 6]), refuse(libc::EPERM), "{n}");
        }
        assert_eq!(answer(&f, ARCH ^ 1, libc::SYS_read, [0; 6]), END, "another machine's numbers");
        assert_eq!(ask(libc::SYS_read | 0x4000_0000, [0; 6]), END, "x32's");
    }

    #[test]
    fn with_limits_alone_only_new_processes_are_refused() {
        let f = no_processes();
        let ask = |nr, args| answer(&f, ARCH, nr, args);
        for n in [libc::SYS_openat, libc::SYS_ioctl, libc::SYS_mmap, libc::SYS_socket, libc::SYS_execve] {
            assert_eq!(ask(n, [u64::MAX; 6]), ALLOW, "{n}");
        }
        let thread = libc::CLONE_THREAD as u64 | libc::CLONE_VM as u64;
        assert_eq!(ask(libc::SYS_clone, [thread, 0, 0, 0, 0, 0]), ALLOW);
        assert_eq!(ask(libc::SYS_clone, [17, 0, 0, 0, 0, 0]), refuse(libc::EPERM));
        assert_eq!(ask(libc::SYS_clone3, [0; 6]), refuse(libc::ENOSYS));
        #[cfg(target_arch = "x86_64")]
        for n in [libc::SYS_fork, libc::SYS_vfork] {
            assert_eq!(ask(n, [0; 6]), refuse(libc::EPERM));
        }
        assert_eq!(answer(&f, ARCH ^ 1, libc::SYS_read, [0; 6]), END, "another machine's numbers");
    }

    #[test]
    fn some_calls_are_allowed_only_with_harmless_arguments() {
        let f = filter();
        let ok = |nr, args| answer(&f, ARCH, nr, args) == ALLOW;
        let thread = libc::CLONE_THREAD as u64 | libc::CLONE_VM as u64;
        assert!(ok(libc::SYS_clone, [thread, 0, 0, 0, 0, 0]) && !ok(libc::SYS_clone, [17, 0, 0, 0, 0, 0]));
        let (rw, rx) = (3, 5);
        for n in [libc::SYS_mmap, libc::SYS_mprotect] {
            assert!(ok(n, [0, 4096, rw, 0, 0, 0]) && !ok(n, [0, 4096, rx, 0, 0, 0]));
        }
        assert!(ok(libc::SYS_prlimit64, [0, 7, 0, 9, 0, 0]));
        assert!(!ok(libc::SYS_prlimit64, [0, 7, 1, 0, 0, 0]) && !ok(libc::SYS_prlimit64, [0, 7, 1 << 32, 0, 0, 0]));
        let name = libc::PR_SET_NAME as u64;
        assert!(ok(libc::SYS_prctl, [name, 0, 0, 0, 0, 0]) && !ok(libc::SYS_prctl, [22, 0, 0, 0, 0, 0]));
        for (what, may) in
            [(libc::F_GETFL, true), (libc::F_GETFD, true), (libc::F_DUPFD_CLOEXEC, true), (libc::F_SETFL, false)]
        {
            assert_eq!(ok(libc::SYS_fcntl, [1, what as u64, 0, 0, 0, 0]), may, "{what}");
        }
        let empty = libc::AT_EMPTY_PATH as u64;
        assert!(ok(libc::SYS_newfstatat, [0, 0, 0, empty, 0, 0]) && !ok(libc::SYS_newfstatat, [0; 6]));
    }
}
