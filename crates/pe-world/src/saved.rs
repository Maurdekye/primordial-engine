//! What a save may hold, and the layouts saves were written with (world-model.md 3.2, release compatibility A9; the user,
//! 2026-12-21: saved homes and worlds always open in later versions). A saved row is raw bytes, so a component whose
//! fields changed under the same id would be misread, with no error if its size stayed the same. Content format 2 names
//! each row's layout by its schema hash ([`crate::content`]); format 1 names none, and has the layouts of [`FORMAT_1`].

use std::sync::LazyLock;

use pe_sim::{Component, ComponentDesc, ComponentId, Transform};

use crate::components::{
    Access, Active, Collider, File, Folder, Invited, Light, Limits, Material, Name, OneThing, Playback, Playlist,
    Protection, Renderer, RigidBody, Separate, SimSize, Sound, Standard, Starter, old,
};

/// (id, name, row size, schema hash) of a component as saves hold it.
pub type Layout = (u128, &'static str, usize, u64);

/// Every component a format 1 home can hold, as v0.2.0 shipped them. The same in every kit back to the first that saved
/// homes (2026-11-28), but for `Sound`, which came later.
///
/// **Never edit a line of this to match the code.** It says what is in files that players have. A changed layout takes a
/// new component id and a converter from the old one. The hash covers the component's name and every field's name, kind,
/// offset, count, unit and colour space, so renaming a field, harmless as it looks, would refuse every saved home too.
pub const FORMAT_1: [Layout; 11] = [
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

/// Components a save may hold since then: each is added here by the commit that lands it on main, and frozen from then on
/// as [`FORMAT_1`] is. Not only once a release ships it: test kits are built from main and save the player's own home. A
/// line stays, and its component stays readable, when the feature it was for is dropped.
pub const SINCE_FORMAT_1: [Layout; 13] = [
    (19, "File", 56, 0x3dcf_2430_3b22_d7c5),
    (20, "Playback", 40, 0x2fbd_632f_ae46_e455),
    (21, "Picture", 56, 0x2a85_fed1_ac82_7c0f),
    (24, "Playlist", 400, 0x7e56_d014_9311_337f),
    (26, "Renderer", 72, 0x2699_df70_5cdb_e62f),
    (27, "Collider", 64, 0xaf48_5972_be33_45e1),
    (28, "Body", 36, 0xd31a_11ef_523c_cdb9),
    (29, "Material", 40, 0xbaa2_4275_a702_2168),
    (30, "Standard", 312, 0xfe8f_af5f_f08d_496e),
    (32, "File", 56, 0xa4f2_3c09_dd03_8779),
    (33, "Active", 264, 0x58ec_f126_4c7b_9e33),
    (36, "OneThing", 4, 0xa19b_721b_40d6_195f),
    (52, "Separate", 4, 0xdffb_62f0_cffc_21f3),
];

/// The engine components a save may hold, in id order, as this build describes them. Not a world's registry: that has
/// only the components the world registered (a home with no folder has no `Folder`), and also those no save holds.
/// `tests/saved_layouts.rs` checks that every engine id is either here or known to be left out.
static SAVED: LazyLock<Vec<ComponentDesc>> = LazyLock::new(|| {
    vec![
        Transform::desc(),
        Name::desc(),
        old::Shape::desc(),
        old::Body::desc(),
        old::Appearance::desc(),
        Light::desc(),
        SimSize::desc(),
        Protection::desc(),
        Folder::desc(),
        Starter::desc(),
        Sound::desc(),
        old::File::desc(),
        Playback::desc(),
        old::Picture::desc(),
        Playlist::desc(),
        Renderer::desc(),
        Collider::desc(),
        RigidBody::desc(),
        Material::desc(),
        Standard::desc(),
        File::desc(),
        Active::desc(),
        OneThing::desc(),
        Separate::desc(),
    ]
});

/// A domain's settings rows. No save holds them, but content can be handed them (an old copy of a `World settings`): it
/// carries them as they are, the edit path refuses them in words, and the home's loader takes them off
/// ([`crate::content::Content::strip_settings`]).
static SETTINGS: LazyLock<Vec<ComponentDesc>> = LazyLock::new(|| vec![Limits::desc(), Access::desc(), Invited::desc()]);

/// The components a save may hold ([`SAVED`]).
pub fn saved() -> &'static [ComponentDesc] {
    &SAVED
}

/// How this build describes component `id`, if a save may hold it.
pub fn saved_desc(id: ComponentId) -> Option<&'static ComponentDesc> {
    SAVED.iter().find(|d| d.id() == id)
}

/// How this build describes component `id`, if content may carry it: a save's, or a settings row.
pub(crate) fn content_desc(id: ComponentId) -> Option<&'static ComponentDesc> {
    saved_desc(id).or_else(|| SETTINGS.iter().find(|d| d.id() == id))
}

/// Whether `id` is one of a domain's settings rows ([`SETTINGS`]).
pub(crate) fn is_settings(id: ComponentId) -> bool {
    SETTINGS.iter().any(|d| d.id() == id)
}

/// The schema hash of component `id` in a format 1 save.
pub fn format_1_hash(id: ComponentId) -> Option<u64> {
    FORMAT_1.iter().find(|l| l.0 == id.0).map(|l| l.3)
}
