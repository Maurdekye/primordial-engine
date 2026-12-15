//! The first session keeps its entry log on disk too (P2-8; S1 finding 3). pe-app named the spill folder only after its
//! first session had started, so that session's agreement node had no spill: a late re-run below what memory keeps
//! (`keep_s`) found nothing, and the member's world parted from the others for good (a 60 s one-way outage on the
//! laptop, 2026-12-15). Watched from outside: while the first session runs, the spill folder beside the identity holds
//! that session's own folder, held by its lock, and the console says where the log is.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use pe_app::net::SPILL_LOCK;

struct Run {
    child: Child,
    dir: PathBuf,
}

impl Run {
    /// pe-app, headless, opening a session of its own, its identity and output in a folder of the test's.
    fn open(name: &str) -> Run {
        let dir = std::env::temp_dir().join(format!("pe-app-spill-first-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a test folder");
        let console = std::fs::File::create(dir.join("console.txt")).expect("console");
        let port = std::net::UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let child = Command::new(env!("CARGO_BIN_EXE_pe-app"))
            .args(["--headless", "--open", "--listen", &format!("127.0.0.1:{port}"), "--identity"])
            .arg(dir.join("id.seed"))
            // No script builds: they'd need the toolchain.
            .env_remove("CARGO")
            .stdin(Stdio::piped())
            .stdout(Stdio::from(console.try_clone().expect("console")))
            .stderr(Stdio::from(console))
            .spawn()
            .expect("pe-app starts");
        let run = Run { child, dir };
        run.wait_for("session 1: open", Duration::from_secs(120));
        run.wait_for("headless: running until", Duration::from_secs(60));
        run
    }

    fn console(&self) -> String {
        std::fs::read_to_string(self.dir.join("console.txt")).unwrap_or_default()
    }

    fn wait_for(&self, what: &str, within: Duration) {
        let end = Instant::now() + within;
        while !self.console().contains(what) {
            assert!(Instant::now() < end, "no {what:?} within {within:?}; console:\n{}", self.console());
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn quit(&mut self) -> Option<i32> {
        let stdin = self.child.stdin.as_mut().expect("piped");
        writeln!(stdin, "quit").expect("typed");
        stdin.flush().expect("typed");
        let end = Instant::now() + Duration::from_secs(60);
        loop {
            if let Some(status) = self.child.try_wait().expect("try_wait") {
                return status.code();
            }
            assert!(Instant::now() < end, "still running; console:\n{}", self.console());
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn the_first_session_keeps_its_entry_log_on_disk() {
    let mut run = Run::open("first");
    let pid = run.child.id();
    let root = run.dir.join("spill");
    let own: Vec<PathBuf> = std::fs::read_dir(&root)
        .map(|d| d.flatten().map(|e| e.path()).collect::<Vec<_>>())
        .unwrap_or_default()
        .into_iter()
        .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(&format!("{pid}-"))))
        .collect();
    assert_eq!(own.len(), 1, "session 1's spill folder under {}: {own:?}; console:\n{}", root.display(), run.console());
    assert!(own[0].join(SPILL_LOCK).exists(), "no {SPILL_LOCK} in {}", own[0].display());
    let said = format!("entry log on disk: {}", own[0].display());
    assert!(run.console().contains(&said), "{said:?} not said; console:\n{}", run.console());
    assert_eq!(run.quit(), Some(0), "console:\n{}", run.console());
}
