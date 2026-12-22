//! The local player's own values of what is drawn (docs/spec/logic.md 7.5; render.md 7.1): fields of an object's
//! `Appearance` and `Light` that are per-player, as this player has them. The view carries the shared values; these
//! replace them in this machine's picture only. A capture draws what the world holds ([`crate::scene::Scene::simulated`]), so
//! it never takes them.

use std::collections::BTreeMap;
use std::sync::Arc;

use pe_seams::{Appearance, Light, ObjectId};

/// One object's own values: `None` leaves the shared one.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct OwnLook {
    pub base_color: Option<[f32; 4]>,
    pub emissive: Option<[f32; 3]>,
    pub roughness: Option<f32>,
    pub metalness: Option<f32>,
    pub light_color: Option<[f32; 3]>,
    pub light_intensity: Option<f32>,
    pub light_range: Option<f32>,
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

    pub fn light(&self, mut l: Light) -> Light {
        put(&mut l.color, self.light_color);
        put(&mut l.intensity, self.light_intensity);
        put(&mut l.range, self.light_range);
        l
    }
}
