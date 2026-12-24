//! Runs a build's processes (rustc, the linker) as one group with one memory budget (docs/spec/logic.md 6.2a
//! item 5): together they may use [`CAP`], and past it the whole group is ended. The group also ends with a stop its
//! caller asks for, and with the engine's own process, however that ends, so no build is ever left running. Its
//! processes run below normal priority.
//!
//! | | Windows | Linux |
//! |---|---|---|
//! | The budget is | a job object's committed memory | the group's resident and swapped private memory |
//! | Held | by the OS: a request past it is refused | by looking every [`POLL`], so it can be passed for that long; and by the OS, for each process, at 4 budgets of private address space |
//! | The group ends with the engine | the job closes with its last handle, which is the engine's | a `sh` in the group waits on a pipe only the engine holds, and ends the group when it closes |
//!
//! Elsewhere (macOS) there is no budget yet, and the group ends as on Linux.
//!
//! What a build prints is held by the engine, not by the group, so it has a limit of its own ([`Limits::output`]): past it
//! the group is ended too.

use std::io::{self, Read};
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// A build's memory budget: 1 GiB, about 7 times what a script of 6,400 lines takes (6.2a item 5).
pub const CAP: u64 = 1 << 30;

/// What a build may take.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// The memory its processes may use together, in bytes.
    pub memory: u64,
    /// How much it may print, in bytes on each of its two outputs. rustc's JSON repeats the source's line with every
    /// message about it.
    pub output: usize,
}

impl Limits {
    /// Every build's, but for a test's.
    pub const BUILD: Limits = Limits { memory: CAP, output: 64 << 20 };
}

/// How often a running build is looked at: its memory where the OS doesn't hold it, its end, and its caller's stop.
const POLL: Duration = Duration::from_millis(25);

/// The Linux net: the private memory one process may map, in budgets. rustc maps about three times what it uses [V: a
/// limit of 2 budgets refused it at two thirds of one], so an honest build stays far from it.
#[cfg(unix)]
const NET: u64 = 4;

/// The variables that tell [`command`]'s shell to make a job server ([`limit_threads`]): where, and its tokens. It unsets
/// both, so the program gets neither.
#[cfg(unix)]
const JOBS_AT: &str = "PE_JOBS_AT";
#[cfg(unix)]
const JOBS: &str = "PE_JOBS";

/// How a group ended.
#[derive(Debug)]
pub enum End {
    /// Its command ended by itself, within the budget. `peak` is the most the group used, where it is measured.
    Done { output: Output, peak: Option<u64> },
    /// It went past the budget. `peak` is the most it was seen to use.
    OverCap { peak: u64 },
    /// It printed more than it may.
    TooMuchOutput,
    /// The caller's stop.
    Stopped,
}

/// The command that runs `program` in a group with a budget of `cap` bytes: add its arguments, folder and environment,
/// then [`run`] it.
pub fn command(program: &Path, cap: u64) -> Command {
    #[cfg(unix)]
    {
        // Set by a shell, which then becomes the program: the engine is never forked for it. `ulimit` counts in KiB. The
        // job server is a pipe the shell opens under the number 9, with a token in it for each further thread. It has a
        // name for that moment only.
        let script = format!(
            "ulimit -c 0 2>/dev/null; ulimit -d {} 2>/dev/null; unset PWD OLDPWD SHLVL; \
             if [ -n \"${JOBS_AT}\" ] && mkfifo -m 600 \"${JOBS_AT}\" 2>/dev/null; then \
             exec 9<>\"${JOBS_AT}\"; rm -f \"${JOBS_AT}\"; printf %s \"${JOBS}\" >&9; \
             export CARGO_MAKEFLAGS='-j --jobserver-fds=9,9 --jobserver-auth=9,9'; fi; unset {JOBS_AT} {JOBS}; \
             command -v nice >/dev/null 2>&1 && exec nice -n 10 \"$@\"; exec \"$@\"",
            (cap / 1024).saturating_mul(NET)
        );
        let mut c = Command::new("/bin/sh");
        c.arg("-c").arg(script).arg("sh").arg(program);
        c
    }
    #[cfg(not(unix))]
    {
        let _ = cap;
        Command::new(program)
    }
}

/// What [`limit_threads`] made; it holds the program to its threads for as long as this lives.
pub struct Threads {
    #[cfg(windows)]
    _server: jobserver::Client,
}

/// Holds `cmd` ([`command`]'s, its environment set) to `threads` threads of rustc's work at once, by what cargo holds it with:
/// GNU make's job server. rustc has one thread without asking, and takes a token from it for each further one. `temp` is an
/// empty folder of the build's own.
///
/// On Linux and macOS [`command`]'s shell makes it: the `jobserver` crate would have the engine forked to hand it over. Where
/// the shell can't (a file system without named pipes), rustc runs without one, with as many threads as it likes.
pub fn limit_threads(cmd: &mut Command, threads: usize, temp: &Path) -> io::Result<Threads> {
    let further = threads.saturating_sub(1);
    #[cfg(windows)]
    {
        let _ = temp;
        let server = jobserver::Client::new(further)?;
        server.configure(cmd);
        Ok(Threads { _server: server })
    }
    #[cfg(not(windows))]
    {
        #[cfg(unix)]
        cmd.env(JOBS_AT, temp.join("threads")).env(JOBS, "|".repeat(further));
        #[cfg(not(unix))]
        let _ = (cmd, further, temp);
        Ok(Threads {})
    }
}

/// Runs `cmd` ([`command`]'s) in a group of its own until it ends, passes one of `limits`, or `stop` says so. Whatever of the group is left then is ended. Its input is empty and its output is kept.
///
/// The pipes are read on threads of their own, and those are waited for only once the whole group has ended by itself:
/// a process that outlived the end would hold a pipe open.
pub fn run(mut cmd: Command, limits: Limits, stop: impl Fn() -> bool) -> io::Result<End> {
    let cap = limits.memory;
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let (mut child, mut group) = Group::spawn(&mut cmd, cap)?;
    let flooded = Arc::new(AtomicBool::new(false));
    let read = |pipe: Option<Box<dyn Read + Send>>| {
        let (tx, rx) = std::sync::mpsc::channel();
        if let Some(pipe) = pipe {
            let (flooded, most) = (flooded.clone(), limits.output);
            let _ = std::thread::Builder::new().name("pe-build-pipe".into()).spawn(move || {
                let mut buf = Vec::new();
                let _ = pipe.take(most as u64 + 1).read_to_end(&mut buf);
                if buf.len() > most {
                    flooded.store(true, Ordering::Release);
                    buf = Vec::new();
                }
                let _ = tx.send(buf);
            });
        }
        rx
    };
    let out = read(child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
    let err = read(child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
    loop {
        let ended = child.try_wait()?;
        let peak = group.peak();
        let over = peak.is_some_and(|p| p > cap);
        let flood = flooded.load(Ordering::Acquire);
        if ended.is_none() && !over && !flood && !stop() {
            std::thread::sleep(POLL);
            continue;
        }
        group.end();
        let _ = child.kill();
        let _ = child.wait();
        if over {
            return Ok(End::OverCap { peak: peak.unwrap_or(0) });
        }
        let Some(status) = ended.filter(|_| !flood) else {
            return Ok(if flood { End::TooMuchOutput } else { End::Stopped });
        };
        let output = Output { status, stdout: out.recv().unwrap_or_default(), stderr: err.recv().unwrap_or_default() };
        // What it printed last, just before it ended.
        if flooded.load(Ordering::Acquire) {
            return Ok(End::TooMuchOutput);
        }
        let refused = !status.success() && out_of_memory(&output.stderr) && refused_here(peak, cap);
        return Ok(if refused { End::OverCap { peak: peak.unwrap_or(0) } } else { End::Done { output, peak } });
    }
}

/// Whether an allocation the OS refused in a group that used `peak` was refused for the budget of `cap`. On Linux it
/// was the net's doing: the group's use never shows it, and a machine that runs out of memory itself ends processes
/// there instead of refusing them. On Windows the peak goes past the budget with the refused request, but no
/// document says so; were it ever to stop short of it, a group past half its budget is taken to have been refused more.
fn refused_here(peak: Option<u64>, cap: u64) -> bool {
    cfg!(target_os = "linux") || peak.is_some_and(|p| p > cap / 2)
}

/// Whether a process of the group died of a refused allocation, by the words of Rust's allocator in the group's own
/// output.
fn out_of_memory(stderr: &[u8]) -> bool {
    String::from_utf8_lossy(stderr)
        .lines()
        .any(|l| l.trim_start().starts_with("memory allocation of ") && l.contains(" bytes failed"))
}

#[cfg(windows)]
use windows_group::Group;

#[cfg(windows)]
mod windows_group {
    use super::*;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION,
        JOB_OBJECT_LIMIT_JOB_MEMORY, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectBasicAccountingInformation, JobObjectExtendedLimitInformation,
        QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
    };
    use windows_sys::Win32::System::Threading::{
        BELOW_NORMAL_PRIORITY_CLASS, CREATE_SUSPENDED, OpenThread, ResumeThread, THREAD_SUSPEND_RESUME,
    };

    /// A job object. Its one handle is this one, which no process inherits, so the job ends when it closes.
    pub struct Group {
        job: OwnedHandle,
    }

    /// `handle`, owned, or the call's error.
    fn owned(handle: *mut core::ffi::c_void) -> io::Result<OwnedHandle> {
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a handle a call just returned to this function's caller, valid and owned by nobody else.
        Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
    }

    fn ok(result: i32) -> io::Result<()> {
        if result == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
    }

    const INFO: u32 = size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32;

    impl Group {
        /// Starts `cmd` in a new job. It starts suspended and runs only once it is in the job, so nothing it starts is
        /// ever outside.
        pub fn spawn(cmd: &mut Command, cap: u64) -> io::Result<(Child, Group)> {
            // SAFETY: both arguments may be null: default security, no name.
            let job = owned(unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) })?;
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_JOB_MEMORY
                | JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
                | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION;
            info.JobMemoryLimit = usize::try_from(cap).unwrap_or(usize::MAX);
            // SAFETY: `info` is the structure this class names, and lives through the call.
            ok(unsafe {
                SetInformationJobObject(
                    job.as_raw_handle(),
                    JobObjectExtendedLimitInformation,
                    (&raw const info).cast(),
                    INFO,
                )
            })?;
            let mut child = cmd.creation_flags(CREATE_SUSPENDED | BELOW_NORMAL_PRIORITY_CLASS).spawn()?;
            // SAFETY: both handles are open.
            let put = ok(unsafe { AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()) });
            if let Err(e) = put.and_then(|()| resume(child.id())) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e);
            }
            Ok((child, Group { job }))
        }

        /// The most the job has used, a request the limit refused included [V tests/build_memory.rs].
        pub fn peak(&mut self) -> Option<u64> {
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            // SAFETY: `info` is the structure this class names, of the size given, and lives through the call.
            ok(unsafe {
                QueryInformationJobObject(
                    self.job.as_raw_handle(),
                    JobObjectExtendedLimitInformation,
                    (&raw mut info).cast(),
                    INFO,
                    std::ptr::null_mut(),
                )
            })
            .ok()?;
            Some(info.PeakJobMemoryUsed as u64)
        }

        /// Ends every process still in the job, and waits a moment for them to be gone: until then they may hold files
        /// of the build's folder open.
        pub fn end(&mut self) {
            // SAFETY: the handle is open.
            unsafe { TerminateJobObject(self.job.as_raw_handle(), 1) };
            for _ in 0..200 {
                if self.processes() == 0 {
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }

        /// How many processes are in the job; 0 if that can't be told.
        fn processes(&self) -> u32 {
            let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
            let size = size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32;
            // SAFETY: `info` is the structure this class names, of the size given, and lives through the call.
            let told = ok(unsafe {
                QueryInformationJobObject(
                    self.job.as_raw_handle(),
                    JobObjectBasicAccountingInformation,
                    (&raw mut info).cast(),
                    size,
                    std::ptr::null_mut(),
                )
            });
            if told.is_ok() { info.ActiveProcesses } else { 0 }
        }
    }

    /// Resumes the threads of the process `id`, which was started suspended (std keeps the process's handle only).
    fn resume(id: u32) -> io::Result<()> {
        // SAFETY: no pointers.
        let all = owned(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) })?;
        let mut entry = THREADENTRY32 { dwSize: size_of::<THREADENTRY32>() as u32, ..Default::default() };
        let mut resumed = false;
        // SAFETY: `entry` has its size set, and lives through each call.
        let mut more = unsafe { Thread32First(all.as_raw_handle(), &mut entry) } != 0;
        while more {
            if entry.th32OwnerProcessID == id {
                // SAFETY: no pointers; the handle is owned below.
                let thread = owned(unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID) })?;
                // SAFETY: the handle is open.
                resumed |= unsafe { ResumeThread(thread.as_raw_handle()) } != u32::MAX;
            }
            // SAFETY: as for the first.
            more = unsafe { Thread32Next(all.as_raw_handle(), &mut entry) } != 0;
        }
        if resumed { Ok(()) } else { Err(io::Error::other("the build's process has no thread to resume")) }
    }
}

#[cfg(unix)]
use unix_group::Group;

#[cfg(unix)]
mod unix_group {
    use super::*;
    use std::os::unix::process::CommandExt;

    /// A process group. Its leader is a `sh` that waits on a pipe only this process holds, and ends the group, itself
    /// included, when the pipe closes: at [`Group::end`], or because this process has ended.
    pub struct Group {
        leader: Child,
        #[cfg(target_os = "linux")]
        used: super::linux_use::Used,
    }

    impl Group {
        pub fn spawn(cmd: &mut Command, _cap: u64) -> io::Result<(Child, Group)> {
            let mut leader = Command::new("/bin/sh")
                .args(["-c", "read -r _; kill -KILL 0"])
                .env_clear()
                .current_dir("/")
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .process_group(0)
                .spawn()?;
            let id = leader.id();
            match cmd.process_group(id as i32).spawn() {
                Ok(child) => Ok((
                    child,
                    Group {
                        leader,
                        #[cfg(target_os = "linux")]
                        used: super::linux_use::Used::of(id),
                    },
                )),
                Err(e) => {
                    let _ = leader.kill();
                    let _ = leader.wait();
                    Err(e)
                }
            }
        }

        #[cfg(target_os = "linux")]
        pub fn peak(&mut self) -> Option<u64> {
            Some(self.used.peak())
        }

        #[cfg(not(target_os = "linux"))]
        pub fn peak(&mut self) -> Option<u64> {
            None
        }

        /// Ends every process still in the group. A leader that died before (nothing here ends it) can't do it, so
        /// `kill` does.
        pub fn end(&mut self) {
            let gone = matches!(self.leader.try_wait(), Ok(Some(_)));
            if gone {
                let _ = Command::new("kill").args(["-KILL", "--", &format!("-{}", self.leader.id())]).output();
            }
            drop(self.leader.stdin.take());
            let _ = self.leader.wait();
        }
    }
}

#[cfg(target_os = "linux")]
mod linux_use {
    /// How many looks at the group's memory go by between two searches for its processes.
    const SEARCH_EVERY: u32 = 4;

    /// The memory the processes of one group use, from `/proc`.
    pub struct Used {
        group: u32,
        looks: u32,
        processes: Vec<u32>,
        peak: u64,
    }

    impl Used {
        pub fn of(group: u32) -> Used {
            Used { group, looks: 0, processes: Vec::new(), peak: 0 }
        }

        /// The most any look has seen, this one included.
        pub fn peak(&mut self) -> u64 {
            if self.looks.is_multiple_of(SEARCH_EVERY) {
                self.processes = members(self.group);
            }
            self.looks += 1;
            self.peak = self.peak.max(self.processes.iter().map(|&p| private(p)).sum());
            self.peak
        }
    }

    /// The processes of `group`.
    fn members(group: u32) -> Vec<u32> {
        let Ok(all) = std::fs::read_dir("/proc") else { return Vec::new() };
        all.flatten()
            .filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok())
            .filter(|id| std::fs::read_to_string(format!("/proc/{id}/stat")).is_ok_and(|s| group_of(&s) == Some(group)))
            .collect()
    }

    /// The process group in a `/proc/<id>/stat` line: the third field after the name, which stands in parentheses and
    /// may hold any character.
    pub fn group_of(stat: &str) -> Option<u32> {
        stat.rsplit_once(')')?.1.split_whitespace().nth(2)?.parse().ok()
    }

    /// The private memory process `id` holds, in memory or swapped out, in bytes; 0 once it has ended.
    fn private(id: u32) -> u64 {
        std::fs::read_to_string(format!("/proc/{id}/status")).map_or(0, |s| private_in(&s))
    }

    pub fn private_in(status: &str) -> u64 {
        let kib = |line: &str| -> Option<u64> {
            let (name, value) = line.split_once(':')?;
            ["RssAnon", "VmSwap"].contains(&name).then(|| value.trim().strip_suffix("kB")?.trim().parse().ok())?
        };
        status.lines().filter_map(kib).sum::<u64>() * 1024
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_refused_allocation_is_told_by_the_allocator_s_own_words() {
        assert!(super::out_of_memory(
            b"note
memory allocation of 600 bytes failed
stack backtrace:
"
        ));
        assert!(!super::out_of_memory(b"error: could not compile `script` (lib) due to 1 previous error"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_process_s_group_and_memory_are_read_whatever_its_name() {
        use super::linux_use::{group_of, private_in};
        assert_eq!(group_of("41 (a) b (c) S 7 1234 99 0 -1"), Some(1234));
        assert_eq!(
            private_in("Name:\tx\nRssAnon:\t     100 kB\nRssFile:\t  900 kB\nVmSwap:\t      20 kB\n"),
            120 * 1024
        );
    }
}
