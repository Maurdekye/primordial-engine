//! No UDP socket in the workspace has a receive timeout (pe_net::udp's module doc): on Windows a `recv_from` under
//! `SO_RCVTIMEO` that expired as a datagram arrived wrote its I/O status block into the caller's stack afterwards,
//! zeroing the low 32 bits of a return address on the `pe-net` thread (hosted runs 47136341870, 49478698858,
//! 49487877179). The race is timing-bound, about one hit a minute in a standalone loop built to provoke it, so no
//! in-tree row can make it fail on demand; this row keeps the cause out instead. Red on main before the fix: five
//! sites (pe-net thread.rs, pe-app address.rs, browse.rs and net.rs's test relay, pe-net tests/status.rs).

use std::path::{Path, PathBuf};

/// The call a receive timeout is set with, spelled so this file doesn't match itself.
fn needle() -> String {
    ["set_read", "_timeout("].concat()
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            if p.file_name().is_some_and(|n| n == "target") {
                continue;
            }
            rust_files(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

#[test]
fn no_workspace_source_sets_a_socket_receive_timeout() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut files = Vec::new();
    rust_files(&crates, &mut files);
    assert!(files.len() > 100, "the workspace's crates weren't found under {}", crates.display());
    let needle = needle();
    let mut found = Vec::new();
    for f in &files {
        let Ok(text) = std::fs::read_to_string(f) else { continue };
        for (i, line) in text.lines().enumerate() {
            if line.contains(&needle) {
                found.push(format!("{}:{}: {}", f.display(), i + 1, line.trim()));
            }
        }
    }
    assert!(
        found.is_empty(),
        "a receive timeout on a socket (use pe_net::udp::UdpReader's recv_timeout instead):\n{}",
        found.join("\n")
    );
}

/// A stopped network thread leaves no reader thread behind, over many starts and stops (a session restarted
/// in-game starts a new handle each time). The only test in this binary that starts readers, so the process-wide
/// count is this test's.
#[test]
fn a_stopped_network_thread_leaves_no_reader_thread_behind() {
    use std::net::UdpSocket;
    use std::sync::Arc;
    use std::time::Instant;

    use pe_net::core::{Config, Core};
    use pe_net::lifecycle::Hello;
    use pe_net::thread::{HostClock, NetHandle};
    use pe_net::udp::UdpReader;
    use pe_net_crypto::identity::Identity;
    use pe_seams::HostTime;

    let hello = Hello {
        protocol: 1,
        build: b"pe 0.1".to_vec(),
        selftest: [7; 32],
        selftest_unix_s: 1_800_000_000,
        line: [9; 32],
        token: Vec::new(),
        addrs: Vec::new(),
        clock_ready: true,
        tag: [0; 4],
        meant: [0; 4],
    };
    let start = Instant::now();
    let clock: HostClock = Arc::new(move || HostTime(start.elapsed().as_nanos() as i64));
    assert_eq!(UdpReader::live(), 0);
    for round in 0..10u8 {
        let core = Core::new(Config::new(hello.clone(), true), Identity::from_seed(&[round; 32]), [round; 32]).unwrap();
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let handle = NetHandle::spawn(core, socket, clock.clone(), 64).unwrap();
        let t = Instant::now();
        while UdpReader::live() == 0 && t.elapsed() < std::time::Duration::from_secs(5) {
            std::thread::yield_now();
        }
        assert_eq!(UdpReader::live(), 1, "round {round}: the handle's reader runs");
        handle.stop().unwrap();
        assert_eq!(UdpReader::live(), 0, "round {round}: stopped, no reader left");
    }
}
