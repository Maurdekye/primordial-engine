//! What a file says about whoever took it is gone once it is stored (`pe_world::private`), and the picture is the one it was:
//! its parts are compared here, its pixels in pe-app's media.rs.

use pe_world::BlobStore;
use pe_world::file::{FileError, Manifest, take_in_told};
use pe_world::private::{Told, clean};

/// Made by testdata/told/make.py. All that they say begins with SECRET, but for the place's seconds.
const FILES: [(&str, &[u8]); 7] = [
    ("photo.jpg", include_bytes!("../testdata/told/photo.jpg")),
    ("progressive.jpg", include_bytes!("../testdata/told/progressive.jpg")),
    ("photo.png", include_bytes!("../testdata/told/photo.png")),
    ("photo.webp", include_bytes!("../testdata/told/photo.webp")),
    ("moving.webp", include_bytes!("../testdata/told/moving.webp")),
    ("moving.gif", include_bytes!("../testdata/told/moving.gif")),
    ("photo.avif", include_bytes!("../testdata/told/photo.avif")),
];

fn holds(bytes: &[u8], what: &[u8]) -> bool {
    bytes.windows(what.len()).any(|w| w == what)
}

/// Whether it says anything of what the files here do. The seconds are 617/50, as Pillow writes them.
fn tells(bytes: &[u8]) -> bool {
    holds(bytes, b"SECRET")
        || holds(bytes, &[0, 0, 2, 0x69, 0, 0, 0, 50])
        || holds(bytes, &[0x69, 2, 0, 0, 50, 0, 0, 0])
}

fn cleaned(file: &[u8]) -> (Vec<u8>, Told) {
    let mut f = file.to_vec();
    let told = clean(&mut f);
    (f, told)
}

fn at(f: &[u8], what: &[u8]) -> usize {
    f.windows(what.len()).position(|w| w == what).unwrap_or_else(|| panic!("no {what:?}"))
}

/// Notes as a phone writes them, big-endian: which way up, and the phone's name.
fn notes(turn: u8) -> Vec<u8> {
    let mut b = b"MM\0*\0\0\0\x08\0\x02\x01\x0f\0\x02\0\0\0\x07\0\0\0\x26".to_vec();
    b.extend_from_slice(&[1, 0x12, 0, 3, 0, 0, 0, 1, 0, turn, 0, 0, 0, 0, 0, 0]);
    b.extend_from_slice(b"SECRET\0");
    b
}

fn segment(code: u8, data: &[u8]) -> Vec<u8> {
    [&[0xff, code][..], &(data.len() as u16 + 2).to_be_bytes(), data].concat()
}

#[test]
fn a_picture_says_nothing_once_it_is_stored() {
    for (name, file) in FILES {
        assert!(tells(file), "{name}: the test shows nothing");
        let store = BlobStore::default();
        let (r, len, told) = take_in_told(&mut &file[..], &store).expect(name);
        assert_eq!(told, Told::Cut, "{name}");
        let mut stored = Vec::new();
        Manifest::of(&store, &r).expect("its manifest").write_to(&store, &mut stored).expect("all here");
        assert_eq!(stored.len() as u64, len, "{name}");
        assert!(!tells(&stored), "{name}");
        assert_eq!(cleaned(&stored), (stored.clone(), Told::Nothing), "{name}: a second time nothing is left to do");
    }
}

/// The parts that are the picture are in it byte for byte, and its colour profile.
#[test]
fn the_picture_itself_is_the_same() {
    let [jpg, progressive, png, webp, moving, gif, avif] = FILES.map(|(_, f)| (f, cleaned(f).0));
    // The first picture, from its first table to its end: the second one is behind it.
    for (f, c) in [jpg, progressive] {
        let from = |b: &[u8]| at(b, &[0xff, 0xdb]);
        let end = |b: &[u8]| from(b) + at(&b[from(b)..], &[0xff, 0xd9]) + 2;
        assert_eq!(f[from(f)..end(f)], c[from(&c)..]);
    }
    assert!(holds(&jpg_profile(FILES[0].1), b"acsp") && holds(&cleaned(FILES[0].1).0, &jpg_profile(FILES[0].1)));
    let until = |b: &[u8], from: &[u8], to: &[u8]| b[at(b, from)..at(b, to)].to_vec();
    assert_eq!(until(png.0, b"IDAT", b"IEND"), until(&png.1, b"IDAT", b"IEND"));
    let profile = |b: &[u8]| {
        let k = at(b, b"iCCP");
        b[k..k + 8 + u32::from_be_bytes(b[k - 4..k].try_into().unwrap()) as usize].to_vec()
    };
    assert_eq!(profile(png.0), profile(&png.1));
    assert!(holds(&png.1, b"eXIf"), "it lies on its side");
    let chunk = |b: &[u8], kind: &[u8]| {
        let k = at(b, kind);
        let n = u32::from_le_bytes(b[k + 4..k + 8].try_into().unwrap()) as usize;
        b[k..k + 8 + n].to_vec()
    };
    for kind in [&b"VP8 "[..], b"ICCP"] {
        assert_eq!(chunk(webp.0, kind), chunk(&webp.1, kind));
    }
    let frames = |b: &[u8]| b.windows(4).filter(|w| w == b"ANMF").count();
    assert_eq!((frames(&moving.1), chunk(&moving.1, b"ANMF")), (3, chunk(moving.0, b"ANMF")));
    for (_, c) in [&webp, &moving] {
        assert_eq!(u32::from_le_bytes(c[4..8].try_into().unwrap()) as usize + 8, c.len(), "it says how long it is");
        assert_eq!(c[20] & 12, 8, "it says that it has notes, ours, and no others");
    }
    assert!(holds(&gif.1, b"NETSCAPE2.0") && gif.1.ends_with(&[0x3b]) && gif.1.len() + 27 == gif.0.len());
    // Nothing in it has moved, and only what it says is different.
    assert_eq!(avif.0.len(), avif.1.len());
    let same = |from: usize, to: usize| assert_eq!(avif.0[from..to], avif.1[from..to]);
    same(at(avif.0, b"iref"), at(avif.0, b"mdat") + 4);
    same(at(avif.0, b"</x:xmpmeta>") + 12, avif.0.len() - b"SECRETfilm".len());
}

/// The colour profile's segment of a JPEG.
fn jpg_profile(f: &[u8]) -> Vec<u8> {
    let k = at(f, b"ICC_PROFILE");
    f[k..k - 2 + usize::from(u16::from_be_bytes([f[k - 2], f[k - 1]]))].to_vec()
}

/// Which way up it is stays, whichever of the eight, and one that stands as it lies has no notes at all.
#[test]
fn which_way_up_it_is_stays() {
    let (plain, _) = cleaned(FILES[1].1);
    let k = at(&plain, b"Exif") - 4;
    let plain = [&plain[..k], &plain[k + 36..]].concat();
    assert_eq!(cleaned(&plain).1, Told::Nothing, "the test's own picture is whole");
    for turn in 0..=9 {
        let theirs = segment(0xe1, &[b"Exif\0\0", &notes(turn)[..]].concat());
        let (c, told) = cleaned(&[&plain[..2], &theirs, &plain[2..]].concat());
        assert!(told == Told::Cut && !tells(&c), "{turn}");
        if (2..=8).contains(&turn) {
            let k = at(&c, b"Exif");
            assert_eq!((c.len(), c[k + 25]), (plain.len() + 36, turn));
        } else {
            assert_eq!(c, plain, "{turn}");
        }
    }
}

/// The small picture in a JPEG's header was made before somebody cut the large one, and shows what they cut away.
#[test]
fn the_small_pictures_inside_go() {
    let (plain, _) = cleaned(FILES[0].1);
    assert!(plain[2..].starts_with(b"\xff\xe0\0\x10JFIF\0"), "its header comes first");
    let small = b"SECRETSEC".repeat(4);
    let mut head = plain[6..20].to_vec();
    (head[12], head[13]) = (3, 4);
    head.extend_from_slice(&small);
    let theirs = [&plain[..2], &segment(0xe0, &head), &segment(0xe0, b"JFXX\0\x13SECRET"), &plain[20..]].concat();
    assert_eq!(cleaned(&theirs), (plain, Told::Cut));
}

/// An iPhone's photograph has the same parts as the AVIF here under another name. The film some phones put behind it goes too.
/// One whose notes share bytes with the picture stays as it is, and one with a film's own parts may still say something.
#[test]
fn an_iphone_s_photograph_is_overwritten_where_it_says_something() {
    let mut heic = FILES[6].1.to_vec();
    heic[8..12].copy_from_slice(b"heic");
    let end = heic.len() - b"SECRETfilm".len();
    heic.truncate(end);
    heic.extend_from_slice(b"\0\0\0\x15mpvdSECRET a film");
    let (c, told) = cleaned(&heic);
    assert!(told == Told::Cut && !tells(&c) && c.len() == heic.len());
    assert!(c.ends_with(&[&b"mpvd"[..], &[0; 13]].concat()));
    // Its notes are empty ones, which a reader takes: zeros alone it refuses.
    assert_eq!(c.windows(18).filter(|w| w == b"\0\0\0\0MM\0*\0\0\0\x08\0\0\0\0\0\0").count(), 1);
    // Its list says that the notes lie within the picture.
    let from = at(&heic, b"MM\0*") as u32 - 10;
    let place = at(&heic, &from.to_be_bytes());
    let mut shared = heic.clone();
    shared[place..place + 4].copy_from_slice(&(from + 400).to_be_bytes());
    assert_eq!(cleaned(&shared), (shared, Told::MayTell));
    let mut moving = heic.clone();
    moving.extend_from_slice(b"\0\0\0\x08moov");
    assert_eq!(cleaned(&moving), (moving, Told::MayTell));
}

fn boxed(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    [&(data.len() as u32 + 8).to_be_bytes()[..], kind, data].concat()
}

/// An iPhone's photograph of these items: each one's kind, how its bytes are found, in which file, and the bytes. `more` lies
/// in its list, and `loose` behind the items' bytes, where the list doesn't name it.
fn heic(items: &[(&[u8; 4], u16, u16, &[u8])], more: &[u8], loose: &[u8]) -> Vec<u8> {
    let start = boxed(b"ftyp", b"heic\0\0\0\0");
    let count = (items.len() as u16).to_be_bytes();
    let mut kinds = [&[0; 4][..], &count].concat();
    for (k, (kind, ..)) in items.iter().enumerate() {
        kinds.extend(boxed(b"infe", &[&[2, 0, 0, 0, 0, k as u8 + 1, 0, 0][..], *kind, b"\0"].concat()));
    }
    let kinds = boxed(b"iinf", &kinds);
    let list = |mut from: u32| {
        let mut places = [&[1, 0, 0, 0, 0x44, 0][..], &count].concat();
        for (k, (_, found, file, bytes)) in items.iter().enumerate() {
            for n in [k as u16 + 1, *found, *file, 1] {
                places.extend(n.to_be_bytes());
            }
            places.extend(from.to_be_bytes());
            places.extend((bytes.len() as u32).to_be_bytes());
            from += bytes.len() as u32;
        }
        boxed(b"meta", &[&[0; 4][..], &kinds, &boxed(b"iloc", &places), more].concat())
    };
    let from = (start.len() + list(0).len() + 8) as u32;
    let bytes = items.iter().flat_map(|i| i.3).chain(loose).copied().collect::<Vec<_>>();
    [start, list(from), boxed(b"mdat", &bytes)].concat()
}

/// Whatever of an iPhone's photograph isn't known to be the picture goes, or the player is asked: never is it said to be
/// clean with something left in it.
#[test]
fn nothing_is_left_in_an_iphone_s_photograph_unsaid() {
    let picture = b"the picture's own bytes";
    let note = b"\0\0\0\0MM\0*\0\0\0\x08\0\0SECRET";
    let plain = [(b"hvc1", 0, 0, &picture[..]), (b"Exif", 0, 0, &note[..])];
    let goes = |f: Vec<u8>, what: &str| {
        let (c, told) = cleaned(&f);
        assert!(told == Told::Cut && !tells(&c) && holds(&c, picture) && c.len() == f.len(), "{what}: {told:?}");
        assert_eq!(cleaned(&c).1, Told::Nothing, "{what}, a second time");
    };
    let asks = |f: Vec<u8>, what: &str| assert_eq!(cleaned(&f), (f.clone(), Told::MayTell), "{what}");
    goes(heic(&plain, b"", b""), "a plain one");
    goes(heic(&plain, &boxed(b"uuid", b"SECRET of another program"), b""), "a box in its list that nobody knows");
    goes(heic(&plain, b"", b"SECRET old note"), "bytes that its list doesn't name");
    goes(heic(&plain[..1], b"", b"SECRET old note"), "the same without a note");
    asks(heic(&[plain[0], (b"Exif", 0, 1, &note[..])], b"", b""), "a note that is said to be in another file");
    asks(heic(&[plain[0], (b"Exif", 2, 0, &note[..])], b"", b""), "a note made of other items");
    asks(heic(&[plain[0], (b"what", 0, 0, &note[..])], b"", b""), "an item of a kind nobody knows");
    assert_eq!(cleaned(&heic(&plain[..1], b"", b"")).1, Told::Nothing, "a picture alone");
    // Its properties: how large it is, a description and a date, and which of them it says it needs.
    let size = boxed(b"ispe", &[0, 0, 0, 0, 0, 0, 0, 9, 0, 0, 0, 7]);
    let words = boxed(b"udes", b"\0\0\0\0en\0SECRET place\0\0\0");
    let made = boxed(b"crtt", b"\0\0\0\0SECRET 8");
    let with = |needs: u8| {
        let which = boxed(b"ipma", &[0, 0, 0, 0, 0, 0, 0, 1, 0, 1, 3, 0x81, needs, 3]);
        boxed(b"iprp", &[boxed(b"ipco", &[&size[..], &words, &made].concat()), which].concat())
    };
    goes(heic(&plain, &with(2), b""), "a description and a date");
    let (c, _) = cleaned(&heic(&plain, &with(2), b""));
    assert!(holds(&c, &size) && holds(&c, &boxed(b"udes", &[0; 22])), "each keeps its place");
    asks(heic(&plain, &with(0x82), b""), "a property nobody knows that the picture needs");
    // An item that has a place and no kind.
    let mut lost = heic(&plain, b"", b"");
    let k = at(&lost, b"infe\x02\0\0\0\0\x02") + 9;
    lost[k] = 9;
    asks(lost, "an item that nobody says the kind of");
}

/// A broken file never panics here, whatever is wrong with it. A picture comes out the same when it is cleaned again, or is
/// refused as it is.
#[test]
fn broken_files_are_followed_or_refused() {
    for (name, file) in FILES {
        let cuts = (0..file.len()).map(|n| file[..n].to_vec());
        let wrong = (0..file.len()).flat_map(|i| {
            [0x00, 0xff, file[i] ^ 0x10].map(|b| {
                let mut f = file.to_vec();
                f[i] = b;
                f
            })
        });
        let (mut kept, mut refused) = (0, 0);
        for f in cuts.chain(wrong) {
            let (c, told) = cleaned(&f);
            match told {
                Told::Refused | Told::Unlooked | Told::Nothing => assert!(c == f, "{name}: {told:?}"),
                Told::MayTell => assert_eq!(c.len(), f.len(), "{name}"),
                Told::Cut => {
                    assert!(
                        name == "photo.avif" || cleaned(&c) == (c.clone(), Told::Nothing),
                        "{name}: not the same again"
                    );
                }
            }
            kept += usize::from(told == Told::Cut);
            refused += usize::from(matches!(told, Told::Refused | Told::MayTell));
        }
        assert!(kept > 100 && refused > 20, "{name}: {kept} kept, {refused} refused");
    }
}

/// A JPEG that breaks off within its picture is what came of it, and one that breaks off before is refused, with nothing
/// stored.
#[test]
fn half_a_photograph_is_shared_and_its_notes_alone_are_not() {
    let (_, photo) = FILES[0];
    let scan = at(photo, &[0xff, 0xda]);
    let (half, told) = cleaned(&photo[..scan + 60]);
    assert!(told == Told::Cut && !tells(&half) && half.ends_with(&photo[scan..scan + 60]));
    let store = BlobStore::default();
    let e = take_in_told(&mut &photo[..scan], &store).unwrap_err();
    assert!(matches!(e, FileError::Unclear), "{e:?}");
}

/// Kinds nobody looks into are as they were, and so is what often says something and can't be followed.
#[test]
fn other_files_are_as_they_were() {
    let mut song = b"fLaC\0\0\0\x22".to_vec();
    song.extend_from_slice(&[7; 40]);
    for (file, says) in [
        (&song[..], Told::Unlooked),
        (b"notes about SECRET things", Told::Unlooked),
        (b"", Told::Unlooked),
        (b"II*\0\x08\0\0\0", Told::MayTell),
        (b"FUJIFILMCCD-RAW ", Told::MayTell),
        (b"\0\0\0\x0cJXL \r\n\x87\n", Told::MayTell),
        (b"\0\0\0\x18ftypcrx ", Told::MayTell),
        (b"\0\0\0\x18ftypheic", Told::MayTell),
        (b"\x89PNG\r\n\x1a\n", Told::Refused),
        (b"\xff\xd8\xff\xd9", Told::Refused),
    ] {
        assert_eq!(cleaned(file), (file.to_vec(), says), "{file:?}");
    }
}
