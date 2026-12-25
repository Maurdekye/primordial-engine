//! DBG, never for a version: where the time of a step goes, by thread.
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::time::Instant;

thread_local!(static ALL: RefCell<BTreeMap<&'static str, (u128, u64)>> = const { RefCell::new(BTreeMap::new()) });

pub struct T(&'static str, Instant);

pub fn t(name: &'static str) -> T {
    T(name, Instant::now())
}

impl Drop for T {
    fn drop(&mut self) {
        let ns = self.1.elapsed().as_nanos();
        ALL.with(|a| {
            let mut a = a.borrow_mut();
            let e = a.entry(self.0).or_default();
            e.0 += ns;
            e.1 += 1;
        });
    }
}

/// Microseconds and calls of each since the last time.
pub fn take() -> String {
    ALL.with(|a| {
        let all = std::mem::take(&mut *a.borrow_mut());
        all.into_iter().map(|(k, (ns, n))| format!("{k} {}us/{n}", ns / 1000)).collect::<Vec<_>>().join(", ")
    })
}
