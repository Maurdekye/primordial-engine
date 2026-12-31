//! (Every player holds the whole domain; `regions/96`) What somebody says of a place that others aren't in is taken only if it could have happened there. This says of
//! every field and every table by which way it can come to be another, and so what whoever hears of it can hold it against.
//!
//! - **Everybody has every signed edit,** and the state from before it. So a name, a wall or a protection that is another all of a sudden, without an edit or a
//!   script that writes it, never happened: whoever says so has a changed game, or one that computes wrongly.
//! - **Of what moves, and of what players do there, nobody else can know.** Throwing a loose thing about is what anybody may do there anyway.
//! - **Whoever adds a component, a field or a table has to say here which it is.** A test goes through all there are. What isn't in here is taken, and counted.

use pe_sim::ComponentId;

use crate::components::ids;
use crate::tree::table;
use crate::world::World;

/// By which way something in a place can come to be another.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Says {
    /// A signed edit, or a script on the thing that writes this field. World logic sets some of these along with an edit: who made a thing and when, and its
    /// size where nobody named one.
    Edit,
    /// Where something is. As [`Says::Edit`] for what is fixed; what moves freely is wherever it was thrown.
    Place,
    /// Only whoever was there can say: what moves, what is held, what players do with their hands and bodies, and what the engine keeps of all that.
    There,
    /// That something is gone. It is looked at with the thing itself, not row by row.
    Gone,
    /// It lies in no place, so everybody has it from the actions alone. Nobody takes it from an answer.
    Nowhere,
}

/// Fields of one component of which the same goes.
struct Fields(ComponentId, Says, &'static [&'static str]);

/// Every field of the engine's own components, but for those that only fill a row up (`_pad`), which are always zero.
const FIELDS: &[Fields] = &[
    // An object that hung on something that a script destroyed hangs on nothing afterwards: that goes with what is gone.
    Fields(ComponentId::NODE, Says::Edit, &["parent", "place", "creator", "version_entry", "version_op", "made"]),
    // World logic's, by what else there is.
    Fields(ComponentId::NODE, Says::There, &["apart"]),
    Fields(ComponentId::TRANSFORM, Says::Place, &["chunk", "pos", "rot"]),
    Fields(ComponentId::TRANSFORM, Says::Edit, &["scale"]),
    Fields(ids::NAME, Says::Edit, &["text"]),
    Fields(ids::BODY_STATE, Says::There, &["linear", "angular", "sleep_time", "awake", "digest"]),
    Fields(ids::LIGHT, Says::Edit, &["kind", "intensity", "range", "color", "inner_angle", "outer_angle"]),
    // Their player's own inputs, which go only to those near them.
    Fields(
        ids::HAND,
        Says::There,
        &[
            "owner",
            "stamp",
            "prev_stamp",
            "span",
            "prev_span",
            "side",
            "grip",
            "strength",
            "engaged",
            "has_prev",
            "mode",
        ],
    ),
    Fields(ids::SIM_SIZE, Says::Edit, &["metres"]),
    Fields(ids::PROTECTION, Says::Edit, &["owner"]),
    Fields(
        ids::PLAYER,
        Says::There,
        &[
            "owner",
            "stamp",
            "span",
            "heading",
            "stick_yaw",
            "jumps",
            "prev_heading",
            "stick",
            "tracked",
            "jump",
            "head_pos",
            "head_rot",
            "prev_head",
            "moved",
            "away",
            "prev_feet",
        ],
    ),
    Fields(ids::PLAYER_NAME, Says::There, &["len", "text"]),
    Fields(ids::LIMITS, Says::Nowhere, &["max_shapes"]),
    Fields(ids::ACCESS, Says::Nowhere, &["reach", "joinable", "browsable", "private"]),
    Fields(ids::INVITED, Says::Nowhere, &["count", "keys", "by_name"]),
    Fields(ids::SCRIPTS_HELD, Says::Nowhere, &["reserved"]),
    Fields(ids::SIM_RANGE, Says::Nowhere, &["angle", "finest", "largest"]),
    Fields(ids::FOLDER, Says::Edit, &["flags"]),
    Fields(ids::STARTER, Says::Edit, &["key"]),
    Fields(ids::ONE_THING, Says::Edit, &["flags"]),
    Fields(ids::SEPARATE, Says::Edit, &["flags"]),
    Fields(ids::SOUND, Says::Edit, &["kind", "generator", "flags", "seed", "gain", "radius", "params", "asset"]),
    Fields(ids::FILE, Says::Edit, &["content", "len", "kind", "card"]),
    // Where it is in its playing follows from the row and the frame, so the row changes only when somebody presses something.
    Fields(ids::PLAYBACK, Says::Edit, &["position", "anchor", "duration", "period", "playing"]),
    Fields(ids::PLAYLIST, Says::Edit, &["clips", "lengths", "gap", "flags"]),
    Fields(ids::RENDERER, Says::Edit, &["mesh", "material", "size", "active", "shadows"]),
    Fields(ids::COLLIDER, Says::Edit, &["mesh", "kind", "size", "density", "own_density", "active"]),
    Fields(
        ids::RIGID_BODY,
        Says::Edit,
        &[
            "kind",
            "friction",
            "restitution",
            "linear_damping",
            "angular_damping",
            "rolling_resistance",
            "gravity_scale",
            "density",
            "bullet",
            "may_sleep",
            "grabbable",
            "active",
        ],
    ),
    Fields(ids::MATERIAL, Says::Edit, &["shader", "blend", "both_sides"]),
    Fields(
        ids::STANDARD,
        Says::Edit,
        &[
            "color_map",
            "normal_map",
            "roughness_map",
            "metalness_map",
            "occlusion_map",
            "emissive_map",
            "color",
            "emissive",
            "roughness",
            "metalness",
            "normal_strength",
            "occlusion_strength",
            "cutoff",
            "tile",
            "offset",
            "flags",
            "unlit",
        ],
    ),
    Fields(ids::ACTIVE, Says::Edit, &["on", "off"]),
    // World logic writes it as a guest makes something, and nothing changes it after that.
    Fields(ids::MADE, Says::Edit, &["cube", "thing"]),
];

/// Of the world's tables ([`table`]), by their numbers.
const TABLES: [Says; table::COUNT] = {
    let mut of = [Says::Nowhere; table::COUNT];
    // Who holds what, and what players sent for their hands and for the things there: that goes only to those near them.
    of[table::CLAIMS as usize] = Says::There;
    of[table::COOLDOWNS as usize] = Says::There;
    of[table::HAND_PACKS as usize] = Says::There;
    of[table::FEED as usize] = Says::There;
    // Its rows for one object. Those for a whole component belong to no place, and come with a script's version.
    of[table::FIELD_MODES as usize] = Says::Edit;
    of[table::TOMBSTONES as usize] = Says::Gone;
    // What the engine keeps of what happened there.
    of[table::HAPPENED as usize] = Says::There;
    of[table::SOUGHT as usize] = Says::There;
    of[table::STOPS as usize] = Says::There;
    of
};

/// By which way a field of an engine component changes. `None` for one that nobody has put down here, and for a script's component ([`World::who_says`]).
pub fn of_field(c: ComponentId, field: &str) -> Option<Says> {
    if FIELDS.iter().any(|f| f.0 == c) && field.starts_with('_') {
        return Some(Says::Edit);
    }
    FIELDS.iter().find(|f| f.0 == c && f.2.contains(&field)).map(|f| f.1)
}

/// The same of a table by its number ([`table`]).
pub fn of_table(t: u8) -> Option<Says> {
    TABLES.get(usize::from(t)).copied()
}

impl World {
    /// By which way the field `n` of component `c` changes, also of a script's. Which scripts there are on a thing only edits change. What a script keeps in
    /// its own components is [`Says::Edit`] too: whether one that is on the thing writes that field, its version says. What the runner notes beside
    /// ([`World::marks`]) only whoever runs it knows. `None` for one that isn't put down here.
    pub fn who_says(&self, c: ComponentId, n: usize) -> Option<Says> {
        if c.0 >= ComponentId::FIRST_USER {
            return Some(if self.is_marks(c) { Says::There } else { Says::Edit });
        }
        of_field(c, &self.store.registry().get(c)?.fields().get(n)?.name)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use pe_sim::{Component, ComponentDesc, Node, Transform};

    use super::*;
    use crate::components::*;
    use crate::script::ENGINE_COMPONENTS;

    /// Every engine component there is.
    fn all() -> Vec<ComponentDesc> {
        let more = [
            Node::desc(),
            Transform::desc(),
            Player::desc(),
            Limits::desc(),
            Folder::desc(),
            Starter::desc(),
            Access::desc(),
            Invited::desc(),
            PlayerName::desc(),
            ScriptsHeld::desc(),
            Made::desc(),
            SimRange::desc(),
        ];
        let mut of: BTreeMap<ComponentId, ComponentDesc> = more.into_iter().map(|d| (d.id(), d)).collect();
        of.extend(engine_registry().iter().map(|d| (d.id(), d.clone())));
        of.into_values().collect()
    }

    /// Whoever adds a component or a field says here how it can change. Red with any one left out of the table, or named there and gone.
    #[test]
    fn every_field_is_put_down_once() {
        let all = all();
        let is: BTreeSet<ComponentId> = all.iter().map(|d| d.id()).collect();
        let not = |c: &ComponentId| ids::RESERVED.contains(c) || ids::RETIRED.contains(c) || old::IDS.contains(c);
        let should: BTreeSet<ComponentId> = (1..=ids::LAST.0).map(ComponentId).filter(|c| !not(c)).collect();
        assert_eq!(is, should, "a component that this test doesn't know");
        for d in &all {
            let mut put: Vec<&str> =
                FIELDS.iter().filter(|f| f.0 == d.id()).flat_map(|f| f.2.iter().copied()).collect();
            let mut has: Vec<&str> =
                d.fields().iter().map(|f| f.name.as_str()).filter(|n| !n.starts_with('_')).collect();
            put.sort_unstable();
            has.sort_unstable();
            assert_eq!(put, has, "{}: how does each of its fields change?", d.name());
        }
        assert!(FIELDS.iter().all(|f| is.contains(&f.0)), "of a component that isn't there any more");
    }

    /// What everybody has from the actions alone is taken from nobody, and so nobody can slip a setting of the whole domain in with a place. What hangs on an object
    /// that has a place is looked at. Red with a table by object said to be nowhere.
    #[test]
    fn what_belongs_to_no_place_is_taken_from_nobody() {
        for t in 0..table::COUNT as u8 {
            let by_object = crate::tree::WITH_OBJECT.contains(&t);
            assert_eq!(of_table(t) != Some(Says::Nowhere), by_object, "table {t}");
        }
        assert_eq!(of_table(table::COUNT as u8), None);
        for c in ids::OF_THE_DOMAIN {
            assert!(FIELDS.iter().filter(|f| f.0 == c).all(|f| f.1 == Says::Nowhere), "{c:?}");
        }
        let nowhere = FIELDS.iter().filter(|f| f.1 == Says::Nowhere).map(|f| f.0).collect::<BTreeSet<_>>();
        assert_eq!(nowhere, ids::OF_THE_DOMAIN.into());
    }

    /// Whatever a script may write is a field that an edit or a script changes, or a place: then its version has to say so. Red with a light's said to be known
    /// only there: any guest could turn off the lights in an admin's house.
    #[test]
    fn what_a_script_may_write_is_held_against_its_version() {
        for e in ENGINE_COMPONENTS.iter().filter(|e| e.scripts_may_write) {
            let of: Vec<Says> = FIELDS.iter().filter(|f| f.0 == e.id).map(|f| f.1).collect();
            assert!(!of.is_empty() && of.iter().all(|s| matches!(s, Says::Edit | Says::Place)), "{}: {of:?}", e.name);
        }
    }
}
