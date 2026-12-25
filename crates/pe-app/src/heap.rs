//! (Diagnosis, never lands) What the memory is held by: one in so many bytes allocated is noted with its stack, for as long as it lives.
#![allow(unsafe_code, missing_docs)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::backtrace::Backtrace;
use std::cell::Cell;
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU16, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

pub struct Heap;

const STEP: usize = 512 << 10;
const SLOTS: usize = 1 << 20;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static BLOCKS: AtomicUsize = AtomicUsize::new(0);
/// How many noted blocks have an address of each hash: mostly none, so that freeing costs one look.
static MAY: [AtomicU16; SLOTS] = [const { AtomicU16::new(0) }; SLOTS];
static NOTED: Mutex<Option<HashMap<usize, (usize, Arc<Backtrace>)>>> = Mutex::new(None);

thread_local! {
    static LEFT: Cell<usize> = const { Cell::new(STEP) };
    static INSIDE: Cell<bool> = const { Cell::new(false) };
}

fn slot(p: usize) -> usize {
    (p >> 4).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 44
}

/// Whatever is allocated in `f` isn't noted.
fn aside<T>(f: impl FnOnce() -> T) -> Option<T> {
    let free = INSIDE.try_with(|i| !i.replace(true)).unwrap_or(false);
    free.then(|| {
        let out = f();
        let _ = INSIDE.try_with(|i| i.set(false));
        out
    })
}

fn came(p: usize, size: usize) {
    LIVE.fetch_add(size, Relaxed);
    BLOCKS.fetch_add(1, Relaxed);
    let due = LEFT.try_with(|l| {
        let left = l.get();
        l.set(if left > size { left - size } else { STEP });
        left <= size
    });
    if due == Ok(true) {
        aside(|| {
            let stack = Arc::new(Backtrace::force_capture());
            let mut all = NOTED.lock().unwrap_or_else(|e| e.into_inner());
            if all.get_or_insert_default().insert(p, (size.max(STEP), stack)).is_none() {
                MAY[slot(p)].fetch_add(1, Relaxed);
            }
        });
    }
}

fn went(p: usize, size: usize) {
    LIVE.fetch_sub(size, Relaxed);
    BLOCKS.fetch_sub(1, Relaxed);
    if MAY[slot(p)].load(Relaxed) > 0 {
        aside(|| {
            let was = NOTED.lock().unwrap_or_else(|e| e.into_inner()).as_mut().and_then(|all| all.remove(&p));
            if was.is_some() {
                MAY[slot(p)].fetch_sub(1, Relaxed);
            }
        });
    }
}

// SAFETY: all of it is the system's allocator; beside it only numbers are kept.
unsafe impl GlobalAlloc for Heap {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(l) };
        if !p.is_null() {
            came(p as usize, l.size());
        }
        p
    }

    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        let p = unsafe { System.alloc_zeroed(l) };
        if !p.is_null() {
            came(p as usize, l.size());
        }
        p
    }

    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        // Before it is free: another thread may get the same address at once.
        went(p as usize, l.size());
        unsafe { System.dealloc(p, l) }
    }

    unsafe fn realloc(&self, p: *mut u8, l: Layout, new: usize) -> *mut u8 {
        went(p as usize, l.size());
        let q = unsafe { System.realloc(p, l, new) };
        match q.is_null() {
            true => came(p as usize, l.size()),
            false => came(q as usize, new),
        }
        q
    }
}

/// The functions of ours in a stack, the innermost first, but for this file's.
fn ours(b: &Backtrace) -> Vec<String> {
    let text = b.to_string();
    let names = text.lines().filter_map(|l| l.trim().split_once(": ")).filter(|(n, _)| n.parse::<u32>().is_ok());
    let mut out: Vec<String> = Vec::new();
    for (_, name) in names {
        let name = name.trim();
        if name.contains("pe_app::heap") || !name.contains("pe_") {
            continue;
        }
        // Without the hash at the end.
        let name = name.rsplit_once("::h").filter(|(_, h)| h.len() == 16).map_or(name, |(n, _)| n).to_string();
        if out.last() != Some(&name) {
            out.push(name);
        }
    }
    out
}

/// What is held, by the stacks it was allocated in, the largest first.
pub fn report(title: &str) {
    aside(|| {
        let all: Vec<(usize, Arc<Backtrace>)> = {
            let noted = NOTED.lock().unwrap_or_else(|e| e.into_inner());
            noted.iter().flat_map(|m| m.values()).cloned().collect()
        };
        let mut by: BTreeMap<Vec<String>, (usize, usize)> = BTreeMap::new();
        let mut near: BTreeMap<String, (usize, usize)> = BTreeMap::new();
        for (size, stack) in &all {
            let names = ours(stack);
            for n in [
                by.entry(names.iter().take(9).cloned().collect()).or_default(),
                near.entry(names.first().cloned().unwrap_or_default()).or_default(),
            ] {
                n.0 += *size;
                n.1 += 1;
            }
        }
        let mb = |n: usize| n as f64 / 1e6;
        eprintln!(
            "HEAP {title}: {:.0} MB held in {} blocks, {:.0} MB of them noted in {}",
            mb(LIVE.load(Relaxed)),
            BLOCKS.load(Relaxed),
            mb(all.iter().map(|a| a.0).sum()),
            all.len()
        );
        let mut near: Vec<_> = near.into_iter().collect();
        near.sort_by_key(|(_, n)| std::cmp::Reverse(n.0));
        near.iter().take(20).for_each(|(s, n)| eprintln!("HEAP {title}   {:7.1} MB {:5} in {s}", mb(n.0), n.1));
        let mut by: Vec<_> = by.into_iter().collect();
        by.sort_by_key(|(_, n)| std::cmp::Reverse(n.0));
        by.iter()
            .take(14)
            .for_each(|(s, n)| eprintln!("HEAP {title}   {:7.1} MB {:5} by {}", mb(n.0), n.1, s.join(" < ")));
    });
}

/// In MB, as far as it went through this.
pub fn held() -> f64 {
    LIVE.load(Relaxed) as f64 / 1e6
}

/// Says it every `secs` seconds, from a thread of its own, if `PE_HEAP` is set to that number.
pub fn watch() {
    let Some(secs) = std::env::var("PE_HEAP").ok().and_then(|s| s.parse::<u64>().ok()).filter(|s| *s > 0) else {
        return;
    };
    let from = std::time::Instant::now();
    let _ = std::thread::Builder::new().name("pe-heap".into()).spawn(move || {
        loop {
            std::thread::sleep(std::time::Duration::from_secs(secs));
            report(&format!("{} s", from.elapsed().as_secs()));
        }
    });
}
