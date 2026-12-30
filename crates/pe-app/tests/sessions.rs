//! In-game sessions from outside the process (app.md 4.1; design d3, test 4): the pe-app binary, headless, does `new`
//! 20 times and then a join by address it cancels (or leaves, when the opener let it in first), all through its
//! console. Watched from outside: its OS thread count comes back
//! to what it was after the first session, no swap used D8's fallback port, no child process is left, and a typed
//! `quit` ends it with exit code 0.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// pe-app, headless, opening a session of its own on `port`, its output in `console.txt`.
struct Run {
    child: Child,
    dir: PathBuf,
}

impl Run {
    fn open(name: &str, port: u16) -> Run {
        Run::open_with(name, port, &[])
    }

    /// [`Run::open`] with these arguments too.
    fn open_with(name: &str, port: u16, extra: &[&str]) -> Run {
        let dir = std::env::temp_dir().join(format!("pe-app-sessions-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a test folder");
        Run::start_in(dir, port, extra)
    }

    /// The same player's next game, its identity kept, after this one ended.
    fn again(mut self, port: u16) -> Run {
        Run::start_in(std::mem::take(&mut self.dir), port, &[])
    }

    fn start_in(dir: PathBuf, port: u16, extra: &[&str]) -> Run {
        let console = std::fs::File::create(dir.join("console.txt")).expect("console");
        let child = Command::new(env!("CARGO_BIN_EXE_pe-app"))
            .args(["--headless", "--open", "--listen", &format!("127.0.0.1:{port}"), "--identity"])
            .arg(dir.join("id.seed"))
            .args(extra)
            // No script builds: they'd need the toolchain.
            .env_remove("CARGO")
            .stdin(Stdio::piped())
            .stdout(Stdio::from(console.try_clone().expect("console")))
            .stderr(Stdio::from(console))
            .spawn()
            .expect("pe-app starts");
        let run = Run { child, dir };
        run.wait_for("session 1: open", Duration::from_secs(120));
        // The console takes `new`, `join` and `cancel` only once the session manager runs, after session 1 opens; a
        // line typed between the two is refused ("waits for the first session to start"). The banner comes after.
        run.wait_for("headless: running until", Duration::from_secs(60));
        run
    }

    /// What it printed so far, fit for a public log ([`redacted`]).
    fn console(&self) -> String {
        let said = std::fs::read_to_string(self.dir.join("console.txt")).unwrap_or_default();
        redacted(&said, &self.dir)
    }

    fn wait_for(&self, what: &str, within: Duration) {
        let end = Instant::now() + within;
        while !self.console().contains(what) {
            assert!(Instant::now() < end, "no {what:?} within {within:?}; console:\n{}", self.console());
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn type_line(&mut self, line: &str) {
        let stdin = self.child.stdin.as_mut().expect("piped");
        writeln!(stdin, "{line}").expect("typed");
        stdin.flush().expect("typed");
    }

    fn wait_exit(&mut self, within: Duration) -> Option<i32> {
        let end = Instant::now() + within;
        loop {
            if let Some(status) = self.child.try_wait().expect("try_wait") {
                return status.code();
            }
            assert!(Instant::now() < end, "still running after {within:?}; console:\n{}", self.console());
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        // Its next game's, if there is one ([`Run::again`]).
        if !self.dir.as_os_str().is_empty() {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

/// `said` without what names the machine it ran on: the test's folder `dir`, the temporary folder, the source tree, and
/// every address but a loopback one. A failing row prints its consoles, and a hosted run's log is public.
fn redacted(said: &str, dir: &std::path::Path) -> String {
    let mut out = said.replace(&dir.display().to_string(), "<test folder>");
    let temp = std::env::temp_dir();
    let sources = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).expect("the workspace");
    for (path, name) in [(sources, "<sources>"), (temp.as_path(), "<temp>")] {
        let path = path.display().to_string();
        let path = path.trim_end_matches(['/', '\\']);
        if !path.is_empty() {
            out = out.replace(path, name);
        }
    }
    let splits = |c: char| c.is_whitespace() || "=(){},;\"'/…".contains(c);
    out.split_inclusive(splits)
        .map(|piece| {
            let word = piece.trim_end_matches(|c: char| splits(c) || c == '.').trim_end_matches(':');
            let ip = word.parse::<std::net::SocketAddr>().map(|a| a.ip()).or_else(|_| word.parse::<std::net::IpAddr>());
            match ip {
                Ok(ip) if !ip.is_loopback() => piece.replacen(word, "<address>", 1),
                _ => piece.to_owned(),
            }
        })
        .collect()
}

/// A console fit for a public log keeps loopback addresses and every other word, and loses the rest.
#[test]
fn a_printed_console_names_no_folder_or_address_of_the_machine() {
    let dir = std::env::temp_dir().join("a-test");
    let said = format!(
        "log on disk: {}\nat 192.0.2.7:4100, [2001:db8::1]:5 (198.51.100.2) by=203.0.113.9: gone.\nasking 127.0.0.1:28981…\npe-app 0.2.0, 3 of 8",
        dir.join("spill").display()
    );
    let want = format!(
        "log on disk: <test folder>{}spill\nat <address>, <address> (<address>) by=<address>: gone.\nasking 127.0.0.1:28981…\npe-app 0.2.0, 3 of 8",
        std::path::MAIN_SEPARATOR
    );
    assert_eq!(redacted(&said, &dir), want);
}

/// This binary's test ports ([`free_port`]); the lib's tests count in 20000..25000.
const PORTS: std::ops::Range<u16> = 25_000..30_000;

/// A loopback UDP port nothing holds now, for a session a test starts there. Handed out from [`PORTS`], below
/// every OS's ephemeral range (Linux's starts at 32768, Windows' and macOS's at 49152), each checked free by a
/// bind and never handed out twice in this process. This binary and the lib's tests count in disjoint
/// ranges, and each process starts at an offset from its id, so two test processes at once (two worktrees' runs)
/// rarely walk the same ports (@engine-architect). (S3 G5) A port read back from a bind to port 0 is an ephemeral
/// one, so between its release and the session's bind any parallel test's ephemeral socket could take it; the
/// session then fell back to a port of the OS's choice (session::bind) and the test asked the old one.
fn free_port() -> u16 {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let len = u32::from(PORTS.end - PORTS.start);
    let offset = std::process::id().wrapping_mul(97) % len;
    loop {
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        assert!(n < len, "this binary's test ports ({PORTS:?}) are used up");
        let port = PORTS.start + u16::try_from((offset + n) % len).expect("within the range");
        if std::net::UdpSocket::bind(("127.0.0.1", port)).is_ok() {
            return port;
        }
    }
}

/// (S3 G5) A test's port is never an ephemeral one, which another socket could take before the child binds it, and
/// never handed out twice. Red on main a33d4624d: a port read back from a bind to port 0.
#[test]
fn a_test_port_is_outside_every_ephemeral_range_and_never_handed_out_twice() {
    let ports: Vec<u16> = (0..3).map(|_| free_port()).collect();
    for p in &ports {
        assert!(PORTS.contains(p), "port {p} is outside {PORTS:?}: an ephemeral bind could take it");
    }
    let distinct: std::collections::BTreeSet<u16> = ports.iter().copied().collect();
    assert_eq!(distinct.len(), ports.len(), "a port handed out twice: {ports:?}");
}

/// The process's OS threads, read from outside it.
fn threads(pid: u32) -> usize {
    #[cfg(windows)]
    {
        let out = Command::new("powershell")
            .args(["-NoProfile", "-Command", &format!("(Get-Process -Id {pid}).Threads.Count")])
            .output()
            .expect("powershell");
        String::from_utf8_lossy(&out.stdout).trim().parse().expect("a thread count")
    }
    #[cfg(target_os = "linux")]
    {
        std::fs::read_dir(format!("/proc/{pid}/task")).expect("/proc").count()
    }
    // macOS has no /proc: `ps -M` prints a header, then one line per thread.
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        let out = Command::new("ps").args(["-M", "-p", &pid.to_string()]).output().expect("ps");
        assert!(out.status.success(), "ps -M: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).lines().skip(1).filter(|l| !l.trim().is_empty()).count()
    }
}

/// The process's OS threads by their ids, each with its name where that can be read from outside; `None` where the ids can't.
fn threads_by_id(pid: u32) -> Option<std::collections::BTreeMap<u64, String>> {
    #[cfg(windows)]
    {
        let out = Command::new("powershell")
            .args(["-NoProfile", "-Command", &format!("(Get-Process -Id {pid}).Threads.Id")])
            .output()
            .expect("powershell");
        let ids = String::from_utf8_lossy(&out.stdout);
        Some(ids.lines().filter_map(|l| Some((l.trim().parse().ok()?, String::new()))).collect())
    }
    #[cfg(target_os = "linux")]
    {
        let all = std::fs::read_dir(format!("/proc/{pid}/task")).expect("/proc").flatten();
        let name = |t: &std::fs::DirEntry| std::fs::read_to_string(t.path().join("comm")).unwrap_or_default();
        let of = |t: std::fs::DirEntry| Some((t.file_name().to_str()?.parse().ok()?, name(&t).trim().to_string()));
        Some(all.filter_map(of).collect())
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        let _ = pid;
        None
    }
}

/// The process's child processes, read from outside it.
fn children(pid: u32) -> Vec<String> {
    #[cfg(windows)]
    {
        // The first line is the process's own start, then one line per process naming it as parent, each as
        // "<start> <pid> <name>"; starts are file times (100 ns ticks, UTC).
        let q = format!(
            "(Get-CimInstance Win32_Process -Filter 'ProcessId={pid}').CreationDate.ToFileTimeUtc(); \
             Get-CimInstance Win32_Process -Filter 'ParentProcessId={pid}' | \
             ForEach-Object {{ \"$($_.CreationDate.ToFileTimeUtc()) $($_.ProcessId) $($_.Name)\" }}"
        );
        let out = Command::new("powershell").args(["-NoProfile", "-Command", &q]).output().expect("powershell");
        let text = String::from_utf8_lossy(&out.stdout);
        let (own, listing) = text.trim().split_once('\n').unwrap_or((text.trim(), ""));
        let own = own.trim().parse().unwrap_or_else(|_| panic!("no start time for {pid}: {text:?}"));
        born_after(own, listing)
    }
    #[cfg(not(windows))]
    {
        let out = Command::new("pgrep").args(["-P", &pid.to_string()]).output().expect("pgrep");
        String::from_utf8_lossy(&out.stdout).lines().map(String::from).collect()
    }
}

/// The processes of `listing` ("<start> <pid> <name>" per line) that are children of a process that started at
/// `parent`, as "<pid> <name>". Windows keeps a process's ParentProcessId after that parent exits and reuses the
/// PID, so processes started long before ours can name it as their parent: boot-time csrss.exe and wininit.exe,
/// whose smss.exe exited at boot (tier 2 run 48860969459), or a pwsh.exe (candidate run 48136663641). Only a
/// process that started at or after ours can be its child. A line whose start doesn't parse is kept, so a reading
/// that fails counts as a child rather than hiding one.
#[cfg_attr(not(windows), allow(dead_code))]
fn born_after(parent: u64, listing: &str) -> Vec<String> {
    // Not trimmed at the front: a process whose start can't be read prints as " <pid> <name>", and trimming would
    // take its PID for its start.
    listing
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| match l.split_once(' ') {
            Some((start, rest)) => match start.parse::<u64>() {
                Ok(start) if start < parent => None,
                Ok(_) => Some(rest.to_string()),
                Err(_) => Some(l.trim().to_string()),
            },
            None => Some(l.trim().to_string()),
        })
        .collect()
}

#[test]
fn a_process_older_than_the_one_it_names_as_parent_is_not_its_child() {
    // Ours started at tick 1,000. csrss.exe and wininit.exe started at boot and name our reused PID; the
    // conhost.exe started after us is a real child; an unreadable start is kept.
    let listing =
        "900 736 csrss.exe\n950 860 wininit.exe\n1000 1200 same-tick.exe\n1500 4321 conhost.exe\r\n 4400 x.exe\n";
    assert_eq!(born_after(1_000, listing), ["1200 same-tick.exe", "4321 conhost.exe", "4400 x.exe"]);
    assert_eq!(born_after(1_000, ""), Vec::<String>::new());
}

/// The steady thread count: the lowest of some readings a moment apart, since short-lived threads (a clock sample, a
/// rayon pool warming, a state's root being taken, which goes on most of the time in a debug build) come and go.
fn steady_threads(pid: u32) -> usize {
    std::thread::sleep(Duration::from_secs(2));
    (0..10)
        .map(|_| {
            std::thread::sleep(Duration::from_millis(300));
            threads(pid)
        })
        .min()
        .unwrap()
}

/// `b`'s threads in session `n`, without the one on which a session just opened sets who may join. That one ends when it
/// says so, at once or, on a machine that falls behind, only once it caught up, however long that takes.
fn threads_in_session(b: &Run, n: u32) -> usize {
    let set = || {
        let console = b.console();
        console
            .rsplit_once(&format!("session {n}: open"))
            .is_some_and(|(_, since)| since.contains("address: LAN and VPN only:"))
    };
    let end = Instant::now() + Duration::from_secs(30);
    while !set() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(50));
    }
    loop {
        let waited = !set();
        let now = steady_threads(b.child.id());
        // It may have ended while they were counted.
        if waited == !set() {
            return now - usize::from(waited);
        }
    }
}

#[test]
fn twenty_new_sessions_and_a_cancelled_join_leave_no_thread_or_process_behind() {
    // A domain to join by its address (the only way in): A opens and stays, so B's status query is answered.
    let a_port = free_port();
    let a = Run::open("a", a_port);

    let mut b = Run::open("b", free_port());
    let pid = b.child.id();
    let first = threads_in_session(&b, 1);
    let at_first = threads_by_id(pid);
    for n in 2..=21 {
        b.type_line("new");
        b.wait_for(&format!("session {n}: open"), Duration::from_secs(60));
    }
    b.type_line(&format!("join 127.0.0.1:{a_port}"));
    b.wait_for("session 22: joining", Duration::from_secs(60));
    std::thread::sleep(Duration::from_millis(500));
    let before = threads_by_id(pid);
    b.type_line("cancel");
    // A admits an address joiner at once, so the cancel can land on any side of the join: before B said it is ready
    // (taken: session 23 opens), after it (refused: LET_IN), or once the join is over, which on a fast loopback can
    // happen inside the sleep above (session 22 joined; a cancel with nothing in flight is taken and says nothing;
    // macOS tier 2 run 46733030332). In the last two B is in A's session, and a `new` leaves it. Either way session
    // 22's threads must end.
    let settled = |c: &str| c.contains("session 23: open") || c.contains(LET_IN) || c.contains(JOINED);
    let end = Instant::now() + Duration::from_secs(60);
    while !settled(&b.console()) {
        assert!(
            Instant::now() < end,
            "no session 23, refused cancel or finished join; console:\n{}\nA's console:\n{}",
            b.console(),
            a.console()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    if !b.console().contains("session 23: open") {
        eprintln!("the cancel came after A let B in, or after the join: leaving with `new`");
        b.type_line("new");
        b.wait_for("session 23: open", Duration::from_secs(60));
    }
    // Now, with session 23's own such thread at most: the ended sessions' ended with them. Then without it too. A new session has
    // others for a moment as well, so where there are more, none may be from before it opened.
    let soon = steady_threads(pid);
    let old = before.zip(at_first).zip(threads_by_id(pid)).map(|((before, first), now)| {
        let name = |id: &u64| {
            format!("{id} {}{}", now[id], if before.contains_key(id) { ", from an ended session" } else { "" })
        };
        eprintln!(
            "not there in session 1: {:?}",
            now.keys().filter(|id| !first.contains_key(id)).map(name).collect::<Vec<_>>()
        );
        now.keys().filter(|id| before.contains_key(id) && !first.contains_key(id)).map(name).collect::<Vec<_>>()
    });
    let last = threads_in_session(&b, 23);
    let left = children(pid);
    let console = b.console();
    eprintln!("threads after session 1: {first}, as 23 opened: {soon}, after it: {last}; children: {left:?}");
    if console.contains("isn't responding") {
        eprintln!("B said A wasn't responding; A's console:\n{}", a.console());
    }
    assert!(
        soon <= first + 1 || old.as_ref().is_some_and(Vec::is_empty),
        "ended sessions' threads: {first} after session 1, {soon} as 23 opened, of them {old:?}\n{console}"
    );
    assert!(last <= first, "threads left behind: {first} after session 1, {last} after 23\n{console}");
    assert!(left.is_empty(), "child processes left: {left:?}");
    assert!(!console.contains("was busy"), "a swap used D8's fallback port\n{console}");
    b.type_line("quit");
    assert_eq!(b.wait_exit(Duration::from_secs(60)), Some(0), "{}", b.console());
    drop(a);
}

/// (M3 A8, 1i) B's game is killed in A's session, with C in it too, and started again with the same identity: it joins the
/// same session again within the join's usual time, while the others' links to the dead game still stand. A and C are told
/// that it is back in the session, once, and never that its connection is. Nobody is blamed or out of sync, and it can be
/// killed and come back once more, through C this time. Red on main: "that session still counts you as a player".
///
/// Release only. In a debug build three games on one hosted machine fall 18 to 38 s behind, and a member that far behind
/// has no world yet from after the return's frame, so the return gives up on it after 30 s.
#[test]
#[cfg_attr(debug_assertions, ignore = "release only: three games on one machine (run with --release)")]
fn a_killed_game_comes_back_into_its_session() {
    let (a_port, c_port, b_port) = (free_port(), free_port(), free_port());
    let mut a = Run::open("back-a", a_port);
    let mut c = Run::open("back-c", c_port);
    c.type_line(&format!("join 127.0.0.1:{a_port}"));
    c.wait_for("session 2: admitted at frame", Duration::from_secs(90));
    let mut b = Run::open("back-b", b_port);
    b.type_line(&format!("join 127.0.0.1:{a_port}"));
    b.wait_for("session 2: admitted at frame", Duration::from_secs(90));
    b.wait_for("Joined: catching up to the present.", Duration::from_secs(90));
    for (n, through) in [(1, a_port), (2, c_port)] {
        b.child.kill().expect("killed");
        let _ = b.child.wait();
        b = b.again(b_port);
        b.type_line(&format!("join 127.0.0.1:{through}"));
        let end = Instant::now() + Duration::from_secs(90);
        while !b.console().contains("Joined: catching up to the present.") {
            let consoles = || format!("B:\n{}\nA:\n{}\nC:\n{}", b.console(), a.console(), c.console());
            assert!(Instant::now() < end, "return {n}: B isn't in; the consoles:\n{}", consoles());
            std::thread::sleep(Duration::from_millis(50));
        }
        for (who, run) in [("A", &a), ("C", &c)] {
            let end = Instant::now() + Duration::from_secs(30);
            while run.console().matches("is back in the session.").count() < n {
                assert!(Instant::now() < end, "{who} wasn't told of return {n}; console:\n{}", run.console());
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
    // Long enough for a signature or two after it, and for the dead games' links to time out.
    std::thread::sleep(Duration::from_secs(40));
    for (who, run) in [("A", &a), ("B", &b), ("C", &c)] {
        // Not the counters printed when a session ends: "split: restore 0.0 ms" is one of them.
        let console = run.console();
        let said = console.lines().filter(|l| !l.starts_with("simulation")).collect::<Vec<_>>().join("\n");
        for never in ["connection is back", "out of sync", "split", "removed", "still counts you"] {
            assert!(!said.contains(never), "{who} says {never:?}; console:\n{said}");
        }
    }
    for (who, run) in [("A", &a), ("C", &c)] {
        assert_eq!(run.console().matches("is back in the session.").count(), 2, "{who}, once for each return");
    }
    for run in [&mut b, &mut c, &mut a] {
        run.type_line("quit");
        assert_eq!(run.wait_exit(Duration::from_secs(60)), Some(0), "{}", run.console());
    }
}

/// What the console says when a cancel comes after the opener let this machine in (pe-app's main.rs).
const LET_IN: &str = "they've let this machine in: the join can't be cancelled now";

/// What the console says once B's join to A is over (session.rs, `start_with`). Since M2 F5 the swap ends at the
/// `Admit` and the image is imported in the session, so the line says "admitted at frame" (it said "joined at frame"
/// after the cut's import before).
const JOINED: &str = "session 22: admitted at frame";

/// The test fault belongs to session 1 (app.md 4.1, D5): after `new`, the console says it ended, a typed `fault`
/// is refused as ended, and session 2 runs without it.
#[test]
fn an_injected_fault_ends_with_session_1() {
    let mut b = Run::open_with("fault", free_port(), &["--inject-fault-at", "1000000"]);
    b.type_line("new");
    b.wait_for("session 2: open", Duration::from_secs(60));
    b.wait_for("the test fault ended with session 1", Duration::from_secs(5));
    b.type_line("fault");
    b.wait_for("`fault` is refused: the test fault ended with session 1", Duration::from_secs(10));
    b.type_line("quit");
    assert_eq!(b.wait_exit(Duration::from_secs(60)), Some(0), "{}", b.console());
}
