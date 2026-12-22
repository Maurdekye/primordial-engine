//! What a saved home holds, frozen (world-model.md 3.2, release compatibility A9; the user, 2026-12-21: saved homes and
//! worlds always open in later versions). A home's rows are raw bytes with no layout beside them (content format 1), so
//! a component whose fields change under the same id would misread every home saved before, with no error if its size
//! stays the same.
//!
//! **If a test here fails, don't edit its table to match.** A changed layout takes a new component id
//! (`ids`, handed out by @world-model) and a converter from the old one; a numbered value is only added at the end.
//! The first release that saves a new component, numbered value or wider range also raises `content::VERSION`: an older
//! build knows a newer save by that number alone.

use pe_sim::{Component, ComponentId, Transform};
use pe_world::components::{
    Appearance, Body, Folder, Light, Name, Protection, Shape, SimSize, Sound, Starter, body_kind, ids, light_kind,
    shape_kind, sound_flags, sound_gen, sound_kind,
};
use pe_world::content::Content;
use pe_world::preset::home::home_on;

/// (id, name, row size, schema hash: the name, every field's name, kind, offset, count and unit).
type Layout = (u128, String, usize, u64);

fn layout<T: Component>() -> Layout {
    let d = T::desc();
    (d.id().0, d.name().to_string(), d.size(), d.schema_hash())
}

/// Every component a home can hold, as v0.2.0 shipped them. The same in every kit back to the first that saved homes
/// (2026-11-28), but for `Sound`, which came later.
const FROZEN: [(u128, &str, usize, u64); 11] = [
    (2, "Transform", 80, 0xdf07_3e78_2cfa_4a9e),
    (3, "Name", 40, 0xbefc_a367_0075_0c95),
    (4, "Shape", 64, 0xb3c7_2327_bf28_c909),
    (5, "Body", 32, 0x1867_3876_ba23_aa85),
    (7, "Appearance", 80, 0x0deb_6ce4_0ded_5bf2),
    (8, "Light", 32, 0x7ff2_f1e5_9b7b_899c),
    (10, "SimSize", 8, 0xfc94_4f47_5c10_d9a1),
    (11, "Protection", 32, 0xc760_c253_f39d_c4bb),
    (14, "Folder", 4, 0xd96e_a43b_5d95_f569),
    (15, "Starter", 8, 0x0ab9_ac2d_08e5_ebf1),
    (17, "Sound", 96, 0x9aff_8861_7224_66fa),
];

/// Ids whose rows no save holds: they last as long as a session, whose members run one build. They move to [`FROZEN`]
/// when whole worlds are saved.
const SESSION_ONLY: [ComponentId; 7] =
    [ComponentId::NODE, ids::BODY_STATE, ids::HAND, ids::PLAYER, ids::LIMITS, ids::ACCESS, ids::INVITED];

/// Components no release has saved yet: they may still change. The first release that ships one moves it to [`FROZEN`].
const UNRELEASED: [ComponentId; 0] = [];

#[test]
fn a_saved_component_never_changes_its_layout() {
    let now = [
        layout::<Transform>(),
        layout::<Name>(),
        layout::<Shape>(),
        layout::<Body>(),
        layout::<Appearance>(),
        layout::<Light>(),
        layout::<SimSize>(),
        layout::<Protection>(),
        layout::<Folder>(),
        layout::<Starter>(),
        layout::<Sound>(),
    ];
    let frozen = FROZEN.map(|(id, n, size, h)| (id, n.to_string(), size, h));
    for (was, is) in frozen.iter().zip(&now) {
        assert_eq!(was, is, "a saved component changed under its id (left: frozen; all now: {now:#x?})");
    }
}

/// Every engine id has a place: frozen, session-only, unreleased or retired, and only one of them.
#[test]
fn every_engine_id_is_accounted_for_once() {
    let mut all: Vec<u128> = FROZEN.iter().map(|f| f.0).collect();
    all.extend(SESSION_ONLY.iter().chain(&UNRELEASED).chain(&ids::RETIRED).map(|c| c.0));
    all.sort_unstable();
    let want: Vec<u128> = (ComponentId::NODE.0..=ids::LAST.0).collect();
    assert_eq!(all, want, "a new id goes in one of this file's lists; a retired one in `ids::RETIRED`, for good");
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
    home_on(line, 5, pe_world::BlobStore::default(), pe_core::Pos::ORIGIN, &c).expect("and the home opens");
}
