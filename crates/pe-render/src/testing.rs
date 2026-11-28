//! For tests only: a renderer on a headless device, one at a time in a process.
//!
//! WARP (D3D12's software rasterizer, which the GPU tests draw on) crashes the process now and then when two of its
//! devices work at once in one process: an access violation inside d3d10warp.dll, on one of WARP's own worker
//! threads, after the tests that made the devices had passed [V 2026-11-28, Session 1, 4 copies of each test binary
//! at once: 3 crashes in 240 runs with the test harness's parallel threads, 0 in 320 with `--test-threads=1`]. The
//! creation lock ([`crate::gpu::creation_lock`]) doesn't cover it: the crash comes while devices draw or are
//! dropped, not while they are made. So a test holds [`TestRenderer`], which holds the process's headless-device
//! lock from before its device is made until after it is dropped, and the tests that draw run one at a time.

use std::cell::Cell;
use std::ops::{Deref, DerefMut};
use std::sync::{Mutex, MutexGuard};

use crate::gpu::{AdapterChoice, GpuContext};
use crate::scene::{RenderSettings, Renderer};

static ONE_DEVICE: Mutex<()> = Mutex::new(());

thread_local! {
    /// This thread holds [`ONE_DEVICE`]: taking it again would wait on itself forever.
    static HELD: Cell<bool> = const { Cell::new(false) };
}

/// The turn [`one_device_at_a_time`] gives: the lock, let go when this drops.
pub struct DeviceTurn {
    _lock: MutexGuard<'static, ()>,
}

impl Drop for DeviceTurn {
    fn drop(&mut self) {
        HELD.with(|h| h.set(false));
    }
}

/// The process's headless-device lock, for a test that makes its own [`GpuContext`] rather than a
/// [`TestRenderer`]. Hold it until the context and everything made on it are dropped. A test that failed while
/// holding it doesn't stop the others. A thread that already holds it panics rather than wait on itself: a test that
/// wants two devices makes them one after the other.
pub fn one_device_at_a_time() -> DeviceTurn {
    assert!(
        !HELD.with(Cell::get),
        "a test holds two headless devices at once: make them one after the other (pe_render::testing)"
    );
    let lock = ONE_DEVICE.lock().unwrap_or_else(|e| e.into_inner());
    HELD.with(|h| h.set(true));
    DeviceTurn { _lock: lock }
}

/// A [`Renderer`] on a headless device, holding the process's headless-device lock while it lives.
pub struct TestRenderer {
    // Declared first, so dropped first: the renderer and its device go before the lock is let go.
    renderer: Renderer,
    _one: DeviceTurn,
}

impl TestRenderer {
    /// A renderer on a headless device of `choice`, after waiting for any other test's device to go. It prints the
    /// adapter, or `SKIPPED: no software adapter (...)` and returns `None` where there's none (tests then pass).
    pub fn new(choice: AdapterChoice, settings: RenderSettings) -> Option<TestRenderer> {
        let one = one_device_at_a_time();
        match GpuContext::headless(choice) {
            Ok(ctx) => {
                eprintln!("adapter: {}", ctx.describe());
                Some(TestRenderer { renderer: Renderer::new(ctx, settings), _one: one })
            }
            Err(e) => {
                eprintln!("SKIPPED: no software adapter ({e})");
                None
            }
        }
    }
}

impl Deref for TestRenderer {
    type Target = Renderer;
    fn deref(&self) -> &Renderer {
        &self.renderer
    }
}

impl DerefMut for TestRenderer {
    fn deref_mut(&mut self) -> &mut Renderer {
        &mut self.renderer
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A second turn on the same thread panics with the reason instead of deadlocking; once the first is let go,
    /// the thread takes a turn again.
    #[test]
    fn a_second_device_on_one_thread_panics_instead_of_waiting() {
        let first = one_device_at_a_time();
        let again = std::panic::catch_unwind(|| drop(one_device_at_a_time()));
        let payload = again.expect_err("refused");
        let msg =
            payload.downcast_ref::<&str>().map(|m| m.to_string()).or_else(|| payload.downcast_ref::<String>().cloned());
        let msg = msg.unwrap_or_default();
        assert!(msg.contains("two headless devices at once"), "{msg}");
        drop(first);
        drop(one_device_at_a_time());
    }
}
