//! The ports pe-api reads and writes through (api.md section 3, 11). pe-app implements them over pe-world's snapshot,
//! the simulation thread's edit queue, pe-render's capture and pe-logic's check; tests use in-memory stand-ins.
//!
//! The snapshot port is deliberately narrow: what `query`, selector resolution and the default `if_version` need,
//! read from one published frame. Field values come out as the JSON forms of api.md 4.4, already converted by the
//! adapter (pe-world's rows and the schema stay on that side), with positions in the frame the caller names.

use std::collections::BTreeMap;

use crate::reach::Reach;
use pe_seams::world_api::{Frame, Json, MemberId, ObjRef, ObjectId, Version};

/// One object as `query` reports it, without its component values.
#[derive(Clone, Debug, PartialEq)]
pub struct ObjInfo {
    pub id: ObjectId,
    pub name: String,
    pub parent: Option<ObjectId>,
    pub version: Version,
    pub creator: MemberId,
    pub held_by: Option<MemberId>,
    pub protected_by: Option<MemberId>,
    /// Component type names, instances after the first as `Type#n` (api.md 4.1); a script's component by its full form
    /// (`Name@a:<64 hex>`) where its bare name doesn't single it out on this object (`crate::names`).
    pub types: Vec<String>,
    /// Those of `types` that are switched off by themselves, whatever the object is.
    pub off_types: Vec<String>,
}

/// A link of an object: which element of which field, by the field's place in the component.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct LinkOn {
    pub component: pe_sim::ComponentId,
    pub field: u16,
    pub element: u32,
}

/// Where a link of an object leads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Link {
    pub on: LinkOn,
    pub to: ObjectId,
    /// It leads to a material, which things share on purpose.
    pub shared: bool,
}

/// One published frame of the world, read-only (api.md 9.1). Implementations must be cheap to hold for one call
/// (structural sharing) and must give the same answers for as long as they are held.
pub trait Snapshot: Send + Sync {
    fn frame(&self) -> Frame;
    fn final_frame(&self) -> Frame;
    /// What part of the world this is; `None` for all of it ([`crate::reach`]).
    fn reach(&self) -> Option<&dyn Reach> {
        None
    }
    /// The caller's own head, as `"me"` names it.
    fn me(&self) -> Option<ObjectId> {
        None
    }
    /// Root objects, in a stable order.
    fn roots(&self) -> Vec<ObjectId>;
    /// Every object, in a stable order (the order paging follows).
    fn all(&self) -> Vec<ObjectId>;
    fn info(&self, id: ObjectId) -> Option<ObjInfo>;
    /// The cell the object's thing lies in, by the world's own reckoning, as `CellPart::cell` names it. `None` where the
    /// world isn't kept by cell, and for what has no place.
    fn cell(&self, _id: ObjectId) -> Option<String> {
        None
    }
    /// Whether the object is switched off, itself or by something above it.
    fn off(&self, _id: ObjectId) -> bool {
        false
    }
    /// Children in their order.
    fn children(&self, id: ObjectId) -> Vec<ObjectId>;
    /// A mark of which children it has, whatever their order (`pe_world::WorldSnapshot::children_mark`).
    fn children_mark(&self, _id: ObjectId) -> u128 {
        0
    }
    /// One component's fields as JSON, positions given relative to `frame` (`"parent"`, an object, `"me"`,
    /// `"world_origin"`; a root's default is its exact `"pos"`, api.md 4.4).
    fn fields(&self, id: ObjectId, component: &str, frame: &ObjRef) -> Option<BTreeMap<String, Json>>;
    /// A projection's read of `name` on one object: its one component keyed by `name`, or, where the bare name is
    /// ambiguous on the object, every match keyed by its full form (api.md 4.3; ruling).
    fn projected(&self, id: ObjectId, name: &str, frame: &ObjRef) -> Vec<(String, BTreeMap<String, Json>)> {
        self.fields(id, name, frame).map(|f| (name.to_string(), f)).into_iter().collect()
    }
    /// Whether the object has a component `name` names, read with no object in mind: a bare name matches any
    /// component so named, a qualified one only its own (`crate::names`). One that is switched off by itself counts only
    /// with `disabled`.
    fn has(&self, info: &ObjInfo, name: &str, disabled: bool) -> bool {
        let named = |x: &&String| *x == name || x.split(['#', '@']).next() == Some(name);
        info.types.iter().filter(named).any(|x| disabled || !info.off_types.contains(x))
    }
    /// The scripts attached to `id`: those whose active version's tag it carries. None by default.
    fn attached(&self, _id: ObjectId) -> Vec<pe_world::script::AssetId> {
        Vec::new()
    }
    /// What a copy of `id` takes, itself first, in the order in which the copies are numbered: all there is below it, or only
    /// its parts where others may have put more on it (world-model.md 3.5a). At most the first `most`, and no more is gone
    /// through.
    fn copied_with(&self, id: ObjectId, most: usize) -> Vec<ObjectId> {
        let (mut out, mut stack) = (vec![], vec![id]);
        while let Some(x) = stack.pop().filter(|_| out.len() < most) {
            out.push(x);
            stack.extend(self.children(x).into_iter().rev());
        }
        out
    }
    /// The links of `id` that an edit can point elsewhere, but for those to something that is gone. None by default.
    fn links(&self, _id: ObjectId) -> Vec<Link> {
        Vec::new()
    }
    /// Whether `field` (`Component.field`) holds a link in any component of that name. No by default.
    fn is_link(&self, _field: &str) -> bool {
        false
    }
    /// Distance in metres between two objects' world positions, or from the caller's own head for `"me"`
    /// (`near`, api.md 5.2). None when either is unknown.
    fn distance(&self, a: ObjectId, b: &ObjRef) -> Option<f64>;
}

/// Where snapshots come from: the newest published frame, the newest final one, or one still retained.
pub trait SnapshotSource {
    type World;
    fn latest(&self) -> Self::World;
    fn final_(&self) -> Self::World;
    fn at(&self, frame: Frame) -> Option<Self::World>;
}
