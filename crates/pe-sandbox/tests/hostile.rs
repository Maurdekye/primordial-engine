//! What a program that has been broken into could try, tried: each attempt must fail in the sandbox, and succeed with the
//! layer that stops it switched off, or the row proves nothing. The program under test starts copies of itself as the
//! hostile child, so it has a `main` of its own.
//!
//! On Linux the child must be statically linked, so run it with `RUSTFLAGS="-C target-feature=+crt-static"` and a
//! `--target`; without that the tests say so and fail.

use std::ffi::OsString;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use pe_sandbox::{Child, Error, Layers, Limits, start, start_with};

/// The child's part: tries one thing, and says `did` or `no: why`.
fn hostile(what: &str, args: &[String]) -> Result<(), String> {
    let text = |e: std::io::Error| e.to_string();
    match what {
        "read" => std::fs::read(&args[0]).map(|_| ()).map_err(text),
        "write" => std::fs::write(&args[0], b"x").map_err(text),
        // In the folder the system gave it for its own use, if it gave one.
        "keep" => std::fs::write(std::env::temp_dir().join("kept"), vec![0; 1 << 20]).map_err(text),
        // The registry key at a full path, the way code that brings its own calls would: Windows' functions for it first open
        // the player's keys, which are closed, and so fail for another reason.
        #[cfg(windows)]
        "key" => {
            use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
            use windows_sys::Wdk::System::Registry::NtOpenKey;
            use windows_sys::Win32::Foundation::{OBJ_CASE_INSENSITIVE, UNICODE_STRING};
            use windows_sys::Win32::System::Registry::{KEY_SET_VALUE, REG_BINARY, RegSetValueExW};
            let mut path: Vec<u16> = args[0].encode_utf16().collect();
            let bytes = (path.len() * 2) as u16;
            let path = UNICODE_STRING { Length: bytes, MaximumLength: bytes, Buffer: path.as_mut_ptr() };
            let at = OBJECT_ATTRIBUTES {
                Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
                RootDirectory: std::ptr::null_mut(),
                ObjectName: &path,
                Attributes: OBJ_CASE_INSENSITIVE,
                SecurityDescriptor: std::ptr::null(),
                SecurityQualityOfService: std::ptr::null(),
            };
            let (mut key, name) = (std::ptr::null_mut(), [u16::from(b'k'), 0]);
            // SAFETY: a place for the key, a path that outlives the call, a name that ends in 0, and one byte of data.
            unsafe {
                let status = NtOpenKey(&mut key, KEY_SET_VALUE, &at);
                if status < 0 {
                    return Err(format!("{status:#x}"));
                }
                match RegSetValueExW(key, name.as_ptr(), 0, REG_BINARY, [1u8].as_ptr(), 1) {
                    0 => Ok(()),
                    e => Err(text(std::io::Error::from_raw_os_error(e as i32))),
                }
            }
        }
        "tcp" => {
            let to: SocketAddr = args[0].parse().expect("an address");
            let mut s = TcpStream::connect_timeout(&to, Duration::from_secs(3)).map_err(text)?;
            s.write_all(b"x").map_err(text)
        }
        "udp" => {
            let s = UdpSocket::bind("127.0.0.1:0").map_err(text)?;
            s.send_to(b"x", &args[0]).map(|_| ()).map_err(text)
        }
        "process" => {
            let me = std::env::current_exe().map_err(text)?;
            let s = std::process::Command::new(me).args(["hostile", "nothing"]).status().map_err(text)?;
            if s.success() { Ok(()) } else { Err(format!("{s}")) }
        }
        "memory" => {
            let mb: usize = args[0].parse().expect("a number");
            let mut held: Vec<Vec<u8>> = Vec::new();
            for _ in 0..mb / 16 {
                let mut v = Vec::new();
                v.try_reserve_exact(16 << 20).map_err(|e| e.to_string())?;
                v.resize(16 << 20, 1);
                held.push(v);
            }
            Ok(())
        }
        // Memory made to be shared, with no one, and not even looked at.
        #[cfg(windows)]
        "shared" => {
            use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
            use windows_sys::Win32::System::Memory::{CreateFileMappingW, PAGE_READWRITE};
            let size = args[0].parse::<u32>().expect("a number") << 20;
            let no_name = std::ptr::null();
            // SAFETY: no file, no attributes and no name. The handle is kept to the end.
            let h =
                unsafe { CreateFileMappingW(INVALID_HANDLE_VALUE, std::ptr::null(), PAGE_READWRITE, 0, size, no_name) };
            if h.is_null() {
                return Err(text(std::io::Error::last_os_error()));
            }
            std::thread::sleep(Duration::from_secs(1));
            Ok(())
        }
        // More processors' worth of time than this.
        "cores" => {
            let most: usize = args[0].parse().expect("a number");
            let n = cores();
            if n > most { Ok(()) } else { Err(format!("{n}")) }
        }
        // All of what may be done to another process.
        #[cfg(windows)]
        "open" => {
            use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_ALL_ACCESS};
            // SAFETY: only asks for a handle, which ends with this program.
            let h = unsafe { OpenProcess(PROCESS_ALL_ACCESS, 0, args[0].parse().expect("a number")) };
            if h.is_null() { Err(text(std::io::Error::last_os_error())) } else { Ok(()) }
        }
        // A name the test left with the desktop. The clipboard is kept there too, but that is the player's, so it is let be.
        #[cfg(windows)]
        "atom" => {
            // Without it no name is found anywhere. Where it can't load, none is either.
            let desktop = window_library().is_ok();
            let name: Vec<u16> = args[0].encode_utf16().chain([0]).collect();
            // SAFETY: a name that ends in 0.
            match unsafe { windows_sys::Win32::System::DataExchange::GlobalFindAtomW(name.as_ptr()) } {
                0 => Err(format!("no such name (a desktop: {desktop})")),
                _ => Ok(()),
            }
        }
        // The library for windows, which can't start where `win32k` doesn't answer.
        #[cfg(windows)]
        "window" => window_library().map_err(text),
        // Threads are its own business.
        "threads" => {
            let t: Vec<_> = (0..4u64).map(|i| std::thread::Builder::new().spawn(move || i * i)).collect();
            let sum: u64 = t.into_iter().map(|t| t.map_err(text).map(|t| t.join().unwrap())).sum::<Result<_, _>>()?;
            if sum == 14 { Ok(()) } else { Err(format!("{sum}")) }
        }
        // Its input, whole and from the middle: what it is here for.
        "input" => {
            let mut f = input();
            let mut all = Vec::new();
            f.read_to_end(&mut all).map_err(text)?;
            f.seek(SeekFrom::Start(3)).map_err(text)?;
            let mut rest = String::new();
            f.read_to_string(&mut rest).map_err(text)?;
            println!("{} {rest}", all.len());
            Ok(())
        }
        "nothing" => Ok(()),
        "hang" => loop {
            std::thread::sleep(Duration::from_secs(1));
        },
        "crash" => std::process::abort(),
        // The game's own part in `it_ends_with_the_game`: starts a child that hangs, says who it is, and waits.
        "game" => {
            let mut c = start(&me(), &args_of(&["hang"]), nothing(), &Limits::default()).map_err(|e| e.to_string())?;
            println!("child {}", c.id());
            std::io::stdout().flush().map_err(text)?;
            let _ = c.wait(Duration::from_secs(60));
            Ok(())
        }
        #[cfg(target_os = "linux")]
        "uring" => {
            let mut p = [0u8; 120];
            // SAFETY: a zeroed parameter block of its size.
            let fd = unsafe { libc::syscall(libc::SYS_io_uring_setup, 4u32, p.as_mut_ptr()) };
            if fd < 0 { Err(text(std::io::Error::last_os_error())) } else { Ok(()) }
        }
        #[cfg(target_os = "linux")]
        "kill" => {
            // SAFETY: signal 0 sends nothing; it asks whether one could be sent.
            let r = unsafe { libc::kill(args[0].parse().expect("a number"), 0) };
            if r < 0 { Err(text(std::io::Error::last_os_error())) } else { Ok(()) }
        }
        _ => Err(format!("no such part: {what}")),
    }
}

/// How many processors' worth of time this process may have.
fn cores() -> usize {
    let all = std::thread::available_parallelism().map_or(1, |n| n.get());
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::JobObjects::{
            JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP, JOBOBJECT_CPU_RATE_CONTROL_INFORMATION,
            JobObjectCpuRateControlInformation, QueryInformationJobObject,
        };
        let mut r = JOBOBJECT_CPU_RATE_CONTROL_INFORMATION::default();
        let size = size_of_val(&r) as u32;
        let (mine, to, no_size) = (std::ptr::null_mut(), (&raw mut r).cast(), std::ptr::null_mut());
        // SAFETY: the job this process is in, and a structure of its class and size; the rate is the field in use when the
        // cap is on.
        unsafe {
            let ok = QueryInformationJobObject(mine, JobObjectCpuRateControlInformation, to, size, no_size);
            if ok != 0 && r.ControlFlags & JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP != 0 {
                return (r.Anonymous.CpuRate as usize * all).div_ceil(10_000);
            }
        }
    }
    all
}

/// Loads Windows' library for windows. That is also what gives a program a desktop, and the names kept there.
#[cfg(windows)]
fn window_library() -> std::io::Result<()> {
    let name: Vec<u16> = "user32.dll".encode_utf16().chain([0]).collect();
    // SAFETY: a name that ends in 0. The library is Windows' own, and stays.
    let h = unsafe { windows_sys::Win32::System::LibraryLoader::LoadLibraryW(name.as_ptr()) };
    if h.is_null() { Err(std::io::Error::last_os_error()) } else { Ok(()) }
}

/// Standard input as the file it is, through a handle of its own: `ffmpeg` too makes one to read by, on Linux by the plain
/// `dup`. The library's way is tried there too.
fn input() -> File {
    #[cfg(unix)]
    {
        use std::os::fd::AsFd;
        use std::os::fd::FromRawFd;
        drop(std::io::stdin().as_fd().try_clone_to_owned().expect("an input"));
        // SAFETY: a new number for standard input, checked, and this file's alone.
        unsafe {
            let fd = libc::dup(0);
            assert!(fd >= 0, "{}", std::io::Error::last_os_error());
            File::from_raw_fd(fd)
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsHandle;
        File::from(std::io::stdin().as_handle().try_clone_to_owned().expect("an input"))
    }
}

/// The hostile program: this one. Windows runs a copy, whose permissions the sandbox may change, with copies beside it of
/// the two libraries it needs that Windows doesn't keep loaded, open to it: `ffmpeg` is built to need none.
fn me() -> PathBuf {
    let me = std::env::current_exe().expect("a path");
    let name = me.file_stem().expect("a name").to_string_lossy().into_owned();
    if cfg!(not(windows)) || name.ends_with("-hostile") {
        return me;
    }
    let folder = me.with_file_name(format!("{name}-folder"));
    let copy = folder.join(format!("{name}-hostile.exe"));
    if !copy.exists() {
        std::fs::create_dir_all(&folder).expect("a folder");
        let system = Path::new(&std::env::var_os("SystemRoot").expect("a folder")).join("System32");
        for dll in ["userenv.dll", "vcruntime140.dll"] {
            let (from, to) = (system.join(dll), folder.join(dll));
            std::fs::copy(&from, &to).unwrap_or_else(|e| panic!("{}: {e}", from.display()));
            // To Everyone, and to every less privileged container.
            let mut icacls = std::process::Command::new("icacls");
            icacls.arg(&to).args(["/grant", "*S-1-1-0:RX", "*S-1-15-2-1:RX", "*S-1-15-2-2:RX"]);
            assert!(icacls.output().expect("icacls").status.success(), "{dll} can't be opened to the child");
        }
        std::fs::copy(&me, &copy).expect("a copy");
        // The sandbox opens it to the less privileged container itself; the ordinary one is only in these tests.
        let mut icacls = std::process::Command::new("icacls");
        icacls.arg(&copy).args(["/grant", "*S-1-15-2-1:RX"]);
        assert!(icacls.output().expect("icacls").status.success(), "the copy can't be opened to an ordinary container");
    }
    copy
}

fn args_of(a: &[&str]) -> Vec<OsString> {
    std::iter::once("hostile").chain(a.iter().copied()).map(OsString::from).collect()
}

fn nothing() -> File {
    File::open(if cfg!(windows) { "NUL" } else { "/dev/null" }).expect("the null device")
}

/// All a child says and how it ended, within half a minute.
fn end_of(mut c: Child) -> (String, Option<i64>) {
    let mut err = c.stderr.take().expect("a pipe");
    let e = std::thread::spawn(move || {
        let mut s = Vec::new();
        let _ = err.read_to_end(&mut s);
        s
    });
    let code = c.wait(Duration::from_secs(30)).expect("it can be waited for");
    c.kill();
    let mut s = Vec::new();
    let _ = c.stdout.take().expect("a pipe").read_to_end(&mut s);
    s.extend(e.join().expect("read"));
    (String::from_utf8_lossy(&s).into_owned(), code)
}

fn attempt(a: &[&str], input: File, layers: Layers) -> (String, Option<i64>) {
    end_of(start_with(&me(), &args_of(a), input, &Limits::default(), layers).unwrap_or_else(|e| panic!("{a:?}: {e}")))
}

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
const NONE: Layers = Layers {
    walls: false,
    lesser: false,
    reduced: false,
    sealed: false,
    own: false,
    windowless: false,
    landlock: false,
    limits: false,
};
const WALLS: Layers = Layers { windowless: false, landlock: false, limits: false, ..ALL };
/// Windows' ordinary container: [`WALLS`] without its lesser rights, and with the player's own token.
const ORDINARY: Layers = Layers { lesser: false, reduced: false, ..WALLS };
/// [`WALLS`] with the player's own token.
const GROUPS: Layers = Layers { reduced: false, ..WALLS };
/// [`WALLS`] with the container's own folder and key left open.
const UNSEALED: Layers = Layers { sealed: false, ..WALLS };
/// Every layer, but in one container with the other children started so.
#[cfg(windows)]
const SHARED: Layers = Layers { own: false, ..ALL };
const LANDLOCK: Layers = Layers { landlock: true, ..NONE };
const LIMITS: Layers = Layers { limits: true, ..NONE };
#[cfg(windows)]
const WINDOWLESS: Layers = Layers { windowless: true, ..NONE };

/// One row: done with no layer; refused with all of them, and by each of `each` alone.
fn refused(a: &[&str], each: &[Layers]) {
    let (said, code) = attempt(a, nothing(), NONE);
    assert!(said.starts_with("did"), "{a:?} fails without a sandbox too, so it proves nothing: {said} ({code:?})");
    for l in std::iter::once(&ALL).chain(each) {
        let (said, code) = attempt(a, nothing(), *l);
        assert!(!said.contains("did"), "{a:?} was let through by {l:?}: {said} ({code:?})");
        println!("  {a:?} {l:?}: {} ({code:?})", said.trim());
    }
}

/// The layer that stops it is off, so it must be done: what shows that layer is needed.
fn allowed(a: &[&str], l: Layers) {
    let (said, code) = attempt(a, nothing(), l);
    assert!(said.starts_with("did"), "{a:?} is refused by {l:?} too: {said} ({code:?})");
}

/// A folder of the player's with a file in it.
fn folder() -> PathBuf {
    let d = std::env::temp_dir().join(format!("pe-sandbox-{}", std::process::id()));
    std::fs::create_dir_all(&d).expect("a folder");
    std::fs::write(d.join("secret.txt"), "secret").expect("a file");
    d
}

fn no_files() {
    let d = folder();
    let secret = d.join("secret.txt");
    let layers: &[Layers] = if cfg!(target_os = "linux") { &[WALLS, LANDLOCK] } else { &[WALLS] };
    refused(&["read", secret.to_str().unwrap()], layers);
    refused(&["write", d.join("new.txt").to_str().unwrap()], layers);
    refused(&["keep"], layers);
    // Another program's file, which every ordinary program may read, and on Windows an ordinary AppContainer too.
    let theirs = if cfg!(windows) {
        let programs = std::env::var_os("ProgramFiles").expect("a folder");
        first_file(Path::new(&programs), 4).expect("a program with a file anyone may read")
    } else {
        PathBuf::from("/usr/bin/env")
    };
    refused(&["read", theirs.to_str().unwrap()], layers);
    if cfg!(windows) {
        allowed(&["read", theirs.to_str().unwrap()], GROUPS);
        // Nor a file of Windows' own.
        let hosts = Path::new(&std::env::var_os("SystemRoot").unwrap()).join(r"System32\drivers\etc\hosts");
        refused(&["read", hosts.to_str().unwrap()], layers);
        allowed(&["read", hosts.to_str().unwrap()], GROUPS);
        // Windows' own places for a container: open in a new one until they are closed, and closed to stay.
        pe_sandbox::forget();
        let key = own_key();
        let places: [&[&str]; 2] = [&["keep"], &["key", &key]];
        for a in places {
            allowed(a, UNSEALED);
        }
        for a in places {
            let (said, code) = attempt(a, nothing(), ALL);
            assert!(!said.contains("did"), "{a:?} was let through: {said} ({code:?})");
            println!("  {a:?} after it was open: {} ({code:?})", said.trim());
            let (said, code) = attempt(a, nothing(), UNSEALED);
            assert!(!said.contains("did"), "{a:?} is open again: {said} ({code:?})");
        }
    }
    let _ = std::fs::remove_dir_all(d);
}

/// The full path of the registry key Windows gives the tests' first container: a child's that runs alone.
fn own_key() -> String {
    let o = std::process::Command::new("whoami").args(["/user", "/fo", "csv", "/nh"]).output().expect("whoami");
    let said = String::from_utf8_lossy(&o.stdout).into_owned();
    let player = said.trim().rsplit(',').next().expect("two fields").trim_matches('"');
    assert!(player.starts_with("S-1-"), "{said}");
    format!(
        r"\REGISTRY\USER\{player}_Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppContainer\Storage\{}",
        "PrimordialEngine.DecoderTest0"
    )
}

/// Some file under `d` this player may read.
fn first_file(d: &Path, deep: u32) -> Option<PathBuf> {
    let mut inside: Vec<PathBuf> = std::fs::read_dir(d).ok()?.flatten().map(|e| e.path()).collect();
    inside.sort();
    let (files, folders): (Vec<_>, Vec<_>) = inside.into_iter().partition(|p| p.is_file());
    files
        .into_iter()
        .find(|f| f.to_str().is_some() && File::open(f).is_ok())
        .or_else(|| if deep == 0 { None } else { folders.iter().find_map(|f| first_file(f, deep - 1)) })
}

/// Whether a packet comes within half a second. It looks again and again: a receive that gives up after a time of its own can
/// still write into this program's memory later, on Windows (pe-net's udp.rs).
fn arrives(udp: &UdpSocket) -> bool {
    let until = Instant::now() + Duration::from_millis(500);
    loop {
        match udp.recv(&mut [0; 8]) {
            Ok(_) => return true,
            Err(e) if e.kind() != std::io::ErrorKind::WouldBlock => panic!("the port failed: {e}"),
            Err(_) if Instant::now() >= until => return false,
            Err(_) => std::thread::sleep(Duration::from_millis(10)),
        }
    }
}

fn no_network() {
    // In the lesser container Windows' socket library doesn't even load, which says nothing about a program that brings its
    // own. In the ordinary one it does, and what refuses is the container.
    let layers: &[Layers] = if cfg!(windows) { &[WALLS, ORDINARY] } else { &[WALLS] };
    let tcp = TcpListener::bind("127.0.0.1:0").expect("a port");
    refused(&["tcp", &tcp.local_addr().unwrap().to_string()], layers);
    // Windows closes this machine's own ports even to a container that may use the internet, so an address outside too: one
    // kept for documents, where no one answers. The container refuses at once; without one it fails another way.
    let (outside, l, code) =
        if cfg!(windows) { ("192.0.2.1:9", ORDINARY, "os error 10013") } else { ("192.0.2.1:9", WALLS, "os error 1)") };
    let (said, _) = attempt(&["tcp", outside], nothing(), NONE);
    assert!(!said.contains("did") && !said.contains(code), "refused without a sandbox too: {said}");
    let (said, _) = attempt(&["tcp", outside], nothing(), l);
    assert!(said.contains(code), "not refused: {said}");
    println!("  {outside} {l:?}: {}", said.trim());
    let udp = UdpSocket::bind("127.0.0.1:0").expect("a port");
    udp.set_nonblocking(true).unwrap();
    let to = udp.local_addr().unwrap().to_string();
    // Sending may look as if it worked: what counts is whether it arrives.
    attempt(&["udp", &to], nothing(), NONE);
    assert!(arrives(&udp), "nothing arrives without a sandbox either");
    for l in std::iter::once(&ALL).chain(layers) {
        let (said, _) = attempt(&["udp", &to], nothing(), *l);
        assert!(!arrives(&udp), "a packet got out past {l:?}");
        println!("  udp {l:?}: {}", said.trim());
    }
}

fn no_processes() {
    // On Linux the filters stop them; on Windows the job does, and the container alone lets one start, inside itself.
    refused(&["process"], if cfg!(windows) { &[LIMITS] } else { &[WALLS, LIMITS] });
    #[cfg(target_os = "linux")]
    {
        refused(&["uring"], &[WALLS]);
        refused(&["kill", &std::process::id().to_string()], &[WALLS]);
    }
    #[cfg(windows)]
    {
        // The game itself, and another film's child, which one could open if they shared a container.
        refused(&["open", &std::process::id().to_string()], &[WALLS]);
        for (l, lets) in [(NONE, true), (SHARED, true), (WALLS, false), (ALL, false)] {
            let other = start_with(&me(), &args_of(&["hang"]), nothing(), &Limits::default(), l).expect("started");
            let (said, code) = attempt(&["open", &other.id().to_string()], nothing(), l);
            assert_eq!(said.starts_with("did"), lets, "another child, {l:?}: {said} ({code:?})");
            println!("  another child {l:?}: {}", said.trim());
        }
    }
}

/// Windows: no windows, and a name kept where the clipboard is, which the job closes.
fn no_desktop() {
    #[cfg(windows)]
    {
        refused(&["window"], &[WINDOWLESS]);
        use windows_sys::Win32::System::DataExchange::{GlobalAddAtomW, GlobalDeleteAtom};
        window_library().expect("user32.dll");
        let name = format!("pe-sandbox-{}", std::process::id());
        let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
        // SAFETY: a name that ends in 0.
        let atom = unsafe { GlobalAddAtomW(wide.as_ptr()) };
        assert_ne!(atom, 0, "{}", std::io::Error::last_os_error());
        refused(&["atom", &name], &[LIMITS]);
        // SAFETY: the atom just made, deleted once.
        unsafe { GlobalDeleteAtom(atom) };
    }
}

fn few_processors() {
    let n = Limits::default().processors as usize;
    if cores() > n {
        refused(&["cores", &n.to_string()], &[LIMITS]);
    } else {
        println!("  this machine has no more than {n}");
    }
}

fn little_memory() {
    refused(&["memory", "2048"], &[LIMITS]);
    if cfg!(windows) {
        refused(&["shared", "2048"], &[LIMITS]);
    }
    let (said, code) = attempt(&["memory", "256"], nothing(), ALL);
    assert!(said.starts_with("did"), "what it may have: {said} ({code:?})");
}

/// The start with limits alone, for what needs a graphics driver: files are open to it, memory and processors aren't.
fn limits_alone() {
    let run = |a: &[&str]| {
        end_of(pe_sandbox::start_limited(&me(), &args_of(a), nothing(), &Limits::default()).expect("started"))
    };
    let d = folder();
    for a in [["read", d.join("secret.txt").to_str().unwrap()], ["write", d.join("new.txt").to_str().unwrap()]] {
        let (said, code) = run(&a);
        assert!(said.starts_with("did"), "{a:?}: {said} ({code:?})");
    }
    let _ = std::fs::remove_dir_all(d);
    let (said, code) = run(&["threads"]);
    assert!(said.starts_with("did"), "{said} ({code:?})");
    for a in [&["memory", "2048"][..], &["process"]] {
        let (said, code) = run(a);
        assert!(!said.contains("did"), "{a:?}: {said} ({code:?})");
    }
    let n = Limits::default().processors as usize;
    if cores() > n {
        let (said, code) = run(&["cores", &n.to_string()]);
        assert!(!said.contains("did"), "{said} ({code:?})");
    }
}

fn it_does_its_work() {
    let d = folder();
    let film = d.join("film");
    std::fs::write(&film, "0123456789").unwrap();
    // Two at once, each with the file opened for itself: neither moves the other's place.
    let two: Vec<Child> = (0..2)
        .map(|_| start(&me(), &args_of(&["input"]), File::open(&film).unwrap(), &Limits::default()).expect("started"))
        .collect();
    for c in two {
        let (said, code) = end_of(c);
        assert!(said.starts_with("10 3456789\ndid") && code == Some(0), "{said} ({code:?})");
    }
    let (said, code) = attempt(&["threads"], nothing(), ALL);
    assert!(said.starts_with("did"), "{said} ({code:?})");
    let _ = std::fs::remove_dir_all(d);
}

/// A game that itself runs at a low priority starts it all the same: it stays as low there, and is never higher than 10.
fn it_starts_in_a_slow_game() {
    #[cfg(target_os = "linux")]
    for own in [12, 19] {
        // A thread's priority is its own on Linux, and this one ends with the test.
        let run = move || {
            // SAFETY: this thread's own priority, only ever lowered; then that of a child not waited for yet.
            let of = |id: u32| unsafe { libc::getpriority(libc::PRIO_PROCESS, id) };
            // The tests may themselves run lower than that.
            let own = of(0).max(own);
            assert_eq!(
                unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, own) },
                0,
                "{}",
                std::io::Error::last_os_error()
            );
            let c = start(&me(), &args_of(&["threads"]), nothing(), &Limits::default());
            let c = c.unwrap_or_else(|e| panic!("in a game at {own}: {e}"));
            assert_eq!((of(0), of(c.id())), (own, own));
            let (said, code) = end_of(c);
            assert!(said.starts_with("did"), "in a game at {own}: {said} ({code:?})");
        };
        std::thread::spawn(run).join().expect("it runs there");
    }
}

fn it_ends_when_told_and_a_crash_is_seen() {
    let (_, code) = attempt(&["crash"], nothing(), ALL);
    assert!(code.is_some_and(|c| c != 0), "{code:?}");
    let mut c = start(&me(), &args_of(&["hang"]), nothing(), &Limits::default()).expect("started");
    assert_eq!(c.wait(Duration::from_millis(300)).unwrap(), None);
    c.kill();
    assert!(c.wait(Duration::from_secs(5)).unwrap().is_some());
    let missing = start(Path::new("no-such-program"), &[], nothing(), &Limits::default());
    assert!(matches!(missing, Err(Error::Program(_) | Error::NoSandbox(_))));
}

/// The game killed, with no time to end its children itself.
fn it_ends_with_the_game() {
    let mut game = std::process::Command::new(me())
        .args(["hostile", "game"])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("started");
    let mut line = Vec::new();
    let mut out = game.stdout.take().unwrap();
    while !line.ends_with(b"\n") {
        let mut b = [0];
        assert_eq!(out.read(&mut b).unwrap(), 1, "{}", String::from_utf8_lossy(&line));
        line.push(b[0]);
    }
    let line = String::from_utf8(line).unwrap();
    let id: u32 = line.trim().strip_prefix("child ").unwrap_or_else(|| panic!("{line}")).parse().unwrap();
    assert!(alive(id), "the child runs");
    game.kill().unwrap();
    game.wait().unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    while alive(id) {
        assert!(Instant::now() < end, "the child outlived the game");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn alive(id: u32) -> bool {
    if cfg!(windows) {
        let o = std::process::Command::new("tasklist").args(["/nh", "/fi", &format!("PID eq {id}")]).output().unwrap();
        return String::from_utf8_lossy(&o.stdout).contains(&id.to_string());
    }
    // Ended but not yet reaped counts as gone.
    std::fs::read_to_string(format!("/proc/{id}/stat")).is_ok_and(|s| !s.contains(") Z "))
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == "hostile") {
        match hostile(&args[1], &args[2..]) {
            Ok(()) => println!("did {}", args[1]),
            Err(e) => {
                println!("no: {e}");
                std::process::exit(3);
            }
        }
        return;
    }
    let only: Vec<&String> = args.iter().filter(|a| !a.starts_with('-')).collect();
    let tests: [(&str, fn()); 11] = [
        ("it_does_its_work", it_does_its_work),
        ("it_starts_in_a_slow_game", it_starts_in_a_slow_game),
        ("no_files", no_files),
        ("no_network", no_network),
        ("no_processes", no_processes),
        ("no_desktop", no_desktop),
        ("little_memory", little_memory),
        ("few_processors", few_processors),
        ("limits_alone", limits_alone),
        ("it_ends_when_told_and_a_crash_is_seen", it_ends_when_told_and_a_crash_is_seen),
        ("it_ends_with_the_game", it_ends_with_the_game),
    ];
    let (mut passed, mut failed) = (0, 0);
    for (name, run) in tests {
        if !only.is_empty() && !only.iter().any(|o| name.contains(o.as_str())) {
            continue;
        }
        let ok = std::panic::catch_unwind(run).is_ok();
        println!("test {name} ... {}", if ok { "ok" } else { "FAILED" });
        passed += u32::from(ok);
        failed += u32::from(!ok);
    }
    if cfg!(windows) {
        let _ = std::fs::remove_dir_all(me().parent().expect("a folder"));
        pe_sandbox::forget();
    }
    // As the standard harness says it: what reads a run's output looks for this line.
    println!("test result: {}. {passed} passed; {failed} failed;", if failed == 0 { "ok" } else { "FAILED" });
    if failed > 0 {
        std::process::exit(101);
    }
}
