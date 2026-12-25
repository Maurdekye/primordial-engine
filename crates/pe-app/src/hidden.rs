//! Whose pictures, sounds and files this player doesn't want to see or hear (the user's ruling, 2026-12-21: anyone's media
//! shows at once, and you can hide a person's afterwards). A local setting (crate::settings): never sent, never shown to
//! the other person, and the world is the same for everyone. What a hidden person brought is still there, as a blank card
//! or board, silent.
//!
//! A thing is its creator's (world-model.md 3.1): whoever brought it in, or made the copy.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use pe_seams::view::{FrameView, SoundGenerator, ViewFlags, ViewObject};
use pe_seams::{MemberKey, Sound, ViewHas};

use crate::settings::{SetError, SettingValue, Settings, hidden_key, hidden_member};

/// The people whose media is hidden, as the settings store has them.
#[derive(Clone)]
pub struct Hidden(Arc<Inner>);

struct Inner {
    settings: Settings,
    /// The store's generation when it was last read, and the people then.
    seen: Mutex<(Option<u64>, BTreeSet<MemberKey>)>,
}

impl Hidden {
    pub fn new(settings: Settings) -> Hidden {
        Hidden(Arc::new(Inner { settings, seen: Mutex::default() }))
    }

    /// Whether `who`'s media is hidden. Cheap: asked for every picture and sound of every frame.
    pub fn hides(&self, who: &MemberKey) -> bool {
        let mut seen = self.0.seen.lock().unwrap_or_else(|e| e.into_inner());
        let now = self.0.settings.generation();
        if seen.0 != Some(now) {
            let people =
                self.0.settings.changed().iter().filter_map(|(k, _)| hidden_member(k)).map(MemberKey).collect();
            *seen = (Some(now), people);
        }
        seen.1.contains(who)
    }

    /// Whether `s` is a sound file of a person it hides. The engine's own sounds are no one's.
    pub fn silences(&self, s: &Sound) -> bool {
        matches!(&s.generator, SoundGenerator::Clips(c) if self.hides(&c.by))
    }

    pub fn set(&self, who: &MemberKey, hidden: bool) -> Result<(), SetError> {
        self.0.settings.set(&hidden_key(&who.0), SettingValue::Bool(hidden))
    }
}

/// The other people whose pictures, sounds or files are in `view`, here or not, in key order. A thing may show two
/// people's: the file one of them brought, and the images or the shader of a material the other made.
pub fn media_of(view: &FrameView) -> Vec<MemberKey> {
    let own = |o: &ViewObject| o.hand_of.filter(|_| o.flags.contains(ViewFlags::OWN_HAND)).map(|h| h.0);
    let me = view
        .heads
        .iter()
        .find(|h| h.own)
        .map(|h| h.member)
        .or_else(|| view.objects.having(ViewHas::HAND).into_iter().find_map(own));
    let of = |o: &ViewObject| {
        let sound = match o.sound.as_ref().map(|s| &s.generator) {
            Some(SoundGenerator::Clips(c)) => Some(c.by),
            _ => None,
        };
        let material = o.drawn.as_ref().filter(|d| d.material.has_media()).and_then(|d| d.material.by);
        [o.file.as_ref().map(|f| f.by).or(sound), material]
    };
    let media = view.objects.having(ViewHas::FILE | ViewHas::SOUND | ViewHas::MAPS);
    let people: BTreeSet<MemberKey> = media.into_iter().flat_map(of).flatten().filter(|k| Some(*k) != me).collect();
    people.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_person_is_hidden_until_shown_again_and_the_store_keeps_it() {
        let s = Settings::in_memory();
        let h = Hidden::new(s.clone());
        let (a, b) = (MemberKey([0xa1; 32]), MemberKey([2; 32]));
        assert!(!h.hides(&a));
        h.set(&a, true).unwrap();
        assert!(h.hides(&a) && !h.hides(&b));
        assert!(Hidden::new(s).hides(&a), "another reader of the same store");
        h.set(&a, false).unwrap();
        assert!(!h.hides(&a));
    }

    /// A view of `objects` alone.
    fn view(objects: Vec<ViewObject>) -> FrameView {
        let clock = crate::clock::LocalClock::new(pe_seams::HostTime(0), pe_seams::SimRate::DEFAULT);
        let mut v = Arc::unwrap_or_clone(crate::standin::view_at(&clock, pe_seams::Frame(1)));
        v.objects = objects.into();
        v
    }

    /// One that shows nothing and carries nothing.
    fn bare() -> ViewObject {
        ViewObject {
            id: pe_seams::ObjectId::from_u128(7),
            class: pe_seams::view::ObjectClass::World,
            pos: pe_seams::Pos::ORIGIN,
            rotation: [0.0, 0.0, 0.0, 1.0],
            scale: [1.0; 3],
            linear_velocity: [0.0; 3],
            angular_velocity: [0.0; 3],
            shape: None,
            light: None,
            sound: None,
            face: None,
            file: None,
            drawn: None,
            radius: 0.2,
            hand_of: None,
            body_of: None,
            held_by: None,
            grip: None,
            fingers: None,
            flags: ViewFlags::default(),
            version: None,
        }
    }

    /// Whoever brought a file is in the list, also when nothing shows it as one: a picture on the wall has no card.
    #[test]
    fn a_picture_s_maker_is_listed_without_a_card() {
        let by = MemberKey([8; 32]);
        let content = pe_seams::BlobRef(pe_seams::Hash([7; 32]));
        let file = pe_seams::CarriedFile { content, name: "holiday.png".into(), by };
        assert_eq!(media_of(&view(vec![bare()])), []);
        assert_eq!(media_of(&view(vec![ViewObject { file: Some(Arc::new(file)), ..bare() }])), [by]);
    }

    /// Whoever made a material with images or a shader is in the list, beside whoever brought the file it is on. One of plain values
    /// lists nobody.
    #[test]
    fn a_material_s_maker_is_listed_if_it_has_images() {
        let [one, two] = [8, 9].map(|k| MemberKey([k; 32]));
        let content = pe_seams::BlobRef(pe_seams::Hash([7; 32]));
        let file = Arc::new(pe_seams::CarriedFile { content, name: "chair.glb".into(), by: one });
        let listed =
            |file: Option<&Arc<pe_seams::CarriedFile>>, maps: pe_seams::Maps, custom: Option<pe_seams::Custom>| {
                let material = pe_seams::Material { by: Some(two), maps, custom, ..pe_seams::Material::PLAIN };
                let ball = pe_seams::Shape::Sphere { radius: 1.0 };
                let drawn = pe_seams::Drawn { material: Arc::new(material), ..pe_seams::Drawn::plain(ball, 1.0) };
                media_of(&view(vec![ViewObject { file: file.cloned(), drawn: Some(drawn), ..bare() }]))
            };
        let none = pe_seams::Maps::default();
        let bumps = pe_seams::Maps { normal: Some(content), ..none };
        assert_eq!(listed(Some(&file), none, None), [one]);
        assert_eq!(listed(Some(&file), bumps, None), [one, two]);
        let bare = (listed(None, none, None), listed(None, bumps, None));
        assert_eq!(bare, (vec![], vec![two]), "one that came from no file");
        let shader = pe_seams::Hash([6; 32]);
        let custom = pe_seams::Custom { shader, words: [].into(), images: [].into(), has_values: true };
        assert_eq!(listed(Some(&file), none, Some(custom)), [one, two]);
    }
}
