//! A development recorder for demo videos, off unless `PE_RECORD_DIR` is set. It redraws the displayed scene
//! offscreen and never reads the screen, a window or the swapchain: the desktop window draws each displayed frame's
//! scene a second time into an offscreen target of its own ([`Renderer::capture`]) at
//! [`FPS`], reads it back without blocking, and a writer thread saves `frame-NNNNN.png` there. Frame N is the frame
//! due at N / FPS seconds after the window opened; a slot with no frame written (none drawn, the writer's queue full,
//! or the file write failed) repeats the last frame written, so the files play back at the real pace
//! (`ffmpeg -framerate 30 -i frame-%05d.png`). The readbacks still in flight when the window closes (up to six frames)
//! are not written.
//!
//! The extra draw and readback cost GPU time, so a recorded run is slightly slower than an unrecorded one.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Instant;

use crate::camera::Camera;
use crate::capture::{Image, PendingCapture};
use crate::scene::{Renderer, Scene};

/// The recorder's environment variable: the folder to write frames into.
pub const RECORD_VAR: &str = "PE_RECORD_DIR";
/// Frames per second recorded.
pub const FPS: f64 = 30.0;
/// Readbacks in flight at most; past this a due frame is skipped (and later repeated).
const IN_FLIGHT: usize = 6;
/// Images waiting for the writer at most (3.7 MB each at 1280x720): past this a finished readback is dropped, and
/// the writer repeats the last frame over its slot, so a slow encoder never grows memory (@shader-lang's M1).
const QUEUED: usize = 8;

pub struct Recorder {
    started: Instant,
    next: u64,
    pending: VecDeque<(u64, PendingCapture)>,
    writer: Option<mpsc::SyncSender<(u64, Image)>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Recorder {
    /// A recorder if `PE_RECORD_DIR` names a folder it can create.
    pub fn from_env() -> Option<Recorder> {
        let dir = PathBuf::from(std::env::var_os(RECORD_VAR)?);
        std::fs::create_dir_all(&dir).ok()?;
        let (tx, rx) = mpsc::sync_channel::<(u64, Image)>(QUEUED);
        let thread = std::thread::spawn(move || {
            let mut last: Option<(u64, PathBuf)> = None;
            for (n, img) in rx {
                let path = dir.join(format!("frame-{n:05}.png"));
                if std::fs::write(&path, img.encode_png()).is_err() {
                    continue;
                }
                // Repeat the last frame over the slots no frame was drawn for.
                if let Some((m, prev)) = &last {
                    for k in m + 1..n {
                        let _ = std::fs::copy(prev, dir.join(format!("frame-{k:05}.png")));
                    }
                }
                last = Some((n, path));
            }
        });
        Some(Recorder {
            started: Instant::now(),
            next: 0,
            pending: VecDeque::new(),
            writer: Some(tx),
            thread: Some(thread),
        })
    }

    /// The graphics card reset: the readbacks in flight were on it. The writer repeats a frame over each.
    pub fn card_reset(&mut self) {
        self.pending.clear();
    }

    /// After a frame is drawn: draw it again for the recording if a slot is due, and hand finished readbacks to the
    /// writer.
    pub fn frame(&mut self, renderer: &mut Renderer, scene: &Scene, camera: Camera, size: [u32; 2]) {
        let due = (self.started.elapsed().as_secs_f64() * FPS) as u64;
        if due >= self.next && self.pending.len() < IN_FLIGHT {
            if let Ok(p) = renderer.capture(scene, camera, size) {
                self.pending.push_back((due, p));
            }
            self.next = due + 1;
        }
        while let Some((n, p)) = self.pending.front() {
            match p.poll(renderer.context()) {
                None => break,
                Some(r) => {
                    if let (Ok(img), Some(w)) = (r, &self.writer) {
                        // Full: drop it; the writer repeats the last frame over the gap.
                        let _ = w.try_send((*n, img));
                    }
                    self.pending.pop_front();
                }
            }
        }
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.writer = None;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
