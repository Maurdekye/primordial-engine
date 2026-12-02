//! The move log (`PE_MOVE_LOG`): a developer recorder of what this machine's own player does, for tuning the pose
//! coalescer's `Move` mark on a real walk (@ticket:primordial-engine/developer-recorder-the-local-player-s-own-head-p,
//! the user's request). Off unless the variable names a file. Then [`crate::sim::Sim`] holds a [`MoveLog`], and each
//! frame with a body writes one line: the local player's own `Move` sample as it goes out, sent or thinned. Nothing
//! about any other player is written, and nothing is sent anywhere. Off, a tick pays one branch on an empty `Option`.
//!
//! The file starts with a `#` line, then one `move` line per frame:
//!
//! ```text
//! move t=<s> frame=<n> sent=<0|1> stick=<x>,<y> yaw=<u32> heading=<u32> jumps=<n> head=<x>,<y>,<z> rot=<x>,<y>,<z>,<w> tracked=<0|1>
//! ```
//!
//! - `t` is host seconds since the log opened; the `#` line gives the Unix time of the opening.
//! - `frame` is the stamp the sample goes out at. `sent` is 0 for a frame the backlog thinned.
//! - `stick` is in steps of 1/127 (x right, y forward), `yaw` and `heading` in 2^32 per turn, as the `Move` carries
//!   them; `head` and `rot` are the tracked head in the rig frame (metres, a unit quaternion).
//!
//! It flushes at least once a second of host time and when dropped. A write error is dropped: the log never stops the
//! simulation.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;

use pe_seams::{Frame, HostTime};
use pe_world::MoveSample;

/// How often the log flushes, in host nanoseconds.
const FLUSH_NS: i64 = 1_000_000_000;

/// The move log's sink and its clock.
pub struct MoveLog {
    out: BufWriter<Box<dyn Write + Send>>,
    opened: HostTime,
    flushed: Option<HostTime>,
    unflushed: bool,
    lines: u64,
}

impl MoveLog {
    /// A new log in a new file at `path`, opened at host time `now` (an existing file is refused, as the cut log does).
    pub fn create(path: &Path, now: HostTime) -> std::io::Result<MoveLog> {
        let file: File = std::fs::OpenOptions::new().write(true).create_new(true).open(path)?;
        MoveLog::to_writer(Box::new(file), now)
    }

    /// A log written to `out` (a file, or a buffer in tests), opened at host time `now`.
    pub fn to_writer(out: Box<dyn Write + Send>, now: HostTime) -> std::io::Result<MoveLog> {
        let mut out = BufWriter::new(out);
        let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        writeln!(
            out,
            "# pe-app move log, opened at Unix time {:.3}: one `move` line per frame, this player's own Move sample; \
             t is the seconds since then",
            unix.as_secs_f64()
        )?;
        out.flush()?;
        Ok(MoveLog { out, opened: now, flushed: None, unflushed: false, lines: 0 })
    }

    /// Lines written so far.
    pub fn lines(&self) -> u64 {
        self.lines
    }

    /// The frame `frame`'s own sample at host time `now`, `sent` or thinned.
    pub fn record(&mut self, now: HostTime, frame: Frame, sent: bool, s: &MoveSample) {
        let _ = self.try_record(now, frame, sent, s);
    }

    fn try_record(&mut self, now: HostTime, frame: Frame, sent: bool, s: &MoveSample) -> std::io::Result<()> {
        let t = now.0.saturating_sub(self.opened.0) as f64 / 1e9;
        let [hx, hy, hz] = s.head_pos;
        let [rx, ry, rz, rw] = s.head_rot;
        writeln!(
            self.out,
            "move t={t:.4} frame={} sent={} stick={},{} yaw={} heading={} jumps={} head={hx:.4},{hy:.4},{hz:.4} \
             rot={rx:.4},{ry:.4},{rz:.4},{rw:.4} tracked={}",
            frame.0,
            u8::from(sent),
            s.stick[0],
            s.stick[1],
            s.stick_yaw,
            s.heading,
            s.jumps,
            u8::from(s.tracked)
        )?;
        self.lines += 1;
        self.unflushed = true;
        self.poll(now);
        Ok(())
    }

    /// Flushes what was written since the last flush once a second of host time has passed (the first line at once).
    pub fn poll(&mut self, now: HostTime) {
        if !self.unflushed {
            return;
        }
        if self.flushed.is_none_or(|f| now.0.saturating_sub(f.0) >= FLUSH_NS) {
            let _ = self.out.flush();
            self.flushed = Some(now);
            self.unflushed = false;
        }
    }
}

impl Drop for MoveLog {
    fn drop(&mut self) {
        let _ = self.out.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    struct Buf(Arc<Mutex<Vec<u8>>>);

    impl Write for Buf {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("the buffer").extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_line_carries_the_sample_as_the_move_does() {
        let buf = Buf::default();
        let mut log = MoveLog::to_writer(Box::new(buf.clone()), HostTime(0)).expect("a log");
        let s = MoveSample {
            stick: [-12, 127],
            stick_yaw: 7,
            heading: 1 << 30,
            jumps: 2,
            head_pos: [0.1, 1.6, -0.25],
            head_rot: [0.0, 0.0, 0.0, 1.0],
            tracked: true,
        };
        log.record(HostTime(1_500_000_000), Frame(90), true, &s);
        log.record(HostTime(1_516_000_000), Frame(91), false, &s);
        drop(log);
        let text = String::from_utf8(buf.0.lock().expect("the buffer").clone()).expect("text");
        let lines: Vec<&str> = text.lines().collect();
        assert!(lines[0].starts_with("# pe-app move log"), "{text}");
        assert_eq!(
            lines[1],
            "move t=1.5000 frame=90 sent=1 stick=-12,127 yaw=7 heading=1073741824 jumps=2 head=0.1000,1.6000,-0.2500 \
             rot=0.0000,0.0000,0.0000,1.0000 tracked=1"
        );
        assert!(lines[2].contains("frame=91 sent=0"), "{text}");
        assert_eq!(lines.len(), 3);
    }
}
