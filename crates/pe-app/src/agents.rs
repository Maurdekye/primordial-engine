//! Agent access for the whole run, whichever session is present: every session's MCP thread is started through
//! [`Agents`], so turning access off stops them all at once and no later session starts one (@coordinator-opus,
//! 2026-12-22: whoever flips that switch wants it to stop now). Turning it on again waits for the next start
//! (crate::launch).

use std::io;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use crate::api::McpThread;

/// A session's MCP thread, while it runs: the session stops it at its own end, unless access was turned off before.
pub type Slot = Arc<Mutex<Option<McpThread>>>;

#[derive(Default)]
struct State {
    off: bool,
    slots: Vec<Weak<Mutex<Option<McpThread>>>>,
}

/// The run's agent access. Cloning shares it.
#[derive(Clone, Default)]
pub struct Agents(Arc<Mutex<State>>);

impl Agents {
    /// Starts a session's MCP thread with `start`, or nothing once access is off. Under the lock, so an off that comes
    /// meanwhile finds it.
    pub fn run(&self, start: impl FnOnce() -> io::Result<McpThread>) -> io::Result<Slot> {
        let mut s = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let slot = Slot::default();
        if !s.off {
            *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(start()?);
            s.slots.retain(|w| w.strong_count() > 0);
            s.slots.push(Arc::downgrade(&slot));
        }
        Ok(slot)
    }

    /// Off for the rest of the run: every agent is disconnected, an agent the game started ends, their tokens are
    /// revoked and nothing listens. Returns how many threads didn't end within `within`; they serve nothing more.
    pub fn turn_off(&self, within: Duration) -> usize {
        let mut s = self.0.lock().unwrap_or_else(|e| e.into_inner());
        s.off = true;
        let slots: Vec<_> = s.slots.drain(..).filter_map(|w| w.upgrade()).collect();
        let mut threads: Vec<_> =
            slots.iter().filter_map(|slot| slot.lock().unwrap_or_else(|e| e.into_inner()).take()).collect();
        // All are told before any is waited for, so no session's agent stays connected while another's ends.
        threads.iter_mut().for_each(McpThread::tell_to_stop);
        let until = Instant::now() + within;
        let left = |t: McpThread| t.stop_within(until.saturating_duration_since(Instant::now())).is_none();
        threads.into_iter().map(left).filter(|left| *left).count()
    }
}
