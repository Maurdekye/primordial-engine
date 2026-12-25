//! What a `remove_script` would do, as the API says it (api.md 7; world-model.md 7.9a): pe-world's plan for the caller,
//! with names, and the other scripts that use the one removed.

use std::sync::Arc;

use pe_core::{MemberKey, ObjectId};
use pe_seams::Version;
use pe_seams::replica::OrderInputs;
use pe_seams::world_api::{ObjectBrief, ObjectList, ScriptRemoval, ScriptUse};
use pe_world::WorldSnapshot;
use pe_world::script::{AssetId, TAG_NAME, is_kept_for_it};

use crate::builds::Builds;

/// What a player calls script `a`: the names of its own components, for want of a name of its own.
pub fn script_name(snap: &WorldSnapshot, a: &AssetId) -> String {
    let of = |ids: &[pe_sim::ComponentId]| {
        let names = ids.iter().filter_map(|&c| snap.component_desc(c)).map(|d| d.name().to_string());
        names.filter(|n| n != TAG_NAME && !is_kept_for_it(n)).collect::<Vec<_>>()
    };
    let running = snap.modules().get(a).map(|m| of(&m.components));
    let idle = || snap.idle_scripts().get(a).map(|i| of(&i.components));
    let waiting = || snap.pending().get(a).map(|p| of(&p.components));
    let mut names = running.or_else(idle).or_else(waiting).unwrap_or_default();
    names.sort();
    match names.as_slice() {
        [] => format!("Script {}", &crate::resolve::asset_text(a)[2..10]),
        [one] => one.clone(),
        [one, two] => format!("{one} and {two}"),
        [one, two, more @ ..] => format!("{one}, {two} and {} more", more.len()),
    }
}

/// The version of `a` to name in a removal: the one that waits for its builds, since it keeps its version when it starts,
/// else the running one, the idle entry's or a voided commit's. `None` for a script the world doesn't have.
pub fn version_to_name(snap: &WorldSnapshot, a: &AssetId) -> Option<Version> {
    let pending = snap.pending().get(a);
    let waiting = pending.filter(|p| p.void.is_none()).map(|p| p.version);
    let running = || snap.modules().get(a).map(|m| m.version);
    let idle = || snap.idle_scripts().get(a).map(|i| i.version);
    waiting.or_else(running).or_else(idle).or_else(|| pending.map(|p| p.version))
}

/// The objects of `ids` as a list, by name where they are still there.
fn list(snap: &WorldSnapshot, ids: &[ObjectId]) -> ObjectList {
    let brief = |&id: &ObjectId| {
        crate::outcome::brief(snap, id).unwrap_or_else(|| ObjectBrief { id: id.into(), name: String::new() })
    };
    ObjectList { count: ids.len() as u64, objects: ids.iter().take(ObjectList::MOST).map(brief).collect() }
}

/// What `by`'s removal of script `a` from `snap` would do. `inputs` and `builds` say which of the scripts that run here use
/// it. `None` for a script the world doesn't have.
pub fn report(
    snap: &WorldSnapshot,
    a: &AssetId,
    by: MemberKey,
    inputs: &OrderInputs,
    builds: Option<&Arc<dyn Builds>>,
) -> Option<ScriptRemoval> {
    let plan = snap.removal(a, by)?;
    let known = |s: &AssetId| builds.is_some() && inputs.scripts.iter().any(|x| x.asset == *s);
    // A shader uses no script.
    let idle = snap.idle_scripts().iter().filter(|(_, i)| i.kind != pe_world::script::Kind::Shader).map(|(s, _)| s);
    let others = snap.modules().keys().chain(idle).filter(|s| *s != a);
    let unknown = others.filter(|s| !known(s)).count() as u32;
    let used_by = builds.map(|b| b.uses(*a, inputs)).unwrap_or_default().into_iter().map(|(s, stops)| ScriptUse {
        script: crate::resolve::asset_text(&s),
        name: script_name(snap, &s),
        stops,
    });
    Some(ScriptRemoval {
        version: crate::world::version_text(&version_to_name(snap, a)?),
        loses_data: list(snap, &plan.data),
        loses_mark: list(snap, &plan.marked),
        deleted: list(snap, &plan.gone),
        protected: list(snap, &plan.protected),
        used_by: used_by.collect(),
        unknown,
    })
}
