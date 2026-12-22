//! Pictures and sounds other players bring in are decoded in the game's own process, so a broken one must cost no more
//! than itself (docs/untrusted-media.md): each file here is cut short everywhere and made wrong byte by byte, and decoded
//! on a small stack with its memory counted. A panic in a decoder is caught by the code under test; a stack overflow or
//! running out of memory wouldn't be, and would end this test.

use std::alloc::{GlobalAlloc, Layout, System};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use pe_app::clip::{Blobs, Clip};
use pe_app::picture;
use pe_world::BlobStore;
use pe_world::file::take_in;

/// The system's allocator, counting what is held and the most that was.
struct Counting;
static HELD: AtomicUsize = AtomicUsize::new(0);
static MOST: AtomicUsize = AtomicUsize::new(0);

// SAFETY: every call is the system allocator's own, with the caller's layout; the counters touch no memory it gives.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        MOST.fetch_max(HELD.fetch_add(l.size(), Ordering::Relaxed) + l.size(), Ordering::Relaxed);
        // SAFETY: as the caller promised us.
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        HELD.fetch_sub(l.size(), Ordering::Relaxed);
        // SAFETY: as the caller promised us.
        unsafe { System.dealloc(p, l) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// The most one decode here may take: these files are small, whatever a wrong byte makes them say.
const MOST_MEMORY: usize = 96 << 20;
/// A quarter of what a thread gets by default.
const STACK: usize = 512 << 10;
/// Pictures a wrong byte made larger than this are checked by their size alone: they may rightly take long.
const LARGE: u64 = 1 << 20;

fn png() -> Vec<u8> {
    let i = image::RgbImage::from_fn(32, 32, |x, y| image::Rgb([x as u8 * 8, y as u8 * 8, 90]));
    let mut out = std::io::Cursor::new(Vec::new());
    i.write_to(&mut out, image::ImageFormat::Png).expect("encoded");
    out.into_inner()
}

/// `whole` cut short and with wrong bytes: everywhere in its first half kilobyte, where its headers are, and at every
/// `step`th place after.
fn broken(whole: &[u8], step: usize) -> impl Iterator<Item = Vec<u8>> + '_ {
    let places = move || (0..whole.len()).filter(move |&i| i < 512 || i % step == 0);
    let cuts = places().map(|n| whole[..n].to_vec());
    let wrong = places().flat_map(move |i| {
        [0x00, 0xff, whole[i] ^ 0x10].into_iter().map(move |b| {
            let mut f = whole.to_vec();
            f[i] = b;
            f
        })
    });
    cuts.chain(wrong)
}

/// Runs `f` and says how much memory it took at its most.
fn counted<T>(f: impl FnOnce() -> T) -> (T, usize) {
    let before = HELD.load(Ordering::Relaxed);
    MOST.store(before, Ordering::Relaxed);
    let out = f();
    (out, MOST.load(Ordering::Relaxed).saturating_sub(before))
}

fn pictures() {
    let files: [(&str, Vec<u8>); 6] = [
        ("png", png()),
        ("jpg", include_bytes!("../testdata/halves.jpg").to_vec()),
        ("progressive jpg", include_bytes!("../testdata/halves-progressive.jpg").to_vec()),
        ("grey jpg", include_bytes!("../testdata/grey.jpg").to_vec()),
        ("webp", include_bytes!("../testdata/halves.webp").to_vec()),
        ("gif", include_bytes!("../testdata/halves.gif").to_vec()),
    ];
    for (name, whole) in files {
        picture::decode(&whole, 64).unwrap_or_else(|e| panic!("the whole {name}: {e}"));
        let (mut n, mut most, mut longest) = (0, 0, Duration::ZERO);
        for f in broken(&whole, 1) {
            let start = Instant::now();
            let ((), took) = counted(|| {
                if let Ok([w, h]) = picture::size(&f)
                    && u64::from(w) * u64::from(h) <= LARGE
                {
                    let _ = picture::decode(&f, 64);
                }
            });
            (n, most, longest) = (n + 1, took.max(most), start.elapsed().max(longest));
        }
        println!("{name}: {n} broken files, at most {} KiB and {longest:?} each", most >> 10);
        assert!(most <= MOST_MEMORY, "a broken {name} took {most} bytes");
    }
}

fn sounds() {
    let files: [(&str, &[u8]); 4] = [
        ("flac", include_bytes!("../testdata/tone.flac")),
        ("mp3", include_bytes!("../testdata/tone.mp3")),
        ("ogg", include_bytes!("../testdata/tone.ogg")),
        ("m4a", include_bytes!("../testdata/tone.m4a")),
    ];
    // All of a file, as the player reads it: from its start, and again from its middle.
    let play = |file: &[u8]| -> Result<f32, String> {
        let store = BlobStore::default();
        let (r, _) = take_in(&mut &file[..], &store).map_err(|e| format!("{e:?}"))?;
        let blobs: Blobs = Arc::new(move |h| store.get_by_hash(h));
        let mut c = Clip::open(&r.hash, &blobs).map_err(|e| format!("{e:?}"))?;
        let length = c.length_us().map_err(|e| format!("{e:?}"))?.min(2_000_000);
        let mut loudest = 0f32;
        let mut out = [[0.0; 2]; 1024];
        for from in [0, length / 2] {
            let mut at = from as f64 / 1e6 * f64::from(c.rate());
            while at < length as f64 / 1e6 * f64::from(c.rate()) {
                c.read(at, 1.0, &mut out).map_err(|e| format!("{e:?}"))?;
                loudest = out.iter().flatten().fold(loudest, |m, x| m.max(x.abs()));
                at += out.len() as f64;
            }
        }
        Ok(loudest)
    };
    for (name, whole) in files {
        if name == "m4a" && !cfg!(feature = "aac") {
            assert!(play(whole).is_err(), "AAC is decoded without its feature");
            continue;
        }
        let loudest = play(whole).unwrap_or_else(|e| panic!("the whole {name}: {e}"));
        assert!(loudest > 0.2, "the whole {name} is quiet: {loudest}");
        let (mut n, mut most, mut longest) = (0, 0, Duration::ZERO);
        for f in broken(whole, 37) {
            let start = Instant::now();
            let (_, took) = counted(|| play(&f));
            (n, most, longest) = (n + 1, took.max(most), start.elapsed().max(longest));
        }
        println!("{name}: {n} broken files, at most {} KiB and {longest:?} each", most >> 10);
        assert!(most <= MOST_MEMORY, "a broken {name} took {most} bytes");
    }
}

/// One test, since the memory is counted for the whole process.
#[test]
fn a_broken_file_costs_no_more_than_itself() {
    for run in [pictures as fn(), sounds] {
        std::thread::Builder::new().stack_size(STACK).spawn(run).expect("a thread").join().expect("it stands");
    }
}

/// The crates that read a stranger's picture or sound, or work for one that does, are those docs/untrusted-media.md
/// lists, at those versions: a new one is read, and written there, before it is used.
#[test]
fn the_decoders_are_the_ones_that_were_read() {
    let lock = include_str!("../../../Cargo.lock");
    // Every package: its name and version, and what it depends on.
    let mut packages: BTreeMap<(&str, &str), Vec<&str>> = BTreeMap::new();
    for p in lock.split("[[package]]").skip(1) {
        let of = |key: &str| p.lines().find_map(|l| l.strip_prefix(key)?.strip_suffix('"'));
        let (Some(name), Some(version)) = (of("name = \""), of("version = \"")) else { panic!("{p}") };
        let on = p.split_once("dependencies = [").map_or("", |d| d.1.split(']').next().unwrap_or_default());
        packages.insert((name, version), on.split('"').skip(1).step_by(2).collect());
    }
    let mut left = vec!["image", "symphonia", "zune-jpeg"];
    let mut found = BTreeMap::new();
    while let Some(d) = left.pop() {
        // A dependency is its name, with its version when the lock has more than one.
        let (name, version) = d.split_once(' ').map_or((d, None), |(n, v)| (n, v.split(' ').next()));
        for (k, on) in packages.iter().filter(|(k, _)| k.0 == name && version.is_none_or(|v| v == k.1)) {
            if found.insert(*k, ()).is_none() {
                left.extend(on);
            }
        }
    }
    let list = include_str!("../../../docs/untrusted-media.md");
    let missing: Vec<String> =
        found.keys().map(|(n, v)| format!("`{n}` {v}")).filter(|c| !list.contains(c.as_str())).collect();
    assert!(missing.is_empty(), "not in docs/untrusted-media.md: {missing:?}");
    assert!(!found.keys().any(|k| k.0 == "rustfft"), "symphonia's `opt-simd` is on");
}
