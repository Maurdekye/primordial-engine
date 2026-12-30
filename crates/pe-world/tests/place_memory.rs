//! (Isolation Invariance, regions) What reading one place of a saved domain takes in memory and from the disk: what is
//! there, however large the domain is and however its file came about. In a program of its own: it counts what is allocated.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::io;
use std::time::Instant;

use pe_core::coords::{CellKey, Offset};
use pe_core::{Frame, MemberKey, ObjectId, Pos};
use pe_sim::{ComponentId, Transform};
use pe_world::components::{RigidBody, body_kind};
use pe_world::savelog::by_place::{ByPlace, Since, Stand, update};
use pe_world::savelog::table::Bytes;
use pe_world::savelog::{At, Change, Changed, Entry, State, encode, encode_base};
use pe_world::test_util::big_home;
use pe_world::{BlobStore, GENESIS, World};

/// The system's allocator, counting what each thread has and the most it had.
struct Counting;

thread_local! {
    static HAS: Cell<isize> = const { Cell::new(0) };
    static MOST: Cell<isize> = const { Cell::new(0) };
}

fn count(by: isize) {
    // Nothing to count on a thread that is ending.
    let _ = HAS.try_with(|n| {
        n.set(n.get() + by);
        let _ = MOST.try_with(|m| m.set(m.get().max(n.get())));
    });
}

// SAFETY: every call is the system allocator's own, with the caller's layout; the counters touch no memory it gives.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        count(l.size() as isize);
        // SAFETY: as the caller promised us.
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        count(-(l.size() as isize));
        // SAFETY: as the caller promised us.
        unsafe { System.dealloc(p, l) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// A file that counts what is read of it.
struct Counted<'a> {
    file: &'a Vec<u8>,
    read: Cell<usize>,
}

impl Bytes for Counted<'_> {
    fn bytes(&self, at: u64, len: usize) -> io::Result<Vec<u8>> {
        self.read.set(self.read.get() + len);
        self.file.bytes(at, len)
    }
}

/// How a home's file came about.
#[derive(Clone, Copy, Debug)]
enum Made {
    /// In the order of the cells, as a new base is.
    ByCell,
    /// Each piece has things from everywhere: what is near takes many pieces.
    Mixed,
    /// By cell, and then a table that is behind: nearly as much was saved since as may be.
    Behind,
}

fn cell_of(e: &Entry) -> CellKey {
    let row = e.rows.iter().find(|r| r.0 == ComponentId::TRANSFORM).expect("a place");
    let t: Transform = bytemuck::pod_read_unaligned(&row.1);
    Pos::ORIGIN.checked_add(Offset(t.pos)).unwrap().cell(-5).unwrap()
}

/// The file of a home with `n` boxes a metre apart.
fn home(n: u32, made: Made) -> Vec<u8> {
    let Changed { mut change, next, .. } = State::default().change_to(&big_home(n, 0, 0));
    change.put.iter_mut().for_each(|(n, e)| e.id = ObjectId::from_u128(u128::from(*n) + 5000));
    let stand = change.put.iter().map(|(n, e)| (*n, Stand::In(cell_of(e)))).collect();
    let mut order: Vec<u64> = change.put.keys().copied().collect();
    match made {
        Made::Mixed => order.sort_by_key(|n| (n.wrapping_mul(0x9E37_79B9_7F4A_7C15), *n)),
        _ => order.sort_by_key(|n| (cell_of(&change.put[n]).c, *n)),
    }
    let mut at = At::first([7; 8]).with_tables();
    let mut file = at.header();
    let base = encode_base(&mut at, &change, next, 0, &order);
    let mut since = Since::default();
    since.take(&base, file.len() as u64).unwrap();
    file.extend(base);
    let len = file.len() as u64;
    file.extend(update(&file, len, &mut at, &since, &stand, 1).unwrap().0);
    if let Made::Behind = made {
        let end = file.len() + (250 << 10);
        // From the far end of the home, so that none of it is asked for.
        for n in change.put.keys().rev() {
            if file.len() >= end {
                break;
            }
            let put = [(*n, change.put[n].clone())].into();
            file.extend(encode(&mut at, &Change { put, ..Change::default() }, next, 2, false));
        }
    }
    file
}

/// What a place took.
struct Took {
    objects: usize,
    most: usize,
    read: usize,
}

/// Reads four cells of 32 m, about 3,100 boxes.
fn read(file: &Vec<u8>) -> Took {
    let src = Counted { file, read: Cell::new(0) };
    let cells: Vec<CellKey> = [[8.0, 8.0], [40.0, 8.0], [8.0, 40.0], [40.0, 40.0]]
        .iter()
        .map(|[x, z]| Pos::ORIGIN.checked_add(Offset([*x, 0.0, *z])).unwrap().cell(-5).unwrap())
        .collect();
    let before = HAS.get();
    MOST.set(before);
    let part = ByPlace::open(&src, file.len() as u64).and_then(|mut o| o.near(&cells)).unwrap();
    Took { objects: part.state.objects.len(), most: (MOST.get() - before) as usize, read: src.read.get() }
}

fn measure(n: u32, made: Made) -> Took {
    let file = home(n, made);
    let t = Instant::now();
    let took = read(&file);
    println!(
        "{n} objects, {made:?}: file {} KB; {} objects in {:?}, at most {} KB in memory, {} KB read",
        file.len() >> 10,
        took.objects,
        t.elapsed(),
        took.most >> 10,
        took.read >> 10
    );
    took
}

#[test]
fn a_place_takes_the_memory_of_what_is_there() {
    let small = measure(10_000, Made::ByCell);
    assert!(small.objects > 3000, "{}", small.objects);
    let large = measure(80_000, Made::ByCell);
    assert_eq!(large.objects, small.objects);
    // The table is a level deeper at most, and the pieces at the edges have other things beside what is wanted.
    assert!(large.most < small.most * 5 / 4 + (1 << 20), "{} against {}", large.most, small.most);
    assert!(large.read < small.read * 5 / 4 + (1 << 20), "{} against {}", large.read, small.read);
    // What was saved since the table adds itself once, not the home.
    let behind = measure(80_000, Made::Behind);
    assert!(behind.most < large.most + (4 << 20), "{} against {}", behind.most, large.most);
    // Even where every piece has to be read, they aren't all in memory at once.
    let mixed = measure(80_000, Made::Mixed);
    assert_eq!(mixed.objects, small.objects);
    assert!(mixed.read > large.read * 3, "{} against {}: this home isn't mixed", mixed.read, large.read);
    assert!(mixed.most < large.most * 3 / 2 + (8 << 20), "{} against {}", mixed.most, large.most);
}

/// The same at a million objects. The numbers are printed.
#[test]
#[ignore = "a measurement: a million objects, in a release build"]
fn a_place_among_a_million() {
    for made in [Made::ByCell, Made::Behind, Made::Mixed] {
        for n in [10_000, 100_000, 1_000_000] {
            measure(n, made);
        }
    }
    let file = home(1_000_000, Made::ByCell);
    let (before, t) = (HAS.get(), Instant::now());
    MOST.set(before);
    let all = pe_world::savelog::read(&file).unwrap().state.objects.len();
    println!("all {all} read whole in {:?}, at most {} KB in memory", t.elapsed(), (MOST.get() - before) >> 10);
}

/// What the game and a job beside it have allocated between them after `steps` steps each, the job on a copy of the world from before: with each asking
/// where things belong in every step, or neither. In a domain of `n` boxes, `moving` of which move at both, elsewhere at each.
fn beside(n: u32, moving: u32, steps: u32, asking: bool) -> isize {
    let of = |n: u32| ObjectId::from_u128(u128::from(n) + 5000);
    let step = move |w: &mut World, s: u32, z: f64| {
        for i in 0..moving {
            let to = Offset([f64::from(i % 64), f64::from(s) * 0.05, z + f64::from(i / 64)]);
            w.insert(of(i), Transform::at(Pos::ORIGIN.checked_add(to).unwrap())).unwrap();
        }
        w.set_frame(Frame(w.frame().0 + 1));
        if asking {
            w.places();
        }
    };
    let before = HAS.get();
    let mut game = World::new(1, BlobStore::default());
    for i in 0..n {
        game.create(of(i), None, MemberKey([1; 32]), GENESIS).unwrap();
        let at = Offset([f64::from(i % 64), 0.0, f64::from(i / 64)]);
        game.insert(of(i), Transform::at(Pos::ORIGIN.checked_add(at).unwrap())).unwrap();
        game.insert(of(i), RigidBody { kind: body_kind::DYNAMIC, ..RigidBody::default() }).unwrap();
    }
    if asking {
        game.places();
    }
    let mut job = game.clone();
    let (to_job, asked) = std::sync::mpsc::sync_channel::<u32>(0);
    let (answer, answers) = std::sync::mpsc::sync_channel::<isize>(0);
    std::thread::scope(|s| {
        s.spawn(move || {
            for n in asked {
                step(&mut job, n, -500.0);
                answer.send(HAS.get()).unwrap();
            }
        });
        let mut of_job = 0;
        for n in 0..steps {
            step(&mut game, n, 500.0);
            to_job.send(n).unwrap();
            of_job = answers.recv().unwrap();
        }
        let took = HAS.get() - before + of_job;
        drop(to_job);
        took
    })
}

/// (Isolation Invariance) What it takes that the game and a job each have their own table of places. It doesn't grow with the steps they are apart, nor with
/// what neither moved.
#[test]
fn a_table_of_its_own_takes_what_moved() {
    let tables = |n, moving, steps| {
        let took = beside(n, moving, steps, true) - beside(n, moving, steps, false);
        println!("{n} boxes, {moving} moving, {steps} steps apart: {} KB for the tables", took >> 10);
        took
    };
    for (n, soon, late) in [(1000, 60, 600), (4000, 10, 60)] {
        let one = tables(n, 0, 1);
        let few = [tables(n, 100, soon), tables(n, 100, late)];
        let all = [tables(n, n, soon), tables(n, n, late)];
        for [short, long] in [few, all] {
            assert!(long < short * 5 / 4 + (64 << 10), "{long} after {late} steps, {short} after {soon}");
        }
        assert!(all[1] < one * 5 / 2 + (64 << 10), "{} with all of them moving, {one} with none", all[1]);
    }
}
