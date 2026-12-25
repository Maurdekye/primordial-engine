//! The saved home's file that only grows (`pe_world::savelog`).

use pe_world::content::{Content, ContentError};
use pe_world::savelog::{At, Change, Changed, HEADER, Read, State, encode, header, read, saves};
use pe_world::test_util::{big_home, shelves};

/// The home's number line, and the file before the one a test writes.
const LINE: [u8; 8] = [7; 8];

/// A file being written, with the state it should hold after each save.
struct Log {
    bytes: Vec<u8>,
    at: At,
    state: State,
    /// Where each save ends, and the content then.
    saved: Vec<(usize, Content)>,
}

impl Log {
    fn new(c: &Content) -> Log {
        Log::in_file(At::first(LINE), c)
    }

    fn in_file(at: At, c: &Content) -> Log {
        let mut l = Log { bytes: header(), at, state: State::default(), saved: Vec::new() };
        l.save_as(c, true);
        l
    }

    fn save_as(&mut self, c: &Content, base: bool) -> usize {
        let Changed { change, next, .. } = self.state.change_to(c);
        let b = encode(&mut self.at, &change, next, self.saved.len() as i64, base);
        self.state.apply(change, next);
        self.bytes.extend_from_slice(&b);
        self.saved.push((self.bytes.len(), self.state.content().0));
        b.len()
    }

    fn save(&mut self, c: &Content) -> usize {
        self.save_as(c, false)
    }
}

/// The same objects, whatever the order of the top-level ones, which means nothing.
fn same(a: &Content, b: &Content) -> bool {
    let tops = |c: &Content| {
        let t: Vec<u32> = c.tops().collect();
        let mut v: Vec<_> = (0..t.len())
            .map(|k| {
                let (from, to) = (t[k] as usize, t.get(k + 1).map_or(c.items.len(), |e| *e as usize));
                let items = c.items[from..to].iter();
                items.map(|i| (i.parent.map(|p| p - t[k]), i.rows.clone())).collect::<Vec<_>>()
            })
            .collect();
        v.sort();
        v
    };
    a.blobs == b.blobs && tops(a) == tops(b)
}

fn content(r: &Read) -> Content {
    r.state.content().0
}

#[test]
fn a_home_reads_back_as_it_was_after_every_save() {
    let mut c = shelves();
    let mut l = Log::new(&c);
    assert!(c.move_top(0, 4.0, 4.0));
    l.save(&c);
    c.append(&big_home(3, 1, 4));
    l.save(&c);
    c.items.remove(0); // the lantern, a top-level object with nothing under it
    c.items.iter_mut().for_each(|i| i.parent = i.parent.map(|p| p - 1));
    l.save(&c);
    let r = read(&l.bytes).unwrap();
    assert!(same(&content(&r), &c) && !r.damaged && r.good == l.bytes.len() && r.state == l.state);
    assert_eq!((r.at, r.time, r.base_time), (l.at, 3, 0));
    // Each save is still there to go back to.
    let ends = saves(&l.bytes);
    assert_eq!(ends.iter().map(|e| e.1).collect::<Vec<_>>(), l.saved.iter().map(|s| s.0).collect::<Vec<_>>());
    for (end, then) in &l.saved {
        assert_eq!(&content(&read(&l.bytes[..*end]).unwrap()), then);
    }
}

/// Isolation Invariance: one moved object adds as much in a home of 20,000 as in one of ten, and nothing moved adds
/// nothing.
#[test]
fn a_save_is_as_large_as_what_changed() {
    let sizes = [10, 20_000].map(|n| {
        let mut c = big_home(n, 0, 0);
        let mut l = Log::new(&c);
        assert_eq!(l.save(&c), 0, "nothing changed");
        assert!(c.move_top(5, 7.0, 7.0));
        l.save(&c)
    });
    assert_eq!(sizes[0], sizes[1]);
    assert!(sizes[0] < 1000, "{} bytes for one box", sizes[0]);
}

/// The last save cut at every byte, and with every byte changed: the home is the one before it, and the rest is no
/// damage. Red with `piece`'s hash check off.
#[test]
fn a_save_that_was_cut_off_leaves_the_one_before_it() {
    let mut c = shelves();
    let mut l = Log::new(&c);
    assert!(c.move_top(0, 4.0, 4.0));
    l.save(&c);
    let (good, then) = l.saved.last().cloned().unwrap();
    assert!(c.move_top(0, 9.0, 9.0));
    l.save(&c);
    let check = |bytes: &[u8], what: &str| {
        let r = read(bytes).unwrap();
        assert!(content(&r) == then && r.good == good && !r.damaged, "{what}");
    };
    for cut in good..l.bytes.len() {
        check(&l.bytes[..cut], &format!("cut at {cut}"));
        let mut b = l.bytes.clone();
        b[cut] ^= 0x40;
        check(&b, &format!("changed at {cut}"));
        // What a disk leaves when only the file's length was kept.
        b[cut..].fill(0);
        if b != l.bytes {
            check(&b, &format!("zeros from {cut}"));
        } // else the save ends in zeros itself, and is whole
    }
    // A home cut off in its very first save holds none.
    let first = l.saved[0].0;
    for cut in 0..first {
        assert!(matches!(read(&l.bytes[..cut]), Err(ContentError::Malformed(_))), "{cut}");
    }
}

/// (@engine-architect) A power cut can leave the later pieces of a save on the disk and not an earlier one. Then the save
/// counts for nothing, and the home is the one before it, an object's old picture with it; it is told as damage unless
/// the end is what's missing. Red with the first piece's mark left out of `last_is_whole`.
#[test]
fn a_save_with_a_hole_in_it_counts_for_nothing() {
    use pe_sim::ComponentId;
    use pe_world::components::{BlobRef, Collider, ids};
    let mut c = big_home(6000, 0, 0);
    let picture = |c: &mut Content, item: usize, fill: u8| {
        let bytes = vec![fill; 300 << 10];
        let row = c.items[item].rows.iter_mut().find(|r: &&mut (ComponentId, _)| r.0 == ids::COLLIDER).unwrap();
        let shape: Collider = bytemuck::pod_read_unaligned(&row.1);
        let old = shape.mesh.hash;
        row.1 = bytemuck::bytes_of(&Collider { mesh: BlobRef::of(&bytes), ..shape }).to_vec();
        c.blobs.remove(&old);
        c.blobs.insert(BlobRef::of(&bytes).hash, bytes);
    };
    picture(&mut c, 0, 1);
    picture(&mut c, 1, 2);
    let mut l = Log::new(&c);
    assert!(c.move_top(5, 4.0, 4.0));
    l.save(&c);
    let (good, then) = l.saved.last().cloned().unwrap();
    picture(&mut c, 0, 3);
    picture(&mut c, 1, 4);
    for k in 0..4000 {
        assert!(c.move_top(k, 60.0, f64::from(k)));
    }
    l.save(&c);
    // Where its pieces start, by the bytes each one starts with.
    let mark = &l.bytes[HEADER..HEADER + 16];
    let starts: Vec<usize> = (good..l.bytes.len() - 16).filter(|&i| l.bytes[i..].starts_with(mark)).collect();
    assert!(starts.len() >= 4, "{} pieces", starts.len());
    assert!(!read(&l.bytes).unwrap().damaged);
    for (k, &from) in starts.iter().enumerate() {
        let end = starts.get(k + 1).copied().unwrap_or(l.bytes.len());
        let mut b = l.bytes.clone();
        b[from..end].fill(0);
        let r = read(&b).unwrap();
        assert!(content(&r) == then, "piece {k} lost: the home before that save");
        assert_eq!((r.good, r.damaged), (good, k + 1 < starts.len()), "piece {k}");
        let mut known = read(&l.bytes[..good]).unwrap();
        assert_eq!(known.go_on(&b[good..]).is_some(), k + 1 == starts.len(), "piece {k}");
    }
}

/// Adding a piece and moving an object straight away write what comparing the whole home with the result finds.
#[test]
fn a_direct_change_is_the_one_that_comparing_finds() {
    let home = big_home(20, 1, 3);
    let state = Log::new(&home).state;
    let (mut now, numbers) = state.content();
    let piece = shelves();
    let mut with = now.clone();
    with.append(&piece);
    let (direct, compared) = (state.add(&piece), state.change_to(&with));
    assert_eq!((&direct.change, direct.next), (&compared.change, compared.next));
    assert_eq!(direct.numbers[..], compared.numbers[now.items.len()..]);

    let top = now.tops().nth(4).unwrap();
    let n = numbers[top as usize];
    assert!(now.move_top(top, 50.0, 6.0));
    assert_eq!(state.move_top(n, 50.0, 6.0), Some(state.change_to(&now).change));
    let mut there = state.clone();
    there.apply(state.move_top(n, 50.0, 6.0).unwrap(), state.next);
    assert_eq!(there.move_top(n, 50.0, 6.0), Some(Change::default()), "it is there already");
    assert_eq!(state.move_top(state.next, 1.0, 1.0), None, "no such object");
}

/// Reading on from an earlier read, however far the file has grown and wherever its last save was cut off, gives what
/// reading the whole file gives. A tail that is damaged, or belongs to another file, is refused and changes nothing.
#[test]
fn reading_on_gives_what_reading_the_whole_file_gives() {
    let mut c = big_home(20, 1, 3);
    let mut l = Log::new(&c);
    for k in 0..4 {
        assert!(c.move_top(k, 50.0, f64::from(k)));
        if k == 2 {
            c.items.remove(5);
        }
        l.save(&c);
    }
    let ends: Vec<usize> = l.saved.iter().map(|s| s.0).collect();
    for &from in &ends {
        let known = read(&l.bytes[..from]).unwrap();
        for to in from..=l.bytes.len() {
            let mut r = known.clone();
            assert!(r.go_on(&l.bytes[from..to]).is_some(), "{from}..{to}");
            assert_eq!(r, read(&l.bytes[..to]).unwrap(), "{from}..{to}");
        }
    }
    let known = read(&l.bytes[..ends[0]]).unwrap();
    let mut bad = l.bytes[ends[0]..].to_vec();
    bad[(ends[1] - ends[0]) / 2] ^= 1;
    let mut other = Log::in_file(At::first([8; 8]), &big_home(20, 1, 3));
    let from = other.bytes.len();
    assert!(c.move_top(0, 60.0, 0.0));
    other.save(&c);
    for tail in [&bad[..], &other.bytes[from..], &l.bytes[ends[1]..]] {
        let mut r = known.clone();
        assert!(r.go_on(tail).is_none());
        assert_eq!(r, known);
    }
}

/// A damaged spot anywhere costs at most the objects in its piece (@engine-architect's High): the others open in their
/// newest state, and the file before it gives back those lost from the base.
#[test]
fn a_damaged_spot_costs_only_what_was_written_there() {
    let mut c = big_home(6000, 0, 0);
    let older = Log::new(&c);
    let mut l = Log::in_file(older.at.next_file(), &c);
    let older = read(&older.bytes).unwrap();
    let stranger = read(&Log::in_file(At::first([8; 8]), &shelves()).bytes).unwrap();
    let base = l.saved[0].0;
    for k in 0..20 {
        assert!(c.move_top(k * 100, 50.0, f64::from(k)));
        l.save(&c);
    }
    let whole = read(&l.bytes).unwrap();
    assert!(!whole.damaged);
    let step = l.bytes.len() / 60;
    for spot in (0..l.saved[19].0).step_by(step).chain([0, HEADER, base - 1, base, base + 1]) {
        let mut b = l.bytes.clone();
        let to = (spot + 100).min(b.len());
        b[spot..to].iter_mut().for_each(|x| *x ^= 0x5a);
        let mut r = read(&b).unwrap_or_else(|e| panic!("{spot}: {e}"));
        assert!(r.damaged, "{spot}");
        assert_eq!((r.good, r.at, r.time), (whole.good, whole.at, whole.time), "{spot}");
        let same = |r: &Read| whole.state.objects.iter().filter(|(n, e)| r.state.objects.get(n) == Some(e)).count();
        let lost = whole.state.objects.len() - same(&r);
        assert!(lost < 2500, "{spot}: {lost} objects lost or older");
        assert!(r.state.objects.keys().all(|n| whole.state.objects.contains_key(n) || spot >= base), "{spot}");
        assert_eq!(r.fill_from(&stranger), 0, "another file's numbers mean other objects");
        r.fill_from(&older);
        let lost = whole.state.objects.keys().filter(|n| !r.state.objects.contains_key(n)).count();
        assert!(lost <= 2, "{spot}: {lost} objects still missing"); // those a lost save put anew
    }
}

/// A child whose folder was lost stays, as a top-level object, and so does one behind a lost sibling.
#[test]
fn what_stood_in_or_behind_a_lost_object_stays() {
    let l = Log::new(&shelves());
    for lost in l.state.objects.keys() {
        let mut s = l.state.clone();
        s.objects.remove(lost);
        let (c, numbers) = s.content();
        assert_eq!(c.items.len(), l.state.objects.len() - 1);
        assert_eq!(numbers.len(), c.items.len());
        assert!(Content::decode(&c.encode()).is_ok(), "{lost}");
    }
}

/// Another build's file is told apart from a damaged one.
#[test]
fn a_later_version_s_file_is_not_a_damaged_one() {
    let l = Log::new(&shelves());
    let mut b = l.bytes.clone();
    for later in [pe_world::savelog::GOES_ON + 1, pe_world::content::VERSION + 1] {
        b[HEADER - 2..HEADER].copy_from_slice(&later.to_le_bytes());
        assert_eq!(read(&b), Err(ContentError::Newer(later)));
    }
    assert_eq!(pe_world::savelog::newer_format(&l.bytes), None);
    // A build that knows only homes in one piece leaves this one alone too.
    assert_eq!(Content::decode(&l.bytes), Err(ContentError::Newer(pe_world::savelog::VERSION)));
}

/// Numbers are never used again, also not after a new base, and a picture no object shows any more isn't in it.
#[test]
fn a_new_base_keeps_the_numbers_and_leaves_out_what_nothing_uses() {
    let c = shelves();
    let mut l = Log::new(&c);
    l.save(&Content::default());
    assert_eq!(read(&l.bytes).unwrap().state.objects.len(), 0);
    l.save(&c);
    let next = l.state.next;
    l.state.blobs.insert([1; 32], vec![1; 100]);
    let base: Change = l.state.base();
    assert!(!base.blobs.contains(&vec![1; 100]));
    let mut b = header();
    b.extend(encode(&mut l.at.next_file(), &base, next, 9, true));
    let r = read(&b).unwrap();
    assert_eq!((&r.state.objects, r.state.next, r.base_time), (&l.state.objects, next, 9));
}

/// What is added to a closed home was made then, by either way of adding it; what is there stays as old as it was.
#[test]
fn what_is_added_to_a_closed_home_was_made_then() {
    let mut c = shelves();
    c.steps = 6_400;
    let mut l = Log::new(&c);
    let (there, piece) = (c.items.len(), big_home(1, 0, 0));
    let to = l.state.add(&piece);
    l.state.apply(to.change, to.next);
    c.append(&piece);
    let want = [vec![0; there], vec![100; piece.items.len()]].concat();
    assert_eq!((&c.made, &l.state.content().0.made), (&want, &want));
}

/// A moved object keeps its number, so it keeps its place in the list and only its own row is written, also when it
/// stands on top of others.
#[test]
fn a_moved_object_keeps_its_number() {
    let mut c = shelves();
    let l = Log::new(&c);
    assert!(c.move_top(1, 9.0, 9.0)); // Tools, with three under it
    let to = l.state.change_to(&c);
    assert_eq!((to.change.put.len(), to.change.gone.len(), to.next), (1, 0, l.state.next));
    let mut s = l.state.clone();
    s.apply(to.change, to.next);
    assert_eq!(s.content(), (c, to.numbers));
}
