//! MEASURING, never lands: sums by name, for whoever writes them down every few seconds.

use std::collections::BTreeMap;
use std::sync::Mutex;

/// How often, the sum and the largest.
type Sums = BTreeMap<String, (u64, u64, u64)>;

static SUMS: Mutex<Sums> = Mutex::new(BTreeMap::new());

pub fn add(name: impl Into<String>, much: u64) {
    let mut all = SUMS.lock().unwrap_or_else(|e| e.into_inner());
    let s = all.entry(name.into()).or_default();
    (s.0, s.1, s.2) = (s.0 + 1, s.1 + much, s.2.max(much));
}

/// How often this has been said since the start, this time included.
pub fn again(what: String) -> u64 {
    static SAID: Mutex<BTreeMap<String, u64>> = Mutex::new(BTreeMap::new());
    let mut all = SAID.lock().unwrap_or_else(|e| e.into_inner());
    let n = all.entry(what).or_default();
    *n += 1;
    *n
}

static WHYS: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Why the game steps again from an earlier frame: the last few are kept.
pub fn why(l: String) {
    let mut all = WHYS.lock().unwrap_or_else(|e| e.into_inner());
    all.push(l);
    let more = all.len().saturating_sub(5);
    all.drain(..more);
}

pub fn whys() -> String {
    WHYS.lock().unwrap_or_else(|e| e.into_inner()).join("; ")
}

static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());
static BEGAN: Mutex<Option<std::time::Instant>> = Mutex::new(None);

/// One line of its own, written down at the end of the tick.
pub fn line(l: String) {
    LINES.lock().unwrap_or_else(|e| e.into_inner()).push(l);
}

pub fn lines() -> Vec<String> {
    std::mem::take(&mut *LINES.lock().unwrap_or_else(|e| e.into_inner()))
}

/// A re-run beside the game begins.
pub fn begins() {
    *BEGAN.lock().unwrap_or_else(|e| e.into_inner()) = Some(std::time::Instant::now());
}

/// How many milliseconds ago that was.
pub fn since() -> u128 {
    BEGAN.lock().unwrap_or_else(|e| e.into_inner()).map_or(0, |b| b.elapsed().as_millis())
}

pub fn take() -> Vec<String> {
    let all = std::mem::take(&mut *SUMS.lock().unwrap_or_else(|e| e.into_inner()));
    all.into_iter().map(|(k, (n, sum, most))| format!("{k}: {n} times, sum {sum}, most {most}")).collect()
}
