//! How the API names component types (api.md 4.3; ruling, after @fable-reviewer).
//!
//! pe-world's registry keeps every script version's components, and every version has its own tag, `pe.tag`. The
//! API shows only what an object can have:
//! - **Visible:** the engine's components (ids below `SCRIPT_ID_FLOOR`, `Node` left out) and the components of each
//!   script's active version (`ModuleRow.components`) or, while none runs, of its idle entry (`IdleScript`, a first
//!   version that waits among them), tags left out. Any other pending, voided or replaced version's components never
//!   resolve and are never listed; a tag is reached only through `attach`/`detach`.
//! - **A call that names an object** resolves a bare name among the engine's components and those of the scripts
//!   attached to that object (whose active tag it carries). Two matches are refused as ambiguous, with the
//!   qualified forms; an engine name a script attached there also declares is ambiguous too, so a later engine
//!   component can never silently rebind a saved name. No match, where some script declares the name, is refused
//!   with "attach the script first".
//! - **A call with no object** (a world query's `has`, `schema`): a read takes every match.
//! - **Qualified forms** are always accepted: `Name@a:<hex>`, any unique prefix of at least [`MIN_PREFIX`] hex
//!   digits, and `Name@engine`. Responses print the full form (all 64 digits) wherever a bare name wouldn't single
//!   the component out on that object.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};

use pe_sim::ComponentId;
use pe_world::WorldSnapshot;
use pe_world::script::{AssetId, SCRIPT_ID_FLOOR, TAG_NAME};

use crate::resolve::asset_text;

/// The qualifier of an engine component's always-accepted form, `Transform@engine`.
pub const ENGINE: &str = "engine";

/// The fewest hex digits a script qualifier's prefix may have.
pub const MIN_PREFIX: usize = 4;

/// Why a name names no single component.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NameError {
    /// Nothing visible has the name.
    Unknown,
    /// More than one component, by their full forms.
    Ambiguous(Vec<String>),
    /// Only scripts not attached to the object declare it, by their full forms.
    NotAttached(Vec<String>),
    /// A script qualifier's prefix that is too short, or matches more than one script (those, in full).
    Prefix(Vec<String>),
}

/// What replaced each engine component whose name is gone (world-model.md 3.2b), for whoever still uses it.
const MOVED: [(&str, &str); 3] = [
    (
        "Shape",
        "Shape is now two components: Collider for what's solid and Renderer for what's drawn. Set both to resize an \
         object. Its density is Body.density.",
    ),
    (
        "Appearance",
        "Appearance is now Standard, on an object with a Material: color (was base), emissive, roughness, metalness and \
         their textures. The Renderer of an object says which Material it has.",
    ),
    ("Picture", "Picture is now a Renderer with a flat mesh, and a Material whose Standard.color_map is the picture."),
];

/// The first component name in `s` that is an engine component's old one.
pub fn old_in(s: &pe_seams::world_api::Selector) -> Option<&str> {
    use pe_seams::world_api::Selector;
    match s {
        Selector::Has(t) if moved(t).is_some() => Some(t),
        Selector::All(all) => all.iter().find_map(old_in),
        _ => None,
    }
}

/// What to use instead of `name`, if it is an engine component's old name.
pub fn moved(name: &str) -> Option<&'static str> {
    let bare = split(name).0;
    MOVED.iter().find(|m| m.0 == bare).map(|m| m.1)
}

impl NameError {
    /// The refusal's text for `name`, for a call that `on_object` names an object or not.
    pub fn message(&self, name: &str) -> String {
        match self {
            NameError::Unknown => match moved(name) {
                Some(now) => now.to_string(),
                None => format!("There is no component {name:?}; schema lists them."),
            },
            NameError::Ambiguous(all) => {
                format!("{name:?} names more than one component here; name one: {}.", all.join(", "))
            }
            NameError::NotAttached(all) => format!(
                "No script attached to the object declares {name:?}; attach the script first, or for a shader's inputs set \
                 Material.shader ({}).",
                all.join(", ")
            ),
            NameError::Prefix(all) if all.is_empty() => {
                format!("{name:?}: a script qualifier needs at least {MIN_PREFIX} hex digits after \"a:\".")
            }
            NameError::Prefix(all) => {
                format!("{name:?}'s script qualifier matches {}; give more digits.", all.join(", "))
            }
        }
    }
}

/// A name as written: bare, or with its qualifier.
enum Qualifier<'s> {
    None,
    Engine,
    Script(&'s str),
}

fn split(name: &str) -> (&str, Qualifier<'_>) {
    match name.rsplit_once('@') {
        Some((bare, ENGINE)) => (bare, Qualifier::Engine),
        Some((bare, q)) if q.starts_with("a:") => (bare, Qualifier::Script(&q[2..])),
        _ => (name, Qualifier::None),
    }
}

/// Whether the game can have domains that aren't there whole for everybody ([`offer_range`]).
static RANGES: AtomicBool = AtomicBool::new(false);

#[cfg(test)]
thread_local! {
    /// [`offer_range`] for one test alone.
    pub(crate) static HERE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// From here on every domain with settings shows `SimRange`, how far things are there, also one that never had it: whoever sets it
/// brings it in. Without this only a domain that has it does, since nobody could join one that got it.
pub fn offer_range(on: bool) {
    RANGES.store(on, Ordering::Relaxed);
}

/// One snapshot's visible component types and their names. Owned, so a view can keep it.
#[derive(Clone, Debug, Default)]
pub struct Names {
    /// Every visible component's bare name.
    name_of: BTreeMap<ComponentId, String>,
    /// Visible components by bare name, in registry order.
    by_name: BTreeMap<String, Vec<ComponentId>>,
    /// Each active version's or idle entry's components, tags left out: their script.
    script_of: BTreeMap<ComponentId, AssetId>,
    /// Each active version's or idle entry's tag, by script.
    tags: BTreeMap<AssetId, ComponentId>,
    /// Each player's shader's component: a shader has no tag (world-model.md 7.9c).
    shaders: BTreeMap<AssetId, ComponentId>,
}

impl Names {
    pub fn new(snap: &WorldSnapshot) -> Names {
        #[cfg(test)]
        let here = HERE.get();
        #[cfg(not(test))]
        let here = false;
        let ranges = here || RANGES.load(Ordering::Relaxed);
        let mut n = Names::default();
        let mut active: BTreeMap<ComponentId, AssetId> = BTreeMap::new();
        // A script without a running version shows its idle entry's: they can be on objects already (logic.md 6.2c).
        let running = snap.modules().iter().map(|(a, m)| (a, &m.components));
        for (a, components) in running.chain(snap.idle_scripts().iter().map(|(a, i)| (a, &i.components))) {
            for c in components {
                active.insert(*c, *a);
            }
        }
        let shaders = snap.idle_scripts().iter().filter(|(_, i)| i.kind == pe_world::script::Kind::Shader);
        n.shaders = shaders.filter_map(|(a, i)| Some((*a, *i.components.first()?))).collect();
        for d in snap.schema() {
            let id = d.id();
            let visible = if id.0 < SCRIPT_ID_FLOOR {
                id != ComponentId::NODE
            } else if let Some(a) = active.get(&id) {
                if d.name() == TAG_NAME {
                    n.tags.insert(*a, id);
                    false
                } else if pe_world::script::is_kept_for_it(d.name()) {
                    false
                } else {
                    n.script_of.insert(id, *a);
                    true
                }
            } else {
                false
            };
            if visible {
                n.name_of.insert(id, d.name().to_string());
                n.by_name.entry(d.name().to_string()).or_default().push(id);
            }
        }
        let range = pe_world::components::ids::SIM_RANGE;
        if let Some(d) = snap.component_desc(range).filter(|_| ranges && !n.visible(range)) {
            n.name_of.insert(range, d.name().to_string());
            n.by_name.entry(d.name().to_string()).or_default().push(range);
        }
        n
    }

    /// Whether the API shows `c` at all.
    pub fn visible(&self, c: ComponentId) -> bool {
        self.name_of.contains_key(&c)
    }

    /// The script whose active version declares `c`; `None` for an engine component.
    pub fn script_of(&self, c: ComponentId) -> Option<AssetId> {
        self.script_of.get(&c).copied()
    }

    /// Whether `c` of `obj` is off by itself: switched off, or its script's tag is, since then the object doesn't have that
    /// script (world-model.md 3.2c).
    pub fn off_alone(&self, snap: &WorldSnapshot, obj: pe_core::ObjectId, c: ComponentId) -> bool {
        let tag = self.script_of(c).and_then(|a| self.tags.get(&a));
        [Some(&c), tag].into_iter().flatten().any(|c| pe_world::switch::alone_off(snap.store(), obj, *c))
    }

    /// `c`'s bare name, if visible.
    pub fn bare(&self, c: ComponentId) -> Option<&str> {
        self.name_of.get(&c).map(String::as_str)
    }

    /// `c`'s full form: `Name@a:<64 hex>` for a script's, `Name@engine` for the engine's.
    pub fn full(&self, c: ComponentId) -> Option<String> {
        let bare = self.bare(c)?;
        Some(match self.script_of(c) {
            Some(a) => format!("{bare}@{}", asset_text(&a)),
            None => format!("{bare}@{ENGINE}"),
        })
    }

    /// The active tag of each script, for attach state.
    pub fn tags(&self) -> impl Iterator<Item = (&AssetId, &ComponentId)> {
        self.tags.iter()
    }

    /// The scripts attached to `obj`: those whose active version's tag it carries, and the shaders its `Material` names or
    /// whose inputs it has.
    pub fn attached(&self, snap: &WorldSnapshot, obj: pe_core::ObjectId) -> Vec<AssetId> {
        let named = || {
            let m = snap.raw_row(obj, pe_world::components::ids::MATERIAL)?;
            m.first_chunk::<32>().copied()
        };
        let named = if self.shaders.is_empty() { None } else { named() };
        let on = |c: &ComponentId| snap.row_tag_of(obj, *c).is_some();
        let shaders = self.shaders.iter().filter(|(a, c)| named == Some(**a) || on(c)).map(|(a, _)| *a);
        self.tags.iter().filter(|(_, t)| on(t)).map(|(a, _)| *a).chain(shaders).collect()
    }

    /// The visible components `obj` has a row of, in registry order.
    pub fn on(&self, snap: &WorldSnapshot, obj: pe_core::ObjectId) -> Vec<ComponentId> {
        snap.components_on(obj).into_iter().filter(|c| self.visible(*c)).collect()
    }

    /// The script a qualifier's prefix names, among scripts with an active version.
    fn script(&self, hex: &str) -> Result<AssetId, NameError> {
        // Hex digits in either case; responses print lowercase.
        if hex.len() < MIN_PREFIX || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(NameError::Prefix(vec![]));
        }
        let hex = hex.to_ascii_lowercase();
        let hex = hex.as_str();
        let mut found = self.tags.keys().chain(self.shaders.keys()).filter(|a| asset_text(a)[2..].starts_with(hex));
        match (found.next(), found.next()) {
            (Some(a), None) => Ok(*a),
            (None, _) => Err(NameError::Unknown),
            (Some(a), Some(b)) => {
                let mut all = vec![asset_text(a), asset_text(b)];
                all.extend(found.map(asset_text));
                Err(NameError::Prefix(all))
            }
        }
    }

    /// The one component a qualified name names, whatever is attached.
    fn qualified(&self, bare: &str, q: Qualifier<'_>) -> Result<ComponentId, NameError> {
        let ids = self.by_name.get(bare).map(Vec::as_slice).unwrap_or_default();
        match q {
            Qualifier::Engine => ids.iter().copied().find(|c| self.script_of(*c).is_none()).ok_or(NameError::Unknown),
            Qualifier::Script(hex) => {
                let a = self.script(hex)?;
                ids.iter().copied().find(|c| self.script_of(*c) == Some(a)).ok_or(NameError::Unknown)
            }
            Qualifier::None => unreachable!("bare names resolve by context"),
        }
    }

    /// The component `name` names on an object to which `attached` are attached (a call that names an object).
    pub fn resolve_on(&self, attached: &[AssetId], name: &str) -> Result<ComponentId, NameError> {
        let (bare, q) = split(name);
        if !matches!(q, Qualifier::None) {
            return self.qualified(bare, q);
        }
        let ids = self.by_name.get(bare).map(Vec::as_slice).unwrap_or_default();
        let here: Vec<ComponentId> =
            ids.iter().copied().filter(|c| self.script_of(*c).is_none_or(|a| attached.contains(&a))).collect();
        let full = |cs: &[ComponentId]| cs.iter().filter_map(|c| self.full(*c)).collect::<Vec<_>>();
        match here[..] {
            [c] => Ok(c),
            [] if ids.is_empty() => Err(NameError::Unknown),
            [] => Err(NameError::NotAttached(full(ids))),
            _ => Err(NameError::Ambiguous(full(&here))),
        }
    }

    /// Every component `name` names, for a read with no object (a world query's `has`, `schema`).
    pub fn resolve_all(&self, name: &str) -> Result<Vec<ComponentId>, NameError> {
        let (bare, q) = split(name);
        if !matches!(q, Qualifier::None) {
            return self.qualified(bare, q).map(|c| vec![c]);
        }
        match self.by_name.get(bare) {
            Some(ids) if !ids.is_empty() => Ok(ids.clone()),
            _ => Err(NameError::Unknown),
        }
    }

    /// [`moved`], unless a script here declares the name.
    pub fn moved(&self, name: &str) -> Option<&'static str> {
        moved(name).filter(|_| self.resolve_all(name).is_err())
    }

    /// How a response names `c` on an object to which `attached` are attached: bare where the bare name resolves to
    /// it there, its full form otherwise.
    pub fn shown_on(&self, attached: &[AssetId], c: ComponentId) -> Option<String> {
        let bare = self.bare(c)?;
        if self.resolve_on(attached, bare) == Ok(c) { Some(bare.to_string()) } else { self.full(c) }
    }
}
