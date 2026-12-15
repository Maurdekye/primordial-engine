//! Receiving on a UDP socket with a deadline, without a socket timeout (transport.md 7).
//!
//! On Windows a `recv_from` under a receive timeout (`SO_RCVTIMEO`, `UdpSocket::set_read_timeout`) that times out
//! can still complete a moment later. The kernel then writes the receive's I/O status block (a 32-bit status of 0,
//! then the length) into the stack where Winsock's `recvfrom` frame was, which by then belongs to whatever ran next.
//! Microsoft's documentation for `SO_RCVTIMEO` warns that a socket in this state is indeterminate. In pe-net's loop
//! (a timeout every 0.5-100 ms) it zeroed the low 32 bits of a return address on the `pe-net` thread, which jumped
//! to `0x7ff7_0000_0000`: hosted Windows runs 47136341870, 49478698858 and 49487877179, the dumps showing the status
//! block's length (650 and 653 bytes) right above the corrupted slot. A standalone repro with no engine code saw 4
//! such writes in 120 s of timeouts that raced arrivals; the reader below saw none in 180 s.
//!
//! [`UdpReader`] never sets a timeout on the socket. A thread of its own blocks in `recv_from` with no deadline, so
//! no receive is ever cancelled, and hands each datagram over a channel; the deadline is the channel's
//! (`recv_timeout`). The same on every OS. Nothing in the workspace may call `set_read_timeout` on a UDP socket
//! (tests/no_socket_timeouts.rs checks).

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TryRecvError, TrySendError, sync_channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// The largest UDP payload, the reader's receive buffer.
const MAX_DATAGRAM: usize = 65_536;

/// How long [`UdpReader::stop`] keeps waking its thread before it gives up on it.
const STOP_BOUND: Duration = Duration::from_secs(2);

/// Reader threads now running, process-wide (for tests: a stopped session leaves none behind).
static LIVE: AtomicUsize = AtomicUsize::new(0);

/// One datagram from a [`UdpReader`]: its bytes (empty for a wake-up), its sender, and when the reader received
/// it (a datagram may wait in the queue: its handler's time can then be its receive time, not the hand-over's).
#[derive(Debug)]
pub struct Datagram {
    pub data: Vec<u8>,
    pub from: SocketAddr,
    pub at: Instant,
}

/// A UDP socket's receiving side, on a thread of its own with no socket timeout (module doc).
pub struct UdpReader {
    rx: Option<Receiver<Datagram>>,
    /// Spent buffers going back to the thread, so a datagram costs a copy of its bytes and no allocation.
    free: SyncSender<Vec<u8>>,
    /// The socket, shared, to wake the thread at [`UdpReader::stop`].
    socket: Arc<UdpSocket>,
    wake: SocketAddr,
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl UdpReader {
    /// Start a thread named `name` receiving on `socket`. `queue` bounds the datagrams it holds for
    /// [`UdpReader::recv_timeout`]; past it the thread waits, and the socket's own buffer fills as before.
    ///
    /// The socket is shared, never duplicated (`try_clone`). With duplicates, on Windows a stopped session's port
    /// stayed bound 5-16 ms after every handle was closed, so an immediate rebind failed (pe-app's session tests, 9
    /// runs in 19; shared, 0 in 8). Why a duplicate lags is inferred, not shown: a standalone loop didn't reproduce
    /// it. Shared, the last [`Arc`] to go closes the one handle, after [`UdpReader::stop`] and the caller's own drop.
    pub fn spawn(socket: &Arc<UdpSocket>, name: &str, queue: usize) -> io::Result<Self> {
        let theirs = Arc::clone(socket);
        let mine = Arc::clone(socket);
        let wake = loopback_to(socket.local_addr()?);
        let (tx, rx) = sync_channel(queue.max(1));
        let (free, free_rx) = sync_channel(queue.max(1));
        let stop = Arc::new(AtomicBool::new(false));
        let halt = stop.clone();
        LIVE.fetch_add(1, Ordering::AcqRel);
        let join = std::thread::Builder::new().name(name.into()).spawn(move || {
            read(&theirs, &tx, &free_rx, &halt);
            LIVE.fetch_sub(1, Ordering::AcqRel);
        });
        let join = match join {
            Ok(j) => j,
            Err(e) => {
                LIVE.fetch_sub(1, Ordering::AcqRel);
                return Err(e);
            }
        };
        Ok(Self { rx: Some(rx), free, socket: mine, wake, stop, join: Some(join) })
    }

    /// The next datagram, waiting up to `wait`: an error of kind `TimedOut` if none came, `BrokenPipe` if the
    /// thread is gone. Give its buffer back with [`UdpReader::recycle`].
    pub fn recv_timeout(&self, wait: Duration) -> io::Result<Datagram> {
        let Some(rx) = &self.rx else { return Err(gone()) };
        match rx.recv_timeout(wait) {
            Ok(d) => Ok(d),
            Err(RecvTimeoutError::Timeout) => Err(io::ErrorKind::TimedOut.into()),
            Err(RecvTimeoutError::Disconnected) => Err(gone()),
        }
    }

    /// The next datagram if one is waiting.
    pub fn try_recv(&self) -> io::Result<Option<Datagram>> {
        let Some(rx) = &self.rx else { return Err(gone()) };
        match rx.try_recv() {
            Ok(d) => Ok(Some(d)),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => Err(gone()),
        }
    }

    /// Up to `max` datagrams that are waiting, each to `f`, in arrival order; how many there were. Bounded, so a
    /// reader refilling the queue as fast as it drains can't hold its caller in here (@engine-architect).
    pub fn take_waiting(&self, max: usize, mut f: impl FnMut(Datagram)) -> io::Result<usize> {
        for n in 0..max {
            match self.try_recv()? {
                Some(d) => f(d),
                None => return Ok(n),
            }
        }
        Ok(max)
    }

    /// Hand a datagram's buffer back for reuse.
    pub fn recycle(&self, mut data: Vec<u8>) {
        data.clear();
        let _ = self.free.try_send(data);
    }

    /// Stop the thread and wait for it: `true` once it has ended, `false` if it was still running after
    /// [`STOP_BOUND`] of wake-ups (it then ends at the next datagram, holding the socket until then).
    pub fn stop(mut self) -> bool {
        self.halt()
    }

    fn halt(&mut self) -> bool {
        let Some(join) = self.join.take() else { return true };
        self.stop.store(true, Ordering::Release);
        // A thread waiting on a full queue wakes as the receiver goes.
        self.rx = None;
        let start = Instant::now();
        while !join.is_finished() && start.elapsed() < STOP_BOUND {
            let _ = self.socket.send_to(&[], self.wake);
            std::thread::sleep(Duration::from_millis(2));
        }
        if join.is_finished() {
            let _ = join.join();
            true
        } else {
            false
        }
    }

    /// Reader threads running in this process now.
    pub fn live() -> usize {
        LIVE.load(Ordering::Acquire)
    }
}

impl Drop for UdpReader {
    fn drop(&mut self) {
        self.halt();
    }
}

/// The thread: receive with no deadline, copy each datagram into a recycled buffer, hand it on.
fn read(socket: &UdpSocket, tx: &SyncSender<Datagram>, free: &Receiver<Vec<u8>>, stop: &AtomicBool) {
    let mut buf = vec![0u8; MAX_DATAGRAM];
    let mut failures = 0u32;
    while !stop.load(Ordering::Acquire) {
        match socket.recv_from(&mut buf) {
            Ok((n, from)) => {
                let at = Instant::now();
                failures = 0;
                if stop.load(Ordering::Acquire) {
                    return;
                }
                let mut data = free.try_recv().unwrap_or_default();
                data.extend_from_slice(&buf[..n]);
                match tx.try_send(Datagram { data, from, at }) {
                    Ok(()) => {}
                    // Full: wait for room, as the loop used to leave datagrams in the socket's buffer.
                    Err(TrySendError::Full(d)) => {
                        if tx.send(d).is_err() {
                            return;
                        }
                    }
                    Err(TrySendError::Disconnected(_)) => return,
                }
            }
            // On Windows an ICMP port-unreachable for something sent surfaces here as a reset: nothing to read. An
            // error that repeats (a socket gone bad) mustn't spin a core.
            Err(_) => {
                failures = failures.saturating_add(1);
                if failures > 8 {
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        }
    }
}

fn gone() -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, "the socket's reader thread is gone")
}

/// Where to send a datagram that reaches a socket bound at `local`: loopback for an unspecified address.
pub fn loopback_to(local: SocketAddr) -> SocketAddr {
    match local.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => SocketAddr::new(Ipv4Addr::LOCALHOST.into(), local.port()),
        IpAddr::V6(ip) if ip.is_unspecified() => SocketAddr::new(Ipv6Addr::LOCALHOST.into(), local.port()),
        _ => local,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair() -> (Arc<UdpSocket>, UdpSocket, SocketAddr) {
        let a = Arc::new(UdpSocket::bind("127.0.0.1:0").unwrap());
        let b = UdpSocket::bind("127.0.0.1:0").unwrap();
        let to = a.local_addr().unwrap();
        (a, b, to)
    }

    #[test]
    fn a_datagram_comes_through_with_its_sender_and_a_deadline_passes_without_one() {
        let (a, b, to) = pair();
        let r = UdpReader::spawn(&a, "test-rx", 8).unwrap();
        assert!(r.try_recv().unwrap().is_none(), "nothing waiting");
        let t = Instant::now();
        let e = r.recv_timeout(Duration::from_millis(30)).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::TimedOut);
        assert!(t.elapsed() >= Duration::from_millis(29), "{:?}", t.elapsed());
        b.send_to(b"hello", to).unwrap();
        let d = r.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!((&d.data[..], d.from), (&b"hello"[..], b.local_addr().unwrap()));
        assert!(d.at <= Instant::now() && d.at >= t, "received during the wait");
        r.recycle(d.data);
        b.send_to(b"queued", to).unwrap();
        let t = Instant::now();
        let queued = loop {
            if let Some(d) = r.try_recv().unwrap() {
                break d;
            }
            assert!(t.elapsed() < Duration::from_secs(5), "try_recv never saw it");
            std::thread::yield_now();
        };
        assert_eq!(&queued.data[..], b"queued");
        // Five waiting: a bounded take hands over three, the next the other two, in order.
        for i in 0..5u8 {
            b.send_to(&[i], to).unwrap();
        }
        // Loopback delivers at once; the reader has them queued well within this.
        std::thread::sleep(Duration::from_millis(300));
        let mut got = Vec::new();
        assert_eq!(r.take_waiting(3, |d| got.push(d.data[0])).unwrap(), 3, "bounded at three");
        assert_eq!(r.take_waiting(10, |d| got.push(d.data[0])).unwrap(), 2, "the rest");
        assert_eq!(got, vec![0, 1, 2, 3, 4], "in arrival order");
        assert_eq!(r.take_waiting(10, |_| {}).unwrap(), 0, "none left");
        b.send_to(b"", to).unwrap();
        assert!(r.recv_timeout(Duration::from_secs(5)).unwrap().data.is_empty(), "a wake-up is an empty datagram");
        assert!(r.stop(), "stopped");
    }

    /// Stopping ends the thread whether it waits on the socket or on a full queue, and a dropped reader ends it too.
    #[test]
    fn stop_ends_the_thread_idle_or_with_a_full_queue() {
        let (a, b, to) = pair();
        let idle = UdpReader::spawn(&a, "test-rx", 1).unwrap();
        let t = Instant::now();
        assert!(idle.stop(), "idle");
        assert!(t.elapsed() < Duration::from_secs(1), "{:?}", t.elapsed());
        let full = UdpReader::spawn(&a, "test-rx", 1).unwrap();
        for _ in 0..4 {
            b.send_to(b"x", to).unwrap();
        }
        std::thread::sleep(Duration::from_millis(50));
        assert!(full.stop(), "blocked on a full queue");
        // Dropped without a stop: the drop stops it.
        drop(UdpReader::spawn(&a, "test-rx", 1).unwrap());
    }
}
