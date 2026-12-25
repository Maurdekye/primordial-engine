//! What a saved home holds, frozen (world-model.md 3.2, release compatibility A9; the user, 2026-12-21: saved homes and
//! worlds always open in later versions). `pe_world::saved` has the layouts that saves were written with.
//!
//! **If a test here fails, don't edit the frozen table to match.** A changed layout takes a new component id
//! (`ids`, handed out by @world-model) and a converter from the old one; a numbered value is only added at the end.
//! The commit that lands a new numbered value or a wider range also raises `content::VERSION`: the component table doesn't
//! show it, so an older build knows such a save by that number alone. A new component needs no new number, since the
//! table names it.

use pe_sim::ComponentId;
use pe_world::components::old::picture_flags;
use pe_world::components::{
    BuiltinMesh, Sound, blend, body_kind, file_kind, ids, light_kind, playlist_flags, shape_kind, sound_flags,
    sound_gen, sound_kind, standard_flags,
};
use pe_world::content::{Content, ContentError, MAGIC};
use pe_world::preset::home::{home_on, starter};
use pe_world::saved::{FORMAT_1, SINCE_FORMAT_1, saved, saved_desc};
use pe_world::test_util::rehash;

/// Ids whose rows no save holds: they last as long as a session, whose members run one build. They join the frozen ones
/// when whole worlds are saved.
const SESSION_ONLY: [ComponentId; 11] = [
    ComponentId::NODE,
    ids::BODY_STATE,
    ids::HAND,
    ids::PLAYER,
    ids::LIMITS,
    ids::ACCESS,
    ids::INVITED,
    ids::PLAYER_NAME,
    ids::SCRIPTS_HELD,
    ids::MADE,
    ids::SIM_RANGE,
];

#[test]
fn a_saved_component_never_changes_its_layout() {
    let mut changed = Vec::new();
    for l in FORMAT_1.iter().chain(&SINCE_FORMAT_1) {
        let d = saved_desc(ComponentId(l.0))
            .unwrap_or_else(|| panic!("{} is in saves, which would be refused without it", l.1));
        let is = (d.id().0, d.name(), d.size(), d.schema_hash());
        if *l != is {
            changed.push(format!("{:?}, was {l:?}, is {is:?}, its hash {:#x}", l.1, is.3));
        }
    }
    assert!(changed.is_empty(), "saved components changed under their ids: {changed:#?}");
}

/// Every engine id has a place: saved (and then frozen, also when only older saves hold it), session-only, reserved or
/// retired, and only one of them. A component missing from `saved` would be left out of every home without a word.
#[test]
fn every_engine_id_is_accounted_for_once() {
    let mut all: Vec<ComponentId> = saved().iter().map(|d| d.id()).collect();
    assert!(all.is_sorted(), "in id order");
    let mut placed: Vec<ComponentId> = FORMAT_1.iter().chain(&SINCE_FORMAT_1).map(|l| ComponentId(l.0)).collect();
    placed.sort_unstable();
    assert_eq!(all, placed, "each saved component is frozen by the commit that lands it");
    all.extend(SESSION_ONLY.iter().chain(ids::RESERVED).chain(&ids::RETIRED));
    all.sort_unstable();
    let want: Vec<ComponentId> = (ComponentId::NODE.0..=ids::LAST.0).map(ComponentId).collect();
    assert_eq!(
        all, want,
        "a new id goes in one of these lists; one no save ever held, once dropped, in `ids::RETIRED`, for good"
    );
}

/// The numbers a saved row names things by. No schema hash sees a change to one.
#[test]
fn a_numbered_value_keeps_its_meaning() {
    assert_eq!(
        [shape_kind::BOX, shape_kind::SPHERE, shape_kind::CAPSULE, shape_kind::MESH, shape_kind::HULL],
        [1, 2, 3, 4, 5]
    );
    assert_eq!([body_kind::STATIC, body_kind::KINEMATIC, body_kind::DYNAMIC], [0, 1, 2]);
    assert_eq!([light_kind::POINT, light_kind::SPOT, light_kind::DIRECTIONAL], [0, 1, 2]);
    assert_eq!([sound_kind::GENERATOR, sound_kind::CLIP, sound_kind::SCRIPT], [0, 1, 2]);
    assert_eq!([sound_gen::NONE, sound_gen::DAWN_V8], [0, 1]);
    assert_eq!([sound_flags::ENABLED, sound_flags::SPATIAL], [1, 2]);
    assert_eq!([file_kind::OTHER, file_kind::PICTURE, file_kind::SOUND, file_kind::VIDEO], [0, 1, 2, 3]);
    assert_eq!([picture_flags::BOTH_SIDES, playlist_flags::RANDOM_START], [1, 1]);
    assert_eq!([blend::SOLID, blend::CUTOUT, blend::BLENDED], [0, 1, 2]);
    assert_eq!([standard_flags::GREEN_DOWN, standard_flags::SHARP, standard_flags::CLAMP], [1, 2, 4]);
    let meshes =
        [BuiltinMesh::Box, BuiltinMesh::Sphere, BuiltinMesh::Capsule, BuiltinMesh::Flat].map(BuiltinMesh::blob);
    let names = [&b"pe.mesh.box"[..], b"pe.mesh.sphere", b"pe.mesh.capsule", b"pe.mesh.flat"];
    assert_eq!(meshes, names.map(pe_world::BlobRef::of), "a built-in mesh is named by these bytes for good");
}

/// The highest values v0.2.0's edits let a saved sound hold. A lower cap would refuse a home that holds one, whole.
#[test]
fn a_check_on_a_saved_value_is_only_loosened() {
    const { assert!(Sound::MAX_GAIN >= 4.0 && sound_gen::DAWN_V8_PARAM_MAX >= 4.0) }
}

/// A home as v0.2.0 saved it: its courtyard (meshes, materials, a sound) and the starter objects, written by that
/// version's code. It opens for good. The counts are the file's own, not today's `starter()`, which may
/// change.
#[test]
fn a_home_v0_2_0_saved_still_opens() {
    let bytes = include_bytes!("data/home-v0.2.0.bin");
    let c = Content::decode(bytes).expect("content format 1 is read for good");
    assert_eq!((c.items.len(), c.tops().count(), c.blobs.len()), (336, 11, 197), "every object and blob is there");
    let line = pe_world::preset::genesis_line(b"a home's record");
    let h = home_on(line, 5, pe_world::BlobStore::default(), pe_core::Pos::ORIGIN, &c).expect("and the home opens");
    assert!(h.left.whole() && c.corrected == 0, "whole, as it was");
    assert_eq!(Content::decode(&c.encode()).as_ref(), Ok(&c), "and it is the same home in the current format");
}

/// The component table of encoded content: (its count's offset, its entries). Each entry is an id and a schema hash.
fn table(bytes: &[u8]) -> (usize, Vec<(u128, u64)>) {
    let at = MAGIC.len() + 2 + 32; // after the hash
    let n = u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap()) as usize;
    let entry =
        |b: &[u8]| (u128::from_le_bytes(b[..16].try_into().unwrap()), u64::from_le_bytes(b[16..].try_into().unwrap()));
    (at, bytes[at + 8..at + 8 + 24 * n].chunks(24).map(entry).collect())
}

/// `bytes` with its component table replaced, and its hash written again.
fn with_table(bytes: &[u8], t: &[(u128, u64)]) -> Vec<u8> {
    let (at, was) = table(bytes);
    let mut out = bytes[..at].to_vec();
    out.extend((t.len() as u64).to_le_bytes());
    for (id, hash) in t {
        out.extend(id.to_le_bytes());
        out.extend(hash.to_le_bytes());
    }
    out.extend(&bytes[at + 8 + 24 * was.len()..]);
    rehash(&mut out);
    out
}

/// Format 2 names the layout of every component it holds: a row in another layout, of the same size or not, is refused
/// by name, and as another build's content, not a damaged file. The table is canonical.
#[test]
fn content_in_another_layout_is_refused_by_name() {
    let c = starter();
    let bytes = c.encode();
    let (_, t) = table(&bytes);
    assert_eq!(with_table(&bytes, &t), bytes);
    assert!(t.is_sorted_by(|a, b| a.0 < b.0) && t.iter().any(|e| e.0 == ids::COLLIDER.0));
    let refused = |t: &[(u128, u64)]| Content::decode(&with_table(&bytes, t)).unwrap_err();
    let mut other = t.clone();
    let i = t.iter().position(|e| e.0 == ids::COLLIDER.0).unwrap();
    other[i].1 ^= 1;
    let e = refused(&other);
    assert_eq!(e, ContentError::Layout("Collider"));
    assert!(e.other_build() && e.to_string().contains("Collider"), "{e}");
    let mut unknown = t.clone();
    unknown.push((ids::LAST.0 + 1000, 7));
    let e = refused(&unknown);
    assert_eq!(e, ContentError::Component(ComponentId(ids::LAST.0 + 1000)));
    assert!(e.other_build());
    // One too many, one too few, out of order: not what any build writes.
    let light = (ids::LIGHT.0, saved_desc(ids::LIGHT).unwrap().schema_hash());
    let mut more = t.clone();
    more.push(light);
    more.sort_unstable();
    let mut swapped = t.clone();
    swapped.swap(0, 1);
    for bad in [more, t[1..].to_vec(), swapped] {
        let e = refused(&bad);
        assert_eq!(e, ContentError::Malformed("component table"));
        assert!(!e.other_build());
    }
}

/// Format 1 has no table: a component v0.2.0 couldn't save is refused by its id. But for the settings rows a home from
/// before 2026-12-17 can hold, which the home's loader takes off.
#[test]
fn format_1_holds_only_what_v0_2_0_saved() {
    let one = |id: ComponentId| {
        let mut b = MAGIC.to_vec();
        b.extend(1u16.to_le_bytes());
        b.extend(1u64.to_le_bytes());
        b.extend(u32::MAX.to_le_bytes());
        b.extend(1u32.to_le_bytes());
        b.extend(id.0.to_le_bytes());
        b.extend(4u64.to_le_bytes());
        b.extend([1, 0, 0, 0]);
        b.extend(0u64.to_le_bytes());
        Content::decode(&b)
    };
    assert!(one(ids::FOLDER).is_ok());
    assert_eq!(one(ids::HAND), Err(ContentError::Component(ids::HAND)));
    let mut c = one(ids::ACCESS).expect("a copied settings row");
    assert_eq!(c.strip_settings(), 1);
    assert!(c.items[0].rows.is_empty());
}

/// Content carries a settings row it is handed as it is, in either format: the edit path is what refuses it, in words. A
/// row that went missing on the way would let the insert through without a word. Its layout isn't checked, as no save holds
/// one and so none is frozen: content still decodes with the `Access` row of before 2026-12-17 (4 bytes), and after a
/// release changes that layout again.
#[test]
fn content_never_drops_a_settings_row_by_itself() {
    let mut c = starter();
    let limits = pe_world::components::Limits { max_shapes: 900 };
    c.items[0].rows.push((ids::LIMITS, bytemuck::bytes_of(&limits).to_vec()));
    c.items[0].rows.push((ids::ACCESS, vec![1, 0, 0, 0]));
    c.items[0].rows.sort_by_key(|r| r.0);
    assert_eq!(Content::decode(&c.encode()).as_ref(), Ok(&c));
    assert_eq!(Content::from_text(&c.to_text()).as_ref(), Ok(&c));
    let (_, mut t) = table(&c.encode());
    let access = t.iter_mut().find(|e| e.0 == ids::ACCESS.0).expect("in the table");
    access.1 ^= 1;
    assert_eq!(Content::decode(&with_table(&c.encode(), &t)).as_ref(), Ok(&c));
}

/// One object as v0.3.0's file browser saved it to a `.peobject` file: an import, its body and three hulls. It opens for
/// good, in a home and so with its hulls checked. The counts are the file's own.
#[test]
fn an_object_file_v0_3_0_saved_still_opens() {
    let bytes = include_bytes!("data/object-v0.3.0.peobject");
    let c = Content::decode(bytes).expect("content format 2 is read for good");
    assert_eq!(
        (c.items.len(), c.tops().count(), c.blobs.len()),
        (3, 1, 6),
        "every part is there, with its hull and its name"
    );
    let line = pe_world::preset::genesis_line(b"a home's record");
    let h = home_on(line, 5, pe_world::BlobStore::default(), pe_core::Pos::ORIGIN, &c).expect("and the home opens");
    assert!(h.left.whole() && c.corrected == 0, "whole, as it was");
}

/// How many units ordinary worlds come in, and how large the largest is (world-model.md 3.5a; @engine-architect): one that turned
/// into a single unit would be on every machine. Measured, not gated.
#[test]
#[ignore = "a measurement: cargo test -p pe-world --test saved_layouts how_large_what_belongs_together_is -- --ignored --nocapture"]
fn how_large_what_belongs_together_is() {
    use pe_world::preset::{ball_pit_on, gym, plane_on, tower_on};
    let line = pe_world::preset::genesis_line(b"a home's record");
    let (origin, blobs) = (pe_core::Pos::ORIGIN, pe_world::BlobStore::default);
    let home = |c: &Content| home_on(line, 5, blobs(), origin, c).expect("the home opens").world;
    let saved = |b: &[u8]| home(&Content::decode(b).expect("it is read"));
    let worlds = [
        ("a new home", home(&starter())),
        ("the home v0.2.0 saved", saved(include_bytes!("data/home-v0.2.0.bin"))),
        ("the home v0.2.1 saved", saved(include_bytes!("data/home-v0.2.1.bin"))),
        (
            "the home v0.3.0 saved",
            home(
                &pe_world::savelog::read(include_bytes!("data/home-v0.3.0.bin")).expect("it is read").state.content().0,
            ),
        ),
        ("an import v0.3.0 saved", saved(include_bytes!("data/object-v0.3.0.peobject"))),
        ("the plane", plane_on(line, 5, blobs(), origin)),
        ("the ball pit", ball_pit_on(line, 5, blobs(), origin, 200)),
        ("the tower", tower_on(line, 5, blobs(), origin, None)),
        ("the gym", gym::gym_on(line, 5, blobs(), origin)),
    ];
    for (name, w) in worlds {
        let places = w.places();
        let mut units = std::collections::BTreeMap::<_, usize>::new();
        w.store().objects().for_each(|x| *units.entry(w.unit_of(x)).or_default() += 1);
        // In how many of them something lies in a cell of 64 m or more, and the most objects in one of these.
        let metres = |x| places.cell(x).map_or(0.0, |c| 1024.0 * 2f64.powi(c.level));
        let largest = units.iter().max_by_key(|u| u.1).map(|(&x, &n)| (n, metres(x))).expect("a unit");
        let large: Vec<(f64, usize)> = units.iter().map(|(&x, &n)| (metres(x), n)).filter(|u| u.0 >= 64.0).collect();
        println!(
            "{name}: {} objects in {} units, the largest of {} in a cell of {} m; in cells of 64 m or more: {large:?}",
            w.store().objects().count(),
            units.len(),
            largest.0,
            largest.1
        );
    }
}
