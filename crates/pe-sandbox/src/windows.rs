//! The sandbox on Windows: a less privileged AppContainer (LPAC) with no capabilities, and a job object, both given to
//! `CreateProcessAsUserW` so the program is in them from its first instruction.
//!
//! - An ordinary AppContainer belongs to `ALL APPLICATION PACKAGES`, which much of the system lets read; a less privileged
//!   one opts out of that group. Windows still opens its own folder and `Program Files` to it, and some programs keep a
//!   player's data there.
//! - So its token's groups, all but Everyone, can only deny ([`token`]). Those folders are open to groups, not to the
//!   player by name, and in a container both the player and the container must be let in. The player's own folders are
//!   closed to the container.
//! - **So the program may import only what Windows keeps loaded** (its "known DLLs", such as `kernel32`), or what lies
//!   beside it: it can't read the rest of `System32`. Windows refuses to start it otherwise (0xC0000135).
//! - The container has a profile registered for the player (made once, [`forget`] removes it). Without one Windows refuses to
//!   start anything in it.
//! - **Each child that runs at once has a container of its own** ([`claim`]). Windows lets a container do anything to the
//!   processes in it, so two children in one could take each other over.
//! - It may read the program's own file because [`admit`] says so on that file, and on nothing else.
//! - Windows gives every container a folder and a registry key of its own to write to. [`seal`] takes them away.
//! - `win32k`, the part of the kernel that draws windows, large and often broken into, doesn't answer it. So the program can't
//!   use `user32.dll` or what needs it, such as `shell32.dll`: they don't even start (0xC0000142).
//! - The job's memory limit doesn't count memory made to be shared, even when no one shares it. [`watch`] does, and ends a
//!   child that has too much.

use std::ffi::{OsStr, OsString, c_void};
use std::fs::File;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use windows_sys::Wdk::System::Threading::{NtQueryInformationProcess, ProcessVmCounters};
use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, ERROR_INVALID_ACL, ERROR_PATH_NOT_FOUND,
    ERROR_SUCCESS, GetLastError, HANDLE, HANDLE_FLAG_INHERIT, LocalFree, SetHandleInformation, WAIT_OBJECT_0,
    WAIT_TIMEOUT, WIN32_ERROR,
};
use windows_sys::Win32::Security::Authorization::{
    ACCESS_MODE, ConvertSidToStringSidW, ConvertStringSidToSidW, EXPLICIT_ACCESS_W, GRANT_ACCESS,
    GetNamedSecurityInfoW, NO_MULTIPLE_TRUSTEE, REVOKE_ACCESS, SE_FILE_OBJECT, SE_OBJECT_TYPE, SE_REGISTRY_KEY,
    SetEntriesInAclW, SetNamedSecurityInfoW, TRUSTEE_IS_SID, TRUSTEE_IS_UNKNOWN, TRUSTEE_W,
};
use windows_sys::Win32::Security::Isolation::{
    CreateAppContainerProfile, DeleteAppContainerProfile, DeriveAppContainerSidFromAppContainerName,
    GetAppContainerFolderPath,
};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACL, CreateRestrictedToken, CreateWellKnownSid, DACL_SECURITY_INFORMATION,
    DISABLE_MAX_PRIVILEGE, EqualSid, FreeSid, GetAce, GetTokenInformation, INHERIT_ONLY_ACE, NO_INHERITANCE,
    PSECURITY_DESCRIPTOR, PSID, SECURITY_CAPABILITIES, SECURITY_MAX_SID_SIZE, SID_AND_ATTRIBUTES, TOKEN_ASSIGN_PRIMARY,
    TOKEN_DUPLICATE, TOKEN_GROUPS, TOKEN_QUERY, TokenGroups, WinWorldSid,
};
use windows_sys::Win32::Storage::FileSystem::{FILE_GENERIC_EXECUTE, FILE_GENERIC_READ};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::JobObjects::{
    CreateJobObjectW, JOB_OBJECT_CPU_RATE_CONTROL_ENABLE, JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP,
    JOB_OBJECT_LIMIT_ACTIVE_PROCESS, JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION, JOB_OBJECT_LIMIT_JOB_MEMORY,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_UILIMIT_DESKTOP, JOB_OBJECT_UILIMIT_DISPLAYSETTINGS,
    JOB_OBJECT_UILIMIT_EXITWINDOWS, JOB_OBJECT_UILIMIT_GLOBALATOMS, JOB_OBJECT_UILIMIT_HANDLES,
    JOB_OBJECT_UILIMIT_READCLIPBOARD, JOB_OBJECT_UILIMIT_SYSTEMPARAMETERS, JOB_OBJECT_UILIMIT_WRITECLIPBOARD,
    JOBOBJECT_BASIC_UI_RESTRICTIONS, JOBOBJECT_CPU_RATE_CONTROL_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectBasicUIRestrictions, JobObjectCpuRateControlInformation, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::Threading::{
    BELOW_NORMAL_PRIORITY_CLASS, CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, CreateMutexW, CreateProcessAsUserW,
    DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess, GetExitCodeProcess,
    InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST, OpenProcessToken,
    PROC_THREAD_ATTRIBUTE_ALL_APPLICATION_PACKAGES_POLICY, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
    PROC_THREAD_ATTRIBUTE_JOB_LIST, PROC_THREAD_ATTRIBUTE_MITIGATION_POLICY,
    PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOEXW,
    TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject,
};

use windows_sys::core::PWSTR;

use crate::{Child, Error, Layers, Limits};

/// The containers' name in the player's registry, before their number. The tests have their own, so they never touch the
/// game's.
const CONTAINER: &str =
    if cfg!(feature = "test-util") { "PrimordialEngine.DecoderTest" } else { "PrimordialEngine.Decoder" };
/// Where Windows keeps each container's registry key.
const STORAGE: &str = concat!(
    r"CURRENT_USER\Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion",
    r"\AppContainer\Storage\",
);
/// `PROCESS_CREATION_ALL_APPLICATION_PACKAGES_OPT_OUT`: what makes the container less privileged.
const OPT_OUT: u32 = 1;
/// `PROCESS_CREATION_MITIGATION_POLICY_WIN32K_SYSTEM_CALL_DISABLE_ALWAYS_ON`.
const WINDOWLESS: u64 = 1 << 28;
/// `SE_GROUP_INTEGRITY`.
const INTEGRITY: u32 = 0x20;
/// `HRESULT_FROM_WIN32(ERROR_ALREADY_EXISTS)`.
const ALREADY_THERE: i32 = 0x8007_00B7_u32 as i32;
/// How many children can run at once on this PC, of every copy of the game.
const MOST: u32 = 16;
/// How often a child's memory is looked at.
const LOOK: Duration = Duration::from_millis(50);
/// How much a pipe holds, bytes: about one 720p picture.
const PIPE: u32 = 1 << 21;

pub struct Running {
    process: Arc<OwnedHandle>,
    id: u32,
    /// Closing it ends the child.
    _job: OwnedHandle,
    /// [`watch`], which ends with the child and then gives its container back.
    watch: Option<JoinHandle<()>>,
}

impl Running {
    pub fn id(&self) -> u32 {
        self.id
    }

    pub fn kill(&mut self) {
        // SAFETY: a process handle we own, with the right to end it. One already ended refuses, which is as well.
        unsafe { TerminateProcess(self.process.as_raw_handle(), 1) };
    }

    pub fn wait(&mut self, long: Duration) -> io::Result<Option<i64>> {
        let ms = u32::try_from(long.as_millis()).unwrap_or(u32::MAX - 1).min(u32::MAX - 1);
        let mut code = 0;
        // SAFETY: a process handle we own, and a place for its code.
        unsafe {
            match WaitForSingleObject(self.process.as_raw_handle(), ms) {
                WAIT_OBJECT_0 => {}
                WAIT_TIMEOUT => return Ok(None),
                _ => return Err(io::Error::last_os_error()),
            }
            if GetExitCodeProcess(self.process.as_raw_handle(), &mut code) == 0 {
                return Err(io::Error::last_os_error());
            }
        }
        // It ends with the child, so this waits for nothing: once told of the end, the caller finds the container free.
        if let Some(w) = self.watch.take() {
            let _ = w.join();
        }
        Ok(Some(i64::from(code)))
    }
}

fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain([0]).collect()
}

/// A failed step of setting the sandbox up.
fn unset(what: &str) -> Error {
    Error::NoSandbox(format!("{what}: {}", io::Error::last_os_error()))
}

fn unset_as(what: &str, code: i32) -> Error {
    Error::NoSandbox(format!("{what}: {}", io::Error::from_raw_os_error(code)))
}

/// A container no other child is in, for as long as the handle lives: its name. The handle is a named object, which the
/// system frees with the game however it ends; its name is one for the whole PC, so another copy of the game sees it.
fn claim() -> Result<(String, OwnedHandle), Error> {
    let mut other = None;
    for i in 0..MOST {
        let name = format!("{CONTAINER}{i}");
        let object = wide(format!(r"Global\{name}"));
        // SAFETY: a name that ends in 0 and outlives the call; the handle, once checked, is ours alone.
        unsafe {
            let h = CreateMutexW(null(), 0, object.as_ptr());
            let why = GetLastError();
            if h.is_null() {
                // Another player's on this PC, or something is wrong.
                if why != ERROR_ACCESS_DENIED {
                    other = Some(why);
                }
                continue;
            }
            let h = OwnedHandle::from_raw_handle(h);
            if why != ERROR_ALREADY_EXISTS {
                return Ok((name, h));
            }
        }
    }
    Err(match other {
        Some(e) => unset_as("a container of its own", e as i32),
        None => Error::NoSandbox(format!("{MOST} are running already")),
    })
}

/// A container's identity, its profile registered.
struct Container(PSID);

impl Container {
    fn open(name: &str) -> Result<Container, Error> {
        let name = wide(name);
        let shown = wide("Primordial Engine video decoder");
        let mut sid: PSID = null_mut();
        // SAFETY: the strings end in 0 and outlive the calls; `sid` takes a SID that `FreeSid` frees (Drop).
        unsafe {
            let mut hr = CreateAppContainerProfile(name.as_ptr(), shown.as_ptr(), shown.as_ptr(), null(), 0, &mut sid);
            if hr == ALREADY_THERE {
                hr = DeriveAppContainerSidFromAppContainerName(name.as_ptr(), &mut sid);
            }
            if hr < 0 || sid.is_null() {
                return Err(unset_as("the container's profile", hr));
            }
        }
        Ok(Container(sid))
    }
}

impl Drop for Container {
    fn drop(&mut self) {
        // SAFETY: the SID `open` was given.
        unsafe { FreeSid(self.0) };
    }
}

pub fn forget() {
    // One that is claimed is in use.
    let free: Vec<_> = (0..MOST).map_while(|_| claim().ok()).collect();
    for name in free.iter().map(|(n, _)| n.as_str()).chain([CONTAINER]) {
        let name = wide(name);
        // SAFETY: a string that ends in 0 and outlives the call.
        unsafe { DeleteAppContainerProfile(name.as_ptr()) };
    }
}

/// The two groups `program` must be open to for a child to read and run it: Everyone, which is all its token has left, and
/// every less privileged container. By group and not by container, so it is done once for a program.
const READERS: [&str; 2] = ["S-1-1-0", "S-1-15-2-2"];

/// Lets a child read and run `program`, one file that is the same for every player. Its other permissions stay, and nothing
/// is changed where they say so already.
fn admit(program: &Path) -> Result<(), Error> {
    let (path, rights) = (wide(program), FILE_GENERIC_READ | FILE_GENERIC_EXECUTE);
    for who in READERS {
        let who = wide(who);
        let mut sid: PSID = null_mut();
        // SAFETY: a string that ends in 0, and a place for the SID, which is freed once, below.
        if unsafe { ConvertStringSidToSidW(who.as_ptr(), &mut sid) } == 0 {
            return Err(unset("a group's name"));
        }
        let e = match Permissions::of(&path, SE_FILE_OBJECT) {
            Ok(p) if p.allow(sid, rights) => ERROR_SUCCESS,
            Ok(_) => permit(&path, SE_FILE_OBJECT, sid, GRANT_ACCESS, rights),
            Err(e) => e,
        };
        // SAFETY: the call's own allocation.
        unsafe { LocalFree(sid) };
        if e != ERROR_SUCCESS {
            let what = "the program isn't open to a sandbox, and its permissions can't be changed where it is";
            return Err(unset_as(what, e as i32));
        }
    }
    Ok(())
}

/// Takes the container's rights off the folder and the registry key Windows makes for every container to keep things in, so
/// a child leaves nothing behind for the next one and can't fill the disk. What the child may do is decided by what is
/// granted to the container, so it can't give them back to itself. What is in them is the player's again.
fn seal(c: &Container, name: &str) -> Result<(), Error> {
    let mut text: PWSTR = null_mut();
    let mut folder: PWSTR = null_mut();
    // SAFETY: a live SID; each string is the system's, read up to its 0 and freed once, the way its call says.
    let folder = unsafe {
        if ConvertSidToStringSidW(c.0, &mut text) == 0 {
            return Err(unset("the container's name"));
        }
        let hr = GetAppContainerFolderPath(text, &mut folder);
        LocalFree(text.cast());
        if hr < 0 {
            return Err(unset_as("the container's own folder", hr));
        }
        let n = (0..).take_while(|&i| *folder.add(i) != 0).count();
        let path: Vec<u16> = std::slice::from_raw_parts(folder, n).iter().copied().chain([0]).collect();
        CoTaskMemFree(folder.cast());
        path
    };
    let key = wide(format!("{STORAGE}{name}"));
    for (path, kind, what) in [(folder, SE_FILE_OBJECT, "folder"), (key, SE_REGISTRY_KEY, "registry key")] {
        let e = permit(&path, kind, c.0, REVOKE_ACCESS, 0);
        // One that isn't there can't be written to.
        if e != ERROR_SUCCESS && e != ERROR_FILE_NOT_FOUND && e != ERROR_PATH_NOT_FOUND {
            return Err(unset_as(&format!("the container's own {what} can't be closed"), e as i32));
        }
    }
    Ok(())
}

/// The list of who may do what with a thing.
struct Permissions {
    /// Points into `whole`. Null where the thing has no list, and is open to anyone.
    list: *mut ACL,
    whole: PSECURITY_DESCRIPTOR,
}

impl Permissions {
    fn of(path: &[u16], kind: SE_OBJECT_TYPE) -> Result<Permissions, WIN32_ERROR> {
        assert_eq!(path.last(), Some(&0));
        let mut p = Permissions { list: null_mut(), whole: null_mut() };
        let (at, dacl) = (path.as_ptr(), DACL_SECURITY_INFORMATION);
        // SAFETY: the path ends in 0; places for the list and for what it is part of, which `Drop` frees.
        let e = unsafe {
            GetNamedSecurityInfoW(at, kind, dacl, null_mut(), null_mut(), &mut p.list, null_mut(), &mut p.whole)
        };
        if e == ERROR_SUCCESS { Ok(p) } else { Err(e) }
    }

    /// Whether they let `who` do all of `rights`, by an entry in its own name.
    fn allow(&self, who: PSID, rights: u32) -> bool {
        if self.list.is_null() {
            return true;
        }
        // SAFETY: a list the system gave us, alive as long as `whole`; an entry is read as one that allows only once its
        // head says it is one, and its SID starts in it and follows it.
        unsafe {
            (0..u32::from((*self.list).AceCount)).any(|i| {
                let mut entry: *mut c_void = null_mut();
                if GetAce(self.list, i, &mut entry) == 0 {
                    return false;
                }
                let a: *mut ACCESS_ALLOWED_ACE = entry.cast();
                // `ACCESS_ALLOWED_ACE_TYPE` is 0.
                (*a).Header.AceType == 0
                    && u32::from((*a).Header.AceFlags) & INHERIT_ONLY_ACE == 0
                    && (*a).Mask & rights == rights
                    && EqualSid((&raw mut (*a).SidStart).cast(), who) != 0
            })
        }
    }
}

impl Drop for Permissions {
    fn drop(&mut self) {
        // SAFETY: the system's allocation, freed once.
        unsafe { LocalFree(self.whole) };
    }
}

/// Grants `rights` on the thing at `path` to `who`, or takes away all it was granted there. Every other permission stays.
fn permit(path: &[u16], kind: SE_OBJECT_TYPE, who: PSID, mode: ACCESS_MODE, rights: u32) -> WIN32_ERROR {
    let old = match Permissions::of(path, kind) {
        Ok(p) => p,
        Err(e) => return e,
    };
    if old.list.is_null() {
        // A list of this entry alone would shut everyone else out.
        return ERROR_INVALID_ACL;
    }
    let entry = EXPLICIT_ACCESS_W {
        grfAccessPermissions: rights,
        grfAccessMode: mode,
        grfInheritance: NO_INHERITANCE,
        Trustee: TRUSTEE_W {
            pMultipleTrustee: null_mut(),
            MultipleTrusteeOperation: NO_MULTIPLE_TRUSTEE,
            TrusteeForm: TRUSTEE_IS_SID,
            TrusteeType: TRUSTEE_IS_UNKNOWN,
            ptstrName: who.cast(),
        },
    };
    let (at, dacl) = (path.as_ptr(), DACL_SECURITY_INFORMATION);
    let mut new: *mut ACL = null_mut();
    // SAFETY: the old list lives in `old`; the trustee's SID and the path, which ends in 0, outlive the calls; the new list
    // is the system's allocation, freed once.
    unsafe {
        let mut e = SetEntriesInAclW(1, &entry, old.list, &mut new);
        if e == ERROR_SUCCESS {
            e = SetNamedSecurityInfoW(at, kind, dacl, null_mut(), null_mut(), new, null());
            LocalFree(new.cast());
        }
        e
    }
}

/// The game's own token, with no privileges, and when `reduced` with every group but Everyone turned to one that can only
/// deny. Everyone stays: the known DLLs are open to it.
fn token(reduced: bool) -> Result<OwnedHandle, Error> {
    // SAFETY: each handle, once checked, is ours alone. `room` is aligned for the structure Windows writes in it, and lives
    // while `groups`, which points into it, is used; `everyone` has room for any SID.
    unsafe {
        let mut h: HANDLE = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY | TOKEN_DUPLICATE | TOKEN_ASSIGN_PRIMARY, &mut h) == 0 {
            return Err(unset("the game's token"));
        }
        let own = OwnedHandle::from_raw_handle(h);
        let mut deny: Vec<SID_AND_ATTRIBUTES> = Vec::new();
        let mut size = 0;
        GetTokenInformation(h, TokenGroups, null_mut(), 0, &mut size);
        let mut room = vec![0usize; (size as usize).div_ceil(size_of::<usize>()).max(1)];
        if reduced {
            if GetTokenInformation(h, TokenGroups, room.as_mut_ptr().cast(), size, &mut size) == 0 {
                return Err(unset("the player's groups"));
            }
            let mut everyone = [0usize; (SECURITY_MAX_SID_SIZE as usize).div_ceil(size_of::<usize>())];
            let mut n = size_of_val(&everyone) as u32;
            if CreateWellKnownSid(WinWorldSid, null_mut(), everyone.as_mut_ptr().cast(), &mut n) == 0 {
                return Err(unset("the group Everyone"));
            }
            let list: *const TOKEN_GROUPS = room.as_ptr().cast();
            let groups = std::slice::from_raw_parts((&raw const (*list).Groups).cast(), (*list).GroupCount as usize);
            // The integrity level is in the list too, and isn't a group.
            deny.extend(groups.iter().filter(|g: &&SID_AND_ATTRIBUTES| {
                g.Attributes & INTEGRITY == 0 && EqualSid(g.Sid, everyone.as_mut_ptr().cast()) == 0
            }));
        }
        let mut new: HANDLE = null_mut();
        let (n, none) = (deny.len() as u32, null());
        if CreateRestrictedToken(h, DISABLE_MAX_PRIVILEGE, n, deny.as_ptr(), 0, none, 0, null(), &mut new) == 0 {
            return Err(unset("the child's token"));
        }
        drop(own);
        Ok(OwnedHandle::from_raw_handle(new))
    }
}

/// A job that ends its process with the last handle to it, and holds it to `limits` when `limited`.
fn job(limits: &Limits, limited: bool) -> Result<OwnedHandle, Error> {
    // SAFETY: no name and no attributes; the handle, once checked, is ours alone. Each structure is the one its class
    // names, at its size.
    unsafe {
        let h = CreateJobObjectW(null(), null());
        if h.is_null() {
            return Err(unset("a job object"));
        }
        let job = OwnedHandle::from_raw_handle(h);
        let mut l = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        l.BasicLimitInformation.LimitFlags =
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION;
        if limited {
            l.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_ACTIVE_PROCESS | JOB_OBJECT_LIMIT_JOB_MEMORY;
            l.BasicLimitInformation.ActiveProcessLimit = 1;
            l.JobMemoryLimit = usize::try_from(limits.memory).unwrap_or(usize::MAX);
        }
        let size = size_of_val(&l) as u32;
        if SetInformationJobObject(h, JobObjectExtendedLimitInformation, (&raw const l).cast(), size) == 0 {
            return Err(unset("the job's limits"));
        }
        if limited {
            // No clipboard, no desktop, no windows, names or settings of others, no signing out.
            let r = JOBOBJECT_BASIC_UI_RESTRICTIONS {
                UIRestrictionsClass: JOB_OBJECT_UILIMIT_DESKTOP
                    | JOB_OBJECT_UILIMIT_DISPLAYSETTINGS
                    | JOB_OBJECT_UILIMIT_EXITWINDOWS
                    | JOB_OBJECT_UILIMIT_GLOBALATOMS
                    | JOB_OBJECT_UILIMIT_HANDLES
                    | JOB_OBJECT_UILIMIT_READCLIPBOARD
                    | JOB_OBJECT_UILIMIT_SYSTEMPARAMETERS
                    | JOB_OBJECT_UILIMIT_WRITECLIPBOARD,
            };
            let size = size_of_val(&r) as u32;
            if SetInformationJobObject(h, JobObjectBasicUIRestrictions, (&raw const r).cast(), size) == 0 {
                return Err(unset("the job's limits on the desktop"));
            }
        }
        let all = std::thread::available_parallelism().map_or(1, |n| n.get() as u32);
        if limited && limits.processors < all {
            let mut r = JOBOBJECT_CPU_RATE_CONTROL_INFORMATION {
                ControlFlags: JOB_OBJECT_CPU_RATE_CONTROL_ENABLE | JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP,
                ..Default::default()
            };
            // Hundredths of a percent of the whole machine.
            r.Anonymous.CpuRate = (limits.processors.max(1) * 10_000 / all).max(1);
            let size = size_of_val(&r) as u32;
            if SetInformationJobObject(h, JobObjectCpuRateControlInformation, (&raw const r).cast(), size) == 0 {
                return Err(unset("the job's share of the processor"));
            }
        }
        Ok(job)
    }
}

/// The memory a process has claimed, bytes: its own, and what it made to be shared.
fn claimed(process: &OwnedHandle) -> Option<u64> {
    // `VM_COUNTERS_EX2` (Windows 10 1607 and later): 14 numbers, the 12th `PrivateUsage`, the 14th `SharedCommitUsage`.
    let mut n = [0usize; 14];
    let size = size_of_val(&n) as u32;
    let (h, to) = (process.as_raw_handle(), n.as_mut_ptr().cast());
    // SAFETY: a process handle that lives, and room of the size it is told.
    let status = unsafe { NtQueryInformationProcess(h, ProcessVmCounters, to, size, null_mut()) };
    (status >= 0).then(|| n[11] as u64 + n[13] as u64)
}

/// Ends the child once it has claimed more than `most` bytes of memory, or that can't be told. Holds its container until it
/// has ended.
fn watch(process: Arc<OwnedHandle>, most: u64, container: Option<OwnedHandle>) -> io::Result<JoinHandle<()>> {
    std::thread::Builder::new().name("decoder watch".into()).spawn(move || {
        let h = process.as_raw_handle();
        // SAFETY: a process handle this thread keeps alive, with the right to wait for it and to end it.
        unsafe {
            while WaitForSingleObject(h, LOOK.as_millis() as u32) == WAIT_TIMEOUT {
                if claimed(&process).is_none_or(|n| n > most) {
                    TerminateProcess(h, 1);
                }
            }
        }
        drop(container);
    })
}

/// A pipe: our end, and the child's.
fn pipe() -> Result<(OwnedHandle, OwnedHandle), Error> {
    let (mut r, mut w): (HANDLE, HANDLE) = (null_mut(), null_mut());
    // SAFETY: two places for the handles, which are ours alone once checked.
    unsafe {
        if CreatePipe(&mut r, &mut w, null(), PIPE) == 0 {
            return Err(Error::Program(io::Error::last_os_error()));
        }
        Ok((OwnedHandle::from_raw_handle(r), OwnedHandle::from_raw_handle(w)))
    }
}

/// `CreateProcessAsUserW`'s attribute list, freed with it. What it points to must outlive it.
struct Attributes(Vec<usize>);

impl Attributes {
    fn new(n: u32) -> Result<Attributes, Error> {
        let mut size = 0;
        // SAFETY: the first call only says the size; the second gets that much, aligned as a pointer.
        unsafe {
            InitializeProcThreadAttributeList(null_mut(), n, 0, &mut size);
            let mut room = vec![0usize; size.div_ceil(size_of::<usize>()).max(1)];
            if InitializeProcThreadAttributeList(room.as_mut_ptr().cast(), n, 0, &mut size) == 0 {
                return Err(unset("the start's attributes"));
            }
            Ok(Attributes(room))
        }
    }

    fn list(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        self.0.as_mut_ptr().cast()
    }

    /// # Safety
    /// `value` must be what `which` takes, `size` bytes of it, and live as long as this.
    unsafe fn set(&mut self, which: u32, value: *const c_void, size: usize, what: &str) -> Result<(), Error> {
        // SAFETY: the list is initialised, with room for it; the value is as the caller promises.
        let ok = unsafe { UpdateProcThreadAttribute(self.list(), 0, which as usize, value, size, null_mut(), null()) };
        if ok == 0 { Err(unset(what)) } else { Ok(()) }
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: an initialised list, deleted once.
        unsafe { DeleteProcThreadAttributeList(self.list()) };
    }
}

/// The command line a program built with Microsoft's C runtime splits back into `program` and `args`.
fn command_line(program: &Path, args: &[OsString]) -> Vec<u16> {
    let mut line: Vec<u16> = Vec::new();
    for a in std::iter::once(program.as_os_str()).chain(args.iter().map(OsString::as_os_str)) {
        if !line.is_empty() {
            line.push(b' '.into());
        }
        line.push(b'"'.into());
        let mut slashes = 0;
        for c in a.encode_wide() {
            if c == u16::from(b'\\') {
                slashes += 1;
            } else {
                if c == u16::from(b'"') {
                    // Backslashes before a quote count double, and one more is for the quote.
                    line.extend(std::iter::repeat_n(u16::from(b'\\'), slashes + 1));
                }
                slashes = 0;
            }
            line.push(c);
        }
        line.extend(std::iter::repeat_n(u16::from(b'\\'), slashes));
        line.push(b'"'.into());
    }
    line.push(0);
    line
}

/// The child's whole environment: what Windows needs to start anything in a container, and nothing of the player's.
fn environment() -> Vec<u16> {
    let mut block = Vec::new();
    for name in ["LOCALAPPDATA", "SystemRoot", "TEMP", "TMP"] {
        if let Some(v) = std::env::var_os(name) {
            block.extend(OsStr::new(name).encode_wide().chain([u16::from(b'=')]).chain(v.encode_wide()).chain([0]));
        }
    }
    block.extend([0, 0]);
    block
}

pub fn start(program: &Path, args: &[OsString], input: File, limits: &Limits, layers: Layers) -> Result<Child, Error> {
    let (name, held) = if layers.walls && layers.own {
        let (name, h) = claim()?;
        (name, Some(h))
    } else {
        (CONTAINER.to_string(), None)
    };
    let container = if layers.walls {
        let c = Container::open(&name)?;
        if layers.sealed {
            seal(&c, &name)?;
        }
        admit(program)?;
        Some(c)
    } else {
        None
    };
    let token = token(layers.reduced)?;
    let job = job(limits, layers.limits)?;
    let (out, out_theirs) = pipe()?;
    let (err, err_theirs) = pipe()?;
    let theirs: [HANDLE; 3] = [input.as_raw_handle(), out_theirs.as_raw_handle(), err_theirs.as_raw_handle()];
    let jobs: [HANDLE; 1] = [job.as_raw_handle()];
    let caps = SECURITY_CAPABILITIES {
        AppContainerSid: container.as_ref().map_or(null_mut(), |c| c.0),
        Capabilities: null_mut(),
        CapabilityCount: 0,
        Reserved: 0,
    };
    let (opt_out, windowless) = (OPT_OUT, WINDOWLESS);
    let mut list = Attributes::new(5)?;
    // SAFETY: each value is of the kind its attribute takes, and declared above, so it outlives `list`.
    unsafe {
        let (h, n) = ((&raw const theirs).cast(), size_of_val(&theirs));
        list.set(PROC_THREAD_ATTRIBUTE_HANDLE_LIST, h, n, "the child's handles")?;
        list.set(PROC_THREAD_ATTRIBUTE_JOB_LIST, (&raw const jobs).cast(), size_of_val(&jobs), "the child's job")?;
        if container.is_some() {
            let (c, n) = ((&raw const caps).cast(), size_of_val(&caps));
            list.set(PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, c, n, "the container")?;
        }
        if container.is_some() && layers.lesser {
            let (o, n) = ((&raw const opt_out).cast(), size_of_val(&opt_out));
            list.set(PROC_THREAD_ATTRIBUTE_ALL_APPLICATION_PACKAGES_POLICY, o, n, "the container's lesser rights")?;
        }
        if layers.windowless {
            let (w, n) = ((&raw const windowless).cast(), size_of_val(&windowless));
            list.set(PROC_THREAD_ATTRIBUTE_MITIGATION_POLICY, w, n, "the end of its window calls")?;
        }
    }
    let mut start = STARTUPINFOEXW::default();
    start.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    start.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    [start.StartupInfo.hStdInput, start.StartupInfo.hStdOutput, start.StartupInfo.hStdError] = theirs;
    start.lpAttributeList = list.list();
    let (name, mut line, env) = (wide(program), command_line(program, args), environment());
    // Not the game's own folder, which the child would hold open.
    let folder = wide(std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\".into()));
    let mut made = PROCESS_INFORMATION::default();
    // SAFETY: strings that end in 0 (the environment in two), a command line it may write to, and structures that outlive
    // the call. The three handles are ours; they are inheritable only around it, and only by a child that lists them or one
    // another thread starts at this moment with every inheritable handle, which the standard library's does.
    let ok = unsafe {
        for h in theirs {
            SetHandleInformation(h, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT);
        }
        let ok = CreateProcessAsUserW(
            token.as_raw_handle(),
            name.as_ptr(),
            line.as_mut_ptr(),
            null(),
            null(),
            1,
            EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT | CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS,
            env.as_ptr().cast(),
            folder.as_ptr(),
            (&raw const start).cast(),
            &mut made,
        );
        let failed = io::Error::last_os_error();
        for h in theirs {
            SetHandleInformation(h, HANDLE_FLAG_INHERIT, 0);
        }
        if ok == 0 { Err(Error::Program(failed)) } else { Ok(()) }
    };
    ok?;
    // SAFETY: two handles the call gave us, ours alone.
    let process = unsafe {
        drop(OwnedHandle::from_raw_handle(made.hThread));
        OwnedHandle::from_raw_handle(made.hProcess)
    };
    let process = Arc::new(process);
    let most = if layers.limits { limits.memory } else { u64::MAX };
    // If it can't be, the job goes, and the child with it.
    let watch = watch(process.clone(), most, held)
        .map_err(|e| Error::NoSandbox(format!("the child's memory can't be watched: {e}")))?;
    let running = Running { process, id: made.dwProcessId, _job: job, watch: Some(watch) };
    Ok(Child { stdout: Some(File::from(out)), stderr: Some(File::from(err)), running })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_come_through_as_they_were() {
        let line = |a: &[&str]| {
            let args: Vec<OsString> = a.iter().map(OsString::from).collect();
            let l = command_line(Path::new("x.exe"), &args);
            String::from_utf16(&l[..l.len() - 1]).unwrap()
        };
        assert_eq!(line(&["a b", ""]), r#""x.exe" "a b" """#);
        assert_eq!(line(&[r#"say "hi""#]), r#""x.exe" "say \"hi\"""#);
        assert_eq!(line(&[r"c:\a b\"]), r#""x.exe" "c:\a b\\""#);
        assert_eq!(line(&[r#"\\"x"#]), r#""x.exe" "\\\\\"x""#);
    }
}
