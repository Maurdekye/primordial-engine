//! TRACE, never lands: what in a tick takes long. Each mark names what ran since the last one on this thread, if that took more than 100 ms.
use std::cell::Cell;
use std::time::{Duration, Instant};

thread_local! { static AT: Cell<Option<Instant>> = const { Cell::new(None) }; }

pub(crate) fn begin() {
    AT.set(Some(Instant::now()));
}

pub(crate) fn mark(what: impl std::fmt::Display) {
    let now = Instant::now();
    if let Some(took) = AT.get().map(|at| now.duration_since(at)).filter(|d| *d > Duration::from_millis(100)) {
        crate::out!("SLOW {what}: {} ms", took.as_millis());
    }
    AT.set(Some(Instant::now()));
}
