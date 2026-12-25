//! The local player's own values of what is drawn (docs/spec/logic.md 7.5; render.md 7.1): fields of an object's
//! `Standard`, `Light` or player's shader's inputs that are per-player, as this player has them. The view carries the shared values; these
//! replace them in this machine's picture only. A capture draws what the world holds ([`crate::scene::Scene::simulated`]), so
//! it never takes them.

use std::collections::BTreeMap;
use std::sync::Arc;

use pe_seams::{Appearance, Custom, Hash, Light, Material, ObjectId};

/// One object's own values: `None` leaves the shared one.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OwnLook {
    pub base_color: Option<[f32; 4]>,
    pub emissive: Option<[f32; 3]>,
    pub roughness: Option<f32>,
    pub metalness: Option<f32>,
    pub light_color: Option<[f32; 3]>,
    pub light_intensity: Option<f32>,
    pub light_range: Option<f32>,
    /// Of a player's shader, each over those before it.
    pub inputs: Vec<OwnInput>,
}

/// The player's own numbers for one input of a shader: the words from `first` on ([`Custom::words`]).
#[derive(Clone, Debug, PartialEq)]
pub struct OwnInput {
    /// The version they are for: a material that has another by now keeps the shared ones.
    pub shader: Hash,
    pub first: u32,
    pub words: Vec<u32>,
}

pub type OwnLooks = BTreeMap<ObjectId, OwnLook>;

/// Where a presenter takes them from, once per display frame: the newest there are, without waiting for anyone.
pub type OwnLooksSource = fn() -> Arc<OwnLooks>;

fn put<T>(to: &mut T, own: Option<T>) {
    if let Some(v) = own {
        *to = v;
    }
}

impl OwnLook {
    pub fn appearance(&self, mut a: Appearance) -> Appearance {
        put(&mut a.base_color, self.base_color);
        put(&mut a.emissive, self.emissive);
        put(&mut a.roughness, self.roughness);
        put(&mut a.metalness, self.metalness);
        a
    }

    /// `m` with the player's own inputs for its shader.
    pub fn material(&self, m: Arc<Material>) -> Arc<Material> {
        let Some(c) = &m.custom else { return m };
        let mine = || self.inputs.iter().filter(|i| i.shader == c.shader);
        if mine().next().is_none() {
            return m;
        }
        let mut words = c.words.to_vec();
        for i in mine() {
            let to = words.get_mut(i.first as usize..).and_then(|w| w.get_mut(..i.words.len()));
            if let Some(to) = to {
                to.copy_from_slice(&i.words);
            }
        }
        let custom = Some(Custom { words: words.into(), ..c.clone() });
        Arc::new(Material { custom, ..(*m).clone() })
    }

    pub fn light(&self, mut l: Light) -> Light {
        put(&mut l.color, self.light_color);
        put(&mut l.intensity, self.light_intensity);
        put(&mut l.range, self.light_range);
        l
    }
}
